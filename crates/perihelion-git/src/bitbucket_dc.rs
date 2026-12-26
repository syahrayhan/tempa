//! Bitbucket Data Center through its REST API, at the server address saved in Settings with an
//! HTTP access token. The endpoints and what is offered are T3 Code's.

use std::path::Path;

use serde_json::{Value, json};

use crate::bitbucket::{NO_ISSUES, NO_LABELS, accounts};
use crate::forge::{BitbucketToken, Forge, NewPull, unsupported};
use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::{PrHost, PullRequestInfo, opt_str};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewDecision, ReviewOutcome, Reviewer,
};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{DraftComment, Posted, ReviewResult, ReviewSubmission, Verdict};
use crate::publish::NewRepository;
use crate::reactions::IssueReactions;
use crate::rest::{Api, PAGES, Secret, filled, name_or_ghost};
use crate::{Error, NewIssue, Result};

pub(crate) struct DataCenter;

/// The host of the saved server, with its port; empty when none is saved.
fn server_host(server: &str) -> &str {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default()
}

fn bare(host: &str) -> &str {
    host.split_once(':').map_or(host, |(name, _)| name)
}

/// Whether the saved server is the one `domain` names, over `ssh` or the web.
pub(crate) fn serves(server: &str, domain: &str) -> bool {
    !server.is_empty() && bare(server_host(server)).eq_ignore_ascii_case(bare(domain))
}

/// The web host and `PROJECT/slug` of a remote on a Data Center server, however its address
/// writes them: `scm/key/slug`, `key/slug`, or below the path the server is mounted on.
pub(crate) fn address(server: &str, domain: &str, path: &str) -> Option<(String, String)> {
    let mut parts = path.rsplit('/');
    let (slug, project) = (parts.next()?, parts.next()?);
    if slug.is_empty() || project.is_empty() {
        return None;
    }
    let domain = match serves(server, domain) {
        true => server_host(server),
        false => domain,
    };
    // Project keys are upper case on the server but lower case in clone URLs; a person's own
    // is `~name`.
    let project = match project.starts_with('~') {
        true => project.to_owned(),
        false => project.to_ascii_uppercase(),
    };
    Some((domain.to_owned(), format!("{project}/{slug}")))
}

/// The page of pull request `number`.
pub(crate) fn web_url(server: &str, repo: &RepoId, number: u64) -> String {
    let base = match serves(server, &repo.domain) {
        true => server.trim_end_matches('/').to_owned(),
        false => format!("https://{}", repo.domain),
    };
    let (project, slug) = repo.path.split_once('/').unwrap_or_default();
    let owner = match project.strip_prefix('~') {
        Some(user) => format!("users/{user}"),
        None => format!("projects/{project}"),
    };
    format!("{base}/{owner}/repos/{slug}/pull-requests/{number}")
}

/// The API of the saved server, only for the repository's own host.
fn open(repo: &RepoId) -> Result<Api> {
    let accounts = accounts()?;
    if !serves(&accounts.server, &repo.domain) {
        return Err(unsupported(&format!(
            "No Bitbucket Data Center server is set up for {}. Add its address and an HTTP \
             access token in Settings \u{2192} Source control.",
            repo.domain
        )));
    }
    let token = accounts.token(BitbucketToken::Server)?;
    if token.is_empty() {
        return Err(unsupported(
            "Add an HTTP access token for the Bitbucket Data Center server in Settings \
             \u{2192} Source control.",
        ));
    }
    Ok(Api {
        base: accounts.server.trim_end_matches('/').to_owned(),
        secret: Secret::Bearer(token),
    })
}

/// Who the saved server token belongs to, for Settings.
pub(crate) fn viewer_of(server: &str) -> Result<String> {
    let repo = RepoId {
        host: PrHost::Bitbucket,
        domain: server_host(server).to_owned(),
        path: String::new(),
    };
    whoami(&open(&repo)?)
}

fn whoami(api: &Api) -> Result<String> {
    // The server names the caller in a header of every answer.
    let reply = api.send("GET", "/rest/api/latest/application-properties", None)?;
    Ok(reply.user)
}

/// `/rest/{api}/latest/projects/KEY/repos/slug`.
fn repo_path(api: &str, repo: &RepoId) -> Result<String> {
    match repo.path.split_once('/') {
        Some((project, slug)) if !slug.contains('/') => Ok(format!(
            "/rest/{api}/latest/projects/{}/repos/{}",
            encode(project),
            encode(slug)
        )),
        _ => Err(unsupported("That is not a Bitbucket repository.")),
    }
}

fn pull_path(repo: &RepoId, number: u64) -> Result<String> {
    Ok(format!(
        "{}/pull-requests/{number}",
        repo_path("api", repo)?
    ))
}

impl Api {
    /// Every value of a Data Center list, and whether some were left.
    fn entries(&self, path: &str) -> Result<(Vec<Value>, bool)> {
        let join = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        let mut start = 0;
        for _ in 0..PAGES {
            let mut page = self.get(&format!("{path}{join}limit=100&start={start}"))?;
            if let Value::Array(rows) = page["values"].take() {
                all.extend(rows);
            }
            match page["nextPageStart"].as_u64() {
                Some(next) if page["isLastPage"] != true => start = next,
                _ => return Ok((all, false)),
            }
        }
        Ok((all, true))
    }
}

fn rows_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

fn who(user: &Value) -> String {
    name_or_ghost(user, &["name", "slug", "displayName"])
}

/// RFC 3339 of milliseconds since 1970; empty without them.
pub(crate) fn time(v: &Value) -> String {
    let Some(millis) = v.as_u64() else {
        return String::new();
    };
    let (days, second) = (millis / 86_400_000, millis / 1000 % 86_400);
    // Howard Hinnant's days-to-date, for dates after 1970.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

fn info(v: &Value) -> Result<PullRequestInfo> {
    let state = match v["state"].as_str() {
        Some("MERGED") => "MERGED",
        Some("OPEN") => "OPEN",
        _ => "CLOSED",
    };
    Ok(PullRequestInfo {
        host: PrHost::Bitbucket,
        number: v["id"]
            .as_u64()
            .ok_or_else(|| Error::Parse("a pull request without a number".to_owned()))?,
        title: opt_str(v, "title"),
        url: opt_str(&v["links"]["self"][0], "href"),
        state: state.to_owned(),
        is_draft: v["draft"] == true,
        head_branch: opt_str(&v["fromRef"], "displayId"),
        base_branch: opt_str(&v["toRef"], "displayId"),
        head_sha: opt_str(&v["fromRef"], "latestCommit"),
        ended_at: if state == "OPEN" {
            String::new()
        } else {
            time(&v["closedDate"])
        },
    })
}

fn same_repository(v: &Value) -> bool {
    let id = |side: &str| v[side]["repository"]["id"].as_u64();
    id("fromRef").is_some() && id("fromRef") == id("toRef")
}

fn pull(api: &Api, repo: &RepoId, number: u64) -> Result<Value> {
    api.find(&pull_path(repo, number)?)?
        .ok_or(Error::PrNotFound(number))
}

fn reviewers(pull: &Value) -> Vec<Reviewer> {
    rows_of(pull, "reviewers")
        .chain(rows_of(pull, "participants"))
        .filter_map(|participant| {
            let outcome = match participant["status"].as_str() {
                Some("APPROVED") => Some(ReviewOutcome::Approved),
                Some("NEEDS_WORK") => Some(ReviewOutcome::ChangesRequested),
                // Only who was asked is listed without a verdict.
                _ if participant["role"] == "REVIEWER" => None,
                _ => return None,
            };
            Some(Reviewer {
                login: who(&participant["user"]),
                outcome,
                stale: false,
            })
        })
        .collect()
}

/// What every reviewer asked together says; a comment of someone else decides nothing.
fn decision(pull: &Value) -> Option<ReviewDecision> {
    let statuses: Vec<_> = rows_of(pull, "reviewers")
        .map(|r| r["status"].as_str())
        .collect();
    if statuses.contains(&Some("NEEDS_WORK")) {
        Some(ReviewDecision::ChangesRequested)
    } else if statuses.is_empty() {
        None
    } else if statuses.iter().all(|s| *s == Some("APPROVED")) {
        Some(ReviewDecision::Approved)
    } else {
        Some(ReviewDecision::ReviewRequired)
    }
}

fn row(row: &Value) -> Result<PrRow> {
    Ok(PrRow {
        info: info(row)?,
        author: who(&row["author"]["user"]),
        labels: Vec::new(),
        review: decision(row),
        checks: None,
        // An outcome for an older commit says nothing about this one.
        conflicting: row["properties"]["mergeResult"]["current"] == true
            && row["properties"]["mergeResult"]["outcome"] == "CONFLICTED",
        review_requests: rows_of(row, "reviewers")
            .filter(|r| r["approved"] != true && r["status"] != "NEEDS_WORK")
            .map(|r| who(&r["user"]))
            .collect(),
        created_at: time(&row["createdDate"]),
        updated_at: time(&row["updatedDate"]),
        additions: 0,
        deletions: 0,
    })
}

/// The merge test's answer; only a finished one without conflicts proves a merge would work.
fn mergeability(test: &Value) -> Mergeability {
    match test["conflicted"].as_bool() {
        Some(true) => Mergeability::Conflicting,
        Some(false) if test["outcome"] != "UNKNOWN" => Mergeability::Mergeable,
        _ => Mergeability::Unknown,
    }
}

fn note(comment: &Value, pr_url: &str) -> PrNote {
    let id = comment["id"].as_u64().unwrap_or(0).to_string();
    PrNote {
        url: format!("{pr_url}?commentId={id}"),
        id,
        author: who(&comment["author"]),
        is_bot: false,
        trusted: false,
        body: opt_str(comment, "text"),
        at: time(&comment["createdDate"]),
    }
}

/// `comment` and every reply below it, oldest first.
fn replies(comment: &Value, pr_url: &str, notes: &mut Vec<PrNote>) {
    notes.push(note(comment, pr_url));
    for reply in rows_of(comment, "comments") {
        replies(reply, pr_url, notes);
    }
}

fn conversation(activities: &[Value], pr_url: &str) -> PrActivity {
    let mut activity = PrActivity::default();
    let mut seen = Vec::new();
    let mut withdrawn = Vec::new();
    // Newest first from the server.
    for row in activities {
        let verdict = match row["action"].as_str() {
            Some("APPROVED") => Some(ReviewOutcome::Approved),
            Some("REVIEWED") => Some(ReviewOutcome::ChangesRequested),
            _ => None,
        };
        // A withdrawn verdict leaves with every older one.
        if row["action"] == "UNAPPROVED" {
            withdrawn.push(who(&row["user"]));
        }
        if let Some(outcome) = verdict.filter(|_| !withdrawn.contains(&who(&row["user"]))) {
            let author = who(&row["user"]);
            activity.reviews.push(PrReview {
                note: PrNote {
                    id: format!("review:{}", row["id"].as_u64().unwrap_or(0)),
                    author,
                    is_bot: false,
                    trusted: false,
                    body: String::new(),
                    url: pr_url.to_owned(),
                    at: time(&row["createdDate"]),
                },
                outcome: Some(outcome),
                commit: None,
            });
        }
        let comment = &row["comment"];
        let Some(id) = comment["id"].as_u64() else {
            continue;
        };
        // An edit or a reply shows the comment again.
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        // The older activities of a deleted comment would bring it back.
        if row["commentAction"] == "DELETED" {
            continue;
        }
        let anchor = match row["commentAnchor"].is_object() {
            true => &row["commentAnchor"],
            false => &comment["anchor"],
        };
        let mut notes = Vec::new();
        replies(comment, pr_url, &mut notes);
        if !anchor.is_object() {
            activity.comments.extend(notes);
            continue;
        }
        let outdated = anchor["orphaned"] == true;
        activity.threads.push(PrThread {
            id: id.to_string(),
            path: opt_str(anchor, "path"),
            line: anchor["line"]
                .as_u64()
                .and_then(|line| u32::try_from(line).ok())
                .filter(|_| !outdated),
            old_side: anchor["fileType"] == "FROM",
            // A task is resolved by its own state; any other comment by its thread's.
            resolved: match comment["severity"] == "BLOCKER" {
                true => comment["state"] == "RESOLVED",
                false => comment["threadResolved"] == true,
            },
            outdated,
            notes,
        });
    }
    activity.reviews.sort_by(|a, b| a.note.at.cmp(&b.note.at));
    activity.comments.sort_by(|a, b| a.at.cmp(&b.at));
    activity
        .threads
        .sort_by(|a, b| a.notes[0].at.cmp(&b.notes[0].at));
    activity
}

/// The patch with `git`'s usual prefixes; the server writes `src://` and `dst://`.
fn usual_prefixes(patch: &str) -> String {
    patch
        .split_inclusive('\n')
        .map(|line| {
            if let Some(rest) = line.strip_prefix("diff --git src://") {
                format!("diff --git a/{}", rest.replacen(" dst://", " b/", 1))
            } else if let Some(rest) = line.strip_prefix("--- src://") {
                format!("--- a/{rest}")
            } else if let Some(rest) = line.strip_prefix("+++ dst://") {
                format!("+++ b/{rest}")
            } else {
                line.to_owned()
            }
        })
        .collect()
}

/// What the server calls the line a comment is on; it refuses a wrong one.
fn line_type(comment: &DraftComment) -> &'static str {
    // Only an unchanged line has a number in both versions.
    match (comment.other_line, comment.old_side) {
        (Some(_), _) => "CONTEXT",
        (None, true) => "REMOVED",
        (None, false) => "ADDED",
    }
}

fn check_status(state: &str) -> CheckStatus {
    match state {
        "SUCCESSFUL" => CheckStatus::Success,
        "FAILED" => CheckStatus::Failure,
        "INPROGRESS" => CheckStatus::Pending,
        "CANCELLED" => CheckStatus::Cancelled,
        _ => CheckStatus::Neutral,
    }
}

/// The strategy for `method` that the repository has switched on, the plainest first.
fn strategy(method: MergeMethod, enabled: &[String]) -> Option<&'static str> {
    let ids: &[&str] = match method {
        MergeMethod::Merge => &["no-ff", "ff"],
        MergeMethod::Squash => &["squash", "squash-ff-only"],
        MergeMethod::Rebase => &["rebase-ff-only", "rebase-no-ff"],
        MergeMethod::FastForward => &["ff-only"],
    };
    ids.iter()
        .find(|id| enabled.iter().any(|on| on == *id))
        .copied()
}

fn enabled_strategies(api: &Api, repo: &RepoId) -> Result<Vec<String>> {
    let settings = api.get(&format!(
        "{}/settings/pull-requests",
        repo_path("api", repo)?
    ))?;
    Ok(rows_of(&settings["mergeConfig"], "strategies")
        .filter(|strategy| strategy["enabled"] != false)
        .map(|strategy| opt_str(strategy, "id"))
        .collect())
}

fn can_write(api: &Api, repo: &RepoId) -> bool {
    let (project, slug) = repo.path.split_once('/').unwrap_or_default();
    let path = format!(
        "/rest/api/latest/repos?projectkey={}&name={}&permission=REPO_WRITE",
        encode(project),
        encode(slug)
    );
    // Withholding the controls from who may use them is the worse mistake.
    api.entries(&path).map_or(true, |(rows, _)| {
        rows.iter()
            .any(|row| opt_str(row, "slug").eq_ignore_ascii_case(slug))
    })
}

fn post_comment(api: &Api, repo: &RepoId, number: u64, body: Value) -> Result<()> {
    let path = format!("{}/comments", pull_path(repo, number)?);
    api.write("POST", &path, Some(body))
}

/// `name`'s slug, which the participant paths take.
fn slug(api: &Api, name: &str) -> Result<String> {
    let found = api.get(&format!(
        "/rest/api/latest/users?limit=100&filter={}",
        encode(name)
    ))?;
    rows_of(&found, "values")
        .find(|user| opt_str(user, "name") == name)
        .map(|user| opt_str(user, "slug"))
        .filter(|slug| !slug.is_empty())
        .ok_or_else(|| Error::InvalidInput(format!("the server has no user {name}")))
}

/// `head` is the commit the user saw, so the server knows what the verdict is about.
fn set_status(api: &Api, repo: &RepoId, number: u64, status: &str, head: &str) -> Result<()> {
    let me = slug(api, &whoami(api)?)?;
    let path = format!("{}/participants/{}", pull_path(repo, number)?, encode(&me));
    let body = json!({ "status": status, "lastReviewedCommit": head });
    api.write("PUT", &path, Some(body))
}

/// Writes `change` over the pull request as it is. The server takes away what is left out,
/// and refuses a version that moved.
fn update(api: &Api, repo: &RepoId, number: u64, change: impl FnOnce(&mut Value)) -> Result<()> {
    let held = pull(api, repo, number)?;
    let reviewers: Vec<Value> = rows_of(&held, "reviewers")
        .map(|r| json!({ "user": { "name": r["user"]["name"] } }))
        .collect();
    let mut body = json!({
        "version": held["version"],
        "title": held["title"],
        "description": opt_str(&held, "description"),
        "reviewers": reviewers,
    });
    change(&mut body);
    api.write("PUT", &pull_path(repo, number)?, Some(body))
}

fn same_head(held: &Value, head: &str, number: u64) -> Result<()> {
    if opt_str(&held["fromRef"], "latestCommit") == head {
        Ok(())
    } else {
        Err(Error::InvalidInput(format!(
            "#{number} has new commits; refresh it first"
        )))
    }
}

/// The saved server, which a new repository is created on.
pub(crate) fn publish_server() -> Result<String> {
    let server = accounts()?.server;
    if server.is_empty() {
        return Err(unsupported(
            "Add the Bitbucket Data Center server's address in Settings \u{2192} Source \
             control.",
        ));
    }
    Ok(server)
}

impl Forge for DataCenter {
    fn create_repository(&self, _dir: &Path, name: &str, private: bool) -> Result<NewRepository> {
        let server = publish_server()?;
        let (project, slug) = name
            .split_once('/')
            .ok_or_else(|| unsupported("Use PROJECT/repository."))?;
        let project = match project.starts_with('~') {
            true => project.to_owned(),
            false => project.to_ascii_uppercase(),
        };
        let api = open(&RepoId {
            host: PrHost::Bitbucket,
            domain: server_host(&server).to_owned(),
            path: String::new(),
        })?;
        let path = format!("/rest/api/latest/projects/{}/repos", encode(&project));
        let body = json!({ "name": slug, "scmId": "git", "public": !private });
        let reply = api.send("POST", &path, Some(&body))?;
        let v = api
            .value(&reply)
            .map_err(|error| Error::Unsure(error.to_string()))?;
        let clone = |name: &str| {
            v["links"]["clone"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|link| opt_str(link, "name").eq_ignore_ascii_case(name))
                .map(|link| opt_str(link, "href"))
                .unwrap_or_default()
        };
        Ok(NewRepository {
            web_url: opt_str(&v["links"]["self"][0], "href"),
            https_url: clone("http"),
            ssh_url: clone("ssh"),
        })
    }

    fn default_branch(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        let api = open(repo)?;
        let v = api.get(&format!("{}/default-branch", repo_path("api", repo)?))?;
        Some(opt_str(&v, "displayId"))
            .filter(|name| !name.is_empty())
            .ok_or_else(|| unsupported("The repository names no default branch."))
    }

    fn branch_pr(
        &self,
        _dir: &Path,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<PullRequestInfo>> {
        let api = open(repo)?;
        let found = api.get(&format!(
            "{}/pull-requests?state=ALL&order=NEWEST&direction=OUTGOING&limit=50&at={}",
            repo_path("api", repo)?,
            encode(&format!("refs/heads/{branch}"))
        ))?;
        let mine: Vec<&Value> = rows_of(&found, "values")
            .filter(|row| same_repository(row))
            .collect();
        mine.iter()
            .find(|row| row["state"] == "OPEN")
            .or_else(|| mine.first())
            .map(|row| info(row))
            .transpose()
    }

    fn pr_info(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo> {
        info(&pull(&open(repo)?, repo, number)?)
    }

    fn rows(
        &self,
        _dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>> {
        let api = open(repo)?;
        let asked = match state {
            "open" => "OPEN",
            "merged" => "MERGED",
            "closed" => "DECLINED",
            "all" => "ALL",
            _ => return Err(unsupported("unknown state")),
        };
        let mut path = format!(
            "{}/pull-requests?state={asked}&order=NEWEST",
            repo_path("api", repo)?
        );
        if !query.trim().is_empty() {
            path.push_str("&filterText=");
            path.push_str(&encode(query.trim()));
        }
        let (found, _) = api.entries(&path)?;
        found.iter().take(limit).map(row).collect()
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        let api = open(repo)?;
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        let side = |repo: &RepoId, branch: &str| {
            let (project, slug) = repo.path.split_once('/').unwrap_or_default();
            json!({
                "id": format!("refs/heads/{branch}"),
                "repository": { "slug": slug, "project": { "key": project } },
            })
        };
        let body = json!({
            "title": new.title,
            "description": new.body,
            "draft": new.draft,
            "fromRef": side(new.from, new.head),
            "toRef": side(repo, &base),
        });
        let path = format!("{}/pull-requests", repo_path("api", repo)?);
        let reply = api.send("POST", &path, Some(&body))?;
        api.value(&reply)
            .ok()
            .map(|v| opt_str(&v["links"]["self"][0], "href"))
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                Error::Unsure("Bitbucket opened the pull request but named no address.".to_owned())
            })
    }

    fn detail(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let api = open(repo)?;
        let held = pull(&api, repo, number)?;
        let settings = api.get(&repo_path("api", repo)?)?;
        let info = info(&held)?;
        let open_now = info.state == "OPEN";
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let path = pull_path(repo, number)?;
        let (raw, commits_truncated) = api.entries(&format!("{path}/commits"))?;
        let commits: Vec<PrCommit> = raw
            .iter()
            .rev()
            .map(|c| PrCommit {
                oid: opt_str(c, "id"),
                subject: opt_str(c, "message")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                author: who(&c["author"]),
                at: time(&c["committerTimestamp"]),
            })
            .collect();
        let (statuses, checks_truncated) = match info.head_sha.as_str() {
            "" => (Vec::new(), false),
            sha => api.entries(&format!(
                "/rest/build-status/latest/commits/{}",
                encode(sha)
            ))?,
        };
        let checks: Vec<DetailCheck> = statuses
            .iter()
            .map(|status| DetailCheck {
                name: name_or_ghost(status, &["name", "key"]),
                status: check_status(&opt_str(status, "state")),
                link: opt_str(status, "url"),
            })
            .collect();
        // Older servers lack the summary, and only an open pull request has a merge test.
        let stats = api
            .get(&format!("{path}/diff-stats-summary/"))
            .unwrap_or_default();
        let stat = |key: &str| u32::try_from(stats[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
        let mergeable = open_now
            .then(|| api.get(&format!("{path}/merge")))
            .and_then(std::result::Result::ok)
            .map_or(Mergeability::Unknown, |test| mergeability(&test));
        let enabled = enabled_strategies(&api, repo).unwrap_or_default();
        let merge_methods = [
            MergeMethod::Merge,
            MergeMethod::Squash,
            MergeMethod::Rebase,
            MergeMethod::FastForward,
        ]
        .into_iter()
        .filter(|method| strategy(*method, &enabled).is_some())
        .collect();
        let reviewers = reviewers(&held);
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: settings["public"] != true,
            body: opt_str(&held, "description"),
            author: who(&held["author"]["user"]),
            viewer: whoami(&api).unwrap_or_default(),
            created_at: time(&held["createdDate"]),
            updated_at: time(&held["updatedDate"]),
            merged_at: (state == PrState::Merged).then(|| info.ended_at.clone()),
            closed_at: (state == PrState::Closed).then(|| info.ended_at.clone()),
            is_fork: !same_repository(&held),
            additions: stat("totalInsertions"),
            deletions: stat("totalDeletions"),
            changed_files: stat("filesChanged"),
            labels: Vec::new(),
            decision: decision(&held),
            reviewers,
            mergeable,
            behind_base: false,
            checks_truncated,
            can_auto_merge: false,
            checks,
            commits,
            commits_truncated,
            auto_merge: None,
            merge_methods,
            can_write: can_write(&api, repo),
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let api = open(repo)?;
        let url = info(&pull(&api, repo, number)?)?.url;
        let (rows, truncated) = api.entries(&format!("{}/activities", pull_path(repo, number)?))?;
        Ok(PrActivity {
            truncated,
            ..conversation(&rows, &url)
        })
    }

    fn diff(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        commit: Option<&str>,
    ) -> Result<PrDiff> {
        let api = open(repo)?;
        let head = |api: &Api| -> Result<String> {
            Ok(opt_str(
                &pull(api, repo, number)?["fromRef"],
                "latestCommit",
            ))
        };
        let (patch, before) = match commit {
            Some(sha) => {
                let path = format!("{}/commits/{}/diff", repo_path("api", repo)?, encode(sha));
                (usual_prefixes(&api.text(&path)?), sha.to_owned())
            }
            None => {
                let before = head(&api)?;
                let patch =
                    usual_prefixes(&api.text(&format!("{}/diff", pull_path(repo, number)?))?);
                if head(&api)? != before {
                    return Err(unsupported(
                        "New commits were pushed while the diff was read.",
                    ));
                }
                (patch, before)
            }
        };
        Ok(PrDiff {
            patch,
            head: before,
            partial: false,
            omitted: Vec::new(),
        })
    }

    fn fork_head(&self, _repo: &RepoId, number: u64) -> Result<(Option<String>, String)> {
        Ok((None, format!("refs/pull-requests/{number}/from")))
    }

    fn viewer(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        whoami(&open(repo)?)
    }

    fn change(&self, _dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        let api = open(repo)?;
        let path = pull_path(repo, number)?;
        let versioned = |route: &str, body: Value| -> Result<()> {
            let held = pull(&api, repo, number)?;
            let url = format!("{path}/{route}?version={}", held["version"]);
            api.write("POST", &url, Some(body))
        };
        match action {
            PrAction::Merge { method, head } => {
                let held = pull(&api, repo, number)?;
                same_head(&held, head, number)?;
                let id = strategy(*method, &enabled_strategies(&api, repo)?)
                    .ok_or_else(|| unsupported("This repository does not merge that way."))?;
                let url = format!("{path}/merge?version={}", held["version"]);
                api.write("POST", &url, Some(json!({ "strategyId": id })))
            }
            PrAction::Close => versioned("decline", json!({})),
            PrAction::Reopen => versioned("reopen", json!({})),
            PrAction::Ready => update(&api, repo, number, |body| body["draft"] = json!(false)),
            PrAction::Draft => update(&api, repo, number, |body| body["draft"] = json!(true)),
            PrAction::SetTitle(title) => {
                filled(title, "title")?;
                update(&api, repo, number, |body| body["title"] = json!(title))
            }
            PrAction::SetBody(text) => update(&api, repo, number, |body| {
                body["description"] = json!(text);
            }),
            PrAction::Approve { head } => {
                same_head(&pull(&api, repo, number)?, head, number)?;
                set_status(&api, repo, number, "APPROVED", head)
            }
            PrAction::Comment(text) => {
                filled(text, "comment")?;
                post_comment(&api, repo, number, json!({ "text": text }))
            }
            PrAction::AskReview(name) => {
                filled(name, "reviewer")?;
                let body = json!({ "user": { "name": name }, "role": "REVIEWER" });
                api.write("POST", &format!("{path}/participants"), Some(body))
            }
            PrAction::UnaskReview(name) => {
                let user = slug(&api, name)?;
                let path = format!("{path}/participants/{}", encode(&user));
                api.write("DELETE", &path, None)
            }
            PrAction::ResolveThread { id, resolved } => {
                let id: u64 = id
                    .parse()
                    .map_err(|_| unsupported("That is not a conversation."))?;
                let comment = api.get(&format!("{path}/comments/{id}"))?;
                let body = json!({ "version": comment["version"], "threadResolved": resolved });
                api.write("PUT", &format!("{path}/comments/{id}"), Some(body))
            }
            PrAction::DeleteBranch(branch) => {
                let held = pull(&api, repo, number)?;
                if held["state"] == "OPEN"
                    || !same_repository(&held)
                    || held["fromRef"]["displayId"] != branch.as_str()
                {
                    return Err(unsupported("That branch is still needed."));
                }
                let body = json!({
                    "name": held["fromRef"]["id"],
                    "endPoint": held["fromRef"]["latestCommit"],
                    "dryRun": false,
                });
                let path = format!("{}/branches", repo_path("branch-utils", repo)?);
                api.write("DELETE", &path, Some(body))
            }
            PrAction::AddLabel(_) | PrAction::RemoveLabel(_) => Err(unsupported(NO_LABELS)),
            _ => Err(unsupported("Perihelion can't do this on Bitbucket.")),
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
        let api = open(repo)?;
        let held = pull(&api, repo, number)?;
        same_head(&held, &review.head, number)?;
        // The line comments first, so a review that fails part way leaves no verdict.
        for comment in &review.comments {
            let mut body = json!({
                "text": comment.body,
                "anchor": {
                    "path": comment.path,
                    "line": comment.line,
                    "lineType": line_type(comment),
                    "fileType": if comment.old_side { "FROM" } else { "TO" },
                    "diffType": "EFFECTIVE",
                },
            });
            // Only a renamed file names where it came from.
            if let Some(old) = comment
                .old_path
                .as_ref()
                .filter(|old| **old != comment.path)
            {
                body["anchor"]["srcPath"] = json!(old);
            }
            post_comment(&api, repo, number, body)?;
            result.posted.push(comment.id);
            posted(Posted::Comment(comment.id));
        }
        if !review.body.trim().is_empty() {
            post_comment(&api, repo, number, json!({ "text": review.body }))?;
            result.body_posted = true;
            posted(Posted::Summary);
        }
        match review.verdict {
            Verdict::Approve => set_status(&api, repo, number, "APPROVED", &review.head),
            Verdict::RequestChanges => set_status(&api, repo, number, "NEEDS_WORK", &review.head),
            Verdict::Comment => Ok(()),
        }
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
        let body = json!({ "text": body, "parent": { "id": id } });
        post_comment(&open(repo)?, repo, number, body)
    }

    fn collaborators(&self, _dir: &Path, repo: &RepoId) -> Result<(Vec<String>, bool)> {
        let api = open(repo)?;
        let (project, slug) = repo.path.split_once('/').unwrap_or_default();
        let (users, more) = api.entries(&format!(
            "/rest/api/latest/users?permission.1=REPO_READ&permission.1.projectKey={}\
             &permission.1.repositorySlug={}",
            encode(project),
            encode(slug)
        ))?;
        Ok((users.iter().map(who).collect(), more))
    }

    fn labels(&self, _dir: &Path, _repo: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        Ok((Vec::new(), false))
    }

    fn reactions(&self, _: &Path, _: &RepoId, _: u64, _: bool) -> Result<IssueReactions> {
        Err(unsupported(
            "Perihelion does not read reactions on Bitbucket.",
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
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_every_reviewer_approves_and_only_a_finished_test_proves_a_merge() {
        let asked = |status: &str| {
            let approved = status == "APPROVED";
            json!({"user": {"name": status}, "status": status, "approved": approved})
        };
        let pull = json!({
            "reviewers": [asked("APPROVED"), asked("UNAPPROVED")],
            "participants": [asked("APPROVED")],
        });
        assert_eq!(decision(&pull), Some(ReviewDecision::ReviewRequired));
        assert_eq!(
            decision(&json!({"participants": [asked("APPROVED")]})),
            None
        );
        assert_eq!(
            decision(&json!({"reviewers": [asked("APPROVED")]})),
            Some(ReviewDecision::Approved)
        );

        assert_eq!(
            mergeability(&json!({"conflicted": false, "outcome": "UNKNOWN"})),
            Mergeability::Unknown
        );
        assert_eq!(mergeability(&json!({})), Mergeability::Unknown);
        assert_eq!(
            mergeability(&json!({"conflicted": false, "outcome": "CLEAN"})),
            Mergeability::Mergeable
        );

        let listed = row(&json!({
            "id": 3, "state": "OPEN",
            "reviewers": [asked("APPROVED"), asked("UNAPPROVED")],
            "properties": {"mergeResult": {"outcome": "CONFLICTED", "current": false}},
        }))
        .unwrap();
        assert!(!listed.conflicting);
        assert_eq!(listed.review_requests, ["UNAPPROVED"]);
    }

    #[test]
    fn a_withdrawn_approval_and_a_deleted_comment_are_gone_and_a_task_has_its_own_state() {
        let by = |action: &str, id: u64| json!({"id": id, "action": action, "createdDate": id * 1000, "user": {"name": "bo"}});
        let comment = |id: u64, change: &str, comment: Value| {
            let mut row = by("COMMENTED", id);
            row["commentAction"] = json!(change);
            row["comment"] = comment;
            row["commentAnchor"] = json!({"path": "a.rs", "line": 1});
            row
        };
        // Newest first, as the server sends them.
        let rows = [
            comment(6, "DELETED", json!({"id": 10, "text": "gone"})),
            comment(
                5,
                "ADDED",
                json!({"id": 11, "text": "do it", "severity": "BLOCKER",
                       "state": "OPEN", "threadResolved": true}),
            ),
            by("UNAPPROVED", 4),
            comment(3, "ADDED", json!({"id": 10, "text": "gone"})),
            by("APPROVED", 2),
        ];
        let activity = conversation(&rows, "https://x/1");
        assert!(activity.reviews.is_empty());
        assert_eq!(activity.threads.len(), 1);
        assert_eq!(activity.threads[0].id, "11");
        assert!(!activity.threads[0].resolved);
    }
}
