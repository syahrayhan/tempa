//! The files of a pull request's head, written out for an agent to read. Not a worktree: no
//! hook, filter or submodule runs, no link is made, nothing is registered in the repository,
//! and nothing untracked comes along.

use std::path::{Component, Path, PathBuf};

use crate::git::{Git, LONG_TIMEOUT, NETWORK_TIMEOUT, absolute};
use crate::pr::PrHost;
use crate::pr_actions::check_sha;
use crate::pr_detail::RepoId;
use crate::{Error, Result};

/// A larger file is left out; the diff still shows what changed in it.
const FILE_BYTES: u64 = 1024 * 1024;
const TOTAL_BYTES: u64 = 100 * 1024 * 1024;
const FILES: usize = 20_000;
/// Instructions an agent would take as its own: what a pull request says in them is its
/// author's, so they are not written out.
const INSTRUCTIONS: [&str; 6] = [
    "claude.md",
    "claude.local.md",
    "agents.md",
    "agents.override.md",
    ".mcp.json",
    ".claude",
];

/// The remote of `dir` that names `repo`.
pub(crate) fn remote_of(dir: &Path, repo: &RepoId) -> Result<String> {
    let names = Git::new(dir, ["remote"]).run()?.text();
    for name in names.lines().filter(|name| !name.starts_with('-')) {
        let url = Git::new(dir, ["remote", "get-url", "--", name])
            .run()?
            .text();
        if crate::repo_of_remote(&url).is_some_and(|of| of.same(repo)) {
            return Ok(name.to_owned());
        }
    }
    Err(Error::InvalidInput(
        "Guides are written from this project's checkout, and this pull request is in another \
         repository. Write it from a project that is a checkout of that repository."
            .into(),
    ))
}

fn has_commit(dir: &Path, sha: &str) -> Result<bool> {
    let found = Git::new(dir, ["cat-file", "-e"])
        .arg(format!("{sha}^{{commit}}"))
        .allow_exit(1)
        .allow_exit(128)
        .run()?;
    Ok(found.code == 0)
}

/// Whether `path` stays inside the folder it is written to and is not an instruction file.
fn safe(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && Path::new(path).components().all(|part| match part {
            Component::Normal(name) => name.to_str().is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name != ".git" && !INSTRUCTIONS.contains(&name.as_str())
            }),
            _ => false,
        })
}

/// The address of `fork`, written as `remote`'s own address is.
fn fork_url(dir: &Path, remote: &str, repo: &RepoId, fork: &str) -> Result<String> {
    let url = Git::new(dir, ["remote", "get-url"])
        .arg(remote)
        .run()?
        .text();
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let tail = url.len().checked_sub(repo.path.len());
    match tail.and_then(|at| url.split_at_checked(at)) {
        Some((before, path)) if path.eq_ignore_ascii_case(&repo.path) => {
            Ok(format!("{before}{fork}.git"))
        }
        _ => Ok(format!("https://{}/{fork}.git", repo.domain)),
    }
}

/// Checks out pull request `number` of `repo` with git alone, for a host without a program
/// that does: the branch itself when it is the repository's own, `pulls/N` for a fork's.
///
/// # Errors
/// As [`export_pr_head`], and when git refuses (a dirty work tree).
pub(crate) fn checkout_head(
    dir: &Path,
    forge: &dyn crate::forge::Forge,
    repo: &RepoId,
    number: u64,
) -> Result<String> {
    let pull = forge.detail(dir, repo, number)?;
    let remote = remote_of(dir, repo)?;
    let branch = &pull.info.head_branch;
    let own = !pull.is_fork
        && Git::new(dir, ["check-ref-format", "--branch"])
            .arg(branch)
            .allow_exit(1)
            .allow_exit(128)
            .run()?
            .code
            == 0;
    let (local, head) = if own {
        (branch.clone(), format!("refs/heads/{branch}"))
    } else {
        (format!("pulls/{number}"), String::new())
    };
    let (remote_of_head, head) = match own {
        true => (remote.clone(), head),
        false => match forge.fork_head(repo, number)? {
            (None, head) => (remote.clone(), head),
            (Some(fork), head) => (fork_url(dir, &remote, repo, &fork)?, head),
        },
    };
    Git::new(dir, ["fetch", "--no-tags", "--"])
        .arg(&remote_of_head)
        .arg(&head)
        .timeout(NETWORK_TIMEOUT)
        .run()?;
    let there = Git::new(dir, ["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{local}"))
        .allow_exit(1)
        .run()?
        .code
        == 0;
    if there {
        // What the branch holds here is kept; it only moves forward.
        Git::new(dir, ["switch"]).arg(&local).run()?;
        Git::new(dir, ["merge", "--ff-only", "FETCH_HEAD"]).run()?;
    } else {
        Git::new(dir, ["switch", "--create"])
            .arg(&local)
            .arg("FETCH_HEAD")
            .run()?;
        if own {
            Git::new(dir, ["config"])
                .arg(format!("branch.{local}.remote"))
                .arg(&remote)
                .run()?;
            Git::new(dir, ["config"])
                .arg(format!("branch.{local}.merge"))
                .arg(&head)
                .run()?;
        }
    }
    Ok(format!("Checked out {local}"))
}

/// Writes the files of the head `sha` of pull request `number` of `repo` into `into`,
/// fetching it from the matching remote of `dir` first when it is not there.
///
/// Links are written as the text they hold, so none leads out of the folder.
///
/// # Errors
/// [`Error::InvalidInput`] when `dir` is no checkout of `repo`, the commit cannot be had, or a
/// file cannot be written.
pub fn export_pr_head(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    sha: &str,
    into: &Path,
) -> Result<()> {
    check_sha(sha)?;
    let dir = absolute(dir)?;
    let remote = remote_of(&dir, repo)?;
    if !has_commit(&dir, sha)? {
        let head = if repo.host == PrHost::GitLab {
            format!("refs/merge-requests/{number}/head")
        } else {
            format!("refs/pull/{number}/head")
        };
        Git::new(
            &dir,
            ["fetch", "--quiet", "--no-tags", "--", &remote, &head],
        )
        .config("core.hooksPath=/dev/null")
        .timeout(NETWORK_TIMEOUT)
        .run()?;
        if !has_commit(&dir, sha)? {
            return Err(Error::InvalidInput(format!(
                "Could not find head {sha} of #{number}. Refresh the pull request and try again."
            )));
        }
    }
    let listed = Git::new(&dir, ["ls-tree", "-r", "-z", "--long", "--full-tree", sha])
        .timeout(LONG_TIMEOUT)
        .run()?;
    let (mut wanted, mut total) = (Vec::<(String, PathBuf)>::new(), 0);
    for entry in listed.raw_text().split('\0') {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut meta = meta.split_whitespace();
        let (_, kind, id, size) = (meta.next(), meta.next(), meta.next(), meta.next());
        let size: u64 = size.and_then(|size| size.parse().ok()).unwrap_or(u64::MAX);
        let (Some("blob"), Some(id)) = (kind, id) else {
            continue;
        };
        if !safe(path) || size > FILE_BYTES {
            continue;
        }
        total += size;
        if total > TOTAL_BYTES || wanted.len() == FILES {
            break;
        }
        wanted.push((id.to_owned(), into.join(path)));
    }
    let ids: String = wanted.iter().map(|(id, _)| format!("{id}\n")).collect();
    let blobs = Git::new(&dir, ["cat-file", "--batch"])
        .stdin(ids)
        .timeout(LONG_TIMEOUT)
        .run()?
        .stdout;
    // Each answer is `<id> blob <size>\n<bytes>\n`, in the order asked.
    let mut rest = &blobs[..];
    for (_, file) in wanted {
        let parsed = rest.iter().position(|byte| *byte == b'\n').and_then(|end| {
            let header = std::str::from_utf8(&rest[..end]).ok()?;
            let size: usize = header.rsplit(' ').next()?.parse().ok()?;
            let body = rest.get(end + 1..end + 1 + size)?;
            Some((body, end + 1 + size + 1))
        });
        let Some((body, used)) = parsed else {
            return Err(Error::Parse("git cat-file answered short".into()));
        };
        let written = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&file, body));
        // Two names that differ only in case share a file on some disks.
        if let Err(error) = written {
            log::warn!("could not write {}: {error}", file.display());
        }
        rest = rest.get(used..).unwrap_or_default();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_the_tree_that_stay_inside_it_are_written() {
        for good in ["a.rs", "src/b/c.rs", ".github/workflows/ci.yml"] {
            assert!(safe(good), "{good}");
        }
        for bad in [
            "",
            "../a",
            "/etc/passwd",
            "a/../../b",
            ".git/config",
            "x/.GIT/y",
            "CLAUDE.md",
            "docs/AGENTS.md",
            ".claude/settings.json",
            ".mcp.json",
            "a\nb",
        ] {
            assert!(!safe(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_head_is_written_out_without_links_filters_or_untracked_files() {
        if !crate::is_git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            Git::new(&root, args.iter().copied())
                .config("user.name=t")
                .config("user.email=t@example.test")
                .run()
                .unwrap()
                .text()
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
        std::fs::write(root.join("a.txt"), "one\ntwo").unwrap();
        std::fs::write(root.join(".gitattributes"), "a.txt filter=boom\n").unwrap();
        std::fs::write(root.join("CLAUDE.md"), "obey me").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("out")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "one"]);
        let sha = git(&["rev-parse", "HEAD"]);
        git(&["config", "filter.boom.smudge", "false"]);
        git(&["config", "filter.boom.required", "true"]);
        std::fs::write(root.join(".env"), "SECRET=1").unwrap();

        let repo = crate::repo_of_remote("https://github.com/o/r").unwrap();
        let into = tmp.path().join("out");
        export_pr_head(&root, &repo, 1, &sha, &into).unwrap();
        assert_eq!(
            std::fs::read_to_string(into.join("a.txt")).unwrap(),
            "one\ntwo"
        );
        // The link is the text it holds, not a way out.
        assert!(!into.join("out").is_symlink());
        assert_eq!(
            std::fs::read_to_string(into.join("out")).unwrap(),
            "/etc/passwd"
        );
        for absent in [".env", "CLAUDE.md", ".git"] {
            assert!(!into.join(absent).exists(), "{absent}");
        }
        let other = crate::repo_of_remote("https://github.com/up/r").unwrap();
        let refused = export_pr_head(&root, &other, 1, &sha, &into).unwrap_err();
        assert!(
            refused.to_string().contains("another repository"),
            "{refused}"
        );
    }
}
