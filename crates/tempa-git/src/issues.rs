//! Issues of the repository through the `gh` and `glab` command line tools: listing, reading
//! and changing them. Text a person or an agent typed travels on stdin as JSON.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::absolute;
use crate::pr::{
    PrHost, cli_failed, detect_pr_host, json_array, num_field, parse_json, run_cli, str_field,
};
use crate::pr_actions::{CliCall, encode, run_call};
use crate::pr_detail::{RepoId, read_cli};
use crate::{Error, Result};

/// An open issue on GitHub or GitLab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueInfo {
    /// Which service it lives on.
    pub host: PrHost,
    /// Issue number (GitLab's `iid`).
    pub number: u64,
    /// Title as shown on the host.
    pub title: String,
    /// Web URL.
    pub url: String,
    /// Description, empty when there is none.
    pub body: String,
    /// Label names.
    pub labels: Vec<String>,
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Label names from either `[{"name": ...}]` (GitHub) or `["..."]` (GitLab).
fn labels(v: &Value) -> Vec<String> {
    v.get("labels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|l| {
                    l.as_str()
                        .or_else(|| l.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parses `gh issue list --json number,title,url,body,labels`.
pub fn parse_github_issue_list(json: &str) -> Result<Vec<IssueInfo>> {
    json_array(json)?
        .iter()
        .map(|v| {
            Ok(IssueInfo {
                host: PrHost::GitHub,
                number: num_field(v, "number")?,
                title: str_field(v, "title")?,
                url: str_field(v, "url")?,
                body: text(v, "body"),
                labels: labels(v),
            })
        })
        .collect()
}

/// Parses `glab issue list -F json`.
pub fn parse_gitlab_issue_list(json: &str) -> Result<Vec<IssueInfo>> {
    json_array(json)?
        .iter()
        .map(|v| {
            Ok(IssueInfo {
                host: PrHost::GitLab,
                number: num_field(v, "iid")?,
                title: str_field(v, "title")?,
                url: str_field(v, "web_url")?,
                body: text(v, "description"),
                labels: labels(v),
            })
        })
        .collect()
}

/// Open issues of the repository, at most `limit`, newest first (GitHub and GitLab).
///
/// Empty when the host is unsupported or the matching CLI is not installed. Other CLI
/// failures (not logged in, no network, issues turned off) are errors.
pub fn list_open_issues(dir: &Path, limit: usize) -> Result<Vec<IssueInfo>> {
    list_issues(dir, IssueState::Open, "", limit)
}

/// [`list_open_issues`] of `state`, narrowed to what the host matches for `query`.
pub fn list_issues(
    dir: &Path,
    state: IssueState,
    query: &str,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let dir = absolute(dir)?;
    issues_of(&dir, detect_pr_host(&dir), None, state, query, limit)
}

/// [`list_issues`] of `repo` and no other: without a name, a fork's `gh` lists the parent's.
pub fn list_issues_in(
    dir: &Path,
    repo: &RepoId,
    state: IssueState,
    query: &str,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let dir = absolute(dir)?;
    issues_of(&dir, repo.host, Some(repo), state, query, limit)
}

fn issues_of(
    dir: &Path,
    host: PrHost,
    repo: Option<&RepoId>,
    state: IssueState,
    query: &str,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let query = query.trim();
    if host == PrHost::GitLab {
        return gitlab_issues(dir, repo, state, query, limit);
    }
    if host != PrHost::GitHub {
        return Ok(Vec::new());
    }
    let limit_arg = limit.to_string();
    let mut args: Vec<String> = [
        "issue",
        "list",
        "--state",
        state.github(),
        "--limit",
        &limit_arg,
        "--json",
        "number,title,url,body,labels",
    ]
    .map(String::from)
    .into();
    if !query.is_empty() {
        args.push(format!("--search={query}"));
    }
    if let Some(repo) = repo {
        args.extend(["-R".to_string(), repo.slug()]);
    }
    let Some(out) = run_cli(dir, "gh", &args)? else {
        return Ok(Vec::new());
    };
    if out.code != Some(0) {
        return Err(cli_failed("gh", "issue list", &out));
    }
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let mut issues = parse_github_issue_list(&out.stdout)?;
    issues.truncate(limit);
    Ok(issues)
}

fn gitlab_issues(
    dir: &Path,
    repo: Option<&RepoId>,
    state: IssueState,
    query: &str,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let id = repo.map_or_else(|| ":id".to_string(), |repo| encode(&repo.path));
    let mut path = format!("projects/{id}/issues?per_page={}", limit.min(100));
    match state {
        IssueState::Open => path.push_str("&state=opened"),
        IssueState::Closed => path.push_str("&state=closed"),
        IssueState::All => {}
    }
    if !query.is_empty() {
        path.push_str(&format!("&search={}", encode(query)));
    }
    let mut args = vec!["api".to_string(), path];
    if let Some(repo) = repo {
        args.extend(["--hostname".to_string(), repo.domain.clone()]);
    }
    let Some(out) = run_cli(dir, "glab", &args)? else {
        return Ok(Vec::new());
    };
    if out.code != Some(0) {
        return Err(cli_failed("glab", "api issues", &out));
    }
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    parse_gitlab_issue_list(&out.stdout)
}

/// Which issues a list holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IssueState {
    #[default]
    Open,
    Closed,
    All,
}

impl IssueState {
    fn github(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
}

/// One comment on an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueComment {
    pub author: String,
    pub body: String,
    /// RFC 3339 time.
    pub at: String,
}

/// One issue with its conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueDetail {
    pub info: IssueInfo,
    pub closed: bool,
    pub author: String,
    /// Oldest first, at most 100.
    pub comments: Vec<IssueComment>,
}

/// A change to an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueAction {
    Comment(String),
    Edit { title: String, body: String },
    Close,
    Reopen,
}

fn issue_path(repo: &RepoId) -> String {
    if repo.host == PrHost::GitHub {
        format!("repos/{}/issues", repo.path)
    } else {
        format!("projects/{}/issues", encode(&repo.path))
    }
}

fn read_issue_api(dir: &Path, repo: &RepoId, number: u64, path: &str) -> Result<Value> {
    let program = if repo.host == PrHost::GitHub {
        "gh"
    } else {
        "glab"
    };
    parse_json(&read_cli(
        dir,
        program,
        &["api", "--hostname", &repo.domain, path],
        number,
    )?)
}

/// The issue itself. A pull request number is refused: GitHub serves it here too.
fn issue_value(dir: &Path, repo: &RepoId, number: u64) -> Result<Value> {
    let v = read_issue_api(dir, repo, number, &format!("{}/{number}", issue_path(repo)))?;
    if v.get("pull_request").is_some() {
        return Err(Error::InvalidInput(format!(
            "#{number} is a pull request, not an issue"
        )));
    }
    Ok(v)
}

fn issue_from_api(repo: &RepoId, v: &Value) -> Result<IssueInfo> {
    let github = repo.host == PrHost::GitHub;
    Ok(IssueInfo {
        host: repo.host,
        number: num_field(v, if github { "number" } else { "iid" })?,
        title: str_field(v, "title")?,
        url: str_field(v, if github { "html_url" } else { "web_url" })?,
        body: text(v, if github { "body" } else { "description" }),
        labels: labels(v),
    })
}

/// Issue `number` of `repo` with its comments.
pub fn issue_detail(dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail> {
    let dir = absolute(dir)?;
    let github = repo.host == PrHost::GitHub;
    let v = issue_value(&dir, repo, number)?;
    let notes = if github {
        format!("{}/{number}/comments?per_page=100", issue_path(repo))
    } else {
        format!("{}/{number}/notes?per_page=100&sort=asc", issue_path(repo))
    };
    let notes = read_issue_api(&dir, repo, number, &notes)?;
    let name = |v: &Value| {
        let key = if github { "user" } else { "author" };
        let login = if github { "login" } else { "username" };
        v.get(key).map(|u| text(u, login)).unwrap_or_default()
    };
    let comments = notes
        .as_array()
        .into_iter()
        .flatten()
        // GitLab lists its own "changed the title" lines as notes.
        .filter(|note| note.get("system").and_then(Value::as_bool) != Some(true))
        .map(|note| IssueComment {
            author: name(note),
            body: text(note, "body"),
            at: text(note, "created_at"),
        })
        .collect();
    Ok(IssueDetail {
        info: issue_from_api(repo, &v)?,
        closed: text(&v, "state") == "closed",
        author: name(&v),
        comments,
    })
}

fn issue_call(repo: &RepoId, number: u64, action: &IssueAction) -> Result<CliCall> {
    let github = repo.host == PrHost::GitHub;
    let one = format!("{}/{number}", issue_path(repo));
    let update = |body| CliCall::api(repo, if github { "PATCH" } else { "PUT" }, &one, Some(body));
    let filled = |text: &str, what: &str| {
        if text.trim().is_empty() {
            Err(Error::InvalidInput(format!("empty {what}")))
        } else {
            Ok(())
        }
    };
    Ok(match action {
        IssueAction::Comment(body) => {
            filled(body, "comment")?;
            let kind = if github { "comments" } else { "notes" };
            CliCall::api(
                repo,
                "POST",
                &format!("{one}/{kind}"),
                Some(json!({ "body": body })),
            )
        }
        IssueAction::Edit { title, body } => {
            filled(title, "title")?;
            let key = if github { "body" } else { "description" };
            update(json!({ "title": title, key: body }))
        }
        IssueAction::Close if github => update(json!({ "state": "closed" })),
        IssueAction::Close => update(json!({ "state_event": "close" })),
        IssueAction::Reopen if github => update(json!({ "state": "open" })),
        IssueAction::Reopen => update(json!({ "state_event": "reopen" })),
    })
}

/// Applies `action` to issue `number` of `repo`. Never retried.
pub fn change_issue(dir: &Path, repo: &RepoId, number: u64, action: &IssueAction) -> Result<()> {
    let dir = absolute(dir)?;
    let call = issue_call(repo, number, action)?;
    // Refuses a pull request number before anything is changed.
    issue_value(&dir, repo, number)?;
    run_call(&dir, &call)?;
    Ok(())
}

/// Files an issue and returns it.
pub fn create_issue(
    dir: &Path,
    repo: &RepoId,
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<IssueInfo> {
    if title.trim().is_empty() {
        return Err(Error::InvalidInput("empty title".to_string()));
    }
    let dir = absolute(dir)?;
    let body = if repo.host == PrHost::GitHub {
        json!({ "title": title, "body": body, "labels": labels })
    } else {
        json!({ "title": title, "description": body, "labels": labels.join(",") })
    };
    let call = CliCall::api(repo, "POST", &issue_path(repo), Some(body));
    let out = run_call(&dir, &call)?;
    issue_from_api(repo, &parse_json(&out.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_changes_travel_on_stdin() {
        let repo = crate::items::repo_of_remote("git@github.com:o/r.git").unwrap();
        let call = issue_call(&repo, 4, &IssueAction::Comment("--body".into())).unwrap();
        let (line, stdin) = call.parts();
        assert_eq!(
            line,
            "gh api --hostname github.com -X POST repos/o/r/issues/4/comments --input -"
        );
        assert_eq!(stdin, Some(r#"{"body":"--body"}"#));
        let repo = crate::items::repo_of_remote("git@gitlab.com:g/p.git").unwrap();
        let call = issue_call(&repo, 4, &IssueAction::Close).unwrap();
        let (line, stdin) = call.parts();
        assert!(line.starts_with("glab api --hostname gitlab.com -X PUT projects/g%2Fp/issues/4"));
        assert_eq!(stdin, Some(r#"{"state_event":"close"}"#));
        assert!(issue_call(&repo, 4, &IssueAction::Comment(" ".into())).is_err());
    }

    #[test]
    fn github_issues() {
        let issues = parse_github_issue_list(
            r#"[{"number":12,"title":"Crash on start","url":"https://github.com/o/r/issues/12",
                 "body":"Steps…","labels":[{"name":"bug"},{"name":"p1"}]},
                {"number":13,"title":"Docs","url":"https://github.com/o/r/issues/13",
                 "body":null,"labels":[]}]"#,
        )
        .unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].number, 12);
        assert_eq!(issues[0].labels, vec!["bug", "p1"]);
        assert_eq!(issues[1].body, "");
        assert!(parse_github_issue_list("{}").is_err());
        assert!(parse_github_issue_list(r#"[{"title":"x"}]"#).is_err());
    }

    #[test]
    fn gitlab_issues() {
        let issues = parse_gitlab_issue_list(
            r#"[{"iid":4,"title":"Slow","web_url":"https://gitlab.com/o/r/-/issues/4",
                 "description":"It is slow","labels":["perf"]}]"#,
        )
        .unwrap();
        assert_eq!(issues[0].host, PrHost::GitLab);
        assert_eq!(
            (issues[0].number, issues[0].body.as_str()),
            (4, "It is slow")
        );
        assert_eq!(issues[0].labels, vec!["perf"]);
    }
}
