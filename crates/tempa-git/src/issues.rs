//! Open issues of the repository through the `gh` and `glab` command line tools, so a thread
//! can start from one.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Result;
use crate::git::absolute;
use crate::pr::{PrHost, cli_failed, detect_pr_host, json_array, num_field, run_cli, str_field};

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
    let dir = absolute(dir)?;
    let limit_arg = limit.to_string();
    let (program, args): (&str, Vec<&str>) = match detect_pr_host(&dir) {
        PrHost::GitHub => (
            "gh",
            vec![
                "issue",
                "list",
                "--state",
                "open",
                "--limit",
                &limit_arg,
                "--json",
                "number,title,url,body,labels",
            ],
        ),
        PrHost::GitLab => (
            "glab",
            vec!["issue", "list", "-F", "json", "--per-page", &limit_arg],
        ),
        _ => return Ok(Vec::new()),
    };
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let Some(out) = run_cli(&dir, program, &args)? else {
        return Ok(Vec::new());
    };
    if out.code != Some(0) {
        return Err(cli_failed(program, &args[..2].join(" "), &out));
    }
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let mut issues = if program == "gh" {
        parse_github_issue_list(&out.stdout)?
    } else {
        parse_gitlab_issue_list(&out.stdout)?
    };
    issues.truncate(limit);
    Ok(issues)
}

#[cfg(test)]
mod tests {
    use super::*;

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
