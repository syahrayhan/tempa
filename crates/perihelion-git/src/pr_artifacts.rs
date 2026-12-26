//! The artifacts a pull request's runs left on GitHub: reports in Markdown or HTML.

use std::path::Path;

use serde_json::Value;

use crate::Result;
use crate::git::absolute;
use crate::pr::{PrHost, json_array, opt_str};
use crate::pr_detail::{RepoId, read_cli};

/// T3 Code's limits: a longer page is only opened on the host.
const HTML_BYTES: usize = 2 * 1024 * 1024;
const MARKDOWN_CHARS: usize = 65_536;
const PER_PAGE: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactContent {
    Markdown(String),
    /// Written by the pull request's code: never to be run with access to anything.
    Html(String),
    /// Too large, or of a kind shown only on the host.
    External,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrArtifact {
    pub number: u64,
    pub name: String,
    /// Empty when GitHub does not say.
    pub author: String,
    /// The commit it was made for; may be empty.
    pub commit: String,
    pub content: ArtifactContent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrArtifacts {
    pub items: Vec<PrArtifact>,
    pub has_next: bool,
}

/// Page `page`, from 1, of the artifacts of pull request `number` for the commit `head`.
/// Empty for other hosts than GitHub.
pub fn pr_artifacts(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    head: &str,
    page: u32,
) -> Result<PrArtifacts> {
    if repo.host != PrHost::GitHub {
        return Ok(PrArtifacts::default());
    }
    let mut path = format!(
        "repos/{}/pulls/{number}/artifacts?per_page={PER_PAGE}&page={page}",
        repo.path
    );
    if crate::pr_actions::check_sha(head).is_ok() {
        path = format!("{path}&commit_oid={head}");
    }
    let _of = crate::gh_auth::acting_on(repo);
    let out = read_cli(
        &absolute(dir)?,
        "gh",
        &["api", "--include", "--hostname", &repo.domain, &path],
        number,
    )?;
    parse(&out)
}

/// `gh api --include` puts the status line and headers before the body.
fn parse(out: &str) -> Result<PrArtifacts> {
    let (head, body) = out
        .split_once("\r\n\r\n")
        .or_else(|| out.split_once("\n\n"))
        .filter(|(head, _)| head.starts_with("HTTP/"))
        .unwrap_or(("", out));
    let has_next = head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("link") && value.contains("rel=\"next\"")
        })
    });
    let items = json_array(body)?.iter().filter_map(artifact).collect();
    Ok(PrArtifacts { items, has_next })
}

fn artifact(row: &Value) -> Option<PrArtifact> {
    let body = opt_str(row, "body");
    let content = match opt_str(row, "type").as_str() {
        "embedded_html" if body.len() <= HTML_BYTES => ArtifactContent::Html(body),
        "generic" if body.chars().count() <= MARKDOWN_CHARS => ArtifactContent::Markdown(body),
        _ => ArtifactContent::External,
    };
    Some(PrArtifact {
        number: row["number"].as_u64()?,
        name: opt_str(row, "name"),
        author: row["updated_by_actor"]["login"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        commit: opt_str(row, "commit_oid"),
        content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_artifacts_is_read_with_its_limits() {
        let large = "x".repeat(HTML_BYTES + 1);
        let body = serde_json::json!([
            {"number": 1, "name": "report", "type": "embedded_html", "body": "<p>hi</p>",
             "commit_oid": "abc1234", "updated_by_actor": {"login": "ci"}},
            {"number": 2, "name": "huge", "type": "embedded_html", "body": large},
            {"number": 3, "name": "notes", "type": "generic", "body": "# t", "commit_oid": null},
            {"number": 4, "name": "other", "type": "binary", "body": ""},
        ]);
        let out =
            format!("HTTP/2.0 200 OK\r\nLink: <https://x?page=2>; rel=\"next\"\r\n\r\n{body}");
        let read = parse(&out).unwrap();
        assert!(read.has_next);
        assert_eq!(read.items.len(), 4);
        assert_eq!(read.items[0].author, "ci");
        assert_eq!(
            read.items[0].content,
            ArtifactContent::Html("<p>hi</p>".into())
        );
        assert_eq!(read.items[1].content, ArtifactContent::External);
        assert_eq!(
            read.items[2].content,
            ArtifactContent::Markdown("# t".into())
        );
        assert_eq!(read.items[3].content, ArtifactContent::External);
        assert!(!parse("[]").unwrap().has_next);
    }
}
