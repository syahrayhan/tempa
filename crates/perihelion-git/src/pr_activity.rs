//! The conversation of a pull request: every review thread with its state, the comments and the
//! reviews. Unlike [`pr_feedback`](crate::pr_feedback), which picks what to send to an agent,
//! nothing open or resolved is left out.

use std::path::Path;

use serde_json::Value;

use crate::git::absolute;
use crate::pr::{PrHost, json_array, opt_str, parse_json};
use crate::pr_actions::encode;
use crate::pr_detail::{RepoId, ReviewOutcome, read_cli};
use crate::{Error, Result};

/// One comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrNote {
    pub id: String,
    pub author: String,
    pub is_bot: bool,
    /// The author owns, belongs to or collaborates on the repository, or is a bot. Always
    /// false on GitLab, which does not say on the comment.
    pub trusted: bool,
    pub body: String,
    pub url: String,
    /// RFC 3339 time.
    pub at: String,
}

/// A conversation that can be resolved, usually on a line of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrThread {
    pub id: String,
    /// Empty for a GitLab thread that is not on a file.
    pub path: String,
    /// `None` when the line is no longer in the diff.
    pub line: Option<u32>,
    /// The line is in the old version of the file.
    pub old_side: bool,
    pub resolved: bool,
    pub outdated: bool,
    pub notes: Vec<PrNote>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrReview {
    pub note: PrNote,
    pub outcome: Option<ReviewOutcome>,
    /// The commit the review was given on.
    pub commit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrActivity {
    pub threads: Vec<PrThread>,
    pub comments: Vec<PrNote>,
    pub reviews: Vec<PrReview>,
    /// The host has more than was read.
    pub truncated: bool,
}

const QUERY: &str = "query=query($owner: String!, $repo: String!, $number: Int!) { \
  repository(owner: $owner, name: $repo) { pullRequest(number: $number) { \
    reviewThreads(first: 100) { pageInfo { hasNextPage } nodes { \
      id isResolved isOutdated path line diffSide \
      comments(first: 50) { pageInfo { hasNextPage } nodes { id body createdAt url \
        authorAssociation author { __typename login } } } } } \
    reviews(last: 100) { pageInfo { hasPreviousPage } nodes { id state body submittedAt url \
      authorAssociation commit { oid } author { __typename login } } } \
    comments(last: 100) { pageInfo { hasPreviousPage } nodes { id body createdAt url \
      isMinimized authorAssociation author { __typename login } } } \
  } } }";

/// Most pages of 100 GitLab discussions read for one merge request.
const DISCUSSION_PAGES: usize = 5;

pub(crate) fn nodes<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key)
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn more(v: &Value, key: &str) -> bool {
    v.get(key)
        .and_then(|c| c.get("pageInfo"))
        .is_some_and(|p| flag(p, "hasNextPage") || flag(p, "hasPreviousPage"))
}

fn github_note(v: &Value, at: &str) -> PrNote {
    let author = v.get("author");
    let login = author.map(|a| opt_str(a, "login")).unwrap_or_default();
    let is_bot = author.is_some_and(|a| opt_str(a, "__typename") == "Bot");
    PrNote {
        id: opt_str(v, "id"),
        author: if login.is_empty() {
            "ghost".to_string()
        } else {
            login
        },
        is_bot,
        trusted: is_bot
            || matches!(
                opt_str(v, "authorAssociation").as_str(),
                "OWNER" | "MEMBER" | "COLLABORATOR"
            ),
        body: opt_str(v, "body"),
        url: opt_str(v, "url"),
        at: opt_str(v, at),
    }
}

fn parse_github_activity(json: &str) -> Result<PrActivity> {
    let value = parse_json(json)?;
    let pr = value
        .pointer("/data/repository/pullRequest")
        .filter(|pr| !pr.is_null())
        .ok_or_else(|| Error::Parse("no pullRequest in the GraphQL answer".to_string()))?;
    let threads = nodes(pr, "reviewThreads")
        .map(|t| PrThread {
            id: opt_str(t, "id"),
            path: opt_str(t, "path"),
            line: t
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|l| u32::try_from(l).ok()),
            old_side: opt_str(t, "diffSide") == "LEFT",
            resolved: flag(t, "isResolved"),
            outdated: flag(t, "isOutdated"),
            notes: nodes(t, "comments")
                .map(|c| github_note(c, "createdAt"))
                .collect(),
        })
        .collect();
    let comments = nodes(pr, "comments")
        .filter(|c| !flag(c, "isMinimized"))
        .map(|c| github_note(c, "createdAt"))
        .collect();
    let reviews = nodes(pr, "reviews")
        .filter_map(|r| {
            let state = opt_str(r, "state");
            // A comment-only review without a summary just holds its line comments.
            if state == "PENDING" || (state == "COMMENTED" && opt_str(r, "body").trim().is_empty())
            {
                return None;
            }
            Some(PrReview {
                note: github_note(r, "submittedAt"),
                outcome: ReviewOutcome::from_github(&state),
                commit: r
                    .get("commit")
                    .map(|c| opt_str(c, "oid"))
                    .filter(|oid| !oid.is_empty()),
            })
        })
        .collect();
    let truncated = ["reviewThreads", "reviews", "comments"]
        .iter()
        .any(|key| more(pr, key))
        || nodes(pr, "reviewThreads").any(|t| more(t, "comments"));
    Ok(PrActivity {
        threads,
        comments,
        reviews,
        truncated,
    })
}

fn gitlab_note(v: &Value, pr_url: &str) -> PrNote {
    let id = v
        .get("id")
        .and_then(Value::as_u64)
        .map(|id| id.to_string())
        .unwrap_or_default();
    let author = v.get("author");
    let login = author.map(|a| opt_str(a, "username")).unwrap_or_default();
    PrNote {
        url: format!("{pr_url}#note_{id}"),
        id,
        is_bot: author.is_some_and(|a| flag(a, "bot")),
        author: if login.is_empty() {
            "ghost".to_string()
        } else {
            login
        },
        trusted: false,
        body: opt_str(v, "body"),
        at: opt_str(v, "created_at"),
    }
}

/// Sorts GitLab discussions into threads and single comments, leaving out system notes.
fn add_gitlab_discussions(
    activity: &mut PrActivity,
    discussions: &[Value],
    pr_url: &str,
    head: &str,
) {
    for discussion in discussions {
        let notes: Vec<&Value> = discussion
            .get("notes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|n| !flag(n, "system"))
            .collect();
        let Some(first) = notes.first() else {
            continue;
        };
        let position = first.get("position").filter(|p| !p.is_null());
        if position.is_none() && flag(discussion, "individual_note") {
            activity
                .comments
                .extend(notes.iter().map(|n| gitlab_note(n, pr_url)));
            continue;
        }
        let line = |key: &str| {
            position
                .and_then(|p| p.get(key))
                .and_then(Value::as_u64)
                .and_then(|l| u32::try_from(l).ok())
        };
        let new_line = line("new_line");
        let old_side = new_line.is_none() && line("old_line").is_some();
        let path = position
            .map(|p| opt_str(p, if old_side { "old_path" } else { "new_path" }))
            .unwrap_or_default();
        activity.threads.push(PrThread {
            id: opt_str(discussion, "id"),
            path,
            line: new_line.or_else(|| line("old_line")),
            old_side,
            resolved: flag(first, "resolved"),
            outdated: position.is_some_and(|p| {
                let on = opt_str(p, "head_sha");
                !on.is_empty() && on != head
            }),
            notes: notes.iter().map(|n| gitlab_note(n, pr_url)).collect(),
        });
    }
}

/// Reads the conversation of pull request / merge request `number` in `repository` (as
/// [`pr_detail`](crate::pr_detail) reported it).
///
/// Approvals on GitLab are not comments; they are in the detail's reviewers.
///
/// # Errors
/// [`Error::PrNotFound`], or [`Error::InvalidInput`] when the CLI is missing or fails.
pub fn pr_activity(dir: &Path, repository: &RepoId, number: u64) -> Result<PrActivity> {
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repository.host) {
        return forge.activity(&dir, repository, number);
    }
    let read = |program: &str, args: &[&str]| read_cli(&dir, program, args, number);
    let domain = repository.domain.as_str();
    match repository.host {
        PrHost::GitHub => {
            let (owner, name) = repository.path.split_once('/').unwrap_or_default();
            let answer = read(
                "gh",
                &[
                    "api",
                    "--hostname",
                    domain,
                    "graphql",
                    "-f",
                    QUERY,
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("repo={name}"),
                    "-F",
                    &format!("number={number}"),
                ],
            )?;
            parse_github_activity(&answer)
        }
        PrHost::GitLab => {
            let api = |path: &str| read("glab", &["api", "--hostname", domain, path]);
            let base = format!(
                "projects/{}/merge_requests/{number}",
                encode(&repository.path)
            );
            let mr = parse_json(&api(&base)?)?;
            let (url, head) = (opt_str(&mr, "web_url"), opt_str(&mr, "sha"));
            let mut activity = PrActivity::default();
            for page in 1..=DISCUSSION_PAGES {
                let discussions = json_array(&api(&format!(
                    "{base}/discussions?per_page=100&page={page}"
                ))?)?;
                add_gitlab_discussions(&mut activity, &discussions, &url, &head);
                if discussions.len() < 100 {
                    break;
                }
                activity.truncated = page == DISCUSSION_PAGES;
            }
            Ok(activity)
        }
        _ => Err(Error::InvalidInput(
            "not a GitHub or GitLab repository".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_keeps_every_thread_with_its_state() {
        let activity = parse_github_activity(
            r#"{"data":{"repository":{"pullRequest":{
              "reviewThreads":{"pageInfo":{"hasNextPage":false},"nodes":[
                {"id":"T1","isResolved":true,"isOutdated":true,"path":"a.rs","line":null,
                 "diffSide":"LEFT","comments":{"pageInfo":{"hasNextPage":true},"nodes":[
                  {"id":"C1","body":"x","createdAt":"t","url":"u","authorAssociation":"NONE",
                   "author":null}]}}]},
              "reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[
                {"id":"R1","state":"PENDING","body":"mine","author":{"login":"me"}},
                {"id":"R2","state":"COMMENTED","body":"","author":{"login":"a"}},
                {"id":"R3","state":"APPROVED","body":"","submittedAt":"t","commit":{"oid":"abc"},
                 "authorAssociation":"MEMBER","author":{"login":"a"}}]},
              "comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[
                {"id":"I1","body":"hi","isMinimized":false,
                 "author":{"__typename":"Bot","login":"ci"}},
                {"id":"I2","body":"spam","isMinimized":true,"author":{"login":"s"}}]}
            }}}}"#,
        )
        .unwrap();
        let thread = &activity.threads[0];
        assert!(thread.resolved && thread.outdated && thread.old_side);
        assert_eq!(
            (thread.line, thread.notes[0].author.as_str()),
            (None, "ghost")
        );
        assert!(!thread.notes[0].trusted);
        assert_eq!(activity.reviews.len(), 1);
        assert_eq!(activity.reviews[0].commit.as_deref(), Some("abc"));
        assert_eq!(activity.reviews[0].outcome, Some(ReviewOutcome::Approved));
        assert_eq!(activity.comments.len(), 1);
        assert!(activity.comments[0].is_bot && activity.comments[0].trusted);
        assert!(activity.truncated);
    }

    #[test]
    fn gitlab_discussions_split_into_threads_and_comments() {
        let discussions = json_array(
            r#"[
              {"id":"sys","individual_note":true,"notes":[{"id":1,"system":true,"body":"added"}]},
              {"id":"one","individual_note":true,"notes":[
                {"id":2,"body":"hello","author":{"username":"a"},"created_at":"t"}]},
              {"id":"line","individual_note":false,"notes":[
                {"id":3,"body":"here","resolved":true,"author":null,
                 "position":{"new_path":"b.rs","old_path":"a.rs","new_line":null,"old_line":4,
                             "head_sha":"old"}}]},
              {"id":"general","individual_note":false,"notes":[
                {"id":4,"body":"discuss","resolved":false,"author":{"username":"a"}}]}
            ]"#,
        )
        .unwrap();
        let mut activity = PrActivity::default();
        add_gitlab_discussions(
            &mut activity,
            &discussions,
            "https://g/o/r/-/merge_requests/1",
            "new",
        );
        assert_eq!(activity.comments.len(), 1);
        assert_eq!(
            activity.comments[0].url,
            "https://g/o/r/-/merge_requests/1#note_2"
        );
        let line = &activity.threads[0];
        assert_eq!((line.path.as_str(), line.line), ("a.rs", Some(4)));
        assert!(line.old_side && line.resolved && line.outdated);
        assert_eq!(line.notes[0].author, "ghost");
        assert_eq!(activity.threads[1].path, "");
        assert!(!activity.threads[1].outdated);
    }
}
