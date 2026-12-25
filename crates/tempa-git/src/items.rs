//! Web addresses of pull requests, issues and commits, and the repository a checkout's
//! `origin` names. Everything read here may come from a chat, so a part that could be read
//! as a flag is refused.

use std::path::Path;

use crate::git::{Git, absolute};
use crate::pr::{PrHost, pr_host_from_url};
use crate::pr_detail::RepoId;

/// A pull request or an issue named by its web address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRef {
    pub repo: RepoId,
    pub number: u64,
    pub issue: bool,
}

impl ItemRef {
    /// Reads `…/pull/N`, `…/-/merge_requests/N`, `…/issues/N` and `…/-/issues/N`.
    pub fn parse(url: &str) -> Option<Self> {
        let url = url.trim().split(['?', '#']).next()?.trim_end_matches('/');
        let (base, number) = url.rsplit_once('/')?;
        let number: u64 = number.parse().ok()?;
        let (issue, as_pull) = if let Some(base) = base.strip_suffix("/-/issues") {
            (true, format!("{base}/-/merge_requests/{number}"))
        } else if let Some(base) = base.strip_suffix("/issues") {
            (true, format!("{base}/pull/{number}"))
        } else {
            (false, url.to_string())
        };
        Some(Self {
            repo: RepoId::from_pr_url(&as_pull)?,
            number,
            issue,
        })
    }

    pub fn url(repo: &RepoId, number: u64, issue: bool) -> String {
        let kind = match (repo.host, issue) {
            (PrHost::GitLab, true) => "-/issues",
            (PrHost::GitLab, false) => "-/merge_requests",
            (_, true) => "issues",
            (_, false) => "pull",
        };
        format!("https://{}/{}/{kind}/{number}", repo.domain, repo.path)
    }
}

/// The repository and commit of `…/commit/<sha>` or `…/-/commit/<sha>`.
pub fn parse_commit_url(url: &str) -> Option<(RepoId, String)> {
    let url = url.trim().split(['?', '#']).next()?.trim_end_matches('/');
    let (base, sha) = url.rsplit_once('/')?;
    if !(7..=64).contains(&sha.len()) || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let base = base.strip_suffix("/commit")?;
    let as_pull = match base.strip_suffix("/-") {
        Some(base) => format!("{base}/-/merge_requests/1"),
        None => format!("{base}/pull/1"),
    };
    Some((RepoId::from_pr_url(&as_pull)?, sha.to_string()))
}

/// The repository a remote address (`https://`, `ssh://` or `git@host:path`) names.
pub fn repo_of_remote(remote: &str) -> Option<RepoId> {
    let remote = remote.trim();
    let host = pr_host_from_url(remote);
    if !matches!(host, PrHost::GitHub | PrHost::GitLab) {
        return None;
    }
    let (domain, path) = match remote.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            let domain = authority.rsplit_once('@').map_or(authority, |(_, d)| d);
            // An ssh port is not the web port.
            let domain = if scheme == "ssh" {
                domain.split(':').next()?
            } else {
                domain
            };
            (domain, path)
        }
        None => {
            let (authority, path) = remote.split_once(':')?;
            (
                authority.rsplit_once('@').map_or(authority, |(_, d)| d),
                path,
            )
        }
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let kind = if host == PrHost::GitLab {
        "-/merge_requests"
    } else {
        "pull"
    };
    let mut repo = RepoId::from_pr_url(&format!("https://{domain}/{path}/{kind}/1"))?;
    repo.host = host;
    Some(repo)
}

/// The GitHub or GitLab repository `origin` names; `None` without one.
pub fn origin_repo(dir: &Path) -> Option<RepoId> {
    let dir = absolute(dir).ok()?;
    let out = Git::new(&dir, ["remote", "get-url", "origin"]).run().ok()?;
    repo_of_remote(&out.text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_addresses() {
        let issue = ItemRef::parse("https://github.com/o/r/issues/7#issuecomment-1").unwrap();
        assert!(issue.issue && issue.number == 7 && issue.repo.path == "o/r");
        assert_eq!(
            ItemRef::url(&issue.repo, 7, true),
            "https://github.com/o/r/issues/7"
        );
        let mr = ItemRef::parse("https://gitlab.com/g/s/p/-/merge_requests/3/").unwrap();
        assert!(!mr.issue && mr.repo.path == "g/s/p" && mr.repo.host == PrHost::GitLab);
        assert_eq!(ItemRef::parse("https://github.com/o/r"), None);
        assert_eq!(ItemRef::parse("https://github.com/-o/r/pull/1"), None);
        let (repo, sha) = parse_commit_url("https://github.com/o/r/commit/abcdef1").unwrap();
        assert_eq!((repo.path.as_str(), sha.as_str()), ("o/r", "abcdef1"));
        assert_eq!(parse_commit_url("https://github.com/o/r/commit/main"), None);
    }

    #[test]
    fn remotes() {
        for remote in [
            "git@github.com:o/r.git",
            "https://user@github.com/o/r",
            "ssh://git@github.com:22/o/r.git",
        ] {
            let repo = repo_of_remote(remote).unwrap();
            assert_eq!(
                (repo.domain.as_str(), repo.path.as_str()),
                ("github.com", "o/r")
            );
        }
        assert_eq!(repo_of_remote("git@example.com:o/r.git"), None);
    }
}
