//! Changes to a pull request on the remote. Text a person typed travels on stdin as JSON,
//! percent-encoded inside an API path, or glued to its flag with `=`, so it is never read as a
//! flag; merge, auto-merge and approval only apply to the head commit the caller saw.

use std::path::Path;

use serde_json::json;

use crate::git::{NETWORK_TIMEOUT, absolute};
use crate::pr::{CliOutput, PrHost, cli_failed, opt_str, parse_json, run_cli_input};
use crate::pr_detail::{MergeMethod, RepoId, read_cli};
use crate::{Error, Result, is_protected_branch};

/// One change to a pull request / merge request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrAction {
    /// Merges now, only if the head is still `head`.
    Merge {
        method: MergeMethod,
        head: String,
    },
    /// Lets the host merge once its requirements are met.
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
    /// Adds a comment; closing or reopening with a comment is this and then that.
    Comment(String),
    SetTitle(String),
    SetBody(String),
    AddLabel(String),
    RemoveLabel(String),
    AskReview(String),
    UnaskReview(String),
    ResolveThread {
        id: String,
        resolved: bool,
    },
    /// Deletes the head branch on the remote (GitHub only). Refused unless the pull request is
    /// merged or closed, comes from the same repository and really has this head branch.
    DeleteBranch(String),
}

/// One call of a host CLI.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CliCall {
    program: &'static str,
    args: Vec<String>,
    stdin: Option<String>,
}

impl CliCall {
    fn new(program: &'static str, args: &[&str]) -> Self {
        Self {
            program,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
        }
    }

    /// `gh api` / `glab api` with an optional JSON body on stdin.
    fn api(repo: &RepoId, method: &str, path: &str, body: Option<serde_json::Value>) -> Self {
        let program = if repo.host == PrHost::GitHub {
            "gh"
        } else {
            "glab"
        };
        let mut call = Self::new(
            program,
            &["api", "--hostname", &repo.domain, "-X", method, path],
        );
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

/// Percent-encodes `text` for one place in an API path; `keep_slash` for branch names.
pub(crate) fn encode(text: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_~".contains(&byte) || (keep_slash && byte == b'/') {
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

fn check_sha(head: &str) -> Result<()> {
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

fn github_command(repo: &RepoId, number: u64, action: &PrAction) -> Result<CliCall> {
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
        PrAction::Merge { method, head } => {
            check_sha(head)?;
            pr(
                "merge",
                &[method_flag(*method)?, "--match-head-commit", head],
            )
        }
        PrAction::EnableAutoMerge { method, head } => {
            check_sha(head)?;
            pr(
                "merge",
                &["--auto", method_flag(*method)?, "--match-head-commit", head],
            )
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
                encode(filled(label, "label")?, false)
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
                "query=mutation($id: ID!) {{ {mutation}(input: {{threadId: $id}}) \
                 {{ thread {{ id }} }} }}"
            );
            let id = format!("id={}", thread_id(id)?);
            CliCall::new(
                "gh",
                &[
                    "api",
                    "--hostname",
                    &repo.domain,
                    "graphql",
                    "-f",
                    &query,
                    "-f",
                    &id,
                ],
            )
        }
        PrAction::DeleteBranch(branch) => {
            let branch = filled(branch, "branch name")?;
            if is_protected_branch(branch) || branch.split('/').any(|p| p == "..") {
                return Err(invalid(&format!("refusing to delete {branch}")));
            }
            api(
                "DELETE",
                format!("{base}/git/refs/heads/{}", encode(branch, true)),
                None,
            )
        }
    })
}

fn thread_id(id: &str) -> Result<&str> {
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

fn gitlab_command(repo: &RepoId, number: u64, action: &PrAction) -> Result<CliCall> {
    let n = number.to_string();
    let url = format!("https://{}/{}", repo.domain, repo.path);
    let base = format!(
        "projects/{}/merge_requests/{number}",
        encode(&repo.path, false)
    );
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
        PrAction::Revert => return Err(invalid("revert is not supported on GitLab")),
        PrAction::DeleteBranch(_) => {
            return Err(invalid("deleting a branch is not supported on GitLab"));
        }
    })
}

/// The call for `action`. Pure.
fn action_command(repo: &RepoId, number: u64, action: &PrAction) -> Result<CliCall> {
    match repo.host {
        PrHost::GitHub => github_command(repo, number, action),
        PrHost::GitLab => gitlab_command(repo, number, action),
        _ => Err(invalid("not a GitHub or GitLab repository")),
    }
}

/// Runs a call that changes something on the remote. It is never retried.
pub(crate) fn run_call(dir: &Path, call: &CliCall) -> Result<CliOutput> {
    let program = call.program;
    let out = run_cli_input(
        dir,
        program,
        &call.args,
        call.stdin.clone(),
        NETWORK_TIMEOUT,
    )?
    .ok_or_else(|| invalid(&format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, &call.args[..2].join(" "), &out));
    }
    Ok(out)
}

/// Reads the pull request again so that only its own, finished branch can be deleted.
fn check_deletable(dir: &Path, repo: &RepoId, number: u64, branch: &str) -> Result<()> {
    let n = number.to_string();
    let slug = format!("{}/{}", repo.domain, repo.path);
    let fields = "headRefName,isCrossRepository,state";
    let answer = parse_json(&read_cli(
        dir,
        "gh",
        &["pr", "view", &n, "-R", &slug, "--json", fields],
        number,
    )?)?;
    let same_repo = answer
        .get("isCrossRepository")
        .and_then(serde_json::Value::as_bool)
        == Some(false);
    let finished = matches!(opt_str(&answer, "state").as_str(), "MERGED" | "CLOSED");
    if !same_repo || !finished || opt_str(&answer, "headRefName") != branch {
        return Err(invalid(&format!(
            "{branch} is not the finished branch of #{number} in {}",
            repo.path
        )));
    }
    Ok(())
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
    let dir = absolute(dir)?;
    let call = action_command(repository, number, action)?;
    if let PrAction::DeleteBranch(branch) = action {
        check_deletable(&dir, repository, number, branch)?;
    }
    run_call(&dir, &call)?;
    Ok(())
}

#[cfg(test)]
mod tests;
