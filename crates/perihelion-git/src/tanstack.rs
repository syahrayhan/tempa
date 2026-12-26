//! TanStack Source through its REST API. The endpoints, the sign-in and what is offered are
//! T3 Code's. A repository is written `@owner/name`, as the site and its clone addresses do.

use std::path::Path;

use serde_json::{Value, json};

use crate::forge::{Forge, NewPull, unsupported};
use crate::issues::{
    Assignee, IssueAction, IssueChoices, IssueComment, IssueDetail, IssueFacts, IssueFilter,
    IssueInfo, IssueState, Mine, Person,
};
use crate::pr::{PrHost, PullRequestInfo, opt_str, run_cli};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewOutcome, Reviewer,
};
use crate::pr_diff::{OmittedPatch, PrDiff};
use crate::pr_list::PrRow;
use crate::pr_review::{DraftComment, Posted, ReviewResult, ReviewSubmission, Verdict};
use crate::publish::NewRepository;
use crate::reactions::IssueReactions;
use crate::rest::{Api, PAGES, Secret, filled};
use crate::{Error, NewIssue, Result};

pub(crate) const DOMAIN: &str = "source.tanstack.com";
/// How many CI runs of one pull request are opened to find its jobs.
const CI_RUNS: usize = 12;
/// How many lines from the end of one job's log are asked for.
const LOG_LINES: u64 = 2000;
/// How many pull requests of a list are read in full at once.
const AT_ONCE: usize = 8;

pub(crate) struct TanStack;

/// The token: saved in Settings, `SRC_TOKEN`, or the `src` program's.
fn token() -> Result<String> {
    let saved = crate::forge::own_token(PrHost::TanStackSource, DOMAIN, DOMAIN, "SRC")?;
    if !saved.is_empty() {
        return Ok(saved);
    }
    let args = ["auth", "token", "--hostname", DOMAIN].map(str::to_owned);
    Ok(run_cli(&std::env::temp_dir(), "src", &args)?
        .filter(|out| out.code == Some(0))
        .map(|out| out.stdout.trim().to_owned())
        .unwrap_or_default())
}

/// Refused when Settings switched the host off, and for any other server: the token is for
/// TanStack Source alone.
fn api(domain: &str) -> Result<Api> {
    if crate::forge::is_off(PrHost::TanStackSource) {
        return Err(unsupported(
            "TanStack Source is switched off in Settings \u{2192} Source control.",
        ));
    }
    if domain != DOMAIN {
        return Err(unsupported("That is not TanStack Source."));
    }
    let token = token()?;
    if token.is_empty() {
        return Err(unsupported(
            "No TanStack Source credential: add a token in Settings \u{2192} Source control, set \
             SRC_TOKEN, or install the src CLI and run `src auth login --web`.",
        ));
    }
    let base = crate::forge::api_base(PrHost::TanStackSource)
        .unwrap_or_else(|| format!("https://{DOMAIN}/api/v1"));
    Ok(Api {
        base,
        secret: Secret::Bearer(token),
    })
}

/// Whether there is anything to sign in with; no request is sent.
pub(crate) fn has_token() -> Result<bool> {
    Ok(!token()?.is_empty())
}

/// Who the token belongs to.
pub(crate) fn viewer_name(domain: &str) -> Result<String> {
    Some(opt_str(&api(domain)?.get("/user")?, "username"))
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Error::Parse("TanStack Source named no user".to_owned()))
}

fn part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// `owner` and `name` of `@owner/name` or `owner/name`.
fn owner_name(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix('@')
        .unwrap_or(path)
        .split_once('/')
        .filter(|(owner, name)| part(owner) && part(name))
}

/// The path of a repository as it is kept: `@owner/name`.
pub(crate) fn repository(path: &str) -> Option<String> {
    owner_name(path).map(|(owner, name)| format!("@{owner}/{name}"))
}

fn repo_path(repo: &RepoId) -> Result<String> {
    owner_name(&repo.path)
        .map(|(owner, name)| format!("/repos/{owner}/{name}"))
        .ok_or_else(|| unsupported("That is not a TanStack Source repository."))
}

fn pull_path(repo: &RepoId, number: u64) -> Result<String> {
    Ok(format!("{}/pulls/{number}", repo_path(repo)?))
}

fn rows_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// The name in a field that holds a user name, or `{username}`; `ghost` for none.
fn who(v: &Value) -> String {
    let name = v
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| opt_str(v, "username"));
    match name.trim() {
        "" => "ghost".to_owned(),
        _ => name,
    }
}

/// RFC 3339 of the milliseconds the API writes times as.
fn at(v: &Value) -> String {
    crate::bitbucket_dc::time(v)
}

fn head_branch(head: &str) -> &str {
    let head = head.strip_prefix("refs/heads/").unwrap_or(head);
    head.rsplit_once(':').map_or(head, |(_, branch)| branch)
}

fn info(repo: &RepoId, v: &Value) -> Result<PullRequestInfo> {
    let number = v["number"]
        .as_u64()
        .ok_or_else(|| Error::Parse("a pull request without a number".to_owned()))?;
    let state = match v["state"].as_str() {
        Some("merged") => "MERGED",
        Some("open") => "OPEN",
        _ => "CLOSED",
    };
    Ok(PullRequestInfo {
        host: PrHost::TanStackSource,
        number,
        title: opt_str(v, "title"),
        url: format!("https://{DOMAIN}/{}/pull/{number}", repo.path),
        state: state.to_owned(),
        is_draft: v["draft"] == true,
        head_branch: head_branch(&opt_str(v, "head")).to_owned(),
        base_branch: opt_str(v, "base"),
        head_sha: opt_str(v, "headSha"),
        ended_at: at(&v["mergedAt"]),
    })
}

fn pull(api: &Api, repo: &RepoId, number: u64) -> Result<Value> {
    api.find(&pull_path(repo, number)?)?
        .ok_or(Error::PrNotFound(number))
}

/// Whether the branch of `pull` is in `repo` itself.
fn own_head(repo: &RepoId, pull: &Value) -> bool {
    pull["headRepo"]
        .as_str()
        .is_none_or(|head| owner_name(head).is_some() && owner_name(head) == owner_name(&repo.path))
}

fn mergeable(pull: &Value) -> Mergeability {
    match pull["mergeable"].as_bool() {
        Some(true) => Mergeability::Mergeable,
        Some(false) => Mergeability::Conflicting,
        None => Mergeability::Unknown,
    }
}

fn row(repo: &RepoId, v: &Value) -> Result<PrRow> {
    Ok(PrRow {
        info: info(repo, v)?,
        author: who(&v["author"]),
        labels: rows_of(v, "labels")
            .filter_map(Value::as_str)
            .map(|name| (name.to_owned(), String::new()))
            .collect(),
        review: None,
        checks: None,
        conflicting: mergeable(v) == Mergeability::Conflicting,
        review_requests: rows_of(v, "reviewRequests").map(who).collect(),
        created_at: at(&v["createdAt"]),
        updated_at: at(&v["createdAt"]),
        additions: 0,
        deletions: 0,
    })
}

/// The rows of a list that goes on by a `next` cursor, `want`ed ones at most.
fn listed(api: &Api, path: &str, want: usize) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    let mut cursor = String::new();
    let joint = if path.contains('?') { '&' } else { '?' };
    for _ in 0..PAGES {
        let mut page = api.get(&format!("{path}{cursor}"))?;
        if let Value::Array(rows) = page["items"].take() {
            all.extend(rows);
        }
        match page["next"].as_str() {
            Some(next) if all.len() < want => {
                cursor = format!("{joint}cursor={}", encode(next));
            }
            _ => break,
        }
    }
    all.truncate(want);
    Ok(all)
}

fn check_status(run: &Value) -> CheckStatus {
    if run["status"] != "completed" {
        return match run["status"] == "waiting" {
            true => CheckStatus::ActionRequired,
            false => CheckStatus::Pending,
        };
    }
    match run["conclusion"].as_str() {
        Some("success") => CheckStatus::Success,
        Some("neutral" | "stale") => CheckStatus::Neutral,
        Some("skipped") => CheckStatus::Skipped,
        Some("cancelled") => CheckStatus::Cancelled,
        Some("action_required") => CheckStatus::ActionRequired,
        _ => CheckStatus::Failure,
    }
}

/// An id the server sent, fit to be a part of a path.
fn id_of(v: &Value) -> Option<String> {
    let id = match v {
        Value::Number(n) => n.to_string(),
        v => v.as_str()?.to_owned(),
    };
    part(&id).then_some(id)
}

/// The workflow name and page of each CI job of the runs at `head`, by job id. Without them a
/// check still shows, with no log.
fn ci_jobs(
    api: &Api,
    repo: &RepoId,
    number: u64,
    head: &str,
) -> Result<Vec<(String, String, String)>> {
    let base = repo_path(repo)?;
    let runs = listed(
        api,
        &format!("{base}/ci/runs?pull={number}&limit=30"),
        CI_RUNS * 3,
    )?;
    let mut jobs = Vec::new();
    for run in runs.iter().filter(|r| r["headSha"] == head).take(CI_RUNS) {
        let Some(id) = id_of(&run["id"]) else {
            continue;
        };
        let detail = api.get(&format!("{base}/ci/runs/{id}"))?;
        for job in rows_of(&detail, "jobs") {
            let key = opt_str(job, "key");
            let Some(job_id) = id_of(&job["jobId"]).filter(|_| !key.is_empty()) else {
                continue;
            };
            // Built here: the address the run names could be anywhere. A job's log is found
            // by its key, which the workflow's author names.
            let link = format!(
                "https://{DOMAIN}/{}/ci/{id}?job={}",
                repo.path,
                encode(&key)
            );
            jobs.push((job_id, opt_str(run, "workflow"), link));
        }
    }
    Ok(jobs)
}

/// The checks of the head, the newest run of each name, and what a merge asks of them.
fn checks(api: &Api, repo: &RepoId, pull: &Value) -> Result<(Vec<DetailCheck>, Value)> {
    let head = opt_str(pull, "headSha");
    let Some(number) = pull["number"].as_u64().filter(|_| !head.is_empty()) else {
        return Ok((Vec::new(), Value::Null));
    };
    let runs = api.get(&format!(
        "{}/check-runs?sha={}",
        repo_path(repo)?,
        encode(&head)
    ))?;
    let jobs = ci_jobs(api, repo, number, &head).unwrap_or_default();
    let merge = api.get(&format!("{}/checks", pull_path(repo, number)?))?;
    let started = |run: &Value| {
        run["startedAt"]
            .as_u64()
            .or_else(|| run["completedAt"].as_u64())
            .unwrap_or(0)
    };
    let mut kept: Vec<(u64, DetailCheck)> = Vec::new();
    for run in runs.as_array().into_iter().flatten() {
        if run["view"] == "superseded" {
            continue;
        }
        let job = id_of(&run["jobId"]).and_then(|id| jobs.iter().find(|job| job.0 == id));
        let name = match job {
            Some((_, workflow, _)) => format!("{workflow}/{}", opt_str(run, "name")),
            None => opt_str(run, "name"),
        };
        let check = DetailCheck {
            status: check_status(run),
            link: job.map_or_else(|| opt_str(run, "url"), |job| job.2.clone()),
            name,
        };
        match kept.iter_mut().find(|(_, held)| held.name == check.name) {
            Some(held) if started(run) > held.0 => *held = (started(run), check),
            Some(_) => {}
            None => kept.push((started(run), check)),
        }
    }
    let mut checks: Vec<DetailCheck> = kept.into_iter().map(|(_, check)| check).collect();
    // A check the merge requires that has not reported is still to come.
    for required in rows_of(&merge, "checks") {
        let name = opt_str(required, "name");
        if !name.is_empty() && !checks.iter().any(|c| c.name == name) {
            checks.push(DetailCheck {
                name,
                status: CheckStatus::Pending,
                link: String::new(),
            });
        }
    }
    Ok((checks, merge))
}

fn outcome(state: &str) -> Option<ReviewOutcome> {
    match state {
        "approved" => Some(ReviewOutcome::Approved),
        "changes_requested" => Some(ReviewOutcome::ChangesRequested),
        "commented" => Some(ReviewOutcome::Commented),
        "dismissed" => Some(ReviewOutcome::Dismissed),
        _ => None,
    }
}

fn visible(entry: &Value) -> bool {
    entry["moderation"].is_null() || entry["moderation"] == "visible"
}

fn note(repo: &RepoId, number: u64, v: &Value) -> PrNote {
    let id = id_of(&v["id"]).unwrap_or_default();
    let author = who(&v["author"]);
    PrNote {
        url: format!("https://{DOMAIN}/{}/pull/{number}#comment-{id}", repo.path),
        id,
        is_bot: author.ends_with("[bot]"),
        author,
        trusted: false,
        body: opt_str(v, "comment"),
        at: at(&v["at"]),
    }
}

/// Every entry of the conversation of issue or pull request `number`, and whether some were
/// left.
fn timeline(api: &Api, repo: &RepoId, number: u64) -> Result<(Value, Vec<Value>, bool)> {
    let path = format!("{}/issues/{number}", repo_path(repo)?);
    let mut first = api
        .find(&path)?
        .ok_or_else(|| Error::InvalidInput(format!("there is nothing numbered #{number}")))?;
    let mut entries = Vec::new();
    let mut page = first.clone();
    first["timeline"] = Value::Null;
    for _ in 0..PAGES {
        if let Value::Array(rows) = page["timeline"].take() {
            entries.extend(rows);
        }
        let Some(next) = page["next"].as_str() else {
            return Ok((first, entries, false));
        };
        page = api.get(&format!("{path}?cursor={}", encode(next)))?;
    }
    Ok((first, entries, true))
}

fn side(old: bool) -> &'static str {
    if old { "old" } else { "new" }
}

fn review_comment(comment: &DraftComment, head: &str) -> Value {
    let mut body = json!({
        "path": comment.path,
        "side": side(comment.old_side),
        "line": comment.line,
        "commitId": head,
        "body": comment.body,
    });
    // A range is sent only when both ends are on one side.
    if let Some(start) = comment
        .start_line
        .filter(|start| comment.start_old_side == comment.old_side && *start < comment.line)
    {
        body["startLine"] = json!(start);
    }
    body
}

/// Whether the patch has the file, by its new name.
fn in_patch(patch: &str, path: &str) -> bool {
    patch.lines().any(|line| {
        line.strip_prefix("diff --git a/")
            .is_some_and(|names| names.ends_with(&format!(" b/{path}")))
    })
}

fn issue_info(repo: &RepoId, v: &Value) -> Result<IssueInfo> {
    let number = v["number"]
        .as_u64()
        .ok_or_else(|| Error::Parse("an issue without a number".to_owned()))?;
    let labels: Vec<String> = rows_of(v, "labels")
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(IssueInfo {
        host: PrHost::TanStackSource,
        number,
        title: opt_str(v, "title"),
        url: format!("https://{DOMAIN}/{}/issues/{number}", repo.path),
        body: opt_str(v, "body"),
        closed: v["state"] == "closed",
        facts: IssueFacts {
            author: who(&v["author"]),
            assignees: rows_of(v, "assignees").map(who).collect(),
            comments: v["comments"].as_u64().unwrap_or(0),
            created_at: at(&v["createdAt"]),
            updated_at: at(&v["createdAt"]),
            label_colors: vec![String::new(); labels.len()],
        },
        labels,
    })
}

/// The end of a job's log. The first answer says how long it is.
fn job_log(api: &Api, path: &str) -> Result<String> {
    let head = api.call("GET", &format!("{path}?from=1&to=1"), "text/plain", None)?;
    if !(200..300).contains(&head.status) {
        return Err(api.refusal(&head));
    }
    let steps: Value = serde_json::from_str(&head.log_steps).unwrap_or_default();
    let total: u64 = steps
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| step["lines"].as_u64())
        .sum();
    if total <= 1 {
        return Ok(head.body);
    }
    let from = total.saturating_sub(LOG_LINES - 1).max(1);
    api.text(&format!("{path}?from={from}&to={total}"))
}

/// The run and job of `…/ci/{run}?job={key}` in `repo`.
fn job_of<'a>(repo: &RepoId, link: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = link.strip_prefix(&format!("https://{DOMAIN}/{}/ci/", repo.path))?;
    let (run, job) = rest.split_once("?job=")?;
    let encoded = job
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.~%".contains(&b));
    (part(run) && !job.is_empty() && job != "." && job != ".." && encoded).then_some((run, job))
}

impl Forge for TanStack {
    fn create_repository(&self, _dir: &Path, name: &str, private: bool) -> Result<NewRepository> {
        let api = api(DOMAIN)?;
        let (owner, repo) = owner_name(name).ok_or_else(|| unsupported("Use owner/repo."))?;
        let visibility = if private { "private" } else { "public" };
        let body = json!({ "owner": owner, "name": repo, "visibility": visibility });
        let reply = api.send("POST", "/repos", Some(&body))?;
        let made = api
            .value(&reply)
            .map_err(|error| Error::Unsure(error.to_string()))?;
        let web_url = format!(
            "https://{DOMAIN}/@{}/{}",
            opt_str(&made, "owner"),
            opt_str(&made, "name")
        );
        let clone = Some(opt_str(&made, "cloneUrl"))
            .filter(|url| url.starts_with(&format!("https://{DOMAIN}/")))
            .unwrap_or_else(|| format!("{web_url}.git"));
        // Source serves git over HTTPS only.
        Ok(NewRepository {
            web_url,
            ssh_url: clone.clone(),
            https_url: clone,
        })
    }

    fn default_branch(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        let v = api(&repo.domain)?.get(&repo_path(repo)?)?;
        Some(opt_str(&v, "defaultBranch"))
            .filter(|name| !name.is_empty())
            .ok_or_else(|| unsupported("The repository names no default branch."))
    }

    fn branch_pr(
        &self,
        _dir: &Path,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<PullRequestInfo>> {
        let api = api(&repo.domain)?;
        let page = api.get(&format!(
            "{}/pulls?head={}",
            repo_path(repo)?,
            encode(branch)
        ))?;
        let mut found: Vec<&Value> = rows_of(&page, "items")
            .filter(|row| head_branch(&opt_str(row, "head")) == branch)
            .collect();
        // An open one wins over one that is over.
        found.sort_by_key(|row| row["state"] != "open");
        for row in found.into_iter().take(AT_ONCE) {
            // The list does not say which repository the branch is in.
            let number = info(repo, row)?.number;
            let detail = pull(&api, repo, number)?;
            if own_head(repo, &detail) {
                return info(repo, &detail).map(Some);
            }
        }
        Ok(None)
    }

    fn pr_info(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo> {
        info(repo, &pull(&api(&repo.domain)?, repo, number)?)
    }

    fn rows(
        &self,
        _dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>> {
        let api = api(&repo.domain)?;
        // Source lists open or closed rows; closed ones include the merged.
        let states: &[&str] = match state {
            "open" => &["open"],
            "closed" | "merged" => &["closed"],
            "all" => &["open", "closed"],
            _ => return Err(unsupported("unknown state")),
        };
        let mut found = Vec::new();
        for listed_state in states {
            let mut path = format!("{}/pulls?state={listed_state}", repo_path(repo)?);
            if !query.trim().is_empty() {
                path.push_str(&format!("&query={}", encode(query.trim())));
            }
            found.extend(
                listed(&api, &path, limit)?
                    .into_iter()
                    .filter(|row| state == "all" || row["state"] == state),
            );
        }
        found.sort_by_key(|row| std::cmp::Reverse(row["createdAt"].as_u64()));
        found.truncate(limit);
        // A row of the list names no base branch, so each is read in full.
        let mut rows = Vec::new();
        for some in found.chunks(AT_ONCE) {
            let read: Vec<Result<PrRow>> = std::thread::scope(|scope| {
                let handles: Vec<_> = some
                    .iter()
                    .map(|item| {
                        scope.spawn(|| {
                            let number = info(repo, item)?.number;
                            row(repo, &pull(&api, repo, number)?)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|_| Err(unsupported("Reading the list failed.")))
                    })
                    .collect()
            });
            for one in read {
                rows.push(one?);
            }
        }
        Ok(rows)
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        if !new.from.same(repo) {
            return Err(unsupported(
                "TanStack Source opens pull requests from a branch of the same repository. Push \
                 the branch there first.",
            ));
        }
        let api = api(&repo.domain)?;
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        let mut body = json!({ "title": new.title, "head": new.head, "base": base });
        if !new.body.trim().is_empty() {
            body["body"] = json!(new.body);
        }
        if new.draft {
            body["draft"] = json!(true);
        }
        let path = format!("{}/pulls", repo_path(repo)?);
        let reply = api.send("POST", &path, Some(&body))?;
        let number = api
            .value(&reply)
            .ok()
            .and_then(|v| v["number"].as_u64())
            .ok_or_else(|| {
                Error::Unsure(
                    "TanStack Source opened the pull request but did not number it.".to_owned(),
                )
            })?;
        Ok(format!("https://{DOMAIN}/{}/pull/{number}", repo.path))
    }

    fn detail(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let pull = pull(&api, repo, number)?;
        let info = info(repo, &pull)?;
        let settings = api.get(&repo_path(repo)?)?;
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let (checks, merge) = checks(&api, repo, &pull)?;
        let files = api.get(&format!("{path}/files")).unwrap_or_default();
        let total = |key: &str| {
            let sum: u64 = rows_of(&files, "files")
                .filter_map(|f| f[key].as_u64())
                .sum();
            u32::try_from(sum).unwrap_or(u32::MAX)
        };
        let changed = pull["changedFiles"]
            .as_u64()
            .unwrap_or_else(|| rows_of(&files, "files").count() as u64);
        let commits = api.find(&format!("{path}/commits"))?.unwrap_or_default();
        let commits_truncated = commits["commitsTruncated"] == true;
        let commits: Vec<PrCommit> = rows_of(&commits, "commits")
            .map(|c| PrCommit {
                oid: opt_str(c, "sha"),
                subject: opt_str(c, "title"),
                author: opt_str(&c["author"], "name"),
                at: at(&json!(
                    c["author"]["timestamp"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_mul(1000)
                )),
            })
            .collect();
        let (_, entries, _) = timeline(&api, repo, number)?;
        let mut reviewers: Vec<Reviewer> = rows_of(&pull, "reviewRequests")
            .map(|user| Reviewer {
                login: who(user),
                outcome: None,
                stale: false,
            })
            .collect();
        for entry in entries.iter().filter(|e| visible(e)) {
            let Some(given) = entry["review"].as_str().and_then(outcome) else {
                continue;
            };
            let login = who(&entry["author"]);
            match reviewers.iter_mut().find(|r| r.login == login) {
                // A comment does not take a verdict back.
                Some(held) if given != ReviewOutcome::Commented || held.outcome.is_none() => {
                    held.outcome = Some(given);
                }
                Some(_) => {}
                None => reviewers.push(Reviewer {
                    login,
                    outcome: Some(given),
                    stale: false,
                }),
            }
        }
        let auto = pull["autoMerge"].as_object().map(|auto| {
            match auto.get("method").and_then(Value::as_str) {
                Some("squash") => MergeMethod::Squash,
                _ => MergeMethod::Merge,
            }
        });
        let may_merge = merge["mayMerge"] != false;
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: settings["visibility"] != "public",
            body: opt_str(&pull, "body"),
            author: who(&pull["author"]),
            viewer: viewer_name(&repo.domain).unwrap_or_default(),
            created_at: at(&pull["createdAt"]),
            updated_at: at(&pull["createdAt"]),
            merged_at: (state == PrState::Merged).then(|| info.ended_at.clone()),
            closed_at: None,
            is_fork: !own_head(repo, &pull),
            additions: total("additions"),
            deletions: total("deletions"),
            changed_files: u32::try_from(changed).unwrap_or(u32::MAX),
            labels: rows_of(&pull, "labels")
                .filter_map(Value::as_str)
                .map(|name| PrLabel {
                    name: name.to_owned(),
                    color: None,
                })
                .collect(),
            decision: None,
            reviewers,
            mergeable: mergeable(&pull),
            behind_base: merge["upToDate"] == false,
            checks_truncated: false,
            checks,
            commits,
            commits_truncated,
            auto_merge: auto,
            can_auto_merge: state == PrState::Open,
            merge_methods: match may_merge {
                true => vec![MergeMethod::Merge, MergeMethod::Squash],
                false => Vec::new(),
            },
            can_write: true,
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let api = api(&repo.domain)?;
        let (_, entries, truncated) = timeline(&api, repo, number)?;
        let found = api.get(&format!("{}/comments", pull_path(repo, number)?))?;
        let threads: Vec<PrThread> = found
            .as_array()
            .into_iter()
            .flatten()
            .filter(|thread| thread["comments"].as_array().is_some_and(|c| !c.is_empty()))
            .map(|thread| PrThread {
                id: id_of(&thread["id"]).unwrap_or_default(),
                path: opt_str(thread, "path"),
                line: thread["line"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|line| *line > 0),
                old_side: thread["side"] == "old",
                resolved: thread["resolved"] == true,
                outdated: thread["outdated"] == true,
                notes: rows_of(thread, "comments")
                    .map(|comment| note(repo, number, comment))
                    .collect(),
            })
            .collect();
        let mut comments = Vec::new();
        let mut reviews = Vec::new();
        for entry in entries.iter().filter(|e| e["id"].is_u64() && visible(e)) {
            if let Some(given) = entry["review"].as_str() {
                reviews.push(PrReview {
                    note: note(repo, number, entry),
                    outcome: outcome(given),
                    commit: None,
                });
            } else if entry["path"].is_null() && entry["replyTo"].is_null() {
                comments.push(note(repo, number, entry));
            }
        }
        Ok(PrActivity {
            threads,
            comments,
            reviews,
            truncated,
        })
    }

    fn diff(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        commit: Option<&str>,
    ) -> Result<PrDiff> {
        if commit.is_some() {
            return Err(unsupported("TanStack Source shows no diff of one commit."));
        }
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let diff = api.get(&format!("{path}/diff"))?;
        let patch = diff["patch"]
            .as_str()
            .filter(|_| diff["available"] != false)
            .ok_or_else(|| unsupported("TanStack Source has no diff for this pull request now."))?
            .to_owned();
        let files = api.get(&format!("{path}/files")).unwrap_or_default();
        // Files the cut-off patch leaves out still show, as counts.
        let omitted: Vec<OmittedPatch> = rows_of(&files, "files")
            .filter(|file| !in_patch(&patch, &opt_str(file, "path")))
            .map(|file| {
                let count =
                    |key: &str| u32::try_from(file[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
                OmittedPatch {
                    path: opt_str(file, "path"),
                    additions: count("additions"),
                    deletions: count("deletions"),
                }
            })
            .collect();
        let head = Some(opt_str(&diff, "headSha"))
            .filter(|head| !head.is_empty())
            .map_or_else(
                || pull(&api, repo, number).map(|p| opt_str(&p, "headSha")),
                Ok,
            )?;
        Ok(PrDiff {
            partial: diff["truncated"] == true,
            patch,
            head,
            omitted,
        })
    }

    fn viewer(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        viewer_name(&repo.domain)
    }

    fn change(&self, _dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let base = repo_path(repo)?;
        let same_head = |head: &str| {
            if pull(&api, repo, number)?["headSha"] == head {
                Ok(())
            } else {
                Err(Error::InvalidInput(format!(
                    "#{number} has new commits; refresh it first"
                )))
            }
        };
        let method_word = |method: &MergeMethod| match method {
            MergeMethod::Merge => Ok("merge"),
            MergeMethod::Squash => Ok("squash"),
            _ => Err(unsupported("TanStack Source merges or squashes.")),
        };
        match action {
            // The head goes with the merge, and the server refuses another one.
            PrAction::Merge { method, head } => {
                let body = json!({ "merge_method": method_word(method)?, "sha": head });
                api.write("PUT", &format!("{path}/merge"), Some(body))
            }
            PrAction::EnableAutoMerge { method, head } => {
                let body = json!({ "merge_method": method_word(method)? });
                same_head(head)?;
                api.write("PUT", &format!("{path}/auto-merge"), Some(body))
            }
            PrAction::DisableAutoMerge => api.write("DELETE", &format!("{path}/auto-merge"), None),
            PrAction::Ready => api.write("PUT", &format!("{path}/ready"), None),
            PrAction::Draft => api.write("DELETE", &format!("{path}/ready"), None),
            PrAction::Close => api.write("PATCH", &path, Some(json!({ "state": "closed" }))),
            PrAction::Reopen => api.write("PATCH", &path, Some(json!({ "state": "open" }))),
            PrAction::Approve { head } => {
                same_head(head)?;
                let body = json!({ "verdict": "approved" });
                api.write("POST", &format!("{path}/reviews"), Some(body))
            }
            PrAction::Comment(body) => {
                filled(body, "comment")?;
                let to = format!("{base}/issues/{number}/comments");
                api.write("POST", &to, Some(json!({ "body": body })))
            }
            PrAction::EditComment { id, body, .. } => {
                filled(body, "comment")?;
                if !id.bytes().all(|b| b.is_ascii_digit()) || id.is_empty() {
                    return Err(unsupported("That is not a comment."));
                }
                let to = format!("{base}/issues/comments/{id}");
                api.write("PATCH", &to, Some(json!({ "body": body })))
            }
            PrAction::SetTitle(title) => {
                filled(title, "title")?;
                api.write("PATCH", &path, Some(json!({ "title": title })))
            }
            PrAction::SetBody(body) => api.write("PATCH", &path, Some(json!({ "body": body }))),
            PrAction::AskReview(login) | PrAction::UnaskReview(login) => {
                filled(login, "reviewer")?;
                let key = if matches!(action, PrAction::AskReview(_)) {
                    "add"
                } else {
                    "remove"
                };
                let mut body = json!({});
                body[key] = json!([login]);
                api.write("POST", &format!("{path}/reviewers"), Some(body))
            }
            PrAction::AddLabel(name) => {
                filled(name, "label")?;
                let to = format!("{base}/issues/{number}/labels");
                api.write("POST", &to, Some(json!({ "labels": [name] })))
            }
            PrAction::RemoveLabel(name) => {
                filled(name, "label")?;
                let to = format!("{base}/issues/{number}/labels/{}", encode(name));
                api.write("DELETE", &to, None)
            }
            PrAction::ResolveThread { id, resolved } => {
                if !id.bytes().all(|b| b.is_ascii_digit()) || id.is_empty() {
                    return Err(unsupported("That is not a conversation."));
                }
                let body = json!({ "resolved": resolved });
                api.write("PUT", &format!("{path}/threads/{id}"), Some(body))
            }
            _ => Err(unsupported("TanStack Source can't do this.")),
        }
    }

    fn review(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        review: &ReviewSubmission,
        result: &mut ReviewResult,
        posted: &mut dyn FnMut(Posted),
    ) -> Result<()> {
        let api = api(&repo.domain)?;
        if pull(&api, repo, number)?["headSha"] != review.head.as_str() {
            return Err(Error::InvalidInput(format!(
                "#{number} has new commits; refresh it before reviewing"
            )));
        }
        let verdict = match review.verdict {
            Verdict::Approve => "approved",
            Verdict::RequestChanges => "changes_requested",
            Verdict::Comment => "commented",
        };
        let mut body = json!({ "verdict": verdict });
        if !review.body.trim().is_empty() {
            body["body"] = json!(review.body);
        }
        if !review.comments.is_empty() {
            let comments: Vec<Value> = review
                .comments
                .iter()
                .map(|comment| review_comment(comment, &review.head))
                .collect();
            body["comments"] = json!(comments);
        }
        // One request: the whole review is taken, or none of it.
        let path = format!("{}/reviews", pull_path(repo, number)?);
        api.write("POST", &path, Some(body))?;
        for comment in &review.comments {
            result.posted.push(comment.id);
            posted(Posted::Comment(comment.id));
        }
        if !review.body.trim().is_empty() {
            result.body_posted = true;
            posted(Posted::Summary);
        }
        Ok(())
    }

    fn reply(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        thread: &str,
        body: &str,
    ) -> Result<()> {
        filled(body, "reply")?;
        let id: u64 = thread
            .parse()
            .map_err(|_| unsupported("That is not a conversation."))?;
        let path = format!("{}/comments", pull_path(repo, number)?);
        let body = json!({ "replyTo": id, "body": body });
        api(&repo.domain)?.write("POST", &path, Some(body))
    }

    /// Source lists nobody to ask: the name is typed.
    fn collaborators(&self, _dir: &Path, _repo: &RepoId) -> Result<(Vec<String>, bool)> {
        Ok((Vec::new(), false))
    }

    fn labels(&self, _dir: &Path, repo: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        let found = api(&repo.domain)?.get(&format!("{}/labels", repo_path(repo)?))?;
        let labels = found
            .as_array()
            .into_iter()
            .flatten()
            .map(|label| PrLabel {
                name: opt_str(label, "name"),
                color: Some(opt_str(label, "color").trim_start_matches('#').to_owned())
                    .filter(|color| !color.is_empty()),
            })
            .collect();
        Ok((labels, false))
    }

    fn reactions(&self, _: &Path, _: &RepoId, _: u64, _: bool) -> Result<IssueReactions> {
        Err(unsupported("TanStack Source reactions are not read here."))
    }

    fn issues(
        &self,
        _dir: &Path,
        repo: &RepoId,
        state: IssueState,
        query: &str,
        filter: &IssueFilter,
        limit: usize,
    ) -> Result<Vec<IssueInfo>> {
        let api = api(&repo.domain)?;
        let mut params = String::new();
        if !query.trim().is_empty() {
            params.push_str(&format!("&query={}", encode(query.trim())));
        }
        if let Some(label) = filter.labels.first() {
            params.push_str(&format!("&label={}", encode(label)));
        }
        match &filter.assignee {
            Some(Assignee::Me) => params.push_str("&assignee=%40me"),
            Some(Assignee::Named(name)) => {
                params.push_str(&format!("&assignee={}", encode(name)));
            }
            None => {}
        }
        match filter.mine {
            Some(Mine::Authored) => params.push_str("&author=%40me"),
            Some(Mine::Mentioned) => params.push_str("&mention=%40me"),
            None => {}
        }
        let states: &[&str] = match state {
            IssueState::Open => &["open"],
            IssueState::Closed => &["closed"],
            IssueState::All => &["open", "closed"],
        };
        let mut found = Vec::new();
        for state in states {
            let path = format!("{}/issues?state={state}{params}", repo_path(repo)?);
            found.extend(listed(&api, &path, limit)?);
        }
        if states.len() > 1 {
            found.sort_by_key(|row| std::cmp::Reverse(row["createdAt"].as_u64()));
        }
        let rows: Vec<IssueInfo> = found
            .iter()
            .filter(|row| visible(row))
            .map(|row| issue_info(repo, row))
            .collect::<Result<_>>()?;
        Ok(rows
            .into_iter()
            .filter(|row| filter.labels.iter().all(|l| row.labels.contains(l)))
            .take(limit)
            .collect())
    }

    fn issue(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail> {
        let api = api(&repo.domain)?;
        let (found, entries, _) = timeline(&api, repo, number)?;
        if found["kind"] == "pull" {
            return Err(Error::InvalidInput(format!(
                "#{number} is a pull request, not an issue."
            )));
        }
        let info = issue_info(repo, &found)?;
        Ok(IssueDetail {
            closed: info.closed,
            author: info.facts.author.clone(),
            comments: entries
                .iter()
                .filter(|e| e["event"].is_null() && e["id"].is_u64() && visible(e))
                .map(|comment| IssueComment {
                    id: id_of(&comment["id"]).unwrap_or_default(),
                    author: who(&comment["author"]),
                    body: opt_str(comment, "comment"),
                    at: at(&comment["at"]),
                })
                .collect(),
            info,
        })
    }

    fn change_issue(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        action: &IssueAction,
    ) -> Result<()> {
        let api = api(&repo.domain)?;
        let path = format!("{}/issues/{number}", repo_path(repo)?);
        match action {
            IssueAction::Comment(body) => {
                filled(body, "comment")?;
                let to = format!("{path}/comments");
                api.write("POST", &to, Some(json!({ "body": body })))
            }
            IssueAction::Edit { title, body } => {
                filled(title, "title")?;
                api.write(
                    "PATCH",
                    &path,
                    Some(json!({ "title": title, "body": body })),
                )
            }
            IssueAction::Close => api.write("PATCH", &path, Some(json!({ "state": "closed" }))),
            IssueAction::Reopen => api.write("PATCH", &path, Some(json!({ "state": "open" }))),
            IssueAction::React { .. } => Err(unsupported(
                "TanStack Source reactions are not written here.",
            )),
        }
    }

    fn create_issue(&self, _dir: &Path, repo: &RepoId, issue: &NewIssue) -> Result<IssueInfo> {
        filled(&issue.title, "title")?;
        let api = api(&repo.domain)?;
        let path = format!("{}/issues", repo_path(repo)?);
        let mut body = json!({ "title": issue.title });
        if !issue.body.trim().is_empty() {
            body["body"] = json!(issue.body);
        }
        let reply = api.send("POST", &path, Some(&body))?;
        let number = api
            .value(&reply)
            .ok()
            .and_then(|v| v["number"].as_u64())
            .ok_or_else(|| {
                Error::Unsure("TanStack Source opened the issue but did not number it.".to_owned())
            })?;
        let url = format!("https://{DOMAIN}/{}/issues/{number}", repo.path);
        let sets = [("labels", &issue.labels), ("assignees", &issue.assignees)];
        for (what, names) in sets {
            if names.is_empty() {
                continue;
            }
            let mut body = json!({});
            body[what] = json!(names);
            api.write("PUT", &format!("{path}/{number}/{what}"), Some(body))
                .map_err(|error| {
                    Error::Unsure(format!("{url} is open but its {what} are not set: {error}"))
                })?;
        }
        Ok(IssueInfo {
            host: PrHost::TanStackSource,
            number,
            title: issue.title.clone(),
            url,
            body: issue.body.clone(),
            labels: issue.labels.clone(),
            closed: false,
            facts: IssueFacts::default(),
        })
    }

    fn issue_choices(&self, dir: &Path, repo: &RepoId) -> Result<IssueChoices> {
        let (labels, _) = self.labels(dir, repo)?;
        // Source lists no one to assign but the reader.
        let people = viewer_name(&repo.domain)
            .map(|name| {
                vec![Person {
                    id: name.clone(),
                    name,
                }]
            })
            .unwrap_or_default();
        Ok(IssueChoices {
            labels: labels.into_iter().map(|l| l.name).collect(),
            people,
        })
    }

    fn check_log(&self, _dir: &Path, repo: &RepoId, link: &str) -> Result<Option<String>> {
        let Some((run, job)) = job_of(repo, link) else {
            return Ok(None);
        };
        let api = api(&repo.domain)?;
        let path = format!("{}/ci/runs/{run}/jobs/{job}/logs", repo_path(repo)?);
        job_log(&api, &path).map(Some)
    }
}

#[cfg(test)]
mod tests;
