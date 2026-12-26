//! GitCafe through its REST API. The endpoints, the sign-in and what is offered are T3
//! Code's. Issues are only read, and a comment cannot be written on a line.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::forge::{Forge, NewPull, unsupported};
use crate::issues::{
    Assignee, IssueAction, IssueChoices, IssueComment, IssueDetail, IssueFacts, IssueFilter,
    IssueInfo, IssueState, Mine,
};
use crate::pr::{PrHost, PullRequestInfo, opt_str, run_cli_input};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewOutcome, Reviewer,
};
use crate::pr_diff::{OmittedPatch, PrDiff};
use crate::pr_list::PrRow;
use crate::pr_review::{Posted, ReviewResult, ReviewSubmission, Verdict};
use crate::publish::NewRepository;
use crate::reactions::{IssueReactions, Reactable, Reaction, ReactionCount};
use crate::rest::{Api, PAGES, Secret, filled, name_or_ghost};
use crate::{Error, NewIssue, Result};

pub(crate) const DOMAINS: [&str; 2] = ["git.cafe", "staging.git.cafe"];
pub(crate) const NO_LINE_COMMENTS: &str = "GitCafe line comments are not supported yet.";
const READ_ONLY_ISSUES: &str = "GitCafe's issues are only read here.";
/// How much of one check's log is asked for.
const LOG_BYTES: usize = 256 * 1024;
/// GitCafe takes a repository in and then sets it up, which this waits for.
const ADMISSION_POLLS: usize = if cfg!(test) { 3 } else { 60 };
const ADMISSION_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 500 });

pub(crate) struct GitCafe;

/// The token for `domain`: saved in Settings, `CAFE_TOKEN`, or the `cafe` program's.
fn token(domain: &str) -> Result<String> {
    let saved = crate::forge::own_token(PrHost::GitCafe, domain, DOMAINS[0], "CAFE")?;
    if !saved.is_empty() {
        return Ok(saved);
    }
    let base = format!("https://{domain}/api");
    let args = ["auth", "http", "credential", "--host", &base, "get"].map(str::to_owned);
    let input = format!("protocol=https\nhost={domain}\n\n");
    let out = run_cli_input(
        &std::env::temp_dir(),
        "cafe",
        &args,
        Some(input),
        Duration::from_secs(10),
    )?;
    Ok(out
        .filter(|out| out.code == Some(0))
        .and_then(|out| {
            out.stdout
                .lines()
                .find_map(|line| line.strip_prefix("password=").map(str::to_owned))
        })
        .unwrap_or_default())
}

/// Refused when Settings switched the host off, and for a server that is not GitCafe's: the
/// token is for those alone.
fn api(domain: &str) -> Result<Api> {
    if crate::forge::is_off(PrHost::GitCafe) {
        return Err(unsupported(
            "GitCafe is switched off in Settings \u{2192} Source control.",
        ));
    }
    if !DOMAINS.contains(&domain) {
        return Err(unsupported("That is not a GitCafe server."));
    }
    let token = token(domain)?;
    if token.is_empty() {
        return Err(Error::InvalidInput(format!(
            "No GitCafe credential for {domain}: add a token in Settings \u{2192} Source control, \
             set CAFE_TOKEN, or install the GitCafe CLI and run `cafe auth login`."
        )));
    }
    let base =
        crate::forge::api_base(PrHost::GitCafe).unwrap_or_else(|| format!("https://{domain}/api"));
    Ok(Api {
        base,
        secret: Secret::Bearer(token),
    })
}

/// Whether there is anything to sign in with; no request is sent.
pub(crate) fn has_token() -> Result<bool> {
    Ok(!token(DOMAINS[0])?.is_empty())
}

/// Who the token belongs to.
pub(crate) fn viewer_name(domain: &str) -> Result<String> {
    let v = api(domain)?.get("/auth/principal")?;
    Ok(name_or_ghost(&v, &["handle", "actorId"]))
}

fn part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn repo_path(repo: &RepoId) -> Result<String> {
    match repo.path.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) => Ok(format!("/repos/{owner}/{name}")),
        _ => Err(unsupported("That is not a GitCafe repository.")),
    }
}

fn pull_path(repo: &RepoId, number: u64) -> Result<String> {
    Ok(format!("{}/pulls/{number}", repo_path(repo)?))
}

/// An id the server sent, fit to be a part of a path.
fn id_of(v: &Value) -> Result<String> {
    let id = match v {
        Value::Number(n) => n.to_string(),
        v => v.as_str().unwrap_or_default().to_owned(),
    };
    match part(&id) {
        true => Ok(id),
        false => Err(Error::Parse(
            "GitCafe sent an id that can't be used".to_owned(),
        )),
    }
}

fn rows_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// Every item of a list, and whether some were left.
fn items(api: &Api, path: &str) -> Result<(Vec<Value>, bool)> {
    let mut all = Vec::new();
    let mut after = String::new();
    let joint = if path.contains('?') { '&' } else { '?' };
    for _ in 0..PAGES {
        let mut page = api.get(&format!("{path}{joint}limit=100{after}"))?;
        if let Value::Array(rows) = page["items"].take() {
            all.extend(rows);
        }
        match page["next"].as_str() {
            Some(next) => after = format!("&after={}", encode(next)),
            None => return Ok((all, false)),
        }
    }
    Ok((all, true))
}

/// The name of an actor; `ghost` for one that is gone.
fn who(actor: &Value) -> String {
    name_or_ghost(actor, &["handle", "login"])
}

fn is_bot(actor: &Value) -> bool {
    actor["bot"] == true || opt_str(actor, "handle").ends_with("[bot]")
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
    let ended_at = Some(opt_str(v, "mergedAt"))
        .filter(|at| !at.is_empty())
        .unwrap_or_else(|| opt_str(v, "closedAt"));
    Ok(PullRequestInfo {
        host: PrHost::GitCafe,
        number,
        title: opt_str(v, "title"),
        url: format!("https://{}/{}/pulls/{number}", repo.domain, repo.path),
        state: state.to_owned(),
        is_draft: v["draft"] == true,
        head_branch: opt_str(v, "sourceBranch"),
        base_branch: opt_str(v, "targetBranch"),
        head_sha: opt_str(v, "headOid"),
        ended_at,
    })
}

fn pull(api: &Api, repo: &RepoId, number: u64) -> Result<Value> {
    api.find(&pull_path(repo, number)?)?
        .ok_or(Error::PrNotFound(number))
}

/// What a write names the revision it was read at by.
fn version(pull: &Value) -> Value {
    pull["version"].clone()
}

fn labels_of(v: &Value) -> impl Iterator<Item = PrLabel> {
    rows_of(v, "labels").map(|label| PrLabel {
        name: opt_str(label, "name"),
        color: Some(opt_str(label, "color").trim_start_matches('#').to_owned())
            .filter(|color| !color.is_empty()),
    })
}

fn row(repo: &RepoId, v: &Value) -> Result<PrRow> {
    Ok(PrRow {
        info: info(repo, v)?,
        author: who(&v["author"]),
        labels: labels_of(v)
            .map(|l| (l.name, l.color.unwrap_or_default()))
            .collect(),
        review: None,
        checks: None,
        conflicting: false,
        review_requests: rows_of(v, "reviewers")
            .map(|r| {
                who(if r["actor"].is_object() {
                    &r["actor"]
                } else {
                    r
                })
            })
            .collect(),
        created_at: opt_str(v, "createdAt"),
        updated_at: opt_str(v, "updatedAt"),
        additions: 0,
        deletions: 0,
    })
}

/// The state of one check as GitCafe says it; anything unknown is a failure.
fn check_status(check: &Value) -> CheckStatus {
    if check["status"] != "completed" {
        return CheckStatus::Pending;
    }
    match check["conclusion"].as_str() {
        Some("success") => CheckStatus::Success,
        Some("neutral") => CheckStatus::Neutral,
        Some("skipped") => CheckStatus::Skipped,
        Some("cancelled") => CheckStatus::Cancelled,
        Some("action_required") => CheckStatus::ActionRequired,
        _ => CheckStatus::Failure,
    }
}

/// The checks of a commit, the newest run of each.
fn checks(api: &Api, repo: &RepoId, head: &str) -> Result<(Vec<DetailCheck>, bool)> {
    if head.is_empty() {
        return Ok((Vec::new(), false));
    }
    let path = format!("{}/commits/{}/checks", repo_path(repo)?, encode(head));
    let (all, more) = items(api, &path)?;
    let number = |check: &Value| {
        let id = id_of(&check["id"]).unwrap_or_default();
        id.parse::<u64>().unwrap_or(0)
    };
    let key = |check: &Value| {
        format!(
            "{}|{}|{}",
            check["provider"], check["githubApp"], check["name"]
        )
    };
    let mut kept: Vec<(String, u64, DetailCheck)> = Vec::new();
    for check in &all {
        let next = (
            key(check),
            number(check),
            DetailCheck {
                name: opt_str(check, "name"),
                status: check_status(check),
                link: opt_str(check, "detailsUrl"),
            },
        );
        match kept.iter_mut().find(|held| held.0 == next.0 && next.1 > 0) {
            Some(held) if next.1 > held.1 => *held = next,
            Some(_) => {}
            None => kept.push(next),
        }
    }
    Ok((kept.into_iter().map(|(_, _, check)| check).collect(), more))
}

/// The id of the GitHub Actions job a check's address names, the only logs GitCafe holds.
fn job_id(url: &str) -> Option<&str> {
    let parts: Vec<&str> = url
        .split(['?', '#'])
        .next()?
        .strip_prefix("https://")?
        .split('/')
        .collect();
    let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        [.., "runs", run, "job" | "jobs", job] if number(run) && number(job) => Some(job),
        [_, _, _, "runs", job] if number(job) => Some(job),
        _ => None,
    }
}

fn verdict(review: &Value) -> ReviewOutcome {
    if review["dismissedAt"].is_string() {
        return ReviewOutcome::Dismissed;
    }
    match review["verdict"].as_str() {
        Some("approve") => ReviewOutcome::Approved,
        Some("request_changes") => ReviewOutcome::ChangesRequested,
        _ => ReviewOutcome::Commented,
    }
}

/// Who was asked, and each reviewer's latest verdict.
fn reviewers(requested: &[Value], reviews: &[Value], head: &str) -> Vec<Reviewer> {
    let mut all: Vec<Reviewer> = requested
        .iter()
        .map(|entry| Reviewer {
            login: who(&entry["actor"]),
            outcome: None,
            stale: false,
        })
        .collect();
    let mut given: Vec<&Value> = reviews.iter().collect();
    given.sort_by_key(|review| opt_str(review, "createdAt"));
    for review in given {
        let login = who(&review["author"]);
        let outcome = verdict(review);
        let on = opt_str(review, "commitOid");
        let stale = !on.is_empty() && on != head;
        match all.iter_mut().find(|r| r.login == login) {
            // A comment does not take a verdict back.
            Some(held) if outcome != ReviewOutcome::Commented || held.outcome.is_none() => {
                held.outcome = Some(outcome);
                held.stale = stale;
            }
            Some(_) => {}
            None => all.push(Reviewer {
                login,
                outcome: Some(outcome),
                stale,
            }),
        }
    }
    all
}

fn note(repo: &RepoId, number: u64, v: &Value) -> PrNote {
    let id = id_of(&v["id"]).unwrap_or_default();
    PrNote {
        url: format!(
            "https://{}/{}/pulls/{number}#comment-{id}",
            repo.domain, repo.path
        ),
        id,
        author: who(&v["author"]),
        is_bot: is_bot(&v["author"]),
        trusted: false,
        body: opt_str(v, "body"),
        at: opt_str(v, "createdAt"),
    }
}

/// The comments on lines as threads, and the rest.
fn conversation(repo: &RepoId, number: u64, comments: &[Value]) -> (Vec<PrThread>, Vec<PrNote>) {
    let mut ordered: Vec<&Value> = comments.iter().collect();
    ordered.sort_by_key(|c| opt_str(c, "createdAt"));
    let mut threads: Vec<PrThread> = Vec::new();
    let mut plain = Vec::new();
    for comment in ordered {
        let thread = id_of(&comment["threadId"]).unwrap_or_default();
        if let Some(held) = threads.iter_mut().find(|t| t.id == thread) {
            held.notes.push(note(repo, number, comment));
        } else if comment["path"].is_string() && !thread.is_empty() {
            threads.push(PrThread {
                id: thread,
                path: opt_str(comment, "path"),
                line: comment["line"].as_u64().and_then(|n| u32::try_from(n).ok()),
                old_side: comment["side"] == "left",
                resolved: comment["resolvedAt"].is_string(),
                outdated: false,
                notes: vec![note(repo, number, comment)],
            });
        } else {
            plain.push(note(repo, number, comment));
        }
    }
    (threads, plain)
}

/// A file name as a patch header writes it, quoted when it holds what a header cannot.
pub(crate) fn quoted_path(path: &str) -> String {
    if !path
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\')
    {
        return path.to_owned();
    }
    let mut out = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\{:03o}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether the file's lines are to be asked for apart.
fn wants_lines(file: &Value) -> bool {
    let changed = ["additions", "deletions"]
        .iter()
        .any(|key| file[*key].as_u64().unwrap_or(0) > 0);
    changed
        && !["binary", "tooLarge", "hunksOmitted", "isSubmodule"]
            .iter()
            .any(|key| file[*key] == true)
        && file["hunks"].as_array().is_none_or(Vec::is_empty)
}

/// GitCafe's files as one patch, and the files whose lines it left out.
fn patch(files: &[Value]) -> (String, Vec<OmittedPatch>) {
    let mut out = String::new();
    let mut omitted = Vec::new();
    for file in files {
        let path = opt_str(file, "path");
        let old = Some(opt_str(file, "oldPath"))
            .filter(|old| !old.is_empty())
            .unwrap_or_else(|| path.clone());
        let status = opt_str(file, "status");
        let a = quoted_path(&format!("a/{old}"));
        let b = quoted_path(&format!("b/{path}"));
        let before = if status == "added" { "/dev/null" } else { &a };
        let after = if status == "deleted" { "/dev/null" } else { &b };
        let submodule = file["isSubmodule"] == true;
        let mode = if submodule { "160000" } else { "100644" };
        out.push_str(&format!("diff --git {a} {b}\n"));
        match status.as_str() {
            "added" => out.push_str(&format!("new file mode {mode}\n")),
            "deleted" => out.push_str(&format!("deleted file mode {mode}\n")),
            "renamed" | "copied" => {
                let verb = if status == "renamed" {
                    "rename"
                } else {
                    "copy"
                };
                out.push_str(&format!(
                    "{verb} from {}\n{verb} to {}\n",
                    quoted_path(&old),
                    quoted_path(&path)
                ));
            }
            _ => {}
        }
        let count = |key: &str| u32::try_from(file[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
        if file["binary"] == true {
            out.push_str(&format!("Binary files {before} and {after} differ\n"));
        } else if file["tooLarge"] == true || file["hunksOmitted"] == true {
            omitted.push(OmittedPatch {
                path,
                additions: count("additions"),
                deletions: count("deletions"),
            });
        } else if submodule {
            let commit = |key: &str, there: bool| {
                Some(opt_str(file, key)).filter(|oid| there && !oid.is_empty())
            };
            let old = commit("oldOid", status != "added");
            let new = commit("newOid", status != "deleted");
            let size = |one: &Option<String>| if one.is_some() { "1" } else { "0,0" };
            out.push_str(&format!(
                "--- {before}\n+++ {after}\n@@ -{} +{} @@\n",
                size(&old),
                size(&new)
            ));
            if let Some(oid) = old {
                out.push_str(&format!("-Subproject commit {oid}\n"));
            }
            if let Some(oid) = new {
                out.push_str(&format!("+Subproject commit {oid}\n"));
            }
        } else {
            hunks(&mut out, file, before, after);
        }
    }
    (out, omitted)
}

fn hunks(out: &mut String, file: &Value, before: &str, after: &str) {
    const NO_NEWLINE: &str = "\\ No newline at end of file\n";
    // `=`, `>` and `<` say that the file ends without a line break.
    let end = |line: &Value| matches!(line["origin"].as_str(), Some("=" | ">" | "<"));
    if file["hunks"].as_array().is_some_and(|h| !h.is_empty()) {
        out.push_str(&format!("--- {before}\n+++ {after}\n"));
    }
    for hunk in rows_of(file, "hunks") {
        let n = |key: &str| hunk[key].as_u64().unwrap_or(0);
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            n("oldStart"),
            n("oldLines"),
            n("newStart"),
            n("newLines")
        ));
        let lines: Vec<&Value> = rows_of(hunk, "lines").collect();
        for (ix, line) in lines.iter().enumerate() {
            if end(line) {
                out.push_str(NO_NEWLINE);
                continue;
            }
            let origin = opt_str(line, "origin");
            // Only what a patch line starts with; anything else would add lines of its own.
            if !matches!(origin.as_str(), "+" | "-" | " ") {
                continue;
            }
            let content = opt_str(line, "content");
            let text = content.strip_suffix('\n').unwrap_or(&content);
            out.push_str(&origin);
            out.push_str(&text.replace('\n', " "));
            out.push('\n');
            if !content.ends_with('\n') && !lines.get(ix + 1).is_some_and(|next| end(next)) {
                out.push_str(NO_NEWLINE);
            }
        }
    }
}

/// The changed files of the pull request as `pull` was read, and whether some were left.
fn changes(api: &Api, path: &str, pull: &Value) -> Result<(Vec<Value>, Value, bool)> {
    let mut files = Vec::new();
    let mut after = String::new();
    let mut base = Value::Null;
    let version = version(pull);
    let moved = || unsupported("The pull request changed while its diff was read.");
    for _ in 0..PAGES {
        let mut page = api.get(&format!(
            "{path}/changes?expectedVersion={version}&limit=100{after}"
        ))?;
        if page["version"] != version
            || (pull["headOid"].is_string() && page["headOid"] != pull["headOid"])
            || (!base.is_null() && page["comparisonBaseOid"] != base)
        {
            return Err(moved());
        }
        base = page["comparisonBaseOid"].clone();
        if let Value::Array(rows) = page["items"].take() {
            files.extend(rows);
        }
        match page["next"].as_str() {
            Some(next) => after = format!("&after={}", encode(next)),
            None => return Ok((files, base, false)),
        }
    }
    Ok((files, base, true))
}

/// The label or reviewer `add`ed to or taken from those the pull request has, sent as the
/// whole list.
fn toggle(api: &Api, path: &str, what: (&str, &str), id: &str, add: bool) -> Result<()> {
    let (name, key) = what;
    let at = version(&api.get(path)?);
    let (listed, more) = items(api, &format!("{path}/{name}"))?;
    if more {
        return Err(unsupported(
            "This pull request has too many to change here.",
        ));
    }
    let mut ids: Vec<String> = listed
        .iter()
        .map(|entry| id_of(&entry["id"]))
        .collect::<Result<_>>()?;
    ids.retain(|held| held != id);
    if add {
        ids.push(id.to_owned());
    }
    let mut body = json!({ "expectedVersion": at });
    body[key] = json!(ids);
    api.write("PUT", &format!("{path}/{name}"), Some(body))
}

fn comment_version(api: &Api, path: &str, id: &str) -> Result<Value> {
    Ok(version(&api.get(&format!("{path}/comments/{id}/detail"))?))
}

/// `pull_request|id` or `pull_request_comment|id`, as a reaction's subject is passed around.
fn subject_id(subject: &Value) -> String {
    format!(
        "{}|{}",
        opt_str(subject, "kind"),
        id_of(&subject["id"]).unwrap_or_default()
    )
}

fn reaction_of(item: &Value) -> Option<Reaction> {
    if item["emoji"]["kind"] != "unicode" {
        return None;
    }
    // Some servers add the mark that asks for the coloured form.
    let value = opt_str(&item["emoji"], "value").replace('\u{fe0f}', "");
    Reaction::ALL.into_iter().find(|r| r.emoji() == value)
}

fn who_reacted(reactions: &[Value], of: &str) -> Vec<ReactionCount> {
    reactions
        .iter()
        .filter(|item| subject_id(&item["subject"]) == of)
        .filter_map(|item| {
            Some(ReactionCount {
                content: reaction_of(item)?,
                count: item["count"].as_u64().unwrap_or(0),
                mine: item["viewerReactionId"].is_string(),
            })
        })
        .filter(|count| count.count > 0)
        .collect()
}

fn react(api: &Api, path: &str, subject: &str, content: Reaction, on: bool) -> Result<()> {
    let (kind, id) = subject
        .split_once('|')
        .filter(|(kind, id)| part(kind) && part(id))
        .ok_or_else(|| unsupported("That cannot be reacted to."))?;
    let path = format!("{path}/reactions/");
    if on {
        let body = json!({
            "subject": { "kind": kind, "id": id },
            "emoji": { "kind": "unicode", "value": content.emoji() },
        });
        return api.write("POST", &path, Some(body));
    }
    let (all, _) = items(api, &path)?;
    let mine = all
        .iter()
        .find(|item| subject_id(&item["subject"]) == subject && reaction_of(item) == Some(content));
    match mine.filter(|item| item["viewerReactionId"].is_string()) {
        Some(item) => {
            let id = id_of(&item["viewerReactionId"])?;
            api.write("DELETE", &format!("{path}{id}"), None)
        }
        None => Ok(()),
    }
}

fn issue_info(repo: &RepoId, v: &Value) -> Result<IssueInfo> {
    let number = v["number"]
        .as_u64()
        .ok_or_else(|| Error::Parse("an issue without a number".to_owned()))?;
    let labels: Vec<PrLabel> = labels_of(v).collect();
    let state = opt_str(v, "stateType").to_ascii_lowercase();
    Ok(IssueInfo {
        host: PrHost::GitCafe,
        number,
        title: opt_str(v, "title"),
        url: format!("https://{}/{}/issues/{number}", repo.domain, repo.path),
        body: opt_str(v, "description"),
        labels: labels.iter().map(|l| l.name.clone()).collect(),
        closed: v["closedAt"].is_string()
            || matches!(state.as_str(), "closed" | "completed" | "canceled"),
        facts: IssueFacts {
            author: who(&v["author"]),
            assignees: rows_of(v, "assignees").map(|a| who(&a["actor"])).collect(),
            comments: 0,
            created_at: opt_str(v, "createdAt"),
            updated_at: opt_str(v, "updatedAt"),
            label_colors: labels
                .into_iter()
                .map(|l| l.color.unwrap_or_default())
                .collect(),
        },
    })
}

/// The repository as `POST` answered it, once GitCafe has set it up.
fn admitted(api: &Api, mut made: Value) -> Result<Value> {
    let settled = |v: &Value| matches!(v["state"].as_str(), Some("complete" | "blocked"));
    let unsure = |why: String| Error::Unsure(why);
    for _ in 0..ADMISSION_POLLS {
        if settled(&made) {
            break;
        }
        std::thread::sleep(ADMISSION_PAUSE);
        let path = format!(
            "/orgs/{}/admissions/{}",
            encode(&opt_str(&made, "owner")),
            id_of(&made["repoId"]).map_err(|e| unsure(e.to_string()))?
        );
        made = api.get(&path).map_err(|e| unsure(e.to_string()))?;
    }
    match made["state"].as_str() {
        Some("complete") => Ok(made),
        state => Err(unsure(format!(
            "The GitCafe repository is {}. Check it on GitCafe before you try again.",
            state.unwrap_or("not ready")
        ))),
    }
}

impl Forge for GitCafe {
    fn create_repository(&self, _dir: &Path, name: &str, private: bool) -> Result<NewRepository> {
        let api = api(DOMAINS[0])?;
        let (owner, repo) = name
            .split_once('/')
            .filter(|(owner, repo)| part(owner) && part(repo))
            .ok_or_else(|| unsupported("Use owner/repo."))?;
        let body = json!({
            "name": repo,
            "requestKey": uuid::Uuid::new_v4().to_string(),
            "visibility": if private { "private" } else { "public" },
            "defaultBranch": "main",
        });
        let reply = api.send("POST", &format!("/orgs/{owner}/repos"), Some(&body))?;
        let made = api
            .value(&reply)
            .map_err(|error| Error::Unsure(error.to_string()))?;
        let made = admitted(&api, made)?;
        let path = format!("{}/{}", opt_str(&made, "owner"), opt_str(&made, "name"));
        let web_url = format!("https://{}/{path}", DOMAINS[0]);
        Ok(NewRepository {
            https_url: format!("{web_url}.git"),
            // GitCafe's SSH user is `ssh`.
            ssh_url: format!("ssh@{}:{path}.git", DOMAINS[0]),
            web_url,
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
        let path = format!(
            "{}/pulls?sourceBranches={}&sort=newest&limit=50",
            repo_path(repo)?,
            encode(&json!([branch]).to_string())
        );
        let page = api.get(&path)?;
        // An open one wins over one that is over.
        let found: Vec<&Value> = rows_of(&page, "items")
            .filter(|row| row["sourceBranch"] == branch)
            .collect();
        let ordered = found
            .iter()
            .filter(|row| row["state"] == "open")
            .chain(found.iter().filter(|row| row["state"] != "open"));
        for row in ordered {
            // The list does not say which repository the branch is in, and a fork's is not
            // this one's.
            let number = info(repo, row)?.number;
            let detail = pull(&api, repo, number)?;
            let source = &detail["sourceRepo"];
            let of = format!("{}/{}", opt_str(source, "owner"), opt_str(source, "name"));
            if of.eq_ignore_ascii_case(&repo.path) {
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
        let mut path = format!(
            "{}/pulls?sort=newest&limit={}",
            repo_path(repo)?,
            limit.clamp(1, 100)
        );
        match state {
            "open" | "merged" | "closed" => path.push_str(&format!("&state={state}")),
            "all" => {}
            _ => return Err(unsupported("unknown state")),
        }
        if !query.trim().is_empty() {
            path.push_str(&format!("&q={}", encode(query.trim())));
        }
        let mut rows = Vec::new();
        let mut after = String::new();
        for _ in 0..PAGES {
            let page = api.get(&format!("{path}{after}"))?;
            for item in rows_of(&page, "items") {
                rows.push(row(repo, item)?);
            }
            match page["next"].as_str() {
                Some(next) if rows.len() < limit => after = format!("&after={}", encode(next)),
                _ => break,
            }
        }
        rows.truncate(limit);
        Ok(rows)
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        let api = api(&repo.domain)?;
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        // GitCafe names the head by its repository's id.
        let head = api.get(&repo_path(new.from)?)?["id"].clone();
        let mut body = json!({ "repo": head, "source": new.head, "target": base,
            "title": new.title });
        if !new.body.trim().is_empty() {
            body["description"] = json!(new.body);
        }
        let path = format!("{}/pulls", repo_path(repo)?);
        let reply = api.send("POST", &path, Some(&body))?;
        let number = api
            .value(&reply)
            .ok()
            .and_then(|v| v["number"].as_u64())
            .ok_or_else(|| {
                Error::Unsure("GitCafe opened the pull request but did not number it.".to_owned())
            })?;
        let url = format!("https://{}/{}/pulls/{number}", repo.domain, repo.path);
        if new.draft {
            self.change(dir, repo, number, &PrAction::Draft)
                .map_err(|error| {
                    Error::Unsure(format!("{url} is open but not marked as a draft: {error}"))
                })?;
        }
        Ok(url)
    }

    fn detail(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let pull = pull(&api, repo, number)?;
        let settings = api.get(&repo_path(repo)?)?;
        let info = info(repo, &pull)?;
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let open_now = info.state == "OPEN";
        // What it merges with; a failed read offers no merge and claims nothing.
        let status = open_now
            .then(|| api.get(&format!("{path}/status")).ok())
            .flatten()
            .unwrap_or_default();
        let merge = &status["merge"];
        let mergeable = match merge["conflicts"].as_str() {
            Some("conflicting") => Mergeability::Conflicting,
            Some("none") => Mergeability::Mergeable,
            _ => Mergeability::Unknown,
        };
        let blocked: Vec<&str> = rows_of(merge, "blockers")
            .flat_map(|blocker| rows_of(blocker, "blockedStrategies"))
            .filter_map(Value::as_str)
            .collect();
        let merge_methods: Vec<MergeMethod> =
            match merge["permitted"] != false && pull["mergeRoute"] != "unsupported" {
                true => rows_of(&status["merge"], "strategies")
                    .filter_map(Value::as_str)
                    .filter(|strategy| !blocked.contains(strategy))
                    .filter_map(|strategy| match strategy {
                        "merge" => Some(MergeMethod::Merge),
                        "squash" => Some(MergeMethod::Squash),
                        "rebase" => Some(MergeMethod::Rebase),
                        _ => None,
                    })
                    .collect(),
                false => Vec::new(),
            };
        let (checks, checks_truncated) = checks(&api, repo, &info.head_sha)?;
        let (requested, _) = items(&api, &format!("{path}/reviewers"))?;
        let (reviews, _) = items(&api, &format!("{path}/reviews"))?;
        let (labels, _) = items(&api, &format!("{path}/labels"))?;
        // A pull request without a head yet has no commits to list.
        let commits = api.find(&format!("{path}/commits"))?.unwrap_or_default();
        let commits_truncated = commits["truncated"] == true || commits["next"].is_string();
        let commits: Vec<PrCommit> = rows_of(&commits, "items")
            .map(|c| PrCommit {
                oid: opt_str(c, "oid"),
                subject: opt_str(c, "summary"),
                author: String::new(),
                at: c["time"]
                    .as_u64()
                    .map(|secs| crate::bitbucket_dc::time(&json!(secs.saturating_mul(1000))))
                    .unwrap_or_default(),
            })
            .collect();
        let files = changes(&api, &path, &pull).map(|(files, _, _)| files);
        let files = files.unwrap_or_default();
        let total = |key: &str| {
            let sum: u64 = files.iter().filter_map(|f| f[key].as_u64()).sum();
            u32::try_from(sum).unwrap_or(u32::MAX)
        };
        let viewer = viewer_name(&repo.domain).unwrap_or_default();
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: settings["visibility"] != "public",
            body: opt_str(&pull, "description"),
            author: who(&pull["author"]),
            viewer,
            created_at: opt_str(&pull, "createdAt"),
            updated_at: opt_str(&pull, "updatedAt"),
            merged_at: (state == PrState::Merged).then(|| info.ended_at.clone()),
            closed_at: (state == PrState::Closed).then(|| info.ended_at.clone()),
            is_fork: {
                let source = &pull["sourceRepo"];
                let of = format!("{}/{}", opt_str(source, "owner"), opt_str(source, "name"));
                !of.eq_ignore_ascii_case(&repo.path)
            },
            additions: total("additions"),
            deletions: total("deletions"),
            changed_files: u32::try_from(files.len()).unwrap_or(u32::MAX),
            labels: labels
                .iter()
                .map(|label| PrLabel {
                    name: opt_str(label, "name"),
                    color: Some(opt_str(label, "color").trim_start_matches('#').to_owned())
                        .filter(|color| !color.is_empty()),
                })
                .collect(),
            decision: None,
            reviewers: reviewers(&requested, &reviews, &info.head_sha),
            mergeable,
            behind_base: false,
            checks,
            checks_truncated,
            commits,
            commits_truncated,
            auto_merge: None,
            can_auto_merge: false,
            merge_methods,
            can_write: pull["capabilities"]["merge"] != false,
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let (comments, more) = items(&api, &format!("{path}/comments/"))?;
        let (threads, plain) = conversation(repo, number, &comments);
        let (reviews, more_reviews) = items(&api, &format!("{path}/reviews"))?;
        let reviews = reviews
            .iter()
            .map(|review| PrReview {
                note: note(repo, number, review),
                outcome: Some(verdict(review)),
                commit: Some(opt_str(review, "commitOid")).filter(|oid| !oid.is_empty()),
            })
            .collect();
        Ok(PrActivity {
            threads,
            comments: plain,
            reviews,
            truncated: more || more_reviews,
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
            return Err(unsupported("GitCafe shows no diff of one commit."));
        }
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let pull = pull(&api, repo, number)?;
        let (mut files, base, partial) = changes(&api, &path, &pull)?;
        let wanted: Vec<String> = files
            .iter()
            .filter(|file| wants_lines(file))
            .map(|file| opt_str(file, "path"))
            .collect();
        for paths in wanted.chunks(64) {
            let body = json!({ "paths": paths, "expectedVersion": version(&pull) });
            // It only reads, whatever its method says.
            let reply = api
                .send("POST", &format!("{path}/diff-files"), Some(&body))
                .map_err(|error| match error {
                    Error::Unsure(why) => Error::InvalidInput(why),
                    error => error,
                })?;
            let answer = api.value(&reply)?;
            if answer["version"] != pull["version"]
                || answer["headOid"] != pull["headOid"]
                || answer["comparisonBaseOid"] != base
            {
                return Err(unsupported(
                    "The pull request changed while its diff was read.",
                ));
            }
            for full in rows_of(&answer, "items") {
                if let Some(held) = files.iter_mut().find(|file| file["path"] == full["path"]) {
                    *held = full.clone();
                }
            }
        }
        let (patch, omitted) = patch(&files);
        Ok(PrDiff {
            patch,
            head: opt_str(&pull, "headOid"),
            partial,
            omitted,
        })
    }

    fn viewer(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        viewer_name(&repo.domain)
    }

    /// GitCafe has no refs for pull requests, so a fork's branch is read from the fork.
    fn fork_head(&self, repo: &RepoId, number: u64) -> Result<(Option<String>, String)> {
        let pull = pull(&api(&repo.domain)?, repo, number)?;
        let source = &pull["sourceRepo"];
        let (owner, name) = (opt_str(source, "owner"), opt_str(source, "name"));
        let branch = opt_str(&pull, "sourceBranch");
        if !part(&owner) || !part(&name) || branch.is_empty() {
            return Err(unsupported("The fork of this pull request is gone."));
        }
        Ok((
            Some(format!("{owner}/{name}")),
            format!("refs/heads/{branch}"),
        ))
    }

    fn change(&self, _dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let read = || pull(&api, repo, number);
        let same_head = |pull: &Value, head: &str| {
            if pull["headOid"] == head {
                Ok(())
            } else {
                Err(Error::InvalidInput(format!(
                    "#{number} has new commits; refresh it first"
                )))
            }
        };
        let state = |to: &str| -> Result<()> {
            let body = json!({ "expectedVersion": version(&read()?) });
            api.write("POST", &format!("{path}/{to}"), Some(body))
        };
        let patch = |mut body: Value| -> Result<()> {
            body["expectedVersion"] = version(&read()?);
            api.write("PATCH", &path, Some(body))
        };
        match action {
            PrAction::Merge { method, head } => {
                let pull = read()?;
                same_head(&pull, head)?;
                let strategy = match method {
                    MergeMethod::Merge => "merge",
                    MergeMethod::Squash => "squash",
                    MergeMethod::Rebase => "rebase",
                    MergeMethod::FastForward => {
                        return Err(unsupported("GitCafe has no fast-forward merge."));
                    }
                };
                if pull["mergeRoute"] == "unsupported" {
                    return Err(unsupported("GitCafe cannot merge this pull request."));
                }
                let base = match pull["mergeRoute"] == "provider" {
                    true => pull["observedBaseOid"].clone(),
                    false => {
                        let target = format!("refs/heads/{}", opt_str(&pull, "targetBranch"));
                        let at = format!("{}/commit?ref={}", repo_path(repo)?, encode(&target));
                        api.get(&at)?["oid"].clone()
                    }
                };
                if !base.is_string() {
                    return Err(unsupported("GitCafe has not said where the base is."));
                }
                let body = json!({
                    "requestId": uuid::Uuid::new_v4().to_string(),
                    "expectedVersion": version(&pull),
                    "headOid": head,
                    "baseOid": base,
                    "strategy": strategy,
                });
                let reply = api.send("POST", &format!("{path}/merge"), Some(&body))?;
                let answer = api.value(&reply).unwrap_or_default();
                match answer["state"].as_str() {
                    Some("completed") => Ok(()),
                    Some("failed") => Err(Error::InvalidInput(format!(
                        "GitCafe could not merge it: {}",
                        opt_str(&answer, "reason")
                            .chars()
                            .take(300)
                            .collect::<String>()
                    ))),
                    _ => Err(Error::Unsure(
                        "GitCafe is still merging. Look again in a moment.".to_owned(),
                    )),
                }
            }
            PrAction::Ready => state("ready"),
            PrAction::Draft => state("draft"),
            PrAction::Close => state("close"),
            PrAction::Reopen => state("reopen"),
            PrAction::Approve { head } => {
                let pull = read()?;
                same_head(&pull, head)?;
                let body = json!({
                    "verdict": "approve",
                    "commitOid": head,
                    "expectedVersion": version(&pull),
                    "requestId": uuid::Uuid::new_v4().to_string(),
                });
                api.write("POST", &format!("{path}/reviews"), Some(body))
            }
            PrAction::Comment(body) => {
                filled(body, "comment")?;
                api.write(
                    "POST",
                    &format!("{path}/comments/"),
                    Some(json!({ "body": body })),
                )
            }
            PrAction::SetTitle(title) => {
                filled(title, "title")?;
                patch(json!({ "title": title }))
            }
            PrAction::SetBody(body) => patch(json!({ "description": body })),
            PrAction::AskReview(login) | PrAction::UnaskReview(login) => {
                filled(login, "reviewer")?;
                let (candidates, _) = items(&api, &format!("{path}/reviewer-candidates"))?;
                let found = candidates
                    .iter()
                    .find(|entry| who(&entry["actor"]) == *login)
                    .ok_or_else(|| {
                        Error::InvalidInput(format!("{login} cannot review this pull request"))
                    })?;
                let add = matches!(action, PrAction::AskReview(_));
                let id = id_of(&found["id"])?;
                toggle(&api, &path, ("reviewers", "actorIds"), &id, add)
            }
            PrAction::AddLabel(name) | PrAction::RemoveLabel(name) => {
                let (labels, _) = items(&api, &format!("{}/labels", repo_path(repo)?))?;
                let found = labels
                    .iter()
                    .find(|label| opt_str(label, "name") == *name)
                    .ok_or_else(|| Error::InvalidInput(format!("there is no label {name}")))?;
                let add = matches!(action, PrAction::AddLabel(_));
                let id = id_of(&found["id"])?;
                toggle(&api, &path, ("labels", "labelIds"), &id, add)
            }
            PrAction::ResolveThread { id, resolved } => {
                let (comments, _) = items(&api, &format!("{path}/comments/"))?;
                let root = comments
                    .iter()
                    .filter(|c| id_of(&c["threadId"]).is_ok_and(|thread| thread == *id))
                    .min_by_key(|c| opt_str(c, "createdAt"))
                    .ok_or_else(|| unsupported("That conversation is not of this pull request."))?;
                let root = id_of(&root["id"])?;
                let at = comment_version(&api, &path, &root)?;
                let verb = if *resolved { "resolve" } else { "unresolve" };
                let body = json!({ "expectedVersion": at });
                api.write(
                    "POST",
                    &format!("{path}/comments/{root}/{verb}"),
                    Some(body),
                )
            }
            PrAction::EditComment { id, body, .. } => {
                filled(body, "comment")?;
                if !part(id) {
                    return Err(unsupported("That is not a comment."));
                }
                let at = comment_version(&api, &path, id)?;
                let body = json!({ "body": body, "expectedVersion": at });
                api.write("PATCH", &format!("{path}/comments/{id}"), Some(body))
            }
            PrAction::React {
                subject,
                content,
                on,
            } => react(&api, &path, subject, *content, *on),
            _ => Err(unsupported("GitCafe can't do this.")),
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
        // Refused before anything is sent: nothing of the review is posted without its lines.
        if !review.comments.is_empty() {
            return Err(unsupported(NO_LINE_COMMENTS));
        }
        let api = api(&repo.domain)?;
        let pull = pull(&api, repo, number)?;
        if pull["headOid"] != review.head.as_str() {
            return Err(Error::InvalidInput(format!(
                "#{number} has new commits; refresh it before reviewing"
            )));
        }
        let verdict = match review.verdict {
            Verdict::Approve => "approve",
            Verdict::RequestChanges => "request_changes",
            Verdict::Comment => "comment",
        };
        let mut body = json!({
            "verdict": verdict,
            "commitOid": review.head,
            "expectedVersion": version(&pull),
            "requestId": uuid::Uuid::new_v4().to_string(),
        });
        if !review.body.trim().is_empty() {
            body["body"] = json!(review.body);
        }
        api.write(
            "POST",
            &format!("{}/reviews", pull_path(repo, number)?),
            Some(body),
        )?;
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
        if !part(thread) {
            return Err(unsupported("That is not a conversation."));
        }
        let path = format!("{}/comments/{thread}/replies", pull_path(repo, number)?);
        api(&repo.domain)?.write("POST", &path, Some(json!({ "body": body })))
    }

    fn collaborators(&self, _dir: &Path, repo: &RepoId) -> Result<(Vec<String>, bool)> {
        let path = format!("{}/collaborators", repo_path(repo)?);
        let (people, more) = items(&api(&repo.domain)?, &path)?;
        Ok((people.iter().map(who).collect(), more))
    }

    fn labels(&self, _dir: &Path, repo: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        let path = format!("{}/labels", repo_path(repo)?);
        let (labels, more) = items(&api(&repo.domain)?, &path)?;
        let labels = labels
            .iter()
            .map(|label| PrLabel {
                name: opt_str(label, "name"),
                color: Some(opt_str(label, "color").trim_start_matches('#').to_owned())
                    .filter(|color| !color.is_empty()),
            })
            .collect();
        Ok((labels, more))
    }

    fn reactions(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        pull_request: bool,
    ) -> Result<IssueReactions> {
        if !pull_request {
            return Err(unsupported("GitCafe's issues take no reactions here."));
        }
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let own = format!("pull_request|{}", id_of(&pull(&api, repo, number)?["id"])?);
        let (all, _) = items(&api, &format!("{path}/reactions/"))?;
        let (comments, _) = items(&api, &format!("{path}/comments/"))?;
        let comments = comments
            .iter()
            .filter_map(|comment| {
                let id = id_of(&comment["id"]).ok()?;
                let subject = format!("pull_request_comment|{id}");
                let reactable = Reactable {
                    reactions: who_reacted(&all, &subject),
                    id: subject,
                    editable: comment["capabilities"]["edit"] == true,
                };
                Some((id, reactable))
            })
            .collect();
        Ok(IssueReactions {
            issue: Reactable {
                reactions: who_reacted(&all, &own),
                id: own,
                editable: false,
            },
            comments,
        })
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
        // GitCafe lists no issue by who is named in it.
        if filter.mine == Some(Mine::Mentioned) {
            return Err(unsupported("GitCafe cannot list the issues that name you."));
        }
        let api = api(&repo.domain)?;
        let mut path = format!(
            "{}/issues/?sort={}&direction=desc&limit={}",
            repo_path(repo)?,
            if filter.newest { "created" } else { "updated" },
            limit.clamp(1, 100)
        );
        match state {
            IssueState::Open => path.push_str("&statuses=open"),
            IssueState::Closed => path.push_str("&statuses=closed"),
            IssueState::All => {}
        }
        if !query.trim().is_empty() {
            path.push_str(&format!("&q={}", encode(query.trim())));
        }
        let me = || viewer_name(&repo.domain);
        match &filter.assignee {
            Some(Assignee::Me) => path.push_str(&format!("&assignee={}", encode(&me()?))),
            Some(Assignee::Named(name)) => {
                path.push_str(&format!("&assignee={}", encode(name)));
            }
            None => {}
        }
        if filter.mine == Some(Mine::Authored) {
            path.push_str(&format!("&author={}", encode(&me()?)));
        }
        let found = api.get(&path)?;
        let rows: Vec<IssueInfo> = rows_of(&found, "items")
            .map(|item| issue_info(repo, item))
            .collect::<Result<_>>()?;
        Ok(rows
            .into_iter()
            .filter(|row| filter.labels.iter().all(|l| row.labels.contains(l)))
            .take(limit)
            .collect())
    }

    fn issue(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail> {
        let api = api(&repo.domain)?;
        let path = format!("{}/issues/{number}", repo_path(repo)?);
        let found = api
            .find(&path)?
            .ok_or_else(|| Error::InvalidInput(format!("there is no issue #{number}")))?;
        let info = issue_info(repo, &found)?;
        let (comments, _) = items(&api, &format!("{path}/comments/"))?;
        Ok(IssueDetail {
            closed: info.closed,
            author: info.facts.author.clone(),
            comments: comments
                .iter()
                .map(|comment| IssueComment {
                    id: id_of(&comment["id"]).unwrap_or_default(),
                    author: who(&comment["author"]),
                    body: opt_str(comment, "body"),
                    at: opt_str(comment, "createdAt"),
                })
                .collect(),
            info,
        })
    }

    fn change_issue(&self, _: &Path, _: &RepoId, _: u64, _: &IssueAction) -> Result<()> {
        Err(unsupported(READ_ONLY_ISSUES))
    }

    fn create_issue(&self, _: &Path, _: &RepoId, _: &NewIssue) -> Result<IssueInfo> {
        Err(unsupported(READ_ONLY_ISSUES))
    }

    fn issue_choices(&self, dir: &Path, repo: &RepoId) -> Result<IssueChoices> {
        // For the list's filters only: nothing is created here.
        let (labels, _) = self.labels(dir, repo)?;
        Ok(IssueChoices {
            labels: labels.into_iter().map(|l| l.name).collect(),
            people: Vec::new(),
        })
    }

    fn check_log(&self, _dir: &Path, repo: &RepoId, link: &str) -> Result<Option<String>> {
        let Some(job) = job_id(link) else {
            return Ok(None);
        };
        let path = format!(
            "{}/ci/github/checks/{job}/log?tailBytes={LOG_BYTES}",
            repo_path(repo)?
        );
        let log = api(&repo.domain)?.get(&path)?;
        Ok(Some(opt_str(&log, "content")))
    }
}

#[cfg(test)]
mod tests;
