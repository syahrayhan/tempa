//! Changes to a pull request on the remote. Text a person typed travels on stdin as JSON,
//! percent-encoded inside an API path, or glued to its flag with `=`, so it is never read as a
//! flag. Merge and auto-merge only apply to the head commit the caller saw: the host checks it.
//! An approval is recorded on that commit, and on GitHub it is refused when the head has moved.

use std::path::Path;

use serde_json::{Value, json};

use crate::git::{NETWORK_TIMEOUT, absolute};
use crate::pr::{CliOutput, PrHost, opt_str, parse_json, run_cli_input, write_failed};
use crate::pr_detail::{MergeMethod, RepoId, read_cli};
use crate::reactions::{Reaction, reaction_call, refusal};
use crate::{Error, Result, is_protected_branch};

/// One change to a pull request / merge request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrAction {
    /// Merges now, only if the head is still `head`.
    Merge {
        method: MergeMethod,
        head: String,
    },
    /// Lets the host merge once its requirements are met. It never merges at once on GitHub:
    /// the host refuses when nothing is left to wait for.
    EnableAutoMerge {
        method: MergeMethod,
        head: String,
    },
    DisableAutoMerge,
    /// Marks a draft ready for review.
    Ready,
    /// Turns it back into a draft.
    Draft,
    Close,
    Reopen,
    /// Opens a pull request that reverts a merged one (GitHub only).
    Revert,
    Approve {
        head: String,
    },
    /// Lets the workflow runs that wait for a maintainer run, only while the head is still
    /// `head` (GitHub only). It runs the pull request's code.
    ApproveWorkflows {
        head: String,
    },
    /// Adds a comment; closing or reopening with a comment is this and then that.
    Comment(String),
    SetTitle(String),
    SetBody(String),
    AddLabel(String),
    RemoveLabel(String),
    AskReview(String),
    UnaskReview(String),
    /// Refused when the thread is not one of this pull request's.
    ResolveThread {
        id: String,
        resolved: bool,
    },
    /// Deletes the head branch on the remote (GitHub only). Refused unless the pull request is
    /// merged or closed, comes from the same repository and has this head branch, the branch
    /// still ends at its head commit, it is neither the default branch nor `main`, `master`,
    /// `trunk` or `develop`, and no open pull request uses it as head or base. The host deletes
    /// it only if it still ends at that commit.
    DeleteBranch(String),
    /// Adds or takes back the reader's reaction on the pull request or one of its comments,
    /// `subject` being the id [`pr_reactions`](crate::pr_reactions) gave.
    React {
        subject: String,
        content: Reaction,
        on: bool,
    },
    /// Replaces the text of one of the reader's comments, `id` being its
    /// [`PrNote`](crate::PrNote)'s. `line` is set for a comment on the diff (GitHub keeps
    /// those apart).
    EditComment {
        id: String,
        line: bool,
        body: String,
    },
}

/// One call of a host CLI.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CliCall {
    program: &'static str,
    args: Vec<String>,
    stdin: Option<String>,
    /// The repository it acts on, for the choice of `gh` login: the arguments may not say.
    pub(crate) of: Option<RepoId>,
}

impl CliCall {
    pub(crate) fn new(program: &'static str, args: &[&str]) -> Self {
        Self {
            program,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            of: None,
        }
    }

    /// The command line and what goes to stdin, for tests.
    #[cfg(test)]
    pub(crate) fn parts(&self) -> (String, Option<&str>) {
        let line = format!("{} {}", self.program, self.args.join(" "));
        (line, self.stdin.as_deref())
    }

    /// `gh api` / `glab api` with an optional JSON body on stdin.
    pub(crate) fn api(
        repo: &RepoId,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Self {
        let program = if repo.host == PrHost::GitHub {
            "gh"
        } else {
            "glab"
        };
        let mut call = Self::new(
            program,
            &["api", "--hostname", &repo.domain, "-X", method, path],
        );
        call.of = Some(repo.clone());
        if let Some(body) = body {
            call = call.json_body(body);
        }
        call
    }

    fn json_body(mut self, body: serde_json::Value) -> Self {
        self.args.extend(["--input".into(), "-".into()]);
        if self.program == "glab" {
            self.args
                .extend(["-H".into(), "Content-Type: application/json".into()]);
        }
        self.stdin = Some(body.to_string());
        self
    }
}

/// Percent-encodes `text` for one place in an API path.
pub(crate) fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn invalid(message: &str) -> Error {
    Error::InvalidInput(message.to_string())
}

pub(crate) fn check_sha(head: &str) -> Result<()> {
    if (7..=64).contains(&head.len()) && head.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(invalid(
            "the head commit is unknown; refresh the pull request first",
        ))
    }
}

fn filled<'a>(value: &'a str, what: &str) -> Result<&'a str> {
    if value.trim().is_empty() {
        Err(invalid(&format!("empty {what}")))
    } else {
        Ok(value)
    }
}

/// A value `glab` takes in a comma-separated flag. GitLab names have no commas, and `!`, `+`
/// or `-` in front would change what `--reviewer` does.
fn list_item<'a>(value: &'a str, what: &str) -> Result<&'a str> {
    let value = filled(value, what)?;
    if value.contains([',', '"', '\n', '\r']) || value.starts_with(['!', '+', '-']) {
        return Err(invalid(&format!("unsupported {what}: {value}")));
    }
    Ok(value)
}

/// The call that adds a comment to `number` in the repository of the working directory.
pub(crate) fn comment_command(host: PrHost, number: u64, body: &str) -> Result<CliCall> {
    let n = number.to_string();
    match host {
        PrHost::GitHub => Ok(CliCall {
            stdin: Some(body.to_string()),
            ..CliCall::new("gh", &["pr", "comment", &n, "--body-file", "-"])
        }),
        PrHost::GitLab => {
            let path = format!("projects/:id/merge_requests/{number}/notes");
            Ok(CliCall::new("glab", &["api", "-X", "POST", &path])
                .json_body(json!({ "body": body })))
        }
        _ => Err(invalid("origin is not a GitHub or GitLab remote")),
    }
}

/// The refusals that need nothing from the host.
fn deletable_name(branch: &str) -> Result<&str> {
    let branch = filled(branch, "branch name")?;
    if is_protected_branch(branch) || branch == "develop" || branch.split('/').any(|p| p == "..") {
        return Err(invalid(&format!("refusing to delete {branch}")));
    }
    Ok(branch)
}

/// What only the host knows and a mutation needs: a GraphQL id (of the pull request for
/// auto-merge, of the repository for a branch delete) and the commit that branch ends at.
#[derive(Debug, Default)]
pub(crate) struct Live {
    id: String,
    head: String,
    /// The merge commit message to send instead of the host's default.
    pub(crate) message: Option<String>,
    /// The squash commit message, which GitLab keeps apart from the merge one.
    pub(crate) squash_message: Option<String>,
}

/// `updateRefs` deletes a ref given an all-zero `afterOid`, and only while it is at `beforeOid`.
const DELETE_REF: &str = "mutation($repo: ID!, $ref: GitRefname!, $head: GitObjectID!) \
    { updateRefs(input: {repositoryId: $repo, refUpdates: [{name: $ref, beforeOid: $head, \
    afterOid: \"0000000000000000000000000000000000000000\"}]}) { clientMutationId } }";

fn github_command(repo: &RepoId, number: u64, action: &PrAction, live: &Live) -> Result<CliCall> {
    let n = number.to_string();
    let slug = format!("{}/{}", repo.domain, repo.path);
    let base = format!("repos/{}", repo.path);
    let pr = |verb: &str, extra: &[&str]| {
        let mut args = vec!["pr", verb, &n, "-R", &slug];
        args.extend_from_slice(extra);
        CliCall::new("gh", &args)
    };
    let api = |method, path: String, body| CliCall::api(repo, method, &path, body);
    let method_flag = |method: MergeMethod| match method {
        MergeMethod::Merge => Ok("--merge"),
        MergeMethod::Squash => Ok("--squash"),
        MergeMethod::Rebase => Ok("--rebase"),
        MergeMethod::FastForward => Err(invalid("GitHub has no fast-forward merge")),
    };
    let reviewers = |method, login: &str| {
        Ok::<_, Error>(api(
            method,
            format!("{base}/pulls/{n}/requested_reviewers"),
            Some(json!({ "reviewers": [filled(login, "reviewer")?] })),
        ))
    };
    Ok(match action {
        PrAction::React {
            subject,
            content,
            on,
        } => reaction_call(repo, subject, *content, *on)?,
        PrAction::EditComment { id, line, body } => {
            let (name, field) = if *line {
                (
                    "updatePullRequestReviewComment",
                    "pullRequestReviewCommentId",
                )
            } else {
                ("updateIssueComment", "id")
            };
            let query = format!(
                "mutation($id: ID!, $body: String!) {{ {name}(input: {{{field}: $id, body: $body}}) {{ clientMutationId }} }}"
            );
            graphql_call(
                repo,
                &query,
                &[
                    format!("id={}", thread_id(id)?),
                    format!("body={}", filled(body, "comment body")?),
                ],
            )
        }
        // Not one call: see `pr_workflows`.
        PrAction::ApproveWorkflows { .. } => {
            return Err(invalid("workflows are approved run by run"));
        }
        PrAction::Merge { method, head } => {
            check_sha(head)?;
            let mut call = pr(
                "merge",
                &[method_flag(*method)?, "--match-head-commit", head],
            );
            if let Some(message) = &live.message {
                // On stdin, so no text of the host's is read as an option.
                call.args.push("--body-file=-".into());
                call.stdin = Some(message.clone());
            }
            call
        }
        // Not `gh pr merge --auto`, which merges at once when nothing is left to wait for.
        PrAction::EnableAutoMerge { method, head } => {
            check_sha(head)?;
            let method = match method {
                MergeMethod::Merge => "MERGE",
                MergeMethod::Squash => "SQUASH",
                MergeMethod::Rebase => "REBASE",
                MergeMethod::FastForward => {
                    return Err(invalid("GitHub has no fast-forward merge"));
                }
            };
            let (declared, field) = match live.message {
                Some(_) => (", $body: String!", ", commitBody: $body"),
                None => ("", ""),
            };
            let query = format!(
                "mutation($id: ID!, $head: GitObjectID!, $method: PullRequestMergeMethod!{declared}) \
                 {{ enablePullRequestAutoMerge(input: {{pullRequestId: $id, expectedHeadOid: $head, \
                 mergeMethod: $method{field}}}) {{ clientMutationId }} }}"
            );
            let mut variables = vec![
                format!("id={}", filled(&live.id, "pull request id")?),
                format!("head={head}"),
                format!("method={method}"),
            ];
            variables.extend(live.message.as_ref().map(|body| format!("body={body}")));
            graphql_call(repo, &query, &variables)
        }
        PrAction::DisableAutoMerge => pr("merge", &["--disable-auto"]),
        PrAction::Ready => pr("ready", &[]),
        PrAction::Draft => pr("ready", &["--undo"]),
        PrAction::Close => pr("close", &[]),
        PrAction::Reopen => pr("reopen", &[]),
        PrAction::Revert => pr("revert", &[]),
        PrAction::Approve { head } => {
            check_sha(head)?;
            api(
                "POST",
                format!("{base}/pulls/{n}/reviews"),
                Some(json!({ "event": "APPROVE", "commit_id": head })),
            )
        }
        PrAction::Comment(body) => CliCall {
            stdin: Some(filled(body, "comment body")?.to_string()),
            ..pr("comment", &["--body-file", "-"])
        },
        PrAction::SetTitle(title) => api(
            "PATCH",
            format!("{base}/pulls/{n}"),
            Some(json!({ "title": filled(title, "title")? })),
        ),
        PrAction::SetBody(body) => api(
            "PATCH",
            format!("{base}/pulls/{n}"),
            Some(json!({ "body": body })),
        ),
        PrAction::AddLabel(label) => api(
            "POST",
            format!("{base}/issues/{n}/labels"),
            Some(json!({ "labels": [filled(label, "label")?] })),
        ),
        PrAction::RemoveLabel(label) => api(
            "DELETE",
            format!(
                "{base}/issues/{n}/labels/{}",
                encode(filled(label, "label")?)
            ),
            None,
        ),
        PrAction::AskReview(login) => reviewers("POST", login)?,
        PrAction::UnaskReview(login) => reviewers("DELETE", login)?,
        PrAction::ResolveThread { id, resolved } => {
            let mutation = if *resolved {
                "resolveReviewThread"
            } else {
                "unresolveReviewThread"
            };
            let query = format!(
                "mutation($id: ID!) {{ {mutation}(input: {{threadId: $id}}) \
                 {{ thread {{ id }} }} }}"
            );
            graphql_call(repo, &query, &[format!("id={}", thread_id(id)?)])
        }
        PrAction::DeleteBranch(branch) => {
            let branch = deletable_name(branch)?;
            check_sha(&live.head)?;
            graphql_call(
                repo,
                DELETE_REF,
                &[
                    format!("repo={}", filled(&live.id, "repository id")?),
                    format!("ref=refs/heads/{branch}"),
                    format!("head={}", live.head),
                ],
            )
        }
    })
}

/// A GraphQL mutation with string variables, each as `name=value`.
fn graphql_call(repo: &RepoId, query: &str, variables: &[String]) -> CliCall {
    let query = format!("query={query}");
    let mut call = CliCall::new(
        "gh",
        &["api", "--hostname", &repo.domain, "graphql", "-f", &query],
    );
    call.of = Some(repo.clone());
    for variable in variables {
        call.args.extend(["-f".into(), variable.clone()]);
    }
    call
}

pub(crate) fn thread_id(id: &str) -> Result<&str> {
    if !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-=".contains(c))
    {
        Ok(id)
    } else {
        Err(invalid("unsupported thread id"))
    }
}

fn gitlab_command(repo: &RepoId, number: u64, action: &PrAction, live: &Live) -> Result<CliCall> {
    let n = number.to_string();
    let url = format!("https://{}/{}", repo.domain, repo.path);
    let base = format!("projects/{}/merge_requests/{number}", encode(&repo.path));
    let mr = |verb: &str, extra: &[&str]| {
        let mut args = vec!["mr", verb, &n, "-R", &url];
        args.extend_from_slice(extra);
        CliCall::new("glab", &args)
    };
    let api = |method, path: String, body| CliCall::api(repo, method, &path, body);
    let merge = |method: MergeMethod, head: &str, auto: &str| {
        check_sha(head)?;
        let mut extra = vec!["--yes", auto, "--sha", head];
        match method {
            MergeMethod::Squash => extra.push("--squash"),
            MergeMethod::Merge | MergeMethod::FastForward => {}
            // `glab mr merge --rebase` moves the head, so it cannot be pinned.
            MergeMethod::Rebase => return Err(invalid("rebase merge is not supported on GitLab")),
        }
        let message = live
            .message
            .as_ref()
            .map(|text| format!("--message={text}"));
        let squash = live
            .squash_message
            .as_ref()
            .map(|text| format!("--squash-message={text}"));
        // `glab` takes a squash message only beside `--squash`, which changes nothing here.
        if squash.is_some() && !extra.contains(&"--squash") {
            extra.push("--squash");
        }
        extra.extend(message.as_deref());
        extra.extend(squash.as_deref());
        Ok::<_, Error>(mr("merge", &extra))
    };
    let update = |flag: &str, value: String| mr("update", &[&format!("{flag}={value}")]);
    Ok(match action {
        // Without `--auto-merge=false`, glab only queues the merge while a pipeline runs.
        PrAction::Merge { method, head } => merge(*method, head, "--auto-merge=false")?,
        PrAction::EnableAutoMerge { method, head } => merge(*method, head, "--auto-merge=true")?,
        PrAction::DisableAutoMerge => api(
            "POST",
            format!("{base}/cancel_merge_when_pipeline_succeeds"),
            None,
        ),
        PrAction::Ready => mr("update", &["--ready"]),
        PrAction::Draft => mr("update", &["--draft"]),
        PrAction::Close => mr("close", &[]),
        PrAction::Reopen => mr("reopen", &[]),
        PrAction::Approve { head } => {
            check_sha(head)?;
            mr("approve", &["--sha", head])
        }
        PrAction::Comment(body) => api(
            "POST",
            format!("{base}/notes"),
            Some(json!({ "body": filled(body, "comment body")? })),
        ),
        PrAction::SetTitle(title) => api(
            "PUT",
            base,
            Some(json!({ "title": filled(title, "title")? })),
        ),
        PrAction::SetBody(body) => api("PUT", base, Some(json!({ "description": body }))),
        PrAction::AddLabel(label) => update("--label", list_item(label, "label")?.to_string()),
        PrAction::RemoveLabel(label) => update("--unlabel", list_item(label, "label")?.to_string()),
        PrAction::AskReview(login) => {
            update("--reviewer", format!("+{}", list_item(login, "reviewer")?))
        }
        PrAction::UnaskReview(login) => {
            update("--reviewer", format!("-{}", list_item(login, "reviewer")?))
        }
        PrAction::ResolveThread { id, resolved } => api(
            "PUT",
            format!("{base}/discussions/{}?resolved={resolved}", thread_id(id)?),
            None,
        ),
        PrAction::React {
            subject,
            content,
            on,
        } => reaction_call(repo, subject, *content, *on)?,
        PrAction::EditComment { id, body, .. } => {
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("unsupported comment id"));
            }
            api(
                "PUT",
                format!("{base}/notes/{id}"),
                Some(json!({ "body": filled(body, "comment body")? })),
            )
        }
        PrAction::Revert => return Err(invalid("revert is not supported on GitLab")),
        PrAction::ApproveWorkflows { .. } => {
            return Err(invalid("only GitHub holds workflows back for approval"));
        }
        PrAction::DeleteBranch(_) => {
            return Err(invalid("deleting a branch is not supported on GitLab"));
        }
    })
}

/// The call for `action`. Pure.
fn action_command(repo: &RepoId, number: u64, action: &PrAction, live: &Live) -> Result<CliCall> {
    match repo.host {
        PrHost::GitHub => github_command(repo, number, action, live),
        PrHost::GitLab => gitlab_command(repo, number, action, live),
        _ => Err(invalid("not a GitHub or GitLab repository")),
    }
}

/// Runs a call that changes something on the remote. It is never retried.
pub(crate) fn run_call(dir: &Path, call: &CliCall) -> Result<CliOutput> {
    let program = call.program;
    let _of = call.of.as_ref().map(crate::gh_auth::acting_on);
    let out = run_cli_input(
        dir,
        program,
        &call.args,
        call.stdin.clone(),
        NETWORK_TIMEOUT,
    )
    // The call went out, and what came back cannot be taken in.
    .map_err(|error| match error {
        Error::Parse(message) => Error::Unsure(message),
        error => error,
    })?
    .ok_or_else(|| invalid(&format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(write_failed(program, &call.args[..2].join(" "), &out));
    }
    Ok(out)
}

/// A GraphQL read; `variables` are `-f` / `-F` pairs.
fn query(dir: &Path, repo: &RepoId, number: u64, query: &str, variables: &[&str]) -> Result<Value> {
    let query = format!("query={query}");
    let mut args = vec!["api", "--hostname", &repo.domain, "graphql", "-f", &query];
    args.extend_from_slice(variables);
    parse_json(&read_cli(dir, "gh", &args, number)?)
}

/// The id, state and head commit the host holds right now.
pub(crate) fn read_live(dir: &Path, repo: &RepoId, number: u64) -> Result<Value> {
    let n = number.to_string();
    let slug = format!("{}/{}", repo.domain, repo.path);
    let args = [
        "pr",
        "view",
        &n,
        "-R",
        &slug,
        "--json",
        "id,state,headRefOid",
    ];
    parse_json(&read_cli(dir, "gh", &args, number)?)
}

const THREAD_QUERY: &str = "query($id: ID!) { node(id: $id) { ... on PullRequestReviewThread \
    { pullRequest { number repository { nameWithOwner } } } } }";

/// Refuses a thread of another pull request, which the mutation would change just the same.
pub(crate) fn check_thread(dir: &Path, repo: &RepoId, number: u64, id: &str) -> Result<()> {
    let _of = crate::gh_auth::acting_on(repo);
    let answer = query(
        dir,
        repo,
        number,
        THREAD_QUERY,
        &["-f", &format!("id={id}")],
    )?;
    let pr = answer.pointer("/data/node/pullRequest");
    let same = pr.is_some_and(|pr| {
        pr.get("number").and_then(Value::as_u64) == Some(number)
            && pr
                .pointer("/repository/nameWithOwner")
                .and_then(Value::as_str)
                .is_some_and(|name| name.eq_ignore_ascii_case(&repo.path))
    });
    if same {
        Ok(())
    } else {
        Err(invalid(&format!(
            "that thread is not part of #{number} in {}",
            repo.path
        )))
    }
}

const DELETABLE_QUERY: &str = "query($owner: String!, $repo: String!, $number: Int!, \
    $branch: String!) { repository(owner: $owner, name: $repo) { id defaultBranchRef { name } \
    onBase: pullRequests(baseRefName: $branch, states: OPEN) { totalCount } \
    pullRequest(number: $number) { state isCrossRepository headRefName headRefOid \
    headRef { target { oid } associatedPullRequests(states: OPEN) { totalCount } } } } }";

/// Why `branch` has to stay, judged on the answer of [`DELETABLE_QUERY`]. Anything the answer
/// does not say counts against deleting.
fn check_deletable(answer: &Value, number: u64, branch: &str) -> Result<()> {
    let repo = answer.pointer("/data/repository");
    let at = |path: &str| repo.and_then(|r| r.pointer(path));
    let text = |path: &str| at(path).and_then(Value::as_str).unwrap_or_default();
    let none_open = |path: &str| at(path).and_then(Value::as_u64) == Some(0);
    let refuse = |why: String| Err(invalid(&format!("refusing to delete {branch}: {why}")));
    let finished = matches!(text("/pullRequest/state"), "MERGED" | "CLOSED");
    let same_repo = at("/pullRequest/isCrossRepository").and_then(Value::as_bool) == Some(false);
    if !finished || !same_repo || text("/pullRequest/headRefName") != branch {
        return refuse(format!("it is not the finished branch of #{number}"));
    }
    let default = text("/defaultBranchRef/name");
    if default.is_empty() || default == branch {
        return refuse("it is the default branch".into());
    }
    let tip = text("/pullRequest/headRef/target/oid");
    if tip.is_empty() {
        return refuse("it is already gone".into());
    }
    if tip != text("/pullRequest/headRefOid") {
        return refuse(format!(
            "it has moved since #{number}, which would lose commits"
        ));
    }
    if !none_open("/pullRequest/headRef/associatedPullRequests/totalCount")
        || !none_open("/onBase/totalCount")
    {
        return refuse("another open pull request uses it".into());
    }
    Ok(())
}

/// Reads and judges `branch`, and returns what deleting it at that commit takes.
fn read_deletable(dir: &Path, repo: &RepoId, number: u64, branch: &str) -> Result<Live> {
    let (owner, name) = repo.path.split_once('/').unwrap_or_default();
    let answer = query(
        dir,
        repo,
        number,
        DELETABLE_QUERY,
        &[
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("repo={name}"),
            "-F",
            &format!("number={number}"),
            "-f",
            &format!("branch={branch}"),
        ],
    )?;
    check_deletable(&answer, number, branch)?;
    let text = |path: &str| {
        answer
            .pointer(path)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(Live {
        id: text("/data/repository/id"),
        head: text("/data/repository/pullRequest/headRefOid"),
        ..Live::default()
    })
}

/// Applies `action` to pull request / merge request `number` of `repository` (as
/// [`pr_detail`](crate::pr_detail) reported it, or [`RepoId::from_pr_url`]).
///
/// Blocking; `dir` is a checkout signed in to the host.
///
/// # Errors
/// [`Error::InvalidInput`] for input the host cannot take, an unsupported action, a missing CLI,
/// or a refusal by the host (with the CLI's own message).
pub fn run_pr_change(
    dir: &Path,
    repository: &RepoId,
    number: u64,
    action: &PrAction,
) -> Result<()> {
    run_pr_change_with(dir, repository, number, action, false)
}

/// [`run_pr_change`], where `remove_agent_credits` rewrites the message of a merge or an
/// auto-merge without the lines that credit an agent.
///
/// # Errors
/// As [`run_pr_change`], and when the default message cannot be read; nothing is merged then.
pub fn run_pr_change_with(
    dir: &Path,
    repository: &RepoId,
    number: u64,
    action: &PrAction,
    remove_agent_credits: bool,
) -> Result<()> {
    let dir = absolute(dir)?;
    // Agent credits are taken out on GitHub and GitLab only.
    if let Some(forge) = crate::forge::forge(repository.host) {
        return forge.change(&dir, repository, number, action);
    }
    let github = repository.host == PrHost::GitHub;
    // Many calls, each after a check of its own.
    if let PrAction::ApproveWorkflows { head } = action {
        if !github {
            return Err(invalid("only GitHub holds workflows back for approval"));
        }
        return crate::pr_workflows::approve(&dir, repository, number, head);
    }
    let mut live = match action {
        PrAction::EnableAutoMerge { .. } if github => Live {
            id: opt_str(&read_live(&dir, repository, number)?, "id"),
            ..Live::default()
        },
        PrAction::DeleteBranch(branch) if github => {
            read_deletable(&dir, repository, number, deletable_name(branch)?)?
        }
        _ => Live::default(),
    };
    if remove_agent_credits {
        crate::merge_message::read(&dir, repository, number, action, &mut live)?;
    }
    // Refuses bad input before anything is changed.
    let call = action_command(repository, number, action, &live)?;
    match action {
        // `gh` exits 0 for a merged pull request, whatever its head.
        PrAction::Merge { .. } if github => {
            if opt_str(&read_live(&dir, repository, number)?, "state") == "MERGED" {
                return Err(invalid(&format!("#{number} is already merged")));
            }
        }
        // The host takes a review of an older commit, so the head is compared here.
        PrAction::Approve { head } if github => {
            if opt_str(&read_live(&dir, repository, number)?, "headRefOid") != *head {
                return Err(invalid(&format!(
                    "#{number} has new commits; refresh it before approving"
                )));
            }
        }
        // GitLab's path already names the merge request.
        PrAction::ResolveThread { id, .. } if github => {
            check_thread(&dir, repository, number, id)?;
        }
        _ => {}
    }
    let out = run_call(&dir, &call)?;
    // GitLab refuses a reaction with a 200.
    if matches!(action, PrAction::React { .. })
        && let Some(why) = refusal(&out.stdout)
    {
        return Err(Error::InvalidInput(why));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
