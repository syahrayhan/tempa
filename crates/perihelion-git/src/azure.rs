//! Azure DevOps through the Azure CLI (`az`) and its DevOps extension. What is offered is
//! T3 Code's list: comments and reviews are written on Azure's own pages.
//!
//! `az` keeps its own sign-in. Every call names the organization of the repository, so none
//! reaches another, and nothing that writes is sent twice.

use std::io::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use crate::forge::{Forge, HostSignIn, NewPull, unsupported};
use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::{PrHost, PullRequestInfo, opt_str, run_cli_input};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewDecision, ReviewOutcome, Reviewer,
};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{Posted, ReviewResult, ReviewSubmission};
use crate::reactions::IssueReactions;
use crate::{Error, NewIssue, Result, git::Git, git::NETWORK_TIMEOUT};

pub(crate) struct Azure;

const API_VERSION: &str = "7.1";
const INSTALL: &str = "Install the Azure CLI (`az`), then run `az extension add --name \
    azure-devops`.";
const ON_SITE: &str = "Comments and reviews on Azure DevOps are written on its own pages.";
const NO_ISSUES: &str = "Azure DevOps work items are not read here.";
const NO_LABELS: &str = "Labels are changed on Azure DevOps itself.";

/// The organization's address, the project and the repository of `repo`.
struct Place {
    organization: String,
    project: String,
    repository: String,
}

fn place(repo: &RepoId) -> Result<Place> {
    let parts: Vec<&str> = repo.path.split('/').collect();
    let (organization, project, repository) = match parts.as_slice() {
        [org, project, repository] if repo.domain == "dev.azure.com" => (
            format!("https://dev.azure.com/{}", encode(org)),
            project,
            repository,
        ),
        [project, repository] if repo.domain.ends_with(".visualstudio.com") => {
            (format!("https://{}", repo.domain), project, repository)
        }
        _ => return Err(unsupported("That is not an Azure DevOps repository.")),
    };
    Ok(Place {
        organization,
        project: (*project).to_owned(),
        repository: (*repository).to_owned(),
    })
}

/// The page of pull request `number`.
pub(crate) fn web_url(repo: &RepoId, number: u64) -> String {
    let mut parts: Vec<String> = repo.path.split('/').map(encode).collect();
    let repository = parts.pop().unwrap_or_default();
    format!(
        "https://{}/{}/_git/{repository}/pullrequest/{number}",
        repo.domain,
        parts.join("/")
    )
}

/// The web host and `org/project/repo` (or `project/repo` below an organization's own host)
/// of a remote, over the web or `ssh`, with names as they are written, not as a URL has them.
pub(crate) fn address(domain: &str, path: &str) -> Option<(String, String)> {
    let parts: Vec<String> = path.split('/').map(decode).collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let domain = domain.to_ascii_lowercase();
    let (domain, mut names) = match (domain.as_str(), parts.as_slice()) {
        ("ssh.dev.azure.com", ["v3", org, project, repository]) => {
            ("dev.azure.com".to_owned(), vec![*org, project, repository])
        }
        ("vs-ssh.visualstudio.com", ["v3", org, project, repository]) => (
            format!("{}.visualstudio.com", org.to_ascii_lowercase()),
            vec![*project, repository],
        ),
        _ => {
            let names: Vec<&str> = parts
                .iter()
                .copied()
                .filter(|part| !part.eq_ignore_ascii_case("DefaultCollection"))
                .collect();
            let at = names.iter().position(|part| *part == "_git")?;
            let repository = *names.get(at + 1)?;
            let mut before = names[..at].to_vec();
            // A project's first repository has its name, which the address then leaves out.
            let wanted = if domain == "dev.azure.com" { 2 } else { 1 };
            if before.len() + 1 == wanted {
                before.push(repository);
            }
            before.push(repository);
            (domain.clone(), before)
        }
    };
    names.retain(|name| !name.is_empty());
    let wanted = if domain == "dev.azure.com" { 3 } else { 2 };
    let usable = |name: &&str| {
        !name.starts_with('-') && !name.starts_with('@') && !name.chars().any(char::is_control)
    };
    (names.len() == wanted && names.iter().all(usable)).then(|| (domain, names.join("/")))
}

/// `%20` and the like as the letters they stand for.
pub(crate) fn decode(part: &str) -> String {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let coded = (bytes[at] == b'%')
            .then(|| part.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(coded.unwrap_or(bytes[at]));
        at += if coded.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Words of a failed call that leave open whether the change was made.
fn lost(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    [
        "timed out",
        "connection aborted",
        "connectionerror",
        "connection reset",
        "max retries",
        "internal server error",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
    ]
    .iter()
    .any(|words| said.contains(words))
}

/// Runs `az` and reads the JSON it prints; `write` says the call changes something.
fn az(dir: &Path, args: &[&str], write: bool) -> Result<Value> {
    if crate::forge::is_off(PrHost::AzureDevOps) {
        return Err(unsupported(
            "Azure DevOps is switched off in Settings \u{2192} Source control.",
        ));
    }
    let args: Vec<String> = args
        .iter()
        .copied()
        .chain(["--only-show-errors", "--output", "json"])
        .map(str::to_owned)
        .collect();
    let unsure = |why: &str| {
        Error::Unsure(format!(
            "{why} Perihelion couldn't tell whether the change was made, so look at Azure \
             DevOps before you try again."
        ))
    };
    let out = match run_cli_input(dir, "az", &args, None, NETWORK_TIMEOUT) {
        Ok(Some(out)) => out,
        Ok(None) => return Err(unsupported(INSTALL)),
        Err(error) if write => return Err(unsure(&error.to_string())),
        Err(error) => return Err(error),
    };
    if out.code != Some(0) {
        let said: String = out.stderr.trim().chars().take(400).collect();
        if said.contains("az login") {
            return Err(unsupported("Azure CLI is not signed in. Run `az login`."));
        }
        if said.contains("is not in the") && said.contains("command group")
            || said.contains("extension add")
        {
            return Err(unsupported(INSTALL));
        }
        if write && (out.code.is_none() || lost(&said)) {
            return Err(unsure(&said));
        }
        return Err(Error::InvalidInput(format!("az: {said}")));
    }
    if out.stdout.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&out.stdout).map_err(|_| {
        if write {
            unsure("`az` sent an answer that isn't JSON.")
        } else {
            Error::Parse("`az` sent an answer that isn't JSON".to_owned())
        }
    })
}

/// A file `az` reads an argument or a request from, so no text is read as an option.
fn file_of(text: &str) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    Ok(file)
}

/// `az` reads `@path` as the file's contents, and a leading `-` as an option.
fn plain(text: &str, what: &str) -> Result<()> {
    if text.trim().is_empty() {
        Err(Error::InvalidInput(format!("empty {what}")))
    } else if text.starts_with(['@', '-']) {
        Err(Error::InvalidInput(format!(
            "`az` can't take a {what} that starts with `@` or `-`."
        )))
    } else {
        Ok(())
    }
}

/// One `az devops invoke` of the `git` area.
fn invoke(
    dir: &Path,
    repo: &RepoId,
    resource: &str,
    route: &[String],
    body: Option<(&str, &Value)>,
) -> Result<Value> {
    let place = place(repo)?;
    let project = format!("project={}", place.project);
    let repository = format!("repositoryId={}", place.repository);
    let mut args = vec![
        "devops",
        "invoke",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--area",
        "git",
        "--resource",
        resource,
        "--api-version",
        API_VERSION,
        "--route-parameters",
        &project,
        &repository,
    ];
    args.extend(route.iter().map(String::as_str));
    let file = body
        .map(|(_, body)| file_of(&body.to_string()))
        .transpose()?;
    let path = file
        .as_ref()
        .map(|file| file.path().to_string_lossy().into_owned());
    if let (Some((method, _)), Some(path)) = (body, &path) {
        args.extend(["--http-method", method, "--in-file", path]);
    }
    az(dir, &args, body.is_some())
}

fn show(dir: &Path, repo: &RepoId, number: u64) -> Result<Value> {
    let place = place(repo)?;
    let id = number.to_string();
    let args = [
        "repos",
        "pr",
        "show",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--id",
        &id,
    ];
    let pull = az(dir, &args, false).map_err(|error| match error {
        Error::InvalidInput(said) if said.contains("TF401180") => Error::PrNotFound(number),
        error => error,
    })?;
    // A number of another repository of the organization is not this page's.
    let name = opt_str(&pull["repository"], "name");
    if !name.is_empty() && !name.eq_ignore_ascii_case(&place.repository) {
        return Err(Error::PrNotFound(number));
    }
    Ok(pull)
}

fn update(dir: &Path, repo: &RepoId, number: u64, change: &[&str]) -> Result<()> {
    let place = place(repo)?;
    let id = number.to_string();
    let mut args = vec![
        "repos",
        "pr",
        "update",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--id",
        &id,
    ];
    args.extend_from_slice(change);
    az(dir, &args, true).map(drop)
}

fn list(dir: &Path, repo: &RepoId, filter: &[&str]) -> Result<Vec<Value>> {
    let place = place(repo)?;
    let mut args = vec![
        "repos",
        "pr",
        "list",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--project",
        &place.project,
        "--repository",
        &place.repository,
    ];
    args.extend_from_slice(filter);
    Ok(az(dir, &args, false)?
        .as_array()
        .cloned()
        .unwrap_or_default())
}

fn branch_of(v: &Value, key: &str) -> String {
    let name = opt_str(v, key);
    name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned()
}

fn info(repo: &RepoId, v: &Value) -> Result<PullRequestInfo> {
    let number = v["pullRequestId"]
        .as_u64()
        .ok_or_else(|| Error::Parse("a pull request without a number".to_owned()))?;
    let state = match v["status"].as_str() {
        Some("completed") => "MERGED",
        Some("abandoned") => "CLOSED",
        _ => "OPEN",
    };
    Ok(PullRequestInfo {
        host: PrHost::AzureDevOps,
        number,
        title: opt_str(v, "title"),
        url: web_url(repo, number),
        state: state.to_owned(),
        is_draft: v["isDraft"] == true,
        head_branch: branch_of(v, "sourceRefName"),
        base_branch: branch_of(v, "targetRefName"),
        head_sha: opt_str(&v["lastMergeSourceCommit"], "commitId"),
        ended_at: opt_str(v, "closedDate"),
    })
}

/// The name `az` takes for a person again.
fn who(v: &Value) -> String {
    ["uniqueName", "displayName"]
        .iter()
        .map(|key| opt_str(v, key))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "ghost".to_owned())
}

fn outcome(vote: i64) -> Option<ReviewOutcome> {
    match vote {
        5.. => Some(ReviewOutcome::Approved),
        ..0 => Some(ReviewOutcome::ChangesRequested),
        _ => None,
    }
}

fn reviewers(v: &Value) -> Vec<Reviewer> {
    v["reviewers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|reviewer| Reviewer {
            login: who(reviewer),
            outcome: outcome(reviewer["vote"].as_i64().unwrap_or(0)),
            stale: false,
        })
        .collect()
}

fn decision(reviewers: &[Reviewer]) -> Option<ReviewDecision> {
    let said = |wanted| reviewers.iter().any(|r| r.outcome == Some(wanted));
    if said(ReviewOutcome::ChangesRequested) {
        Some(ReviewDecision::ChangesRequested)
    } else {
        said(ReviewOutcome::Approved).then_some(ReviewDecision::Approved)
    }
}

/// The policies of a pull request as its checks.
fn checks(policies: &Value) -> Vec<DetailCheck> {
    policies
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["configuration"]["isEnabled"] != false)
        .filter(|p| p["status"] != "notApplicable")
        .map(|p| {
            let configuration = &p["configuration"];
            let name = [
                &configuration["settings"]["displayName"],
                &p["context"]["buildDefinitionName"],
                &configuration["type"]["displayName"],
            ]
            .into_iter()
            .find_map(Value::as_str)
            .unwrap_or("Policy")
            .to_owned();
            DetailCheck {
                name,
                status: match p["status"].as_str() {
                    Some("approved") => CheckStatus::Success,
                    Some("rejected" | "broken") => CheckStatus::Failure,
                    Some("running" | "queued") => CheckStatus::Pending,
                    _ => CheckStatus::Neutral,
                },
                link: String::new(),
            }
        })
        .collect()
}

/// The conversations: on a file as threads, the rest as comments. Read only.
fn conversation(threads: &Value, url: &str) -> (Vec<PrThread>, Vec<PrNote>) {
    let mut on_files = Vec::new();
    let mut plain = Vec::new();
    for thread in threads["value"].as_array().into_iter().flatten() {
        if thread["isDeleted"] == true {
            continue;
        }
        let id = thread["id"].as_u64().unwrap_or(0);
        let notes: Vec<PrNote> = thread["comments"]
            .as_array()
            .into_iter()
            .flatten()
            // Azure writes its own events into the conversation.
            .filter(|c| c["isDeleted"] != true && c["commentType"] != "system")
            .map(|c| PrNote {
                id: format!("{id}.{}", c["id"].as_u64().unwrap_or(0)),
                author: who(&c["author"]),
                is_bot: false,
                trusted: false,
                body: opt_str(c, "content"),
                url: format!("{url}?discussionId={id}"),
                at: opt_str(c, "publishedDate"),
            })
            .collect();
        if notes.is_empty() {
            continue;
        }
        let context = &thread["threadContext"];
        let path = opt_str(context, "filePath");
        if path.is_empty() {
            plain.extend(notes);
            continue;
        }
        let line = |key: &str| {
            context[key]["line"]
                .as_u64()
                .and_then(|line| u32::try_from(line).ok())
        };
        let (line, old_side) = match (line("rightFileStart"), line("leftFileStart")) {
            (Some(new), _) => (Some(new), false),
            (None, Some(old)) => (Some(old), true),
            (None, None) => (None, false),
        };
        on_files.push(PrThread {
            id: id.to_string(),
            path: path.trim_start_matches('/').to_owned(),
            line,
            old_side,
            resolved: !matches!(thread["status"].as_str(), Some("active" | "pending") | None),
            outdated: false,
            notes,
        });
    }
    (on_files, plain)
}

fn viewer_name(dir: &Path) -> Result<String> {
    Ok(
        az(dir, &["account", "show", "--query", "user.name"], false)?
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

/// Who `az` is signed in as, for Settings.
pub(crate) fn sign_in() -> HostSignIn {
    let dir = std::env::temp_dir();
    let args = ["account", "show", "--output", "json", "--only-show-errors"].map(str::to_owned);
    match run_cli_input(&dir, "az", &args, None, NETWORK_TIMEOUT) {
        Ok(None) => HostSignIn::Missing,
        Ok(Some(out)) if out.code == Some(0) => {
            let account: Value = serde_json::from_str(&out.stdout).unwrap_or_default();
            HostSignIn::SignedIn(vec![opt_str(&account["user"], "name")])
        }
        Ok(Some(_)) => HostSignIn::SignedOut,
        Err(error) => HostSignIn::Unknown(error.to_string()),
    }
}

impl Forge for Azure {
    fn default_branch(&self, dir: &Path, repo: &RepoId) -> Result<String> {
        let place = place(repo)?;
        let args = [
            "repos",
            "show",
            "--detect",
            "false",
            "--organization",
            &place.organization,
            "--project",
            &place.project,
            "--repository",
            &place.repository,
        ];
        let found = az(dir, &args, false)?;
        Some(branch_of(&found, "defaultBranch"))
            .filter(|name| !name.is_empty())
            .ok_or_else(|| unsupported("The repository names no default branch."))
    }

    fn branch_pr(
        &self,
        dir: &Path,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<PullRequestInfo>> {
        plain(branch, "branch")?;
        let found = list(
            dir,
            repo,
            &["--source-branch", branch, "--status", "all", "--top", "20"],
        )?;
        // An open one wins over one that is over; a fork's branch of the same name is not it.
        let mine: Vec<&Value> = found.iter().filter(|p| p["forkSource"].is_null()).collect();
        mine.iter()
            .find(|p| p["status"] == "active")
            .or_else(|| mine.first())
            .map(|p| info(repo, p))
            .transpose()
    }

    fn pr_info(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo> {
        info(repo, &show(dir, repo, number)?)
    }

    fn rows(
        &self,
        dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>> {
        let status = match state {
            "open" => "active",
            "merged" => "completed",
            "closed" => "abandoned",
            "all" => "all",
            _ => return Err(unsupported("unknown state")),
        };
        // `az` has no search, so the titles read are what is searched.
        let query = query.trim().to_lowercase();
        let top = if query.is_empty() {
            limit.to_string()
        } else {
            "200".to_owned()
        };
        list(dir, repo, &["--status", status, "--top", &top])?
            .iter()
            .filter(|p| opt_str(p, "title").to_lowercase().contains(&query))
            .take(limit)
            .map(|p| {
                let reviewers = reviewers(p);
                Ok(PrRow {
                    info: info(repo, p)?,
                    author: who(&p["createdBy"]),
                    labels: Vec::new(),
                    review: decision(&reviewers),
                    checks: None,
                    conflicting: p["mergeStatus"] == "conflicts",
                    review_requests: reviewers
                        .into_iter()
                        .filter(|r| r.outcome.is_none())
                        .map(|r| r.login)
                        .collect(),
                    created_at: opt_str(p, "creationDate"),
                    updated_at: opt_str(p, "creationDate"),
                    additions: 0,
                    deletions: 0,
                })
            })
            .collect()
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        if !new.from.same(repo) {
            return Err(unsupported(
                "Open a pull request from a fork on Azure DevOps itself.",
            ));
        }
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        plain(new.title, "title")?;
        plain(new.head, "branch")?;
        plain(&base, "branch")?;
        let place = place(repo)?;
        let body = file_of(new.body)?;
        let description = format!("@{}", body.path().display());
        let args = [
            "repos",
            "pr",
            "create",
            "--detect",
            "false",
            "--organization",
            &place.organization,
            "--project",
            &place.project,
            "--repository",
            &place.repository,
            "--source-branch",
            new.head,
            "--target-branch",
            &base,
            "--title",
            new.title,
            "--description",
            &description,
            "--draft",
            if new.draft { "true" } else { "false" },
        ];
        let made = az(dir, &args, true)?;
        made["pullRequestId"]
            .as_u64()
            .map(|number| web_url(repo, number))
            .ok_or_else(|| {
                Error::Unsure("Azure DevOps opened the pull request but named none.".to_owned())
            })
    }

    fn detail(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let pull = show(dir, repo, number)?;
        let info = info(repo, &pull)?;
        let open_now = info.state == "OPEN";
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let place = place(repo)?;
        let id = number.to_string();
        let policies = az(
            dir,
            &[
                "repos",
                "pr",
                "policy",
                "list",
                "--detect",
                "false",
                "--organization",
                &place.organization,
                "--id",
                &id,
            ],
            false,
        );
        let checks_truncated = policies.is_err();
        let checks = policies.map(|p| checks(&p)).unwrap_or_default();
        let route = [format!("pullRequestId={number}")];
        let raw = invoke(dir, repo, "pullRequestCommits", &route, None)?;
        let mut commits: Vec<PrCommit> = raw["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| PrCommit {
                oid: opt_str(c, "commitId"),
                subject: opt_str(c, "comment")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                author: opt_str(&c["author"], "name"),
                at: opt_str(&c["author"], "date"),
            })
            .collect();
        commits.sort_by(|a, b| a.at.cmp(&b.at));
        let reviewers = reviewers(&pull);
        let strategy = opt_str(&pull["completionOptions"], "mergeStrategy");
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: pull["repository"]["project"]["visibility"] != "public",
            body: opt_str(&pull, "description"),
            author: who(&pull["createdBy"]),
            viewer: viewer_name(dir).unwrap_or_default(),
            created_at: opt_str(&pull, "creationDate"),
            updated_at: opt_str(&pull, "creationDate"),
            merged_at: (state == PrState::Merged).then(|| info.ended_at.clone()),
            closed_at: (state == PrState::Closed).then(|| info.ended_at.clone()),
            is_fork: !pull["forkSource"].is_null(),
            additions: 0,
            deletions: 0,
            changed_files: 0,
            labels: pull["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|label| PrLabel {
                    name: opt_str(label, "name"),
                    color: None,
                })
                .collect(),
            decision: decision(&reviewers),
            reviewers,
            mergeable: match pull["mergeStatus"].as_str() {
                Some("succeeded") if open_now => Mergeability::Mergeable,
                Some("conflicts") if open_now => Mergeability::Conflicting,
                _ => Mergeability::Unknown,
            },
            behind_base: false,
            checks,
            checks_truncated,
            commits,
            commits_truncated: false,
            auto_merge: (open_now && !pull["autoCompleteSetBy"].is_null()).then_some(
                match strategy.as_str() {
                    "squash" => MergeMethod::Squash,
                    "rebase" => MergeMethod::Rebase,
                    _ => MergeMethod::Merge,
                },
            ),
            can_auto_merge: open_now && !info.is_draft,
            merge_methods: vec![MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase],
            // Azure says nothing of permission here; it refuses what is not allowed.
            can_write: true,
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let pull = show(dir, repo, number)?;
        let route = [format!("pullRequestId={number}")];
        let found = invoke(dir, repo, "pullRequestThreads", &route, None)?;
        let url = web_url(repo, number);
        let (threads, comments) = conversation(&found, &url);
        let reviews = reviewers(&pull)
            .into_iter()
            .filter(|r| r.outcome.is_some())
            .map(|r| PrReview {
                note: PrNote {
                    id: format!("review:{}", r.login),
                    author: r.login,
                    is_bot: false,
                    trusted: false,
                    body: String::new(),
                    url: url.clone(),
                    at: opt_str(&pull, "creationDate"),
                },
                outcome: r.outcome,
                commit: None,
            })
            .collect();
        Ok(PrActivity {
            threads,
            comments,
            reviews,
            truncated: false,
        })
    }

    /// Azure's API has no patch, so the checkout's own `git` writes it from the two commits.
    fn diff(&self, dir: &Path, repo: &RepoId, number: u64, commit: Option<&str>) -> Result<PrDiff> {
        let pull = show(dir, repo, number)?;
        let head = opt_str(&pull["lastMergeSourceCommit"], "commitId");
        let base = opt_str(&pull["lastMergeTargetCommit"], "commitId");
        let range = match commit {
            Some(sha) => format!("{sha}^!"),
            None => {
                crate::pr_actions::check_sha(&head)?;
                crate::pr_actions::check_sha(&base)?;
                format!("{base}...{head}")
            }
        };
        // Deleted branches and forks can't be fetched by name; what is here may still do.
        let remote = crate::pr_checkout::remote_of(dir, repo)?;
        for key in ["sourceRefName", "targetRefName"] {
            let _ = Git::new(dir, ["fetch", "--no-tags", "--"])
                .arg(&remote)
                .arg(opt_str(&pull, key))
                .timeout(NETWORK_TIMEOUT)
                .run();
        }
        let patch = Git::new(
            dir,
            ["diff", "--no-ext-diff", "--no-textconv", "--no-color"],
        )
        .args(&["--src-prefix=a/", "--dst-prefix=b/"])
        .arg(&range)
        .arg("--")
        .run()
        .map_err(|_| {
            unsupported("The commits of this pull request can't be fetched to this checkout.")
        })?
        .text();
        Ok(PrDiff {
            patch: format!("{patch}\n"),
            head: commit.map_or(head, str::to_owned),
            partial: false,
            omitted: Vec::new(),
        })
    }

    fn fork_head(&self, _repo: &RepoId, _number: u64) -> Result<(Option<String>, String)> {
        Err(unsupported(
            "Check a fork's pull request out from the fork itself on Azure DevOps.",
        ))
    }

    fn viewer(&self, dir: &Path, _repo: &RepoId) -> Result<String> {
        viewer_name(dir)
    }

    fn change(&self, dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        // Reading first also refuses a number of another repository.
        let pull = show(dir, repo, number)?;
        let head = opt_str(&pull["lastMergeSourceCommit"], "commitId");
        match action {
            PrAction::Merge { method, head: seen } => {
                if head != *seen {
                    return Err(Error::InvalidInput(format!(
                        "#{number} has new commits; refresh it first"
                    )));
                }
                let strategy = match method {
                    MergeMethod::Squash => "squash",
                    MergeMethod::Rebase => "rebase",
                    MergeMethod::Merge | MergeMethod::FastForward => "noFastForward",
                };
                // Azure completes only the commit named here.
                let body = json!({
                    "status": "completed",
                    "lastMergeSourceCommit": { "commitId": seen },
                    "completionOptions": { "mergeStrategy": strategy },
                });
                let route = [format!("pullRequestId={number}")];
                invoke(dir, repo, "pullRequests", &route, Some(("PATCH", &body))).map(drop)
            }
            PrAction::EnableAutoMerge { method, .. } => update(
                dir,
                repo,
                number,
                &[
                    "--auto-complete",
                    "true",
                    "--squash",
                    if *method == MergeMethod::Squash {
                        "true"
                    } else {
                        "false"
                    },
                ],
            ),
            PrAction::DisableAutoMerge => update(dir, repo, number, &["--auto-complete", "false"]),
            PrAction::Ready => update(dir, repo, number, &["--draft", "false"]),
            PrAction::Draft => update(dir, repo, number, &["--draft", "true"]),
            PrAction::Close => update(dir, repo, number, &["--status", "abandoned"]),
            PrAction::Reopen => update(dir, repo, number, &["--status", "active"]),
            PrAction::SetTitle(title) => {
                plain(title, "title")?;
                update(dir, repo, number, &["--title", title])
            }
            PrAction::SetBody(text) => {
                let file = file_of(text)?;
                let description = format!("@{}", file.path().display());
                update(dir, repo, number, &["--description", &description])
            }
            PrAction::AskReview(name) | PrAction::UnaskReview(name) => {
                plain(name, "reviewer")?;
                let verb = match action {
                    PrAction::AskReview(_) => "add",
                    _ => "remove",
                };
                let place = place(repo)?;
                let id = number.to_string();
                let args = [
                    "repos",
                    "pr",
                    "reviewer",
                    verb,
                    "--detect",
                    "false",
                    "--organization",
                    &place.organization,
                    "--id",
                    &id,
                    "--reviewers",
                    name,
                ];
                az(dir, &args, true).map(drop)
            }
            PrAction::AddLabel(_) | PrAction::RemoveLabel(_) => Err(unsupported(NO_LABELS)),
            PrAction::Comment(_) | PrAction::Approve { .. } => Err(unsupported(ON_SITE)),
            _ => Err(unsupported("Perihelion can't do this on Azure DevOps.")),
        }
    }

    fn review(
        &self,
        _: &Path,
        _: &RepoId,
        _: u64,
        _: &ReviewSubmission,
        _: &mut ReviewResult,
        _: &mut dyn FnMut(Posted),
    ) -> Result<()> {
        Err(unsupported(ON_SITE))
    }

    fn collaborators(&self, _: &Path, _: &RepoId) -> Result<(Vec<String>, bool)> {
        Ok((Vec::new(), false))
    }

    fn labels(&self, _: &Path, _: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        Ok((Vec::new(), false))
    }

    fn reactions(&self, _: &Path, _: &RepoId, _: u64, _: bool) -> Result<IssueReactions> {
        Err(unsupported(
            "Perihelion does not read reactions on Azure DevOps.",
        ))
    }

    fn issues(
        &self,
        _: &Path,
        _: &RepoId,
        _: IssueState,
        _: &str,
        _: &IssueFilter,
        _: usize,
    ) -> Result<Vec<IssueInfo>> {
        Err(unsupported(NO_ISSUES))
    }

    fn issue(&self, _: &Path, _: &RepoId, _: u64) -> Result<IssueDetail> {
        Err(unsupported(NO_ISSUES))
    }

    fn change_issue(&self, _: &Path, _: &RepoId, _: u64, _: &IssueAction) -> Result<()> {
        Err(unsupported(NO_ISSUES))
    }

    fn create_issue(&self, _: &Path, _: &RepoId, _: &NewIssue) -> Result<IssueInfo> {
        Err(unsupported(NO_ISSUES))
    }

    fn issue_choices(&self, _: &Path, _: &RepoId) -> Result<IssueChoices> {
        Err(unsupported(NO_ISSUES))
    }
}

#[cfg(test)]
mod tests;
