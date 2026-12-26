//! Cursor Origin through its REST API with the `origin` program's session, T3 Code's endpoints
//! and its list of what is offered. Git is on `origin.cursor.com`, the pages on
//! `cursor.com/codebase`.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::forge::{Forge, HostSignIn, NewPull, unsupported};
use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::{PrHost, PullRequestInfo, opt_str, run_cli};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewOutcome,
};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{DraftComment, Posted, ReviewResult, ReviewSubmission, Verdict};
use crate::publish::NewRepository;
use crate::reactions::IssueReactions;
use crate::rest::{Api, Secret, filled};
use crate::{Error, NewIssue, Result};

pub(crate) const DOMAIN: &str = "origin.cursor.com";
pub(crate) const WEB: &str = "https://cursor.com/codebase";
const PAGE_SIZE: usize = 100;
/// The most pages one list is read for.
const PAGES: usize = 10;
/// How long between the tries to make a new repository private.
const RETRY: Duration = Duration::from_secs(1);

pub(crate) struct CursorOrigin;

fn program(args: &[&str]) -> Result<Option<crate::pr::CliOutput>> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    run_cli(&std::env::temp_dir(), "origin", &args)
}

/// The program's session token; empty when it is not signed in or not there.
fn token() -> Result<String> {
    Ok(program(&["auth", "token"])?
        .filter(|out| out.code == Some(0))
        .map(|out| out.stdout.trim().to_owned())
        .unwrap_or_default())
}

/// Refused when Settings switched the host off, and for any other server: the token is for
/// Cursor Origin alone.
fn api(domain: &str) -> Result<Api> {
    if crate::forge::is_off(PrHost::CursorOrigin) {
        return Err(unsupported(
            "Cursor Origin is switched off in Settings \u{2192} Source control.",
        ));
    }
    if domain != DOMAIN {
        return Err(unsupported("That is not Cursor Origin."));
    }
    let token = token()?;
    if token.is_empty() {
        return Err(unsupported(
            "Cursor Origin is not signed in: install the origin program and run \
             `origin auth login`.",
        ));
    }
    let base = crate::forge::api_base(PrHost::CursorOrigin)
        .unwrap_or_else(|| "https://api.cursor.com/v1/origin".to_owned());
    Ok(Api {
        base,
        secret: Secret::Bearer(token),
    })
}

/// The signed-in account's email, from `origin auth status`; `None` when the program is not
/// there, and empty when it is signed out.
fn email() -> Result<Option<String>> {
    let Some(out) = program(&["auth", "status", "--json"])? else {
        return Ok(None);
    };
    let status: Value = serde_json::from_str(&out.stdout)
        .map_err(|_| Error::Parse("`origin auth status` gave no readable answer".to_owned()))?;
    if status["authenticated"] != true || status["tokenValid"] == false {
        return Ok(Some(String::new()));
    }
    Ok(Some(opt_str(&status["account"], "email").trim().to_owned()))
}

/// The namespace that owns the signed-in person's repositories.
fn namespace(api: &Api) -> Result<String> {
    let list = api.get("/namespaces")?;
    rows_of(&list, "namespaces")
        .map(|entry| &entry["namespace"])
        .find(|namespace| namespace["type"] == "user")
        .map(|namespace| opt_str(namespace, "slug"))
        .filter(|slug| part(slug))
        .ok_or_else(|| {
            unsupported(
                "This Cursor account has no Origin namespace. Claim one at cursor.com/codebase.",
            )
        })
}

/// Who is signed in, named by the namespace, which is what a new repository goes under.
pub(crate) fn sign_in() -> HostSignIn {
    let found = email().map(|email| match email {
        None => HostSignIn::Missing,
        Some(email) if email.is_empty() => HostSignIn::SignedOut,
        Some(email) => {
            let name = api(DOMAIN).and_then(|api| namespace(&api)).unwrap_or(email);
            HostSignIn::SignedIn(vec![format!("{name} on {DOMAIN}")])
        }
    });
    found.unwrap_or_else(|error| HostSignIn::Unknown(error.to_string()))
}

fn part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn owner_name(path: &str) -> Option<(&str, &str)> {
    path.split_once('/')
        .filter(|(owner, name)| part(owner) && part(name))
}

fn repo_path(repo: &RepoId) -> Result<String> {
    owner_name(&repo.path)
        .map(|(owner, name)| format!("/repos/{owner}/{name}"))
        .ok_or_else(|| unsupported("That is not a Cursor Origin repository."))
}

fn pull_path(repo: &RepoId, number: u64) -> Result<String> {
    Ok(format!("{}/pulls/{number}", repo_path(repo)?))
}

fn rows_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// The API writes 64-bit numbers as strings.
fn int(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn short(v: &Value) -> u32 {
    int(v).map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// The name of an actor, and whether it is a program.
fn actor(v: &Value) -> (String, bool) {
    let named = |v: &Value, keys: &[&str]| {
        keys.iter()
            .map(|key| opt_str(v, key).trim().to_owned())
            .find(|name| !name.is_empty())
    };
    if let Some(name) = named(&v["user"], &["handle", "email", "displayName"]) {
        return (name, false);
    }
    for key in ["app", "serviceAccount"] {
        if let Some(name) = named(&v[key], &["displayName", "id"]) {
            return (name, true);
        }
    }
    ("ghost".to_owned(), false)
}

fn state_word(v: &Value) -> &'static str {
    if v["merged"] == true || v["mergedAt"].as_str().is_some() || v["state"] == "merged" {
        "MERGED"
    } else if v["state"] == "closed" {
        "CLOSED"
    } else {
        "OPEN"
    }
}

fn branch_name(reference: &Value) -> String {
    let name = opt_str(reference, "ref");
    name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned()
}

fn info(repo: &RepoId, v: &Value) -> Result<PullRequestInfo> {
    let number =
        int(&v["number"]).ok_or_else(|| Error::Parse("a pull request without a number".into()))?;
    Ok(PullRequestInfo {
        host: PrHost::CursorOrigin,
        number,
        title: opt_str(v, "title"),
        // Built here: the address the answer names could be anywhere.
        url: format!("{WEB}/{}/pull/{number}", repo.path),
        state: state_word(v).to_owned(),
        is_draft: v["draft"] == true,
        head_branch: branch_name(&v["head"]),
        base_branch: branch_name(&v["base"]),
        head_sha: opt_str(&v["head"], "sha"),
        ended_at: opt_str(v, "mergedAt"),
    })
}

fn labels(v: &Value) -> impl Iterator<Item = (String, String)> {
    rows_of(v, "labels").map(|label| {
        let color = opt_str(label, "color").trim_start_matches('#').to_owned();
        (opt_str(label, "name"), color)
    })
}

fn row(repo: &RepoId, v: &Value) -> Result<PrRow> {
    let created = opt_str(v, "createdAt");
    let updated = opt_str(v, "updatedAt");
    Ok(PrRow {
        info: info(repo, v)?,
        author: actor(&v["author"]).0,
        labels: labels(v).collect(),
        review: None,
        checks: None,
        // A list cannot afford the comparison the detail makes, so it does not guess.
        conflicting: false,
        review_requests: Vec::new(),
        updated_at: if updated.is_empty() {
            created.clone()
        } else {
            updated
        },
        created_at: created,
        additions: int(&v["additions"]).unwrap_or(0),
        deletions: int(&v["deletions"]).unwrap_or(0),
    })
}

/// The items under `key` of every page, `want`ed ones at most, and whether some were left.
fn paged(api: &Api, path: &str, key: &str, want: usize) -> Result<(Vec<Value>, bool)> {
    let joint = if path.contains('?') { '&' } else { '?' };
    let size = want.clamp(1, PAGE_SIZE);
    let mut all = Vec::new();
    let mut token = String::new();
    for _ in 0..PAGES {
        let from = if token.is_empty() {
            String::new()
        } else {
            format!("&pageToken={}", encode(&token))
        };
        let mut page = api.get(&format!("{path}{joint}pageSize={size}{from}"))?;
        if let Value::Array(rows) = page[key].take() {
            all.extend(rows);
        }
        let next = opt_str(&page, "nextPageToken");
        // A token seen again would only read the same page again.
        let more = !next.is_empty() && next != token;
        if !more || all.len() >= want {
            let left = !next.is_empty() || all.len() > want;
            all.truncate(want);
            return Ok((all, left));
        }
        token = next;
    }
    all.truncate(want);
    Ok((all, true))
}

/// Every item of a list, up to the page limit.
fn every(api: &Api, path: &str, key: &str) -> Result<(Vec<Value>, bool)> {
    paged(api, path, key, PAGE_SIZE * PAGES)
}

fn pull(api: &Api, repo: &RepoId, number: u64) -> Result<Value> {
    api.find(&pull_path(repo, number)?)?
        .ok_or(Error::PrNotFound(number))
}

/// Whether the head merges cleanly, from the merge Origin prepared for the latest version.
fn prepared(pull: &Value) -> Mergeability {
    // A version still being built for a new head answers for the old one.
    if pull["version"]["headSha"] != pull["head"]["sha"] {
        return Mergeability::Unknown;
    }
    match pull["version"]["potentialMergeCommit"]["state"].as_str() {
        Some("prepared") => Mergeability::Mergeable,
        Some("merge_conflict") => Mergeability::Conflicting,
        _ => Mergeability::Unknown,
    }
}

/// The prepared merge answers while the base's tip is the one it was made on; once the base
/// moved, only `/mergeability` knows. Whatever cannot be read is unknown.
fn mergeability(api: &Api, repo: &RepoId, number: u64, pull: &Value) -> Result<Mergeability> {
    let head = opt_str(&pull["head"], "sha");
    if state_word(pull) != "OPEN" || head.is_empty() {
        return Ok(Mergeability::Unknown);
    }
    let branch = encode(&format!("heads/{}", branch_name(&pull["base"])));
    let tip = api
        .get(&format!("{}/git/ref/{branch}", repo_path(repo)?))
        .map(|found| opt_str(&found["object"], "sha"))
        .unwrap_or_default();
    if tip.is_empty() {
        return Ok(Mergeability::Unknown);
    }
    let version = &pull["version"];
    let made_on = version["potentialMergeCommit"]["baseSha"]
        .as_str()
        .or_else(|| version["baseSha"].as_str());
    if made_on == Some(&tip) {
        return Ok(prepared(pull));
    }
    let path = format!(
        "{}/mergeability?expectedHeadSha={}",
        pull_path(repo, number)?,
        encode(&head)
    );
    let answer = api.get(&path).unwrap_or_default();
    let moved = answer["headSha"].as_str().is_some_and(|sha| sha != head);
    Ok(if moved {
        Mergeability::Unknown
    } else if rows_of(&answer, "blockers").any(|b| b["kind"] == "merge_conflict") {
        Mergeability::Conflicting
    } else if answer["verdict"] == "mergeable" {
        Mergeability::Mergeable
    } else {
        Mergeability::Unknown
    })
}

fn check(run: &Value) -> DetailCheck {
    let status = if run["status"] != "completed" {
        match run["status"] == "failing" {
            true => CheckStatus::Failure,
            false => CheckStatus::Pending,
        }
    } else {
        match run["conclusion"].as_str() {
            Some("success") => CheckStatus::Success,
            Some("skipped") => CheckStatus::Skipped,
            Some("neutral" | "stale") => CheckStatus::Neutral,
            Some("cancelled") => CheckStatus::Cancelled,
            Some("action_required") => CheckStatus::ActionRequired,
            _ => CheckStatus::Failure,
        }
    };
    DetailCheck {
        name: opt_str(run, "name"),
        status,
        link: Some(opt_str(run, "detailsUrl"))
            .filter(|url| url.starts_with("https://"))
            .unwrap_or_default(),
    }
}

/// A file name as a patch header writes it.
fn header_path(prefix: &str, path: &str) -> String {
    crate::gitcafe::quoted_path(&format!("{prefix}/{path}"))
}

/// Origin's files, GitHub-style hunks each, as one patch; `true` when lines are missing.
fn patch(files: &[Value]) -> (String, bool) {
    let mut out = String::new();
    let mut partial = false;
    for file in files {
        let new = opt_str(file, "filename");
        let old = Some(opt_str(file, "previousFilename"))
            .filter(|old| !old.is_empty())
            .unwrap_or_else(|| new.clone());
        let status = opt_str(file, "status");
        let added = status == "added";
        let removed = status == "removed" || status == "deleted";
        let hunks = opt_str(file, "patch");
        let (a, b) = (header_path("a", &old), header_path("b", &new));
        out.push_str(&format!("diff --git {a} {b}\n"));
        if added {
            out.push_str("new file mode 100644\n");
        } else if removed {
            out.push_str("deleted file mode 100644\n");
        }
        if old != new {
            let how = if status == "copied" { "copy" } else { "rename" };
            let (from, to) = (
                crate::gitcafe::quoted_path(&old),
                crate::gitcafe::quoted_path(&new),
            );
            out.push_str(&format!("{how} from {from}\n{how} to {to}\n"));
        }
        // Origin leaves out the hunks of files too large to show.
        if file["patch"].is_null() {
            partial |= old == new || int(&file["changes"]).unwrap_or(0) > 0;
            continue;
        }
        if hunks.is_empty() {
            continue;
        }
        let from = if added { "/dev/null" } else { &a };
        let to = if removed { "/dev/null" } else { &b };
        out.push_str(&format!("--- {from}\n+++ {to}\n{hunks}"));
        if !hunks.ends_with('\n') {
            out.push('\n');
        }
    }
    (out, partial)
}

/// An id from the server or a page, fit to be a part of a path.
fn path_id(id: &str, what: &str) -> Result<String> {
    Some(id)
        .filter(|id| part(id))
        .map(str::to_owned)
        .ok_or_else(|| unsupported(&format!("That is not a {what}.")))
}

fn review_comment(comment: &DraftComment) -> Value {
    let side = if comment.old_side { "left" } else { "right" };
    // A range is sent only when both ends are on one side.
    let start = comment
        .start_line
        .filter(|start| comment.start_old_side == comment.old_side && *start < comment.line)
        .unwrap_or(comment.line);
    json!({
        "body": comment.body,
        "inline": {
            "path": comment.path,
            "side": side,
            "startLine": start,
            "endLine": comment.line,
        },
    })
}

fn note(v: &Value, at: &str) -> PrNote {
    let (author, is_bot) = actor(&v["author"]);
    PrNote {
        id: opt_str(v, "id"),
        author,
        is_bot,
        trusted: false,
        body: opt_str(v, "body"),
        at: opt_str(v, at),
        url: String::new(),
    }
}

/// Fails for what Origin's package does not do.
fn cannot<T>() -> Result<T> {
    Err(unsupported("Cursor Origin can't do this."))
}

impl Forge for CursorOrigin {
    fn create_repository(&self, _dir: &Path, name: &str, private: bool) -> Result<NewRepository> {
        if !private {
            return Err(unsupported(
                "Cursor Origin repositories are private. Choose private visibility.",
            ));
        }
        let (owner, repo) = owner_name(name).ok_or_else(|| unsupported("Use owner/repo."))?;
        let api = api(DOMAIN)?;
        api.write(
            "POST",
            &format!("/repos/{owner}"),
            Some(json!({ "name": repo })),
        )?;
        // Origin creates repositories the whole team sees, and takes a visibility only on an
        // update. Asking again for the same one changes nothing, so it is tried three times.
        let path = format!("/repos/{owner}/{repo}");
        let body = json!({ "visibility": "private" });
        let mut tries = 0;
        let made = loop {
            tries += 1;
            let asked = api
                .send("PATCH", &path, Some(&body))
                .and_then(|reply| api.value(&reply));
            let why = match asked {
                // An answer without the field is taken at its word, as T3 Code does.
                Ok(made) if made["visibility"].as_str().is_none_or(|v| v == "private") => {
                    break made;
                }
                Ok(_) => String::new(),
                Err(_) if tries < 3 => {
                    std::thread::sleep(RETRY);
                    continue;
                }
                Err(error) => format!(" {error}"),
            };
            // Nothing is pushed to a repository that may be open.
            return Err(Error::Unsure(format!(
                "Created {owner}/{repo}, but Cursor Origin did not make it private, so it may \
                 be public or open to your whole team. Nothing was pushed. Set it to private on \
                 cursor.com.{why}"
            )));
        };
        // HTTPS only: `origin auth login` sets up git's credential helper for it.
        let clone = Some(opt_str(&made, "cloneUrl"))
            .filter(|url| url.starts_with(&format!("https://{DOMAIN}/")))
            .unwrap_or_else(|| format!("https://{DOMAIN}/{owner}/{repo}.git"));
        Ok(NewRepository {
            web_url: format!("{WEB}/{owner}/{repo}"),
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
        let path = format!(
            "{}/pulls?head={}&state=all&sortBy=updated",
            repo_path(repo)?,
            encode(branch)
        );
        let (found, _) = paged(&api, &path, "pullRequests", PAGE_SIZE)?;
        let mut own: Vec<&Value> = found
            .iter()
            .filter(|row| branch_name(&row["head"]) == branch)
            .collect();
        // An open one wins over one that is over.
        own.sort_by_key(|row| state_word(row) != "OPEN");
        own.first().map(|row| info(repo, row)).transpose()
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
        if !["open", "closed", "merged", "all"].contains(&state) {
            return Err(unsupported("unknown state"));
        }
        let api = api(&repo.domain)?;
        let path = format!("{}/pulls?state={state}&sortBy=updated", repo_path(repo)?);
        // Origin has no search, so what was read is filtered here.
        let query = query.trim().to_lowercase();
        let want = if query.is_empty() {
            limit
        } else {
            PAGE_SIZE * PAGES
        };
        let (found, _) = paged(&api, &path, "pullRequests", want)?;
        found
            .iter()
            .filter(|v| state == "all" || state_word(v).eq_ignore_ascii_case(state))
            .filter(|v| opt_str(v, "title").to_lowercase().contains(&query))
            .take(limit)
            .map(|v| row(repo, v))
            .collect()
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        if !new.from.same(repo) {
            return Err(unsupported(
                "Cursor Origin opens pull requests from a branch of the same repository. Push \
                 the branch there first.",
            ));
        }
        let api = api(&repo.domain)?;
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        // Origin opens drafts unless told otherwise, so `draft` is always sent.
        let body = json!({
            "title": new.title,
            "body": new.body,
            "head": new.head,
            "base": base,
            "draft": new.draft,
        });
        let path = format!("{}/pulls", repo_path(repo)?);
        let reply = api.send("POST", &path, Some(&body))?;
        let number = api
            .value(&reply)
            .ok()
            .and_then(|v| int(&v["number"]))
            .ok_or_else(|| {
                Error::Unsure(
                    "Cursor Origin opened the pull request but did not number it.".to_owned(),
                )
            })?;
        Ok(format!("{WEB}/{}/pull/{number}", repo.path))
    }

    /// Origin keeps no refs for pull requests that git is known to serve; the branch is in the
    /// repository itself.
    fn fork_head(&self, repo: &RepoId, number: u64) -> Result<(Option<String>, String)> {
        let pull = pull(&api(&repo.domain)?, repo, number)?;
        Ok((
            Some(repo.path.clone()),
            format!("refs/heads/{}", branch_name(&pull["head"])),
        ))
    }

    fn detail(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let api = api(&repo.domain)?;
        let pull = pull(&api, repo, number)?;
        let info = info(repo, &pull)?;
        let settings = api.get(&repo_path(repo)?)?;
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let (runs, checks_truncated) = match info.head_sha.as_str() {
            "" => (Vec::new(), false),
            head => every(
                &api,
                &format!("{}/commits/{}/check-runs", repo_path(repo)?, encode(head)),
                "checkRuns",
            )?,
        };
        let path = pull_path(repo, number)?;
        let (commits, commits_truncated) = every(&api, &format!("{path}/commits"), "commits")?;
        let commits = commits
            .iter()
            .map(|c| {
                let inner = &c["commit"];
                PrCommit {
                    oid: opt_str(c, "sha"),
                    subject: opt_str(inner, "message")
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    author: opt_str(&inner["author"], "name"),
                    at: Some(opt_str(&inner["committer"], "date"))
                        .filter(|at| !at.is_empty())
                        .unwrap_or_else(|| opt_str(&inner["author"], "date")),
                }
            })
            .collect();
        let author = actor(&pull["author"]).0;
        let email = email().ok().flatten().unwrap_or_default();
        // The author may be named by handle while the session names an email.
        let own = !email.is_empty() && pull["author"]["user"]["email"] == email.as_str();
        let merge_methods = [
            ("allowMergeCommit", MergeMethod::Merge),
            ("allowSquashMerge", MergeMethod::Squash),
        ]
        .into_iter()
        .filter(|(key, _)| settings[*key] != false)
        .map(|(_, method)| method)
        .collect();
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            // Origin's repositories are never public.
            is_private: true,
            body: opt_str(&pull, "body"),
            viewer: if own { author.clone() } else { email },
            author,
            created_at: opt_str(&pull, "createdAt"),
            updated_at: opt_str(&pull, "updatedAt"),
            merged_at: Some(opt_str(&pull, "mergedAt")).filter(|at| !at.is_empty()),
            closed_at: Some(opt_str(&pull, "closedAt")).filter(|at| !at.is_empty()),
            is_fork: false,
            additions: short(&pull["additions"]),
            deletions: short(&pull["deletions"]),
            changed_files: short(&pull["changedFiles"]),
            labels: labels(&pull)
                .map(|(name, color)| PrLabel {
                    name,
                    color: Some(color).filter(|c| !c.is_empty()),
                })
                .collect(),
            decision: None,
            reviewers: Vec::new(),
            mergeable: mergeability(&api, repo, number, &pull)?,
            behind_base: false,
            checks: runs.iter().map(check).collect(),
            checks_truncated,
            commits,
            commits_truncated,
            auto_merge: None,
            can_auto_merge: false,
            merge_methods,
            // Origin says nothing of what the reader may do, and explains a refusal itself.
            can_write: true,
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let head = opt_str(&pull(&api, repo, number)?["head"], "sha");
        let (notes, more_notes) = every(&api, &format!("{path}/comments"), "comments")?;
        let (given, more_reviews) = every(&api, &format!("{path}/reviews"), "reviews")?;
        let mut threads: Vec<PrThread> = Vec::new();
        let mut comments = Vec::new();
        for comment in &notes {
            let thread = &comment["thread"];
            let path = opt_str(thread, "path");
            if path.is_empty() {
                comments.push(note(comment, "createdAt"));
                continue;
            }
            let id = opt_str(thread, "id");
            if let Some(held) = threads.iter_mut().find(|held| held.id == id) {
                held.notes.push(note(comment, "createdAt"));
                continue;
            }
            let version = opt_str(&thread["version"], "headSha");
            threads.push(PrThread {
                id,
                path,
                line: int(&thread["endLine"])
                    .or_else(|| int(&thread["startLine"]))
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|line| *line > 0),
                old_side: thread["side"] == "left",
                resolved: thread["resolvedAt"].as_str().is_some(),
                // Origin leaves a thread on the version it was written on.
                outdated: !head.is_empty() && !version.is_empty() && version != head,
                notes: vec![note(comment, "createdAt")],
            });
        }
        let reviews = given
            .iter()
            .map(|review| PrReview {
                note: note(review, "submittedAt"),
                outcome: Some(if review["dismissal"]["dismissedAt"].as_str().is_some() {
                    ReviewOutcome::Dismissed
                } else {
                    match review["verdict"].as_str() {
                        Some("approve") => ReviewOutcome::Approved,
                        Some("request_changes") => ReviewOutcome::ChangesRequested,
                        _ => ReviewOutcome::Commented,
                    }
                }),
                commit: None,
            })
            .collect();
        Ok(PrActivity {
            threads,
            comments,
            reviews,
            truncated: more_notes || more_reviews,
        })
    }

    fn diff(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        commit: Option<&str>,
    ) -> Result<PrDiff> {
        let api = api(&repo.domain)?;
        if let Some(sha) = commit {
            crate::pr_actions::check_sha(sha)?;
            let path = format!("{}/commits/{sha}/files", repo_path(repo)?);
            let (files, more) = every(&api, &path, "files")?;
            let (patch, partial) = patch(&files);
            return Ok(PrDiff {
                patch,
                head: sha.to_owned(),
                partial: partial || more,
                omitted: Vec::new(),
            });
        }
        let head = opt_str(&pull(&api, repo, number)?["head"], "sha");
        let path = format!("{}/files", pull_path(repo, number)?);
        let (files, more) = every(&api, &path, "files")?;
        // The files are of the newest version, so a push meanwhile would pair them with an
        // old head.
        if opt_str(&pull(&api, repo, number)?["head"], "sha") != head {
            return Err(Error::InvalidInput(format!(
                "#{number} got new commits while its diff was read; refresh it"
            )));
        }
        let (patch, partial) = patch(&files);
        Ok(PrDiff {
            patch,
            head,
            partial: partial || more,
            omitted: Vec::new(),
        })
    }

    /// The signed-in account's email.
    fn viewer(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        api(&repo.domain)?;
        email()?
            .filter(|email| !email.is_empty())
            .ok_or_else(|| unsupported("Cursor Origin is not signed in."))
    }

    fn change(&self, _dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        let api = api(&repo.domain)?;
        let path = pull_path(repo, number)?;
        let base = repo_path(repo)?;
        // Neither a merge nor a review names the commit it is for, so it is looked at first.
        let same_head = |found: &Value, head: &str| {
            if found["head"]["sha"] == head {
                Ok(())
            } else {
                Err(Error::InvalidInput(format!(
                    "#{number} has new commits; refresh it first"
                )))
            }
        };
        match action {
            PrAction::Merge { method, head } => {
                let method = match method {
                    MergeMethod::Merge => "merge",
                    MergeMethod::Squash => "squash",
                    _ => return Err(unsupported("Cursor Origin merges or squashes.")),
                };
                let found = pull(&api, repo, number)?;
                same_head(&found, head)?;
                // Origin would merge every open one below with it, which is not shown here.
                if let Some(parent) = int(&found["stack"]["parentPullRequest"]["number"])
                    && state_word(&pull(&api, repo, parent)?) == "OPEN"
                {
                    return Err(unsupported(&format!(
                        "This pull request is stacked on #{parent}. Merge #{parent} first, or \
                         merge the stack on Cursor Origin."
                    )));
                }
                let body = json!({ "mergeMethod": method });
                api.write("POST", &format!("{path}/merge"), Some(body))
            }
            PrAction::Ready => api.write("PATCH", &path, Some(json!({ "draft": false }))),
            PrAction::Draft => api.write("PATCH", &path, Some(json!({ "draft": true }))),
            PrAction::Close => api.write("PATCH", &path, Some(json!({ "state": "closed" }))),
            PrAction::Reopen => api.write("PATCH", &path, Some(json!({ "state": "open" }))),
            PrAction::Approve { head } => {
                same_head(&pull(&api, repo, number)?, head)?;
                let body = json!({ "verdict": "approve", "body": "", "comments": [] });
                api.write("POST", &format!("{path}/reviews"), Some(body))
            }
            PrAction::Comment(body) => {
                filled(body, "comment")?;
                let body = json!({ "body": body });
                api.write("POST", &format!("{path}/comments"), Some(body))
            }
            PrAction::EditComment { id, body, .. } => {
                filled(body, "comment")?;
                let to = format!("{base}/pulls/comments/{}", path_id(id, "comment")?);
                api.write("PATCH", &to, Some(json!({ "body": body })))
            }
            PrAction::SetTitle(title) => {
                filled(title, "title")?;
                api.write("PATCH", &path, Some(json!({ "title": title })))
            }
            PrAction::SetBody(body) => api.write("PATCH", &path, Some(json!({ "body": body }))),
            PrAction::ResolveThread { id, resolved } => {
                let to = format!("{base}/pulls/threads/{}", path_id(id, "conversation")?);
                api.write("PATCH", &to, Some(json!({ "resolved": resolved })))
            }
            _ => cannot(),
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
        if pull(&api, repo, number)?["head"]["sha"] != review.head.as_str() {
            return Err(Error::InvalidInput(format!(
                "#{number} has new commits; refresh it before reviewing"
            )));
        }
        let verdict = match review.verdict {
            Verdict::Approve => "approve",
            Verdict::RequestChanges => "request_changes",
            Verdict::Comment => "comment",
        };
        let comments: Vec<Value> = review.comments.iter().map(review_comment).collect();
        let body = json!({ "verdict": verdict, "body": review.body, "comments": comments });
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
        let body = json!({ "body": body, "threadId": path_id(thread, "conversation")? });
        let path = format!("{}/comments", pull_path(repo, number)?);
        api(&repo.domain)?.write("POST", &path, Some(body))
    }

    fn collaborators(&self, _: &Path, _: &RepoId) -> Result<(Vec<String>, bool)> {
        cannot()
    }

    fn labels(&self, _: &Path, _: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        cannot()
    }

    fn reactions(&self, _: &Path, _: &RepoId, _: u64, _: bool) -> Result<IssueReactions> {
        cannot()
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
        cannot()
    }

    fn issue(&self, _: &Path, _: &RepoId, _: u64) -> Result<IssueDetail> {
        cannot()
    }

    fn change_issue(&self, _: &Path, _: &RepoId, _: u64, _: &IssueAction) -> Result<()> {
        cannot()
    }

    fn create_issue(&self, _: &Path, _: &RepoId, _: &NewIssue) -> Result<IssueInfo> {
        cannot()
    }

    fn issue_choices(&self, _: &Path, _: &RepoId) -> Result<IssueChoices> {
        cannot()
    }
}

#[cfg(test)]
mod tests;
