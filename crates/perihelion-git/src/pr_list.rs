//! What a row of the pull request list shows and is filtered by, read in one call per
//! repository, and who the signed-in account is.

use std::path::Path;

use serde_json::Value;

use crate::git::absolute;
use crate::pr::{
    cli_failed, github_pr_from_value, gitlab_mr_from_value, json_array, opt_str, parse_json,
    run_cli, str_field,
};
use crate::pr_detail::{ChecksState, RepoId, ReviewDecision, checks_state, github_checks};
use crate::{Error, PrHost, PullRequestInfo, Result};

/// A listed pull request or merge request. GitLab's list says nothing about reviews,
/// checks or size, so those stay empty there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRow {
    pub info: PullRequestInfo,
    /// Login of who opened it.
    pub author: String,
    /// `(name, hex colour without #)`; the colour is empty where the host sends none.
    pub labels: Vec<(String, String)>,
    pub review: Option<ReviewDecision>,
    pub checks: Option<ChecksState>,
    pub conflicting: bool,
    /// Logins and team slugs asked to review.
    pub review_requests: Vec<String>,
    /// RFC 3339, empty when the host did not say.
    pub created_at: String,
    pub updated_at: String,
    pub additions: u64,
    pub deletions: u64,
}

const GITHUB_FIELDS: &str = "number,title,url,state,isDraft,headRefName,baseRefName,headRefOid,\
    author,labels,reviewDecision,reviewRequests,statusCheckRollup,mergeable,createdAt,updatedAt,\
    additions,deletions";

fn login(v: Option<&Value>) -> String {
    let Some(v) = v else { return String::new() };
    ["login", "username", "slug", "name"]
        .iter()
        .map(|key| opt_str(v, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn list(v: &Value, key: &str) -> Vec<Value> {
    v.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn count(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn github_row(v: &Value) -> Result<PrRow> {
    Ok(PrRow {
        info: github_pr_from_value(v)?,
        author: login(v.get("author")),
        labels: list(v, "labels")
            .iter()
            .map(|label| (opt_str(label, "name"), opt_str(label, "color")))
            .collect(),
        review: match opt_str(v, "reviewDecision").as_str() {
            "APPROVED" => Some(ReviewDecision::Approved),
            "CHANGES_REQUESTED" => Some(ReviewDecision::ChangesRequested),
            "REVIEW_REQUIRED" => Some(ReviewDecision::ReviewRequired),
            _ => None,
        },
        checks: checks_state(&github_checks(v, &Default::default())),
        conflicting: opt_str(v, "mergeable") == "CONFLICTING",
        review_requests: list(v, "reviewRequests")
            .iter()
            .map(|who| login(Some(who)))
            .collect(),
        created_at: opt_str(v, "createdAt"),
        updated_at: opt_str(v, "updatedAt"),
        additions: count(v, "additions"),
        deletions: count(v, "deletions"),
    })
}

fn gitlab_row(v: &Value) -> Result<PrRow> {
    Ok(PrRow {
        info: gitlab_mr_from_value(v)?,
        author: login(v.get("author")),
        labels: list(v, "labels")
            .iter()
            .filter_map(Value::as_str)
            .map(|name| (name.to_string(), String::new()))
            .collect(),
        review: None,
        checks: None,
        conflicting: v.get("has_conflicts").and_then(Value::as_bool) == Some(true),
        review_requests: list(v, "reviewers")
            .iter()
            .map(|who| login(Some(who)))
            .collect(),
        created_at: opt_str(v, "created_at"),
        updated_at: opt_str(v, "updated_at"),
        additions: 0,
        deletions: 0,
    })
}

/// Pull requests of `repo` in `state` (`open`, `closed`, `merged` or `all`), at most `limit`,
/// narrowed to what the host matches for `query`.
///
/// # Errors
/// When the CLI is missing, not signed in or refuses.
pub fn list_pr_rows(
    dir: &Path,
    repo: &RepoId,
    state: &str,
    query: &str,
    limit: usize,
    recently_updated: bool,
) -> Result<Vec<PrRow>> {
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repo.host) {
        return forge.rows(&dir, repo, state, query, limit);
    }
    let github = repo.host == PrHost::GitHub;
    let (program, args) =
        crate::pr::list_args(repo, state, query, limit, recently_updated, GITHUB_FIELDS);
    let out = run_cli(&dir, program, &args)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, &args[..2].join(" "), &out));
    }
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let parse = if github { github_row } else { gitlab_row };
    json_array(&out.stdout)?.iter().map(parse).collect()
}

/// Who the host's CLI acts as for `repo`; the same for all with its
/// [`gh_account_key`](crate::gh_account_key).
///
/// # Errors
/// As [`list_pr_rows`].
pub fn viewer_login(dir: &Path, repo: &RepoId) -> Result<String> {
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repo.host) {
        return forge.viewer(&dir, repo);
    }
    let (program, key) = if repo.host == PrHost::GitHub {
        ("gh", "login")
    } else {
        ("glab", "username")
    };
    let _acting = (repo.host == PrHost::GitHub).then(|| crate::gh_auth::acting_on(repo));
    let args = ["api", "--hostname", &repo.domain, "user"].map(String::from);
    let out = run_cli(&dir, program, &args)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, "api user", &out));
    }
    str_field(&parse_json(&out.stdout)?, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_takes_what_each_host_says() {
        let github = serde_json::json!({
            "number": 7, "title": "T", "url": "https://github.com/o/r/pull/7", "state": "OPEN",
            "headRefName": "a", "baseRefName": "main", "author": {"login": "ana"},
            "labels": [{"name": "bug", "color": "ff0000"}], "reviewDecision": "APPROVED",
            "reviewRequests": [{"__typename": "Team", "slug": "o/core"}, {"login": "bo"}],
            "statusCheckRollup": [{"name": "ci", "status": "COMPLETED", "conclusion": "FAILURE"}],
            "mergeable": "CONFLICTING", "additions": 4, "deletions": 1
        });
        let row = github_row(&github).unwrap();
        assert_eq!(row.author, "ana");
        assert_eq!(row.labels, [("bug".to_string(), "ff0000".to_string())]);
        assert_eq!(row.review, Some(ReviewDecision::Approved));
        assert_eq!(row.checks, Some(ChecksState::Failing));
        assert_eq!(row.review_requests, ["o/core", "bo"]);
        assert!(row.conflicting);

        let gitlab = serde_json::json!({
            "iid": 3, "title": "T", "web_url": "https://gitlab.com/g/p/-/merge_requests/3",
            "state": "opened", "source_branch": "a", "target_branch": "main",
            "author": {"username": "cy"}, "labels": ["bug"], "reviewers": [{"username": "di"}]
        });
        let row = gitlab_row(&gitlab).unwrap();
        assert_eq!((row.author.as_str(), row.info.number), ("cy", 3));
        assert_eq!((row.review, row.checks), (None, None));
        assert_eq!(row.review_requests, ["di"]);
    }
}
