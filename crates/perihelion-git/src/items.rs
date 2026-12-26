//! Web addresses of pull requests, issues and commits, and the repository a checkout's
//! `origin` names. Everything read here may come from a chat, so a part that could be read
//! as a flag is refused.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::git::{Git, absolute};
use crate::pr::{
    PrHost, cli_failed, detect_pr_host, opt_str, parse_json, pr_host_from_url, run_cli,
};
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
        let url = url.strip_suffix("/overview").unwrap_or(url);
        let (base, number) = url.rsplit_once('/')?;
        let number: u64 = number.parse().ok()?;
        let (issue, as_pull) = if let Some(base) = base.strip_suffix("/-/issues") {
            (true, format!("{base}/-/merge_requests/{number}"))
        } else if let Some(base) = base.strip_suffix("/issues") {
            (true, format!("{base}/{}/{number}", pull_word(base)))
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
        if repo.host == PrHost::AzureDevOps {
            return crate::azure::web_url(repo, number);
        }
        if repo.host == PrHost::Bitbucket && repo.domain != "bitbucket.org" {
            let server = crate::forge::source_hosts()
                .map(|hosts| hosts.bitbucket.server)
                .unwrap_or_default();
            return crate::bitbucket_dc::web_url(&server, repo, number);
        }
        if repo.host == PrHost::CursorOrigin {
            let page = crate::cursor_origin::WEB;
            return format!("{page}/{}/pull/{number}", repo.path);
        }
        let kind = match (repo.host, issue) {
            (PrHost::GitLab, true) => "-/issues",
            (PrHost::GitLab, false) => "-/merge_requests",
            (PrHost::Forgejo | PrHost::GitCafe, false) => "pulls",
            (PrHost::Bitbucket, false) => "pull-requests",
            (_, true) => "issues",
            (_, false) => "pull",
        };
        format!("https://{}/{}/{kind}/{number}", repo.domain, repo.path)
    }
}

/// The word a pull request's page has in its address on the server of `base`.
fn pull_word(base: &str) -> &'static str {
    match host_of_web(base) {
        PrHost::Forgejo | PrHost::GitCafe => "pulls",
        PrHost::Bitbucket => "pull-requests",
        PrHost::AzureDevOps => "pullrequest",
        _ => "pull",
    }
}

/// The host a web address is of, by its name or by the sign-ins that know the server.
fn host_of_web(url: &str) -> PrHost {
    match pr_host_from_url(url) {
        PrHost::Other => url
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .and_then(crate::forge::host_of_server)
            .unwrap_or(PrHost::Other),
        named => named,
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
        None => format!("{base}/{}/1", pull_word(base)),
    };
    Some((RepoId::from_pr_url(&as_pull)?, sha.to_string()))
}

/// The host and path of a remote address, and whether `ssh` is what reaches it.
fn remote_parts(remote: &str) -> Option<(&str, &str, bool)> {
    match remote.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            let domain = authority.rsplit_once('@').map_or(authority, |(_, d)| d);
            // An ssh port is not the web port.
            let ssh = scheme == "ssh";
            let domain = if ssh {
                domain.split(':').next()?
            } else {
                domain
            };
            Some((domain, path, ssh))
        }
        None => {
            let (authority, path) = remote.split_once(':')?;
            // A colon after a slash is part of a local path, as git reads it.
            if authority.contains('/') {
                return None;
            }
            let domain = authority.rsplit_once('@').map_or(authority, |(_, d)| d);
            Some((domain, path, true))
        }
    }
}

/// The web host an ssh remote's `host` reaches. `ssh -G` follows the user's aliases without
/// connecting. `None` for a name that is neither a host of its own nor one ssh maps.
fn web_host(host: &str) -> Option<String> {
    let plain = !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !plain {
        return None;
    }
    // The forges' own names need no asking.
    if matches!(host, "github.com" | "gitlab.com") {
        return Some(host.to_string());
    }
    match ssh_hostname(host).as_deref() {
        // The forges' documented names for ssh over port 443.
        Some("ssh.github.com") => Some("github.com".to_string()),
        Some("altssh.gitlab.com") => Some("gitlab.com".to_string()),
        Some(name) if !name.eq_ignore_ascii_case(host) && name.parse::<IpAddr>().is_err() => {
            Some(name.to_string())
        }
        _ => host.contains('.').then(|| host.to_string()),
    }
}

/// What `ssh -G` calls `host`, asked once while the app runs. A call that failed is asked
/// again.
fn ssh_hostname(host: &str) -> Option<String> {
    static TOLD: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    let told = || TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(name) = told().get(host) {
        return Some(name.clone());
    }
    let args = ["-G", host].map(str::to_owned);
    let out = run_cli(&std::env::temp_dir(), "ssh", &args)
        .ok()
        .flatten()
        .filter(|out| out.code == Some(0))?;
    let name = out
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("hostname "))?
        .to_owned();
    told().insert(host.to_owned(), name.clone());
    Some(name)
}

/// The forge `remote` is on. An SSH alias need not say so in its name, so for a host that
/// does not, `ssh -G` is asked where it goes.
pub(crate) fn remote_host(remote: &str) -> PrHost {
    let named = pr_host_from_url(remote);
    let remote = remote.trim();
    let host = match remote_parts(remote) {
        Some((host, _, ssh)) if named == PrHost::Other => {
            // An ssh name a sign-in knows stands for its server.
            let web = if ssh {
                web_host_of(host)
            } else {
                Some(host.to_owned())
            };
            web.map_or(PrHost::Other, |web| {
                match pr_host_from_url(&format!("https://{web}/")) {
                    PrHost::Other => crate::forge::host_of_server(&web).unwrap_or(PrHost::Other),
                    named => named,
                }
            })
        }
        _ => named,
    };
    if crate::forge::is_off(host) {
        PrHost::Other
    } else {
        host
    }
}

/// A remote whose name says nothing may be a server a sign-in knows. Only for callers that have
/// just run `git`: parsing text never starts a program.
pub(crate) fn learn_server(remote: &str) {
    if pr_host_from_url(remote) == PrHost::Other {
        crate::forge::refresh_sign_ins();
    }
}

/// The web host an ssh remote's `host` reaches, by a sign-in's ssh name or as ssh says.
fn web_host_of(host: &str) -> Option<String> {
    crate::forgejo::web_host_of_ssh(host).or_else(|| web_host(host))
}

/// Why `remote` names no repository when the reason is its SSH alias, as a sentence.
pub fn alias_refusal(remote: &str) -> Option<String> {
    let (host, _, ssh) = remote_parts(remote.trim())?;
    (ssh && web_host(host).is_none()).then(|| {
        format!(
            "The remote uses the SSH alias `{host}`, and ssh does not say which host it is. \
             Write the real host in the remote URL, or give the alias a HostName in your SSH \
             config."
        )
    })
}

/// The web host and `owner/repo` path a remote address names, on any forge.
pub(crate) fn web_address(remote: &str) -> Option<(String, String)> {
    let (domain, path, ssh) = remote_parts(remote.trim())?;
    let domain = if ssh {
        web_host_of(domain)?
    } else {
        domain.to_string()
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    Some((domain, path.to_string()))
}

/// The repository a remote address (`https://`, `ssh://` or `git@host:path`) names.
pub fn repo_of_remote(remote: &str) -> Option<RepoId> {
    let remote = remote.trim();
    let host = remote_host(remote);
    if !matches!(host, PrHost::GitHub | PrHost::GitLab) && crate::forge::forge(host).is_none() {
        return None;
    }
    let (domain, path, ssh) = remote_parts(remote)?;
    // Azure's addresses have their own shapes, over `ssh` under other host names.
    if host == PrHost::AzureDevOps {
        let path = path.trim_matches('/');
        let (domain, path) = crate::azure::address(domain, path)?;
        return Some(RepoId { host, domain, path });
    }
    let domain = if ssh {
        web_host_of(domain)?
    } else {
        // A name in the address is not part of the host.
        domain.to_string()
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (domain, path) = if host == PrHost::Bitbucket && domain != "bitbucket.org" {
        let server = crate::forge::source_hosts()
            .map(|hosts| hosts.bitbucket.server)
            .unwrap_or_default();
        crate::bitbucket_dc::address(&server, &domain, path)?
    } else {
        (domain, path.to_owned())
    };
    let kind = match host {
        PrHost::GitLab => "-/merge_requests",
        PrHost::Forgejo | PrHost::GitCafe => "pulls",
        PrHost::Bitbucket => "pull-requests",
        PrHost::AzureDevOps => "pullrequest",
        _ => "pull",
    };
    let mut repo = RepoId::from_pr_url(&format!("https://{domain}/{path}/{kind}/1"))?;
    repo.host = host;
    Some(repo)
}

/// The repository `origin` names on a host Perihelion reads; `None` without one.
pub fn origin_repo(dir: &Path) -> Option<RepoId> {
    let dir = absolute(dir).ok()?;
    let out = Git::new(&dir, ["remote", "get-url", "origin"]).run().ok()?;
    learn_server(&out.text());
    repo_of_remote(&out.text())
}

/// [`alias_refusal`] of `origin`: why [`origin_repo`] gave nothing, if that is why.
pub fn origin_alias_refusal(dir: &Path) -> Option<String> {
    let dir = absolute(dir).ok()?;
    let out = Git::new(&dir, ["remote", "get-url", "origin"]).run().ok()?;
    alias_refusal(&out.text())
}

/// Whether `dir` has an `origin` that is not a GitHub or GitLab repository, so that nothing
/// is read for it. `false` without an `origin`.
pub fn origin_unsupported(dir: &Path) -> bool {
    let Ok(dir) = absolute(dir) else { return false };
    Git::new(&dir, ["remote", "get-url", "origin"])
        .run()
        .is_ok_and(|out| {
            let url = out.text();
            repo_of_remote(&url).is_none() && alias_refusal(&url).is_none()
        })
}

/// The repository a page about `dir` shows: the one `gh` and `glab` pick when none is named,
/// which is the parent of a fork clone. Every call of the page names it. `None` without a
/// GitHub or GitLab `origin`, or without that host's CLI.
///
/// Asked once, until the remotes change.
///
/// # Errors
/// [`crate::Error::InvalidInput`] when the CLI cannot tell (not signed in, no network).
pub fn page_repo(dir: &Path) -> crate::Result<Option<RepoId>> {
    static KNOWN: Mutex<BTreeMap<PathBuf, (String, RepoId)>> = Mutex::new(BTreeMap::new());
    let dir = absolute(dir)?;
    let host = detect_pr_host(&dir);
    // These hosts are asked about the repository `origin` names, a fork's own.
    if crate::forge::forge(host).is_some() {
        return Ok(origin_repo(&dir));
    }
    let (program, args, key) = match host {
        PrHost::GitHub => ("gh", ["repo", "view", "--json", "url"], "url"),
        PrHost::GitLab => ("glab", ["repo", "view", "-F", "json"], "web_url"),
        _ => return Ok(None),
    };
    // Also holds the base repository `gh repo set-default` writes.
    let remotes = Git::new(&dir, ["config", "--get-regexp", "^remote\\."])
        .allow_exit(1)
        .run()?
        .text();
    let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, repo)) = known().get(&dir).filter(|(of, _)| *of == remotes) {
        return Ok(Some(repo.clone()));
    }
    let Some(out) = run_cli(&dir, program, &args.map(str::to_owned))? else {
        return Ok(None);
    };
    if out.code != Some(0) {
        return Err(cli_failed(program, "repo view", &out));
    }
    let url = opt_str(&parse_json(&out.stdout)?, key);
    // A web address, so the pull request shape reads it whatever its domain is called.
    let kind = if host == PrHost::GitLab {
        "-/merge_requests"
    } else {
        "pull"
    };
    let mut repo = RepoId::from_pr_url(&format!("{}/{kind}/1", url.trim_end_matches('/')))
        .ok_or_else(|| crate::Error::Parse(format!("unexpected repository url: {url}")))?;
    repo.host = host;
    known().insert(dir, (remotes, repo.clone()));
    Ok(Some(repo))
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

    #[cfg(unix)]
    #[test]
    fn an_ssh_alias_is_followed_to_its_host_or_named() {
        use std::os::unix::fs::PermissionsExt as _;
        // `ssh` is found on `PATH`, which is the whole process's, so the test starts itself
        // again with a fake first on it.
        const CHILD: &str = "PERIHELION_FAKE_SSH";
        if std::env::var_os(CHILD).is_some() {
            for (remote, host) in [
                ("git@github-work:o/r.git", "github.com"),
                ("ssh://git@github.com-work/o/r.git", "github.com"),
                ("git@github.example.com:o/r.git", "github.example.com"),
                // A HostName that is only an address does not rename the host.
                ("git@github.pinned.test:o/r.git", "github.pinned.test"),
                ("git@github-443:o/r.git", "github.com"),
            ] {
                assert_eq!(repo_of_remote(remote).unwrap().domain, host, "{remote}");
                assert_eq!(alias_refusal(remote), None);
            }
            // An alias that names no forge is one still, once ssh says where it goes.
            let repo = repo_of_remote("git@work:o/r.git").unwrap();
            assert_eq!(
                (repo.host, repo.domain.as_str()),
                (PrHost::GitHub, "github.com")
            );
            assert_eq!(remote_host("ssh://git@work/o/r.git"), PrHost::GitHub);
            for elsewhere in ["git@git.example.test:o/r.git", "/tmp/a:b"] {
                assert_eq!(repo_of_remote(elsewhere), None, "{elsewhere}");
                assert_eq!(alias_refusal(elsewhere), None, "{elsewhere}");
            }
            assert!(
                alias_refusal("git@lost:o/r.git")
                    .unwrap()
                    .contains("`lost`")
            );
            let lost = "git@github-lost:o/r.git";
            assert_eq!(repo_of_remote(lost), None);
            assert!(alias_refusal(lost).unwrap().contains("`github-lost`"));
            // Every host was asked once, however often it was looked up.
            let asked = std::fs::read_to_string(std::env::var_os(CHILD).unwrap()).unwrap();
            let asked: Vec<&str> = asked.lines().collect();
            let mut once = asked.clone();
            once.sort_unstable();
            once.dedup();
            assert_eq!(asked.len(), once.len(), "{asked:?}");
            assert!(once.contains(&"work"), "{asked:?}");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let ssh = tmp.path().join("ssh");
        let asked = tmp.path().join("asked");
        std::fs::write(
            &ssh,
            r#"#!/bin/sh
echo "$2" >> "$PERIHELION_FAKE_SSH"
case "$2" in
  github-work|github.com-work|work) echo 'hostname github.com' ;;
  github-443) echo 'hostname ssh.github.com' ;;
  github.pinned.test) echo 'hostname 10.0.0.5' ;;
  *) echo "hostname $2" ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "items::tests::an_ssh_alias_is_followed_to_its_host_or_named",
            ])
            .env(CHILD, &asked)
            .env("PATH", format!("{}:{path}", tmp.path().display()))
            .status()
            .unwrap();
        assert!(status.success());
    }
}
