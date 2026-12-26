//! One pull request (GitHub) or merge request (GitLab) by number, through `gh` and `glab`.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::git::absolute;
use crate::pr::{
    CLI_TIMEOUT, PrHost, PullRequestInfo, cli_failed, detect_pr_host, field, github_pr_from_value,
    gitlab_mr_from_value, json_array, num_field, opt_str, parse_json, run_cli_with_timeout,
};
use crate::pr_activity::nodes;
use crate::{Error, Result};

/// The repository a pull request lives in, taken from the web URL the host reported.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RepoId {
    pub host: PrHost,
    /// Host name, with the port when the URL has one.
    pub domain: String,
    /// `owner/repo`, or `group/sub/project` on GitLab.
    pub path: String,
}

impl RepoId {
    /// "domain/owner/name", as `gh -R` takes it.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.domain, self.path)
    }

    /// Whether both name one repository; hosts ignore the letters' case.
    pub fn same(&self, other: &RepoId) -> bool {
        self.host == other.host && self.slug().eq_ignore_ascii_case(&other.slug())
    }

    /// Reads `https://domain/owner/repo/pull/N`, `https://domain/group/project/-/merge_requests/N`
    /// or Forgejo's `https://domain/owner/repo/pulls/N`.
    /// `None` when the URL has another shape or a part that could be read as a flag.
    pub fn from_pr_url(url: &str) -> Option<Self> {
        // Cursor Origin's pages are on cursor.com; its remotes name the git host.
        let page = [
            "https://cursor.com/codebase/",
            "https://www.cursor.com/codebase/",
        ]
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))
        .map(|rest| format!("https://{}/{rest}", crate::cursor_origin::DOMAIN));
        let url = page.as_deref().unwrap_or(url);
        if crate::pr::pr_host_from_url(url) == PrHost::AzureDevOps {
            return Self::from_azure_url(url);
        }
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))?;
        let (domain, path) = rest.split_once('/')?;
        let (path, host) = [
            ("/-/merge_requests/", PrHost::GitLab),
            ("/pull/", PrHost::GitHub),
            ("/pulls/", PrHost::Forgejo),
            ("/pull-requests/", PrHost::Bitbucket),
        ]
        .into_iter()
        .find_map(|(marker, host)| {
            let (path, number) = path.rsplit_once(marker)?;
            // Data Center's pages end in `/overview`.
            let number = number.trim_end_matches('/');
            number.trim_end_matches("/overview").parse::<u64>().ok()?;
            Some((path, host))
        })?;
        // GitCafe serves both `/pull/N` and `/pulls/N`; some hosts are told by name alone.
        let host = match crate::pr::pr_host_from_url(url) {
            named @ (PrHost::GitCafe | PrHost::TanStackSource | PrHost::CursorOrigin) => named,
            _ => host,
        };
        // `github.com/o/r/pulls/1` is not an address of GitHub's, and no Forgejo lives there.
        if host == PrHost::Forgejo
            && matches!(
                crate::pr::pr_host_from_url(url),
                PrHost::GitHub | PrHost::GitLab
            )
        {
            return None;
        }
        // A Data Center page is `[mount/]projects/KEY/repos/slug`, or `users/name/repos/slug`.
        let data_center = (host == PrHost::Bitbucket)
            .then(|| {
                let parts: Vec<&str> = path.split('/').collect();
                match parts.as_slice() {
                    [.., "projects", key, "repos", slug] => Some(format!("{key}/{slug}")),
                    [.., "users", name, "repos", slug] => Some(format!("~{name}/{slug}")),
                    _ => None,
                }
            })
            .flatten();
        // TanStack Source writes `@owner` on the web, which is how the path is kept.
        let tanstack = (host == PrHost::TanStackSource)
            .then(|| crate::tanstack::repository(path))
            .flatten();
        let path = data_center
            .as_deref()
            .or(tanstack.as_deref())
            .unwrap_or(path);
        let safe = |part: &str| {
            // A personal project's key is `~name`.
            let part = match host {
                PrHost::Bitbucket => part.strip_prefix('~').unwrap_or(part),
                PrHost::TanStackSource => part.strip_prefix('@').unwrap_or(part),
                _ => part,
            };
            !part.is_empty()
                && !part.starts_with('-')
                && part != "."
                && part != ".."
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        let domain_ok = domain.rsplit_once(':').map_or_else(
            || safe(domain),
            |(name, port)| safe(name) && port.parse::<u16>().is_ok(),
        );
        (domain_ok && path.contains('/') && path.split('/').all(safe)).then(|| Self {
            host,
            domain: domain.to_string(),
            path: path.to_string(),
        })
    }
}

impl RepoId {
    /// `…/_git/repo/pullrequest/N`, whose names may hold spaces.
    fn from_azure_url(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("https://")?;
        let (authority, path) = rest.split_once('/')?;
        let domain = authority.rsplit_once('@').map_or(authority, |(_, d)| d);
        let (path, number) = path.trim_end_matches('/').rsplit_once("/pullrequest/")?;
        number.parse::<u64>().ok()?;
        let (domain, path) = crate::azure::address(domain, path)?;
        Some(Self {
            host: PrHost::AzureDevOps,
            domain,
            path,
        })
    }
}

/// Where a pull request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

/// Whether the branch merges into its base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mergeability {
    Mergeable,
    Conflicting,
    /// The host is still working it out.
    Unknown,
}

/// How a pull request is merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
    /// GitLab projects that only fast-forward.
    FastForward,
}

/// State of one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Pending,
    ActionRequired,
    Success,
    Failure,
    Cancelled,
    Skipped,
    Neutral,
}

/// What a list of checks adds up to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksState {
    Passing,
    Failing,
    Pending,
}

/// What the reviews of a pull request add up to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// The verdict of one review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewOutcome {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

impl ReviewOutcome {
    pub(crate) fn from_github(state: &str) -> Option<Self> {
        match state {
            "APPROVED" => Some(Self::Approved),
            "CHANGES_REQUESTED" => Some(Self::ChangesRequested),
            "COMMENTED" => Some(Self::Commented),
            "DISMISSED" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrLabel {
    pub name: String,
    /// Six hex digits without `#`, when the host sends one.
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailCheck {
    pub name: String,
    pub status: CheckStatus,
    /// Details URL, empty when the check has none.
    pub link: String,
}

/// Someone asked to review, or who reviewed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reviewer {
    /// User name, or a team's name.
    pub login: String,
    /// Their latest verdict; `None` while the review is only requested.
    pub outcome: Option<ReviewOutcome>,
    /// The verdict was given on an older commit.
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrCommit {
    pub oid: String,
    pub subject: String,
    pub author: String,
    /// RFC 3339 time.
    pub at: String,
}

/// Everything about one pull request except its conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrDetail {
    /// Includes the head commit, `info.head_sha`.
    pub info: PullRequestInfo,
    pub state: PrState,
    pub repository: RepoId,
    pub is_private: bool,
    pub body: String,
    /// `ghost` for a deleted account.
    pub author: String,
    /// The signed-in user, empty when the host did not say.
    pub viewer: String,
    pub created_at: String,
    pub updated_at: String,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    pub is_fork: bool,
    /// Zero on GitLab, which does not report line counts.
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    pub labels: Vec<PrLabel>,
    pub reviewers: Vec<Reviewer>,
    pub decision: Option<ReviewDecision>,
    pub mergeable: Mergeability,
    pub behind_base: bool,
    pub checks: Vec<DetailCheck>,
    /// The host has more checks than `checks` was made from.
    pub checks_truncated: bool,
    /// Oldest first.
    pub commits: Vec<PrCommit>,
    /// The host has more commits than `commits` holds (the newest 100).
    pub commits_truncated: bool,
    /// Set while the host waits to merge this on its own.
    pub auto_merge: Option<MergeMethod>,
    /// Auto-merge can be turned on now and would wait rather than merge at once.
    pub can_auto_merge: bool,
    pub merge_methods: Vec<MergeMethod>,
    pub can_write: bool,
    /// Workflow runs of the head that wait for a maintainer to approve them.
    pub workflows_waiting: u32,
}

/// The one prominent control of the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryControl {
    Merged,
    Closed,
    ResolveConflicts,
    Ready,
    AutoMergeArmed,
    EnableAutoMerge,
    Merge,
    /// Nothing this account can do.
    None,
}

/// The combined state of `checks`; `None` when there is nothing that passed, failed or runs.
pub fn checks_state(checks: &[DetailCheck]) -> Option<ChecksState> {
    let any = |wanted: &[CheckStatus]| checks.iter().any(|c| wanted.contains(&c.status));
    if any(&[CheckStatus::Failure, CheckStatus::Cancelled]) {
        Some(ChecksState::Failing)
    } else if any(&[CheckStatus::Pending, CheckStatus::ActionRequired]) {
        Some(ChecksState::Pending)
    } else {
        any(&[CheckStatus::Success]).then_some(ChecksState::Passing)
    }
}

/// The status line over a list of checks, for example `3 of 5 running · 1 failed`. A list the
/// host cut (`truncated`) is never called all passed.
pub fn check_summary(checks: &[DetailCheck], truncated: bool) -> String {
    let total = checks.len();
    if total == 0 {
        return "No checks reported".to_string();
    }
    let count =
        |wanted: &[CheckStatus]| checks.iter().filter(|c| wanted.contains(&c.status)).count();
    let pending = count(&[CheckStatus::Pending]);
    let waiting = count(&[CheckStatus::ActionRequired]);
    let failed = count(&[CheckStatus::Failure, CheckStatus::Cancelled]);
    let mut parts = Vec::new();
    if pending > 0 {
        parts.push(format!("{pending} of {total} running"));
    }
    if waiting > 0 {
        parts.push(format!("{waiting} of {total} awaiting action"));
    }
    if failed > 0 {
        parts.push(if parts.is_empty() {
            format!("{failed} of {total} failing")
        } else {
            format!("{failed} failed")
        });
    }
    let cut = format!("showing the first {total} checks");
    if !parts.is_empty() {
        if truncated {
            parts.push(cut);
        }
        return parts.join(" · ");
    }
    let passed = count(&[CheckStatus::Success]);
    if truncated {
        format!("Showing the first {total} checks")
    } else if passed == total {
        "All checks passed".to_string()
    } else {
        format!("{passed} of {total} passing")
    }
}

/// Which primary control to show; the first matching row wins.
pub fn primary_control(detail: &PrDetail) -> PrimaryControl {
    match detail.state {
        PrState::Merged => return PrimaryControl::Merged,
        PrState::Closed => return PrimaryControl::Closed,
        _ => {}
    }
    if detail.mergeable == Mergeability::Conflicting {
        return PrimaryControl::ResolveConflicts;
    }
    if detail.state == PrState::Draft {
        let own = !detail.viewer.is_empty() && detail.viewer == detail.author;
        return if detail.can_write || own {
            PrimaryControl::Ready
        } else {
            PrimaryControl::None
        };
    }
    if detail.auto_merge.is_some() {
        return PrimaryControl::AutoMergeArmed;
    }
    if detail.merge_methods.is_empty() || !detail.can_write {
        return PrimaryControl::None;
    }
    let waiting = matches!(
        checks_state(&detail.checks),
        Some(ChecksState::Failing | ChecksState::Pending)
    );
    if detail.can_auto_merge && waiting {
        PrimaryControl::EnableAutoMerge
    } else {
        PrimaryControl::Merge
    }
}

/// Runs a read and returns its JSON output. A missing pull request is [`Error::PrNotFound`].
pub(crate) fn read_cli(dir: &Path, program: &str, args: &[&str], number: u64) -> Result<String> {
    read_cli_within(dir, program, args, number, CLI_TIMEOUT)
}

fn read_cli_within(
    dir: &Path,
    program: &str,
    args: &[&str],
    number: u64,
    timeout: Duration,
) -> Result<String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let out = run_cli_with_timeout(dir, program, &args, timeout)
        // A read changes nothing, so no answer to it is no doubt about a change.
        .map_err(|error| match error {
            Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
                Error::InvalidInput(format!("`{program} {}`: {io}", args[0]))
            }
            error => error,
        })?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code == Some(0) {
        return Ok(out.stdout);
    }
    let err = out.stderr.to_ascii_lowercase();
    if err.contains("could not resolve to a pullrequest") || err.contains("404 not found") {
        return Err(Error::PrNotFound(number));
    }
    Err(cli_failed(program, &args[0], &out))
}

fn array<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn count(v: &Value, key: &str) -> u32 {
    v.get(key)
        .and_then(Value::as_u64)
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// `v.author.login` or `v.author.username`, `ghost` when the account is gone.
fn who(v: &Value, key: &str) -> String {
    let login = v.get("author").map(|a| opt_str(a, key)).unwrap_or_default();
    if login.is_empty() {
        "ghost".to_string()
    } else {
        login
    }
}

fn some_str(v: &Value, key: &str) -> Option<String> {
    Some(opt_str(v, key)).filter(|s| !s.is_empty())
}

const GITHUB_VIEW: &str = "number,title,url,state,isDraft,body,author,createdAt,updatedAt,\
    mergedAt,closedAt,headRefName,headRefOid,baseRefName,additions,deletions,changedFiles,\
    labels,reviewRequests,reviewDecision,mergeable,mergeStateStatus,statusCheckRollup,\
    autoMergeRequest,isCrossRepository";

/// What `gh pr view` cannot say: repository settings and the signed-in user (`gh repo view` has
/// no auto-merge field), the commit of each latest review, the newest commits with their total,
/// and the event behind each check run.
const GITHUB_QUERY: &str = "query=query($owner: String!, $repo: String!, $number: Int!) { \
    viewer { login } repository(owner: $owner, name: $repo) { isPrivate mergeCommitAllowed \
    squashMergeAllowed rebaseMergeAllowed autoMergeAllowed viewerPermission \
    pullRequest(number: $number) { \
    latestReviews(first: 100) { nodes { state author { login } commit { oid } } } \
    commits(last: 100) { totalCount nodes { commit { oid messageHeadline committedDate \
    authors(first: 1) { nodes { name user { login } } } } } } \
    head: commits(last: 1) { nodes { commit { statusCheckRollup { contexts(last: 100) { totalCount nodes { \
    ... on CheckRun { detailsUrl checkSuite { workflowRun { event } } } } } } } } } } } }";

fn github_check(v: &Value) -> CheckStatus {
    let status = opt_str(v, "status");
    if !status.is_empty() && status != "COMPLETED" {
        return CheckStatus::Pending;
    }
    let result = some_str(v, "conclusion").unwrap_or_else(|| opt_str(v, "state"));
    match result.as_str() {
        "SUCCESS" => CheckStatus::Success,
        "ACTION_REQUIRED" => CheckStatus::ActionRequired,
        "FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE" => CheckStatus::Failure,
        "CANCELLED" => CheckStatus::Cancelled,
        "SKIPPED" => CheckStatus::Skipped,
        "PENDING" | "EXPECTED" => CheckStatus::Pending,
        _ => CheckStatus::Neutral,
    }
}

/// The event (`push`, `pull_request`, ...) of each GitHub Actions run, by its details URL.
fn check_events(pr: &Value) -> HashMap<String, String> {
    nodes(pr, "head")
        .filter_map(|head| head.pointer("/commit/statusCheckRollup"))
        .flat_map(|rollup| nodes(rollup, "contexts"))
        .filter_map(|run| {
            let event = run.pointer("/checkSuite/workflowRun/event")?.as_str()?;
            Some((some_str(run, "detailsUrl")?, event.to_string()))
        })
        .collect()
}

/// How many checks the head commit has, however many of them were read.
fn check_total(pr: &Value) -> u64 {
    nodes(pr, "head")
        .filter_map(|head| head.pointer("/commit/statusCheckRollup/contexts/totalCount"))
        .filter_map(Value::as_u64)
        .sum()
}

/// `statusCheckRollup` entries, check runs and commit statuses alike. Of the runs that share a
/// workflow, event and name, the latest one counts.
pub(crate) fn github_checks(v: &Value, events: &HashMap<String, String>) -> Vec<DetailCheck> {
    let mut runs: Vec<((String, String, String), String, DetailCheck)> = Vec::new();
    for raw in array(v, "statusCheckRollup") {
        let Some(name) = some_str(raw, "name").or_else(|| some_str(raw, "context")) else {
            continue;
        };
        let workflow = opt_str(raw, "workflowName");
        let link = some_str(raw, "detailsUrl").unwrap_or_else(|| opt_str(raw, "targetUrl"));
        // A workflow run whose event is unknown stands alone, so that nothing hides it.
        let event = events.get(&link).cloned().unwrap_or_else(|| {
            if workflow.is_empty() {
                String::new()
            } else {
                link.clone()
            }
        });
        let key = (workflow, event, name.clone());
        let started = opt_str(raw, "startedAt");
        let check = DetailCheck {
            name,
            status: github_check(raw),
            link,
        };
        match runs.iter_mut().find(|run| run.0 == key) {
            Some(run) if started >= run.1 => *run = (key, started, check),
            Some(_) => {}
            None => runs.push((key, started, check)),
        }
    }
    runs.into_iter().map(|run| run.2).collect()
}

/// `v` is what `gh pr view` said and `pr` the pull request of [`GITHUB_QUERY`].
fn github_reviewers(v: &Value, pr: &Value, head: &str) -> Vec<Reviewer> {
    let mut reviewers: Vec<Reviewer> = nodes(pr, "latestReviews")
        .filter_map(|review| {
            let outcome = ReviewOutcome::from_github(&opt_str(review, "state"))?;
            let commit = review
                .get("commit")
                .map(|c| opt_str(c, "oid"))
                .unwrap_or_default();
            Some(Reviewer {
                login: who(review, "login"),
                outcome: Some(outcome),
                stale: !commit.is_empty() && commit != head,
            })
        })
        .collect();
    for request in array(v, "reviewRequests") {
        let login = some_str(request, "login")
            .or_else(|| some_str(request, "slug"))
            .or_else(|| some_str(request, "name"));
        if let Some(login) = login
            && !reviewers.iter().any(|r| r.login == login)
        {
            reviewers.push(Reviewer {
                login,
                outcome: None,
                stale: false,
            });
        }
    }
    reviewers
}

fn github_detail(view: &str, repo_answer: &str) -> Result<PrDetail> {
    let v = parse_json(view)?;
    let info = github_pr_from_value(&v)?;
    let repository = RepoId::from_pr_url(&info.url)
        .ok_or_else(|| Error::Parse(format!("unexpected pull request url: {}", info.url)))?;
    let answer = parse_json(repo_answer)?;
    let data = field(&answer, "data")?;
    let repo = field(data, "repository")?;
    let pr = field(repo, "pullRequest")?;
    let commits: Vec<PrCommit> = nodes(pr, "commits")
        .filter_map(|node| node.get("commit"))
        .map(|c| PrCommit {
            oid: opt_str(c, "oid"),
            subject: opt_str(c, "messageHeadline"),
            author: nodes(c, "authors")
                .next()
                .and_then(|a| {
                    a.get("user")
                        .and_then(|u| some_str(u, "login"))
                        .or_else(|| some_str(a, "name"))
                })
                .unwrap_or_else(|| "ghost".to_string()),
            at: opt_str(c, "committedDate"),
        })
        .collect();
    let total_commits = pr
        .pointer("/commits/totalCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let state = match info.state.as_str() {
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ if info.is_draft => PrState::Draft,
        _ => PrState::Open,
    };
    let merge_state = opt_str(&v, "mergeStateStatus");
    let merge_methods = [
        ("mergeCommitAllowed", MergeMethod::Merge),
        ("squashMergeAllowed", MergeMethod::Squash),
        ("rebaseMergeAllowed", MergeMethod::Rebase),
    ]
    .into_iter()
    .filter(|(key, _)| flag(repo, key))
    .map(|(_, method)| method)
    .collect();
    Ok(PrDetail {
        state,
        repository,
        is_private: flag(repo, "isPrivate"),
        body: opt_str(&v, "body"),
        author: who(&v, "login"),
        viewer: data
            .get("viewer")
            .map(|u| opt_str(u, "login"))
            .unwrap_or_default(),
        created_at: opt_str(&v, "createdAt"),
        updated_at: opt_str(&v, "updatedAt"),
        merged_at: some_str(&v, "mergedAt"),
        closed_at: some_str(&v, "closedAt"),
        is_fork: flag(&v, "isCrossRepository"),
        additions: count(&v, "additions"),
        deletions: count(&v, "deletions"),
        changed_files: count(&v, "changedFiles"),
        labels: array(&v, "labels")
            .map(|l| PrLabel {
                name: opt_str(l, "name"),
                color: some_str(l, "color"),
            })
            .collect(),
        reviewers: github_reviewers(&v, pr, &info.head_sha),
        decision: match opt_str(&v, "reviewDecision").as_str() {
            "APPROVED" => Some(ReviewDecision::Approved),
            "CHANGES_REQUESTED" => Some(ReviewDecision::ChangesRequested),
            "REVIEW_REQUIRED" => Some(ReviewDecision::ReviewRequired),
            _ => None,
        },
        mergeable: match opt_str(&v, "mergeable").as_str() {
            "MERGEABLE" => Mergeability::Mergeable,
            "CONFLICTING" => Mergeability::Conflicting,
            _ => Mergeability::Unknown,
        },
        workflows_waiting: 0,
        behind_base: merge_state == "BEHIND",
        checks: github_checks(&v, &check_events(pr)),
        checks_truncated: check_total(pr) > array(&v, "statusCheckRollup").count() as u64,
        commits_truncated: total_commits > commits.len() as u64,
        commits,
        auto_merge: v.get("autoMergeRequest").filter(|a| !a.is_null()).map(|a| {
            match opt_str(a, "mergeMethod").as_str() {
                "SQUASH" => MergeMethod::Squash,
                "REBASE" => MergeMethod::Rebase,
                _ => MergeMethod::Merge,
            }
        }),
        // Only states that do wait; `UNKNOWN` may turn out mergeable.
        can_auto_merge: flag(repo, "autoMergeAllowed")
            && matches!(merge_state.as_str(), "BLOCKED" | "BEHIND"),
        merge_methods,
        can_write: matches!(
            opt_str(repo, "viewerPermission").as_str(),
            "ADMIN" | "MAINTAIN" | "WRITE"
        ),
        info,
    })
}

fn gitlab_status(status: &str) -> CheckStatus {
    match status {
        "success" => CheckStatus::Success,
        "failed" => CheckStatus::Failure,
        "canceled" | "canceling" => CheckStatus::Cancelled,
        "skipped" => CheckStatus::Skipped,
        "manual" => CheckStatus::Neutral,
        _ => CheckStatus::Pending,
    }
}

/// The jobs of the head pipeline. A `Pipeline` row stands in when the jobs do not show that the
/// pipeline failed or still runs (unreadable jobs, child pipelines).
fn gitlab_checks(mr: &Value, jobs: Option<&str>) -> Result<Vec<DetailCheck>> {
    let Some(pipeline) = mr.get("head_pipeline").filter(|p| !p.is_null()) else {
        return Ok(Vec::new());
    };
    let mut checks: Vec<DetailCheck> = match jobs {
        Some(json) => json_array(json)?
            .iter()
            .map(|job| {
                let mut status = gitlab_status(&opt_str(job, "status"));
                if flag(job, "allow_failure")
                    && matches!(status, CheckStatus::Failure | CheckStatus::Cancelled)
                {
                    status = CheckStatus::Neutral;
                }
                DetailCheck {
                    name: opt_str(job, "name"),
                    status,
                    link: opt_str(job, "web_url"),
                }
            })
            .collect(),
        None => Vec::new(),
    };
    let status = gitlab_status(&opt_str(pipeline, "status"));
    let overall = match status {
        CheckStatus::Failure | CheckStatus::Cancelled => Some(ChecksState::Failing),
        CheckStatus::Pending => Some(ChecksState::Pending),
        _ => None,
    };
    if checks.is_empty() || (overall.is_some() && checks_state(&checks) != overall) {
        checks.push(DetailCheck {
            name: "Pipeline".to_string(),
            status,
            link: opt_str(pipeline, "web_url"),
        });
    }
    Ok(checks)
}

/// The raw answers one GitLab merge request is put together from.
struct GitLabAnswers<'a> {
    mr: &'a Value,
    project: &'a str,
    user: &'a str,
    commits: &'a str,
    /// The second page of commits, read when the first is full.
    more_commits: Option<&'a str>,
    approvals: &'a str,
    jobs: Option<&'a str>,
    /// The second page of jobs, read when the first is full.
    more_jobs: Option<&'a str>,
}

fn gitlab_detail(raw: &GitLabAnswers<'_>) -> Result<PrDetail> {
    let mr = raw.mr;
    let info = gitlab_mr_from_value(mr)?;
    let repository = RepoId::from_pr_url(&info.url)
        .ok_or_else(|| Error::Parse(format!("unexpected merge request url: {}", info.url)))?;
    let project = parse_json(raw.project)?;
    let approvals = parse_json(raw.approvals)?;
    let state = match info.state.as_str() {
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ if info.is_draft => PrState::Draft,
        _ => PrState::Open,
    };
    let approved: Vec<String> = array(&approvals, "approved_by")
        .filter_map(|a| a.get("user"))
        .map(|u| opt_str(u, "username"))
        .filter(|u| !u.is_empty())
        .collect();
    let mut reviewers: Vec<Reviewer> = approved
        .iter()
        .map(|login| Reviewer {
            login: login.clone(),
            outcome: Some(ReviewOutcome::Approved),
            stale: false,
        })
        .collect();
    for reviewer in array(mr, "reviewers") {
        let login = opt_str(reviewer, "username");
        if !login.is_empty() && !approved.contains(&login) {
            reviewers.push(Reviewer {
                login,
                outcome: None,
                stale: false,
            });
        }
    }
    let base_method = if opt_str(&project, "merge_method") == "ff" {
        MergeMethod::FastForward
    } else {
        MergeMethod::Merge
    };
    let merge_methods = match opt_str(&project, "squash_option").as_str() {
        "never" => vec![base_method],
        "always" => vec![MergeMethod::Squash],
        _ => vec![base_method, MergeMethod::Squash],
    };
    let checks = gitlab_checks(mr, raw.jobs)?;
    let merge_status = opt_str(mr, "detailed_merge_status");
    let mergeable = if flag(mr, "has_conflicts") {
        Mergeability::Conflicting
    } else {
        match opt_str(mr, "merge_status").as_str() {
            "can_be_merged" => Mergeability::Mergeable,
            "cannot_be_merged" => Mergeability::Conflicting,
            _ => Mergeability::Unknown,
        }
    };
    let mut commits: Vec<PrCommit> = json_array(raw.commits)?
        .iter()
        .map(|c| PrCommit {
            oid: opt_str(c, "id"),
            subject: opt_str(c, "title"),
            author: opt_str(c, "author_name"),
            at: opt_str(c, "created_at"),
        })
        .collect();
    commits.reverse();
    let commits_truncated = match raw.more_commits {
        Some(page) => !json_array(page)?.is_empty(),
        None => false,
    };
    let checks_truncated = match raw.more_jobs {
        Some(page) => !json_array(page)?.is_empty(),
        None => false,
    };
    Ok(PrDetail {
        state,
        repository,
        is_private: opt_str(&project, "visibility") != "public",
        body: opt_str(mr, "description"),
        author: who(mr, "username"),
        viewer: opt_str(&parse_json(raw.user)?, "username"),
        created_at: opt_str(mr, "created_at"),
        updated_at: opt_str(mr, "updated_at"),
        merged_at: some_str(mr, "merged_at"),
        closed_at: some_str(mr, "closed_at"),
        is_fork: mr.get("source_project_id") != mr.get("target_project_id"),
        additions: 0,
        deletions: 0,
        // `changes_count` is text such as `12` or `1000+`.
        changed_files: opt_str(mr, "changes_count")
            .trim_end_matches('+')
            .parse()
            .unwrap_or(0),
        labels: array(mr, "labels")
            .filter_map(Value::as_str)
            .map(|name| PrLabel {
                name: name.to_string(),
                color: None,
            })
            .collect(),
        reviewers,
        decision: if merge_status == "requested_changes" {
            Some(ReviewDecision::ChangesRequested)
        } else if merge_status == "not_approved" || count(&approvals, "approvals_left") > 0 {
            Some(ReviewDecision::ReviewRequired)
        } else {
            (!approved.is_empty()).then_some(ReviewDecision::Approved)
        },
        mergeable,
        workflows_waiting: 0,
        behind_base: count(mr, "diverged_commits_count") > 0,
        auto_merge: flag(mr, "merge_when_pipeline_succeeds").then(|| {
            if flag(mr, "squash") {
                MergeMethod::Squash
            } else {
                base_method
            }
        }),
        can_auto_merge: checks_state(&checks) == Some(ChecksState::Pending),
        checks,
        checks_truncated,
        commits,
        commits_truncated,
        merge_methods,
        can_write: mr
            .get("user")
            .and_then(|u| u.get("can_merge"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        info,
    })
}

/// Reads pull request / merge request `number` of the repository in `dir`.
///
/// Blocking: makes two calls on GitHub and up to six on GitLab.
///
/// # Errors
/// [`Error::PrNotFound`] when the host has no such number; [`Error::InvalidInput`] when the
/// host is unsupported, the CLI is missing, or it fails.
pub fn pr_detail(dir: &Path, number: u64) -> Result<PrDetail> {
    pr_detail_in(dir, crate::items::page_repo(dir)?.as_ref(), number)
}

/// [`pr_detail`] of a pull request of `other`, or of the checkout's own repository.
pub fn pr_detail_in(dir: &Path, other: Option<&RepoId>, number: u64) -> Result<PrDetail> {
    let dir = absolute(dir)?;
    let host = other.map_or_else(|| detect_pr_host(&dir), |repo| repo.host);
    if let Some(forge) = crate::forge::forge(host) {
        let repo = other
            .cloned()
            .or_else(|| crate::origin_repo(&dir))
            .ok_or_else(|| Error::InvalidInput("`origin` names no repository".to_owned()))?;
        return crate::forge::forge_for(&repo)
            .unwrap_or(forge)
            .detail(&dir, &repo, number);
    }
    let n = number.to_string();
    let read = |program: &str, args: &[&str]| read_cli(&dir, program, args, number);
    let slug = other.map(|repo| format!("{}/{}", repo.domain, repo.path));
    match host {
        PrHost::GitHub => {
            let mut args = vec!["pr", "view", &n, "--json", GITHUB_VIEW];
            if let Some(slug) = &slug {
                args.extend(["-R", slug]);
            }
            let view = read("gh", &args)?;
            let url = opt_str(&parse_json(&view)?, "url");
            let repo = RepoId::from_pr_url(&url)
                .ok_or_else(|| Error::Parse(format!("unexpected pull request url: {url}")))?;
            let (owner, name) = repo.path.split_once('/').unwrap_or_default();
            let answer = read(
                "gh",
                &[
                    "api",
                    "--hostname",
                    &repo.domain,
                    "graphql",
                    "-f",
                    GITHUB_QUERY,
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("repo={name}"),
                    "-F",
                    &format!("number={number}"),
                ],
            )?;
            let mut detail = github_detail(&view, &answer)?;
            let open = matches!(detail.state, PrState::Open | PrState::Draft);
            let held = |c: &DetailCheck| c.status == CheckStatus::ActionRequired;
            // GitHub holds back a fork's runs, most of them before any check exists.
            if open && detail.can_write && (detail.is_fork || detail.checks.iter().any(held)) {
                detail.workflows_waiting =
                    crate::pr_workflows::waiting(&dir, &detail.repository, number)
                        .inspect_err(|error| log::warn!("couldn't read waiting workflows: {error}"))
                        .unwrap_or(0);
            }
            Ok(detail)
        }
        PrHost::GitLab => {
            let id = other.map_or_else(
                || ":id".to_string(),
                |repo| crate::pr_actions::encode(&repo.path),
            );
            let path = format!(
                "projects/{id}/merge_requests/{number}?include_diverged_commits_count=true"
            );
            let mut args = vec!["api", path.as_str()];
            if let Some(repo) = other {
                args.extend(["--hostname", &repo.domain]);
            }
            let mr = parse_json(&read("glab", &args)?)?;
            let url = opt_str(&mr, "web_url");
            let repo = RepoId::from_pr_url(&url)
                .ok_or_else(|| Error::Parse(format!("unexpected merge request url: {url}")))?;
            let api = |path: &str| read("glab", &["api", "--hostname", &repo.domain, path]);
            let project = format!("projects/{}", crate::pr_actions::encode(&repo.path));
            let base = format!("{project}/merge_requests/{number}");
            let pipeline_jobs = match mr.get("head_pipeline").filter(|p| !p.is_null()) {
                Some(pipeline) => {
                    let id = num_field(pipeline, "id")?;
                    let of = num_field(pipeline, "project_id")?;
                    Some(format!("projects/{of}/pipelines/{id}/jobs?per_page=100"))
                }
                None => None,
            };
            let jobs = pipeline_jobs.as_deref().and_then(|path| api(path).ok());
            let more_jobs = match (&pipeline_jobs, &jobs) {
                (Some(path), Some(first)) if json_array(first)?.len() >= 100 => {
                    Some(api(&format!("{path}&page=2"))?)
                }
                _ => None,
            };
            // Newest first, so a full first page is the last 100.
            let commits = api(&format!("{base}/commits?per_page=100"))?;
            let more_commits = if json_array(&commits)?.len() >= 100 {
                Some(api(&format!("{base}/commits?per_page=100&page=2"))?)
            } else {
                None
            };
            gitlab_detail(&GitLabAnswers {
                mr: &mr,
                project: &api(&project)?,
                user: &api("user")?,
                commits: &commits,
                more_commits: more_commits.as_deref(),
                approvals: &api(&format!("{base}/approvals"))?,
                jobs: jobs.as_deref(),
                more_jobs: more_jobs.as_deref(),
            })
        }
        _ => Err(Error::InvalidInput(
            "origin is not a GitHub or GitLab remote".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests;
