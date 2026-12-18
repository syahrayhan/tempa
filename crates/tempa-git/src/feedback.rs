//! Review feedback on a GitHub pull request: unresolved inline review threads, review
//! summaries and conversation comments, read through `gh api graphql` so they can go to the
//! agent that owns the branch.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::git::{NETWORK_TIMEOUT, absolute};
use crate::pr::{PrHost, cli_failed, detect_pr_host, parse_json, run_cli_with_timeout};
use crate::{Error, Result};

/// Where a piece of feedback sits on the pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedbackKind {
    /// An unresolved review thread on a line of a file; the body holds the whole thread.
    Inline {
        path: String,
        /// Line in the new version of the file, when GitHub still knows it.
        line: Option<u64>,
    },
    /// The summary of a review, with its state (`CHANGES_REQUESTED`, `COMMENTED`, ...).
    Review { state: String },
    /// A comment in the pull request's conversation.
    Comment,
}

/// One piece of review feedback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackItem {
    /// Stable id: the node id of the thread's latest comment, the review or the comment, so
    /// a new reply in a thread reads as new feedback.
    pub id: String,
    pub kind: FeedbackKind,
    /// Login of the author (of the thread's first comment for inline threads).
    pub author: String,
    /// Whether the author is a bot account.
    pub is_bot: bool,
    /// Whether the author owns the repository, belongs to its organization or collaborates
    /// on it (or is a bot, which only the owner can install).
    pub trusted: bool,
    /// The text; an inline thread lists each comment as `author: text`.
    pub body: String,
    /// Web URL of the comment, review or thread.
    pub url: String,
    /// RFC 3339 time of the latest comment.
    pub created_at: String,
}

impl FeedbackItem {
    /// `path:line` for inline feedback, else empty.
    pub fn location(&self) -> String {
        match &self.kind {
            FeedbackKind::Inline {
                path,
                line: Some(line),
            } => format!("{path}:{line}"),
            FeedbackKind::Inline { path, line: None } => path.clone(),
            _ => String::new(),
        }
    }
}

const QUERY: &str = "query($owner: String!, $repo: String!, $number: Int!) { \
  repository(owner: $owner, name: $repo) { pullRequest(number: $number) { \
    reviewThreads(first: 100) { nodes { isResolved isOutdated path line \
      comments(first: 30) { nodes { id body createdAt url authorAssociation \
        author { __typename login } } } } } \
    reviews(last: 50) { nodes { id state body submittedAt url authorAssociation \
      author { __typename login } } } \
    comments(last: 50) { nodes { id body createdAt url authorAssociation \
      author { __typename login } } } \
  } } }";

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn nodes<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key)
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// `(login, is_bot, trusted)` of a comment, review or thread comment.
fn author(v: &Value) -> (String, bool, bool) {
    let author = v.get("author");
    let login = author
        .map(|a| text(a, "login"))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "ghost".to_string());
    let is_bot = author.is_some_and(|a| text(a, "__typename") == "Bot");
    let trusted = is_bot
        || matches!(
            text(v, "authorAssociation").as_str(),
            "OWNER" | "MEMBER" | "COLLABORATOR"
        );
    (login, is_bot, trusted)
}

/// Parses the answer of the review feedback GraphQL query: unresolved, current review
/// threads, reviews with a summary or a change request, and non-empty conversation
/// comments, oldest first.
pub fn parse_github_feedback(json: &str) -> Result<Vec<FeedbackItem>> {
    let value = parse_json(json)?;
    let pr = value
        .pointer("/data/repository/pullRequest")
        .filter(|pr| !pr.is_null())
        .ok_or_else(|| Error::Parse("no pullRequest in the GraphQL answer".to_string()))?;
    let mut items = Vec::new();
    for thread in nodes(pr, "reviewThreads") {
        let flag = |k: &str| thread.get(k).and_then(Value::as_bool).unwrap_or(false);
        if flag("isResolved") || flag("isOutdated") {
            continue;
        }
        let comments: Vec<&Value> = nodes(thread, "comments").collect();
        let (Some(first), Some(last)) = (comments.first(), comments.last()) else {
            continue;
        };
        let (login, is_bot, trusted) = author(first);
        let body = comments
            .iter()
            .map(|c| format!("{}: {}", author(c).0, text(c, "body").trim()))
            .collect::<Vec<_>>()
            .join("\n");
        items.push(FeedbackItem {
            id: text(last, "id"),
            kind: FeedbackKind::Inline {
                path: text(thread, "path"),
                line: thread.get("line").and_then(Value::as_u64),
            },
            author: login,
            is_bot,
            trusted,
            body,
            url: text(first, "url"),
            created_at: text(last, "createdAt"),
        });
    }
    for review in nodes(pr, "reviews") {
        let state = text(review, "state");
        let body = text(review, "body").trim().to_string();
        if body.is_empty() && state != "CHANGES_REQUESTED" {
            continue;
        }
        if state == "PENDING" || state == "DISMISSED" {
            continue;
        }
        let (login, is_bot, trusted) = author(review);
        items.push(FeedbackItem {
            id: text(review, "id"),
            kind: FeedbackKind::Review { state },
            author: login,
            is_bot,
            trusted,
            body,
            url: text(review, "url"),
            created_at: text(review, "submittedAt"),
        });
    }
    for comment in nodes(pr, "comments") {
        let body = text(comment, "body").trim().to_string();
        if body.is_empty() {
            continue;
        }
        let (login, is_bot, trusted) = author(comment);
        items.push(FeedbackItem {
            id: text(comment, "id"),
            kind: FeedbackKind::Comment,
            author: login,
            is_bot,
            trusted,
            body,
            url: text(comment, "url"),
            created_at: text(comment, "createdAt"),
        });
    }
    items.retain(|item| !item.id.is_empty());
    items.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(items)
}

/// Review feedback on pull request `number` of the repository in `dir` (GitHub only; empty
/// for other hosts or without `gh`).
pub fn pr_feedback(dir: &Path, number: u64) -> Result<Vec<FeedbackItem>> {
    let dir = absolute(dir)?;
    if detect_pr_host(&dir) != PrHost::GitHub {
        return Ok(Vec::new());
    }
    // `gh` fills `{owner}` and `{repo}` from the repository in `dir`.
    let args: Vec<String> = vec![
        "api".into(),
        "graphql".into(),
        "-F".into(),
        "owner={owner}".into(),
        "-F".into(),
        "repo={repo}".into(),
        "-F".into(),
        format!("number={number}"),
        "-f".into(),
        format!("query={QUERY}"),
    ];
    let Some(out) = run_cli_with_timeout(&dir, "gh", &args, NETWORK_TIMEOUT)? else {
        return Ok(Vec::new());
    };
    if out.code != Some(0) {
        return Err(cli_failed("gh", "api graphql", &out));
    }
    parse_github_feedback(&out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"data":{"repository":{"pullRequest":{
      "reviewThreads":{"nodes":[
        {"isResolved":false,"isOutdated":false,"path":"src/a.rs","line":12,"comments":{"nodes":[
          {"id":"C1","body":"Rename this","createdAt":"2026-12-18T01:00:00Z","url":"https://x/c1",
           "authorAssociation":"OWNER","author":{"__typename":"User","login":"ray"}},
          {"id":"C2","body":"done?","createdAt":"2026-12-18T03:00:00Z","url":"https://x/c2",
           "authorAssociation":"OWNER","author":{"__typename":"User","login":"ray"}}]}},
        {"isResolved":true,"isOutdated":false,"path":"src/b.rs","line":1,"comments":{"nodes":[
          {"id":"C3","body":"old","createdAt":"2026-12-18T00:00:00Z","url":"u",
           "authorAssociation":"OWNER","author":{"__typename":"User","login":"ray"}}]}},
        {"isResolved":false,"isOutdated":true,"path":"src/c.rs","line":null,"comments":{"nodes":[
          {"id":"C4","body":"gone","createdAt":"2026-12-18T00:00:00Z","url":"u",
           "authorAssociation":"OWNER","author":{"__typename":"User","login":"ray"}}]}}]},
      "reviews":{"nodes":[
        {"id":"R1","state":"CHANGES_REQUESTED","body":"","submittedAt":"2026-12-18T02:00:00Z",
         "url":"https://x/r1","authorAssociation":"MEMBER","author":{"__typename":"User","login":"dev"}},
        {"id":"R2","state":"COMMENTED","body":"","submittedAt":"2026-12-18T02:00:00Z","url":"u",
         "authorAssociation":"MEMBER","author":{"__typename":"User","login":"dev"}},
        {"id":"R3","state":"COMMENTED","body":"Looks risky","submittedAt":"2026-12-18T00:30:00Z",
         "url":"u","authorAssociation":"NONE","author":{"__typename":"User","login":"stranger"}}]},
      "comments":{"nodes":[
        {"id":"I1","body":"Please add a test","createdAt":"2026-12-18T00:10:00Z","url":"u",
         "authorAssociation":"NONE","author":{"__typename":"Bot","login":"reviewbot"}},
        {"id":"I2","body":"  ","createdAt":"2026-12-18T00:20:00Z","url":"u",
         "authorAssociation":"OWNER","author":null}]}
    }}}}"#;

    #[test]
    fn keeps_open_threads_reviews_and_comments_in_order() {
        let items = parse_github_feedback(ANSWER).unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["I1", "R3", "R1", "C2"]);

        let thread = &items[3];
        assert_eq!(thread.location(), "src/a.rs:12");
        assert_eq!(thread.body, "ray: Rename this\nray: done?");
        assert_eq!(thread.url, "https://x/c1");
        assert!(thread.trusted);

        assert!(items[0].is_bot && items[0].trusted);
        assert!(!items[1].trusted, "an outside reviewer isn't trusted");
        assert_eq!(
            items[2].kind,
            FeedbackKind::Review {
                state: "CHANGES_REQUESTED".into()
            }
        );
        assert_eq!(items[2].location(), "");
    }

    #[test]
    fn rejects_answers_without_a_pull_request() {
        assert!(parse_github_feedback(r#"{"data":{"repository":{"pullRequest":null}}}"#).is_err());
        assert!(parse_github_feedback("nope").is_err());
    }
}
