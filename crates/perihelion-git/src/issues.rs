//! Issues of the repository through the `gh` and `glab` command line tools: listing, reading
//! and changing them. Text a person or an agent typed travels on stdin as JSON.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::absolute;
use crate::pr::{PrHost, cli_failed, json_array, num_field, parse_json, run_cli, str_field};
use crate::pr_actions::{CliCall, encode, run_call};
use crate::pr_detail::{RepoId, read_cli};
use crate::reactions::{Reaction, reaction_call, refusal};
use crate::{Error, Result};

/// Who a listed issue is assigned to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Assignee {
    Me,
    /// A GitHub login, GitLab username, or Linear or Jira display name.
    Named(String),
}

/// Issues the signed-in account has something to do with besides being assigned. Only
/// GitHub lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mine {
    Authored,
    Mentioned,
}

/// What else narrows and orders a list of issues.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueFilter {
    pub assignee: Option<Assignee>,
    pub mine: Option<Mine>,
    /// An issue has all of them.
    pub labels: Vec<String>,
    /// Newest first instead of the most recently updated first.
    pub newest: bool,
}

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
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub facts: IssueFacts,
}

/// What a list says of an issue beside its title; empty where the host did not say.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueFacts {
    /// Login of who opened it.
    pub author: String,
    /// Logins of whom it is assigned to.
    pub assignees: Vec<String>,
    pub comments: u64,
    /// RFC 3339.
    pub created_at: String,
    pub updated_at: String,
    /// Hex colour without `#` of each label, in the order of the labels.
    pub label_colors: Vec<String>,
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

/// The facts of an issue in the words of `gh issue list` and of either host's REST API.
fn facts(v: &Value) -> IssueFacts {
    let first = |keys: &[&str]| {
        let found = keys.iter().map(|key| text(v, key));
        found.into_iter().find(|at| !at.is_empty())
    };
    let who = |v: &Value| {
        let login = text(v, "login");
        if login.is_empty() {
            text(v, "username")
        } else {
            login
        }
    };
    let all = |key: &str| v.get(key).and_then(Value::as_array).into_iter().flatten();
    IssueFacts {
        author: ["author", "user"]
            .iter()
            .filter_map(|key| v.get(key))
            .map(who)
            .next()
            .unwrap_or_default(),
        assignees: all("assignees").map(who).collect(),
        // GitHub's own list sends none; [`issue_comment_counts`] asks for them.
        comments: ["comments", "user_notes_count"]
            .iter()
            .find_map(|key| v.get(key)?.as_u64())
            .unwrap_or_default(),
        created_at: first(&["createdAt", "created_at"]).unwrap_or_default(),
        updated_at: first(&["updatedAt", "updated_at"]).unwrap_or_default(),
        label_colors: all("labels").map(|label| text(label, "color")).collect(),
    }
}

/// Whether the host calls it closed.
fn closed(v: &Value) -> bool {
    text(v, "state").eq_ignore_ascii_case("closed")
}

/// Parses `gh issue list --json` with the fields of [`LISTED`].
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
                closed: closed(v),
                facts: facts(v),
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
                closed: closed(v),
                facts: facts(v),
            })
        })
        .collect()
}

/// Open issues of the repository, at most `limit`, most recently updated first (GitHub and
/// GitLab).
///
/// Empty when the host is unsupported or the matching CLI is not installed. Other CLI
/// failures (not logged in, no network, issues turned off) are errors.
pub fn list_open_issues(dir: &Path, limit: usize) -> Result<Vec<IssueInfo>> {
    list_issues(dir, IssueState::Open, "", &IssueFilter::default(), limit)
}

/// [`list_open_issues`] of `state`, narrowed to what the host matches for `query`.
pub fn list_issues(
    dir: &Path,
    state: IssueState,
    query: &str,
    filter: &IssueFilter,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let dir = absolute(dir)?;
    match crate::items::page_repo(&dir)? {
        Some(repo) => list_issues_in(&dir, &repo, state, query, filter, limit),
        None => Ok(Vec::new()),
    }
}

/// [`list_issues`] of `repo` and no other: without a name, a fork's `gh` lists the parent's.
pub fn list_issues_in(
    dir: &Path,
    repo: &RepoId,
    state: IssueState,
    query: &str,
    filter: &IssueFilter,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let dir = &absolute(dir)?;
    let host = repo.host;
    let query = query.trim();
    if let Some(forge) = crate::forge::forge(host) {
        return forge.issues(dir, repo, state, query, filter, limit);
    }
    if host == PrHost::GitLab {
        return gitlab_issues(dir, repo, state, query, filter, limit);
    }
    if host != PrHost::GitHub {
        return Ok(Vec::new());
    }
    let args = github_list_args(repo, state, query, filter, limit);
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

/// What `gh issue list` is asked for. Not `comments`: it sends every comment whole.
const LISTED: &str = "number,title,url,body,labels,state,author,assignees,createdAt,updatedAt";

/// How many comments each of `numbers` has, on GitHub, whose list does not say.
///
/// # Errors
/// When `gh` fails.
pub fn issue_comment_counts(
    dir: &Path,
    repo: &RepoId,
    numbers: &[u64],
) -> Result<HashMap<u64, u64>> {
    let Some(&first) = numbers.first().filter(|_| repo.host == PrHost::GitHub) else {
        return Ok(HashMap::new());
    };
    let fields: String = numbers
        .iter()
        .map(|n| format!("i{n}:issue(number:{n}){{comments{{totalCount}}}} "))
        .collect();
    let found = crate::pr_stack::graphql(&absolute(dir)?, repo, first, &fields)?;
    Ok(numbers
        .iter()
        .filter_map(|n| {
            let count = found.pointer(&format!("/i{n}/comments/totalCount"))?;
            Some((*n, count.as_u64()?))
        })
        .collect())
}

/// The arguments of `gh issue list`.
fn github_list_args(
    repo: &RepoId,
    state: IssueState,
    query: &str,
    filter: &IssueFilter,
    limit: usize,
) -> Vec<String> {
    let limit_arg = limit.to_string();
    let mut args: Vec<String> = [
        "issue",
        "list",
        "--state",
        state.github(),
        "--limit",
        &limit_arg,
        "--json",
        LISTED,
    ]
    .map(String::from)
    .into();
    // `gh` takes the order as part of the search.
    let order = if filter.newest { "created" } else { "updated" };
    // Labels go in the search: `--label` reads its value as CSV, and a comma in it asks for
    // either of two labels. Quoted and escaped as T3 Code does.
    let mut search = query.to_owned();
    for label in &filter.labels {
        let escaped = label.replace('\\', "\\\\").replace('"', "\\\"");
        search.push_str(&format!(" label:\"{escaped}\""));
    }
    search.push_str(&format!(" sort:{order}-desc"));
    args.push(format!("--search={}", search.trim_start()));
    // One argument each, so a name never reads as an option.
    match &filter.assignee {
        Some(Assignee::Me) => args.push("--assignee=@me".to_owned()),
        Some(Assignee::Named(name)) => args.push(format!("--assignee={name}")),
        None => {}
    }
    match filter.mine {
        Some(Mine::Authored) => args.push("--author=@me".to_owned()),
        Some(Mine::Mentioned) => args.push("--mention=@me".to_owned()),
        None => {}
    }
    args.extend(["-R".to_string(), repo.slug()]);
    args
}

fn gitlab_issues(
    dir: &Path,
    repo: &RepoId,
    state: IssueState,
    query: &str,
    filter: &IssueFilter,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    let id = encode(&repo.path);
    let mut path = format!("projects/{id}/issues?per_page={}", limit.min(100));
    match state {
        IssueState::Open => path.push_str("&state=opened"),
        IssueState::Closed => path.push_str("&state=closed"),
        IssueState::All => {}
    }
    if !query.is_empty() {
        path.push_str(&format!("&search={}", encode(query)));
    }
    match &filter.assignee {
        Some(Assignee::Me) => path.push_str("&scope=assigned_to_me"),
        Some(Assignee::Named(name)) => {
            path.push_str(&format!("&assignee_username={}", encode(name)));
        }
        None => {}
    }
    if !filter.labels.is_empty() {
        let labels: Vec<String> = filter.labels.iter().map(|label| encode(label)).collect();
        path.push_str(&format!("&labels={}", labels.join(",")));
    }
    let order = if filter.newest {
        "created_at"
    } else {
        "updated_at"
    };
    path.push_str(&format!("&order_by={order}&sort=desc"));
    let args = ["api", &path, "--hostname", &repo.domain].map(str::to_string);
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
    /// What [`crate::IssueReactions`] knows it by.
    pub id: String,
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
    Edit {
        title: String,
        body: String,
    },
    Close,
    Reopen,
    /// `subject` is a [`crate::Reactable`] id of this issue.
    React {
        subject: String,
        content: Reaction,
        on: bool,
    },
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
        closed: closed(v),
        facts: facts(v),
    })
}

/// Issue `number` of `repo` with its comments.
pub fn issue_detail(dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail> {
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repo.host) {
        return forge.issue(&dir, repo, number);
    }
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
            id: note["node_id"]
                .as_str()
                .map_or_else(|| note["id"].to_string(), str::to_owned),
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
        IssueAction::React {
            subject,
            content,
            on,
        } => reaction_call(repo, subject, *content, *on)?,
    })
}

/// Applies `action` to issue `number` of `repo`. Never retried.
pub fn change_issue(dir: &Path, repo: &RepoId, number: u64, action: &IssueAction) -> Result<()> {
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repo.host) {
        return forge.change_issue(&dir, repo, number, action);
    }
    let call = issue_call(repo, number, action)?;
    // Refuses a pull request number before anything is changed.
    issue_value(&dir, repo, number)?;
    let out = run_call(&dir, &call)?;
    match action {
        IssueAction::React { .. } => {
            refusal(&out.stdout).map_or(Ok(()), |why| Err(Error::InvalidInput(why)))
        }
        _ => Ok(()),
    }
}

/// An issue to file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewIssue {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    /// Who it is assigned to: an id from [`IssueChoices`], or a name the host knows.
    pub assignees: Vec<String>,
}

impl NewIssue {
    /// Refuses, before anything is sent, what a host's own form would not take.
    pub fn check(&self) -> Result<()> {
        let fail = |why: &str| Err(Error::InvalidInput(why.to_owned()));
        if self.title.trim().is_empty() {
            return fail("empty title");
        }
        if self.title.chars().count() > 1024 {
            return fail("the title is longer than 1024 characters");
        }
        if self.body.chars().count() > 65_536 {
            return fail("the text is longer than 65536 characters");
        }
        if self.labels.len() > 50 || self.assignees.len() > 25 {
            return fail("too many labels or assignees");
        }
        Ok(())
    }
}

/// Someone an issue can be assigned to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub name: String,
}

/// What a repository, team or project offers for an issue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueChoices {
    pub labels: Vec<String>,
    pub people: Vec<Person>,
}

fn list_api(dir: &Path, repo: &RepoId, path: &str) -> Result<Vec<Value>> {
    let program = if repo.host == PrHost::GitHub {
        "gh"
    } else {
        "glab"
    };
    let args = ["api", "--hostname", &repo.domain, path].map(str::to_string);
    let out = run_cli(dir, program, &args)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, "api", &out));
    }
    json_array(&out.stdout)
}

/// The people of `repo` as the host's lists name them: a GitHub login, or a GitLab
/// username with its numeric id.
fn members(dir: &Path, repo: &RepoId) -> Result<Vec<Value>> {
    let path = if repo.host == PrHost::GitHub {
        format!("repos/{}/assignees?per_page=100", repo.path)
    } else {
        format!("projects/{}/members/all?per_page=100", encode(&repo.path))
    };
    list_api(dir, repo, &path)
}

/// The labels and people of `repo`.
pub fn issue_choices(dir: &Path, repo: &RepoId) -> Result<IssueChoices> {
    let dir = &absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repo.host) {
        return forge.issue_choices(dir, repo);
    }
    let github = repo.host == PrHost::GitHub;
    let labels = if github {
        format!("repos/{}/labels?per_page=100", repo.path)
    } else {
        format!("projects/{}/labels?per_page=100", encode(&repo.path))
    };
    let labels = list_api(dir, repo, &labels)?;
    let login = if github { "login" } else { "username" };
    Ok(IssueChoices {
        labels: labels.iter().map(|label| text(label, "name")).collect(),
        people: members(dir, repo)?
            .iter()
            .map(|who| Person {
                id: text(who, login),
                name: text(who, login),
            })
            .filter(|who| !who.id.is_empty())
            .collect(),
    })
}

/// GitLab takes assignees by number.
fn gitlab_ids(dir: &Path, repo: &RepoId, names: &[String]) -> Result<Vec<u64>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let members = members(dir, repo)?;
    names
        .iter()
        .map(|name| {
            members
                .iter()
                .find(|who| text(who, "username").eq_ignore_ascii_case(name))
                .and_then(|who| who["id"].as_u64())
                .ok_or_else(|| {
                    Error::InvalidInput(format!("`{name}` is not a member of this project"))
                })
        })
        .collect()
}

/// Files an issue and returns it. Never retried: after [`Error::unsure`] it may be filed.
pub fn create_issue(dir: &Path, repo: &RepoId, issue: &NewIssue) -> Result<IssueInfo> {
    issue.check()?;
    let dir = absolute(dir)?;
    if let Some(forge) = crate::forge::forge(repo.host) {
        return forge.create_issue(&dir, repo, issue);
    }
    let body = if repo.host == PrHost::GitHub {
        json!({ "title": issue.title, "body": issue.body, "labels": issue.labels,
                "assignees": issue.assignees })
    } else {
        json!({ "title": issue.title, "description": issue.body,
                "labels": issue.labels.join(","),
                "assignee_ids": gitlab_ids(&dir, repo, &issue.assignees)? })
    };
    let call = CliCall::api(repo, "POST", &issue_path(repo), Some(body));
    let unsure = |error: Error| {
        Error::Unsure(format!(
            "{error} Perihelion couldn't tell whether the issue was filed, so check {} before \
             filing it again.",
            repo.path
        ))
    };
    let out = run_call(&dir, &call).map_err(|error| match error.unsure() {
        true => unsure(error),
        false => error,
    })?;
    // The call went out: an answer that cannot be read proves nothing.
    parse_json(&out.stdout)
        .and_then(|v| issue_from_api(repo, &v))
        .map_err(unsure)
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
    fn a_github_list_is_narrowed_and_ordered_without_loose_arguments() {
        let repo = crate::items::repo_of_remote("git@github.com:o/r.git").unwrap();
        let filter = IssueFilter {
            assignee: Some(Assignee::Named("--web".into())),
            labels: vec!["good first".into()],
            newest: true,
            mine: Some(Mine::Mentioned),
        };
        let args = github_list_args(&repo, IssueState::Open, "crash", &filter, 5);
        for wanted in [
            "--search=crash label:\"good first\" sort:created-desc",
            "--assignee=--web",
            "--mention=@me",
        ] {
            assert!(args.iter().any(|arg| arg == wanted), "{args:?}");
        }
        let plain = github_list_args(&repo, IssueState::All, "", &IssueFilter::default(), 5);
        assert!(plain.iter().any(|arg| arg == "--search=sort:updated-desc"));
    }

    #[test]
    fn a_label_with_a_quote_or_a_comma_stays_one_label() {
        let repo = crate::items::repo_of_remote("git@github.com:o/r.git").unwrap();
        let filter = IssueFilter {
            labels: vec!["say \"hi\"".into(), "a,b".into(), "c\\d".into()],
            ..IssueFilter::default()
        };
        let args = github_list_args(&repo, IssueState::Open, "", &filter, 5);
        let wanted = r#"--search=label:"say \"hi\"" label:"a,b" label:"c\\d" sort:updated-desc"#;
        assert!(args.iter().any(|arg| arg == wanted), "{args:?}");
        assert!(!args.iter().any(|arg| arg.starts_with("--label")));
    }

    #[test]
    fn github_issues() {
        let issues = parse_github_issue_list(
            r#"[{"number":12,"title":"Crash on start","url":"https://github.com/o/r/issues/12",
                 "body":"Steps…","labels":[{"name":"bug","color":"d73a4a"},{"name":"p1"}],
                 "state":"OPEN","author":{"login":"ana"},"assignees":[{"login":"bo"}],
                 "updatedAt":"2026-12-01T00:00:00Z"},
                {"number":13,"title":"Docs","url":"https://github.com/o/r/issues/13",
                 "body":null,"labels":[]}]"#,
        )
        .unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].number, 12);
        assert_eq!(issues[0].labels, vec!["bug", "p1"]);
        let facts = &issues[0].facts;
        assert_eq!((facts.author.as_str(), facts.assignees.len()), ("ana", 1));
        assert_eq!(facts.label_colors, ["d73a4a", ""]);
        assert_eq!(facts.updated_at, "2026-12-01T00:00:00Z");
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
