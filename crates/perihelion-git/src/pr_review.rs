//! Reviews and replies: a review with its line comments, a reply to a conversation, and who and
//! what can be picked for a pull request. Typed text travels on stdin, never as an argument.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::absolute;
use crate::patch::{DiffLineKind, Hunk, parse_patch};
use crate::pr::{PrHost, json_array, opt_str, parse_json};
use crate::pr_actions::{
    CliCall, PrAction, check_sha, check_thread, encode, run_call, run_pr_change, thread_id,
};
use crate::pr_detail::{PrLabel, RepoId, read_cli};
use crate::{Error, Result};

/// A line comment that waits to be sent with a review.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftComment {
    /// Tells drafts apart on this machine.
    pub id: u64,
    pub path: String,
    /// The name before a rename.
    pub old_path: Option<String>,
    /// The last commented line.
    pub line: u32,
    /// `line` is in the old version of the file.
    pub old_side: bool,
    /// The first line of a range.
    pub start_line: Option<u32>,
    pub start_old_side: bool,
    /// The number `line` has in the other version, for an unchanged line. GitLab needs both.
    pub other_line: Option<u32>,
    pub body: String,
    /// The head commit of the diff these line numbers are of.
    pub head: String,
    /// The commented rows as the diff had them, marker first, to find them in a newer one.
    pub quoted: Vec<String>,
    /// The rows of the same hunk before and after them, `CONTEXT` at most.
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// The numbers all these rows, theirs in the middle, have in the old version.
    pub old_lines: Vec<Option<u32>>,
    /// The rows were found once in their file's diff, so they can be told from any other.
    pub alone: bool,
    /// The line it was written on, when it follows that line elsewhere.
    pub moved_from: Option<u32>,
}

impl DraftComment {
    /// `Moved from line 20 to 24`, for a comment that followed its line.
    pub fn moved_note(&self) -> Option<String> {
        let was = self.moved_from?;
        Some(format!("Moved from line {was} to {}", self.line))
    }

    /// `src/lib.rs:12`, or `src/lib.rs:4-7` for a range.
    pub fn place(&self) -> String {
        match self.start_line {
            Some(start) => format!("{}:{start}-{}", self.path, self.line),
            None => format!("{}:{}", self.path, self.line),
        }
    }
}

/// One row of a diff: its hunk, its number in each version and its text, marker first.
struct Row {
    hunk: usize,
    old: Option<u32>,
    new: Option<u32>,
    text: String,
}

impl Row {
    fn number(&self, old_side: bool) -> Option<u32> {
        if old_side { self.old } else { self.new }
    }
}

fn rows(hunks: &[Hunk]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (index, hunk) in hunks.iter().enumerate() {
        let (mut old, mut new) = (hunk.old_start, hunk.new_start);
        for line in &hunk.lines {
            let in_old = line.kind != DiffLineKind::Add;
            let in_new = line.kind != DiffLineKind::Remove;
            let marker = match line.kind {
                DiffLineKind::Context => ' ',
                DiffLineKind::Add => '+',
                DiffLineKind::Remove => '-',
            };
            rows.push(Row {
                hunk: index,
                old: in_old.then_some(old),
                new: in_new.then_some(new),
                text: format!("{marker}{}", line.text),
            });
            old += u32::from(in_old);
            new += u32::from(in_new);
        }
    }
    rows
}

/// Where a comment on the lines from `start` to `end` of a file goes, each a line number with
/// `true` for the old version. `None` unless both are lines of one hunk.
pub fn line_draft(hunks: &[Hunk], start: (bool, u32), end: (bool, u32)) -> Option<DraftComment> {
    let rows = rows(hunks);
    let find = |(old_side, line): (bool, u32)| {
        rows.iter()
            .position(|row| row.number(old_side) == Some(line))
    };
    let (a, b) = (find(start)?, find(end)?);
    let ((first_at, first), (last_at, last)) = if a <= b {
        ((a, start), (b, end))
    } else {
        ((b, end), (a, start))
    };
    if rows[first_at].hunk != rows[last_at].hunk {
        return None;
    }
    let (old_side, line) = last;
    let other_line = rows[last_at].number(!old_side);
    let range = first_at != last_at;
    let quoted: Vec<String> = rows[first_at..=last_at]
        .iter()
        .map(|row| row.text.clone())
        .collect();
    let hunk = rows[first_at].hunk;
    let near = |from: usize, to: usize| rows[from..to].iter().filter(move |row| row.hunk == hunk);
    let (from, to) = (
        first_at.saturating_sub(CONTEXT),
        rows.len().min(last_at + 1 + CONTEXT),
    );
    let texts = |from, to| near(from, to).map(|row| row.text.clone()).collect();
    Some(DraftComment {
        line,
        old_side,
        start_line: range.then_some(first.1),
        start_old_side: range && first.0,
        other_line,
        before: texts(from, first_at),
        after: texts(last_at + 1, to),
        old_lines: near(from, to).map(|row| row.old).collect(),
        alone: found(&rows, &quoted).len() == 1,
        quoted,
        ..DraftComment::default()
    })
}

/// How many lines a comment may have travelled and still be taken to be on the same ones.
const NEAR: u32 = 50;
/// How many rows on each side of a comment are kept to tell its place by.
const CONTEXT: usize = 10;

/// A row's text without its marker.
fn text(row: &str) -> &str {
    row.get(1..).unwrap_or_default()
}

fn blank(row: &str) -> bool {
    text(row).trim().is_empty()
}

/// Where the rows of one hunk read as `quoted` does, markers aside.
fn found(rows: &[Row], quoted: &[String]) -> Vec<usize> {
    rows.windows(quoted.len().max(1))
        .enumerate()
        .filter(|(_, window)| {
            window[0].hunk == window[window.len() - 1].hunk
                && window.len() == quoted.len()
                && window
                    .iter()
                    .zip(quoted)
                    .all(|(row, quoted)| text(&row.text) == text(quoted))
        })
        .map(|(at, _)| at)
        .collect()
}

/// Whether the rows around the one at `first` are all those `draft` had, with the numbers they
/// had in the old version: lines like `return None;` and `}` stand in many places, and so do the
/// lines next to them, but new commits do not renumber the old version. A base that changed too
/// may, and then nobody can tell. A side with nothing but blank rows tells nothing, unless the
/// hunk ended there and the other side does.
///
/// shortcut: a base that lost one of two equal functions while the other gained the commented
/// lines looks the same, keep the merge base with the draft when that happens to someone.
fn same_place(rows: &[Row], first: usize, draft: &DraftComment) -> bool {
    let Some(from) = first.checked_sub(draft.before.len()) else {
        return false;
    };
    let was = || (draft.before.iter().chain(&draft.quoted)).chain(&draft.after);
    let Some(now) = rows.get(from..from + was().count()) else {
        return false;
    };
    let says = |side: &[String]| side.iter().any(|row| !blank(row));
    let unknown = |side: &[String]| side.len() == CONTEXT && !says(side);
    (says(&draft.before) || says(&draft.after))
        && !unknown(&draft.before)
        && !unknown(&draft.after)
        && now.iter().all(|row| row.hunk == rows[first].hunk)
        && now
            .iter()
            .map(|row| text(&row.text))
            .eq(was().map(|row| text(row)))
        && now
            .iter()
            .map(|row| row.old)
            .eq(draft.old_lines.iter().copied())
}

/// `draft` in a newer diff of its file, when it cannot be on another line: rows that were alone
/// in the old diff, found once, near where they were and in the same place of the old version.
/// Blank rows alone tell nothing.
fn moved_draft(hunks: &[Hunk], draft: &DraftComment) -> Option<DraftComment> {
    if !draft.alone || draft.quoted.iter().all(|row| blank(row)) {
        return None;
    }
    let start_old = match draft.start_line {
        Some(_) => draft.start_old_side,
        None => draft.old_side,
    };
    let rows = rows(hunks);
    let [first] = found(&rows, &draft.quoted)[..] else {
        return None;
    };
    let last = first + draft.quoted.len() - 1;
    let line = rows[last].number(draft.old_side)?;
    let same_markers = rows[first..=last]
        .iter()
        .zip(&draft.quoted)
        .all(|(row, quoted)| row.text == *quoted);
    if !same_markers || line.abs_diff(draft.line) > NEAR || !same_place(&rows, first, draft) {
        return None;
    }
    let start = rows[first].number(start_old)?;
    let at = line_draft(hunks, (start_old, start), (draft.old_side, line))?;
    let was = draft.moved_from.unwrap_or(draft.line);
    Some(DraftComment {
        id: draft.id,
        path: draft.path.clone(),
        body: draft.body.clone(),
        moved_from: Some(was).filter(|was| *was != line),
        ..at
    })
}

/// The comments of `drafts` that the diff `patch` of commit `head` still has a sure place for,
/// moved there. The others are left out. Blocking for a big patch.
pub fn moved_drafts(patch: &str, drafts: &[DraftComment], head: &str) -> Vec<DraftComment> {
    let files = parse_patch(patch);
    drafts
        .iter()
        .filter_map(|draft| {
            let file = files.iter().find(|file| file.path == draft.path)?;
            Some(DraftComment {
                old_path: file.old_path.clone(),
                head: head.to_string(),
                ..moved_draft(&file.hunks, draft)?
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verdict {
    #[default]
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Clone, Debug)]
pub struct ReviewSubmission {
    pub verdict: Verdict,
    pub body: String,
    pub comments: Vec<DraftComment>,
    /// The commit the reader saw and the line comments were written on.
    pub head: String,
}

/// A part of a review the host has, told as soon as it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posted {
    /// The line comment with this id.
    Comment(u64),
    Summary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewError {
    pub message: String,
    /// No clear answer came back, so the host may have taken what was sent.
    pub unsure: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewResult {
    /// Line comments the host has now.
    pub posted: Vec<u64>,
    /// The host has the summary now.
    pub body_posted: bool,
    /// Why the rest, verdict included, was not submitted.
    pub error: Option<ReviewError>,
}

fn failure(error: Error) -> ReviewError {
    let unsure = error.unsure();
    let message = match error {
        Error::InvalidInput(message) => message,
        other => other.to_string(),
    };
    ReviewError { message, unsure }
}

fn invalid(message: &str) -> Error {
    Error::InvalidInput(message.to_string())
}

fn side(old: bool) -> &'static str {
    if old { "LEFT" } else { "RIGHT" }
}

/// GitHub takes a review and its comments as one request.
fn github_review(repo: &RepoId, number: u64, review: &ReviewSubmission) -> CliCall {
    let comments: Vec<Value> = review
        .comments
        .iter()
        .map(|c| {
            let mut comment = json!({
                "path": c.path, "line": c.line, "side": side(c.old_side), "body": c.body,
            });
            if let Some(start) = c.start_line {
                comment["start_line"] = json!(start);
                comment["start_side"] = json!(side(c.start_old_side));
            }
            comment
        })
        .collect();
    let event = match review.verdict {
        Verdict::Comment => "COMMENT",
        Verdict::Approve => "APPROVE",
        Verdict::RequestChanges => "REQUEST_CHANGES",
    };
    let path = format!("repos/{}/pulls/{number}/reviews", repo.path);
    let body = json!({
        "commit_id": review.head, "event": event, "body": review.body, "comments": comments,
    });
    CliCall::api(repo, "POST", &path, Some(body))
}

/// The position GitLab wants for one line. A range goes to its last line and says so.
fn gitlab_discussion(repo: &RepoId, number: u64, comment: &DraftComment, refs: &Value) -> CliCall {
    let mut position = json!({
        "position_type": "text",
        "base_sha": opt_str(refs, "base_sha"),
        "start_sha": opt_str(refs, "start_sha"),
        "head_sha": opt_str(refs, "head_sha"),
        "old_path": comment.old_path.as_ref().unwrap_or(&comment.path),
        "new_path": comment.path,
    });
    let (mine, other) = if comment.old_side {
        ("old_line", "new_line")
    } else {
        ("new_line", "old_line")
    };
    position[mine] = json!(comment.line);
    if let Some(line) = comment.other_line {
        position[other] = json!(line);
    }
    let body = match comment.start_line {
        Some(start) => format!("Lines {start} to {}:\n\n{}", comment.line, comment.body),
        None => comment.body.clone(),
    };
    let path = format!(
        "projects/{}/merge_requests/{number}/discussions",
        encode(&repo.path)
    );
    CliCall::api(
        repo,
        "POST",
        &path,
        Some(json!({ "body": body, "position": position })),
    )
}

/// GitLab has no review: line comments go one by one, then the summary, then the approval. The
/// first refusal stops the rest.
fn submit_gitlab(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    review: &ReviewSubmission,
    result: &mut ReviewResult,
    posted: &mut dyn FnMut(Posted),
) -> Result<()> {
    if review.verdict == Verdict::RequestChanges {
        return Err(invalid("GitLab has no request for changes"));
    }
    let base = format!("projects/{}/merge_requests/{number}", encode(&repo.path));
    let args = ["api", "--hostname", &repo.domain, &base];
    let mr = parse_json(&read_cli(dir, "glab", &args, number)?)?;
    if opt_str(&mr, "sha") != review.head {
        return Err(invalid(&format!(
            "!{number} has new commits; load them before you submit"
        )));
    }
    let refs = mr.get("diff_refs").cloned().unwrap_or_default();
    for comment in &review.comments {
        run_call(dir, &gitlab_discussion(repo, number, comment, &refs))?;
        result.posted.push(comment.id);
        posted(Posted::Comment(comment.id));
    }
    if !review.body.trim().is_empty() {
        let note = json!({ "body": review.body });
        run_call(
            dir,
            &CliCall::api(repo, "POST", &format!("{base}/notes"), Some(note)),
        )?;
        result.body_posted = true;
        posted(Posted::Summary);
    }
    if review.verdict == Verdict::Approve {
        let head = review.head.clone();
        run_pr_change(dir, repo, number, &PrAction::Approve { head })?;
    }
    Ok(())
}

fn submit_github(dir: &Path, repo: &RepoId, number: u64, review: &ReviewSubmission) -> Result<()> {
    // GitHub takes an approval of an older commit, so the head is compared here.
    if review.verdict == Verdict::Approve {
        let live = crate::pr_actions::read_live(dir, repo, number)?;
        if opt_str(&live, "headRefOid") != review.head {
            return Err(invalid(&format!(
                "#{number} has new commits; load them before you approve"
            )));
        }
    }
    run_call(dir, &github_review(repo, number, review))?;
    Ok(())
}

/// Submits `review` of pull request `number`. Nothing is retried: what did not get through is
/// in the answer. GitLab takes the parts one by one, and `posted` hears of each as it lands.
///
/// # Errors
/// [`Error::InvalidInput`] when nothing was sent because the input or repository is unusable.
pub fn submit_review(
    dir: &Path,
    repository: &RepoId,
    number: u64,
    review: &ReviewSubmission,
    posted: &mut dyn FnMut(Posted),
) -> Result<ReviewResult> {
    let dir = absolute(dir)?;
    check_sha(&review.head)?;
    let empty = review.body.trim().is_empty() && review.comments.is_empty();
    if empty && review.verdict != Verdict::Approve {
        return Err(invalid("the review is empty"));
    }
    let mut result = ReviewResult::default();
    if let Some(forge) = crate::forge::forge(repository.host) {
        match forge.review(&dir, repository, number, review) {
            Ok(()) => {
                result.posted = review.comments.iter().map(|c| c.id).collect();
                result.body_posted = true;
            }
            Err(error) => result.error = Some(failure(error)),
        }
        return Ok(result);
    }
    let sent = match repository.host {
        PrHost::GitHub => submit_github(&dir, repository, number, review).map(|()| {
            result.posted = review.comments.iter().map(|c| c.id).collect();
            result.body_posted = true;
        }),
        PrHost::GitLab => submit_gitlab(&dir, repository, number, review, &mut result, posted),
        _ => Err(invalid("not a GitHub or GitLab repository")),
    };
    result.error = sent.err().map(failure);
    Ok(result)
}

const REPLY: &str = "mutation($id: ID!, $body: String!) { addPullRequestReviewThreadReply(\
    input: {pullRequestReviewThreadId: $id, body: $body}) { comment { id } } }";

fn reply_command(repo: &RepoId, number: u64, thread: &str, body: &str) -> Result<CliCall> {
    if body.trim().is_empty() {
        return Err(invalid("empty reply"));
    }
    let id = thread_id(thread)?;
    match repo.host {
        PrHost::GitHub => {
            let request = json!({ "query": REPLY, "variables": { "id": id, "body": body } });
            Ok(CliCall::api(repo, "POST", "graphql", Some(request)))
        }
        PrHost::GitLab => {
            let path = format!(
                "projects/{}/merge_requests/{number}/discussions/{id}/notes",
                encode(&repo.path)
            );
            Ok(CliCall::api(
                repo,
                "POST",
                &path,
                Some(json!({ "body": body })),
            ))
        }
        _ => Err(invalid("not a GitHub or GitLab repository")),
    }
}

/// Replies to conversation `thread` of pull request `number`. Never retried.
///
/// # Errors
/// [`Error::InvalidInput`] when the thread is not this pull request's or the host refuses.
pub fn reply_to_thread(
    dir: &Path,
    repository: &RepoId,
    number: u64,
    thread: &str,
    body: &str,
) -> Result<()> {
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repository.host) {
        return forge.reply(&dir, repository, number, thread, body);
    }
    let call = reply_command(repository, number, thread, body)?;
    // GitLab's path already names the merge request.
    if repository.host == PrHost::GitHub {
        check_thread(&dir, repository, number, thread)?;
    }
    run_call(&dir, &call)?;
    Ok(())
}

/// Refuses a review thread that is not of pull request `number`, which resolving would
/// change just the same. GitLab's path names the merge request itself.
pub fn check_review_thread(dir: &Path, repository: &RepoId, number: u64, id: &str) -> Result<()> {
    if repository.host != PrHost::GitHub {
        return Ok(());
    }
    check_thread(&absolute(dir)?, repository, number, thread_id(id)?)
}

/// The first 100 of a repository's `list`, and whether that may not be all of them.
fn first_page(dir: &Path, repo: &RepoId, github: &str, gitlab: &str) -> Result<(Vec<Value>, bool)> {
    let dir = absolute(dir)?;
    let (program, path) = match repo.host {
        PrHost::GitHub => ("gh", format!("repos/{}/{github}?per_page=100", repo.path)),
        PrHost::GitLab => (
            "glab",
            format!("projects/{}/{gitlab}?per_page=100", encode(&repo.path)),
        ),
        _ => return Err(invalid("not a GitHub or GitLab repository")),
    };
    let args = ["api", "--hostname", &repo.domain, &path];
    let items = json_array(&read_cli(&dir, program, &args, 0)?)?;
    let more = items.len() >= 100;
    Ok((items, more))
}

/// Who can be asked for a review, and whether there may be more.
///
/// # Errors
/// [`Error::InvalidInput`] when the CLI is missing or the host refuses.
pub fn pr_collaborators(dir: &Path, repository: &RepoId) -> Result<(Vec<String>, bool)> {
    if let Some(forge) = crate::forge::forge(repository.host) {
        return forge.collaborators(&absolute(dir)?, repository);
    }
    let (items, more) = first_page(dir, repository, "collaborators", "members/all")?;
    let key = if repository.host == PrHost::GitHub {
        "login"
    } else {
        "username"
    };
    let logins = items
        .iter()
        .map(|user| opt_str(user, key))
        .filter(|login| !login.is_empty())
        .collect();
    Ok((logins, more))
}

/// The repository's labels, and whether there may be more.
///
/// # Errors
/// [`Error::InvalidInput`] when the CLI is missing or the host refuses.
pub fn pr_labels(dir: &Path, repository: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
    if let Some(forge) = crate::forge::forge(repository.host) {
        return forge.labels(&absolute(dir)?, repository);
    }
    let (items, more) = first_page(dir, repository, "labels", "labels")?;
    let labels = items
        .iter()
        .map(|label| PrLabel {
            name: opt_str(label, "name"),
            color: Some(opt_str(label, "color").trim_start_matches('#').to_string())
                .filter(|color| !color.is_empty()),
        })
        .filter(|label| !label.name.is_empty())
        .collect();
    Ok((labels, more))
}

#[cfg(test)]
mod tests;
