//! Repository discovery, branch queries and worktree management.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::git::{Git, absolute, head_branch, head_sha};
use crate::{Error, Result};

/// A git work tree attached to a repository (the main one or a linked one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    /// Absolute path of the work tree directory.
    pub path: PathBuf,
    /// Checked-out branch name without `refs/heads/`, or `None` when HEAD is detached.
    pub branch: Option<String>,
    /// The commit HEAD points at (empty for a bare entry).
    pub head: String,
    /// True for the repository's main work tree.
    pub is_main: bool,
    /// True when the worktree is locked (`git worktree lock`).
    pub locked: bool,
}

/// A discovered git repository, identified by the top level of its work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    root: PathBuf,
}

impl Repo {
    /// Finds the repository containing `path` using `git rev-parse --show-toplevel`.
    ///
    /// For a linked worktree this returns that worktree's own top level.
    ///
    /// # Errors
    /// [`Error::NotARepository`] when `path` is not inside a work tree.
    pub fn discover(path: impl AsRef<Path>) -> Result<Repo> {
        let path = path.as_ref();
        if !path.is_dir() {
            return Err(Error::InvalidInput(format!(
                "not a directory: {}",
                path.display()
            )));
        }
        match Git::new(path, ["rev-parse", "--show-toplevel"]).run() {
            Ok(out) => {
                let root = String::from_utf8_lossy(&out.stdout)
                    .trim_end_matches('\n')
                    .to_string();
                Ok(Repo {
                    root: PathBuf::from(root),
                })
            }
            Err(Error::Git { stderr, .. })
                if stderr.contains("not a git repository")
                    || stderr.contains("must be run in a work tree") =>
            {
                Err(Error::NotARepository(path.to_path_buf()))
            }
            Err(e) => Err(e),
        }
    }

    /// The top-level directory of the work tree.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The checked-out branch, or `None` when HEAD is detached.
    ///
    /// Works on a repository without commits (the branch is unborn but named).
    pub fn current_branch(&self) -> Result<Option<String>> {
        head_branch(&self.root)
    }

    /// The full SHA of HEAD, or `None` when the repository has no commits yet.
    pub fn head_commit(&self) -> Result<Option<String>> {
        head_sha(&self.root)
    }

    /// The branch new work should normally be based on.
    ///
    /// Uses the target of `origin/HEAD` when set, otherwise the first of `main` and `master`
    /// that exists locally, otherwise the current branch.
    ///
    /// # Errors
    /// [`Error::NoDefaultBranch`] when none of those apply (detached HEAD, no candidates).
    pub fn default_branch(&self) -> Result<String> {
        let origin = Git::new(
            &self.root,
            [
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
        .allow_exit(1)
        .run()?;
        if origin.code == 0 {
            let name = origin.text();
            return Ok(name.strip_prefix("origin/").unwrap_or(&name).to_string());
        }
        for candidate in ["main", "master"] {
            if branch_exists(&self.root, candidate)? {
                return Ok(candidate.to_string());
            }
        }
        self.current_branch()?.ok_or(Error::NoDefaultBranch)
    }

    /// Lists all work trees of the repository (main first), parsed from
    /// `git worktree list --porcelain`.
    pub fn list_worktrees(&self) -> Result<Vec<Worktree>> {
        // `-z` needs git 2.36; fall back to the newline format on older versions.
        let out = match Git::new(&self.root, ["worktree", "list", "--porcelain", "-z"]).run() {
            Ok(out) => out,
            Err(Error::Git { .. }) => {
                Git::new(&self.root, ["worktree", "list", "--porcelain"]).run()?
            }
            Err(e) => return Err(e),
        };
        Ok(parse_worktrees(&out.stdout))
    }

    /// Creates a linked worktree at `dir` for `branch`.
    ///
    /// When the branch does not exist it is created with `-b`, starting at `base_ref`
    /// (default: HEAD). When it exists it is checked out and `base_ref` is ignored. A relative
    /// `dir` is resolved against the repository root.
    ///
    /// # Errors
    /// [`Error::InvalidInput`] for an invalid branch name or a ref that looks like an option;
    /// [`Error::Git`] when git refuses (branch already checked out elsewhere, path exists, ...).
    pub fn create_worktree(
        &self,
        dir: &Path,
        branch: &str,
        base_ref: Option<&str>,
    ) -> Result<Worktree> {
        self.add_worktree(dir, branch, base_ref, true)
    }

    /// [`Repo::create_worktree`], with the files left out when `checkout` is false.
    pub(crate) fn add_worktree(
        &self,
        dir: &Path,
        branch: &str,
        base_ref: Option<&str>,
        checkout: bool,
    ) -> Result<Worktree> {
        validate_branch_name(&self.root, branch)?;
        if let Some(base) = base_ref {
            reject_option_like(base, "base ref")?;
        }
        let mut git = Git::new(&self.root, ["worktree", "add"]).timeout(crate::git::LONG_TIMEOUT);
        if !checkout {
            git = git.arg("--no-checkout");
        }
        if !branch_exists(&self.root, branch)? {
            git = git.arg("-b").arg(branch);
            git = git.arg("--").arg(dir);
            if let Some(base) = base_ref {
                git = git.arg(base);
            }
        } else {
            git = git.arg("--").arg(dir).arg(branch);
        }
        git.run()?;

        let wanted = absolute(&self.root.join(dir))?;
        let wanted = wanted.canonicalize().unwrap_or(wanted);
        self.list_worktrees()?
            .into_iter()
            .find(|wt| wt.path.canonicalize().unwrap_or_else(|_| wt.path.clone()) == wanted)
            .ok_or_else(|| {
                Error::Parse(format!(
                    "created worktree {} is missing from `git worktree list`",
                    dir.display()
                ))
            })
    }

    /// Removes the linked worktree at `dir` (`git worktree remove`).
    ///
    /// Without `force`, git refuses when the worktree has uncommitted changes or untracked
    /// files. With `force` they are discarded. Locked worktrees are never removed. The branch
    /// is kept.
    ///
    /// Git takes no worktree with filled submodules without `force`: their
    /// repositories are checked and cleared first, and it stays when anything
    /// in them exists only there.
    pub fn remove_worktree(&self, dir: &Path, force: bool) -> Result<()> {
        if !force && dir.join(".git").is_file() {
            crate::submodules::clear_submodules(dir)?;
        }
        // git's own last look before it deletes must not miss what the user's
        // settings hide from `status`.
        let mut git = Git::new(&self.root, ["worktree", "remove"])
            .config("status.showUntrackedFiles=normal")
            .config("core.fileMode=true");
        if force {
            git = git.arg("--force");
        }
        git.arg("--").arg(dir).run()?;
        Ok(())
    }

    /// Takes away a worktree made just now that nothing has worked in, also a
    /// half made or locked one, and `branch` when one was made for it. Runs
    /// even when the thread's work was cancelled.
    ///
    /// # Errors
    /// When the folder or the branch cannot be removed.
    pub fn discard_worktree(&self, dir: &Path, branch: Option<&str>) -> Result<()> {
        crate::git::uncancellable(|| {
            // Forced twice: `worktree add` holds its own lock while it works.
            let remove = || {
                Git::new(
                    &self.root,
                    ["worktree", "remove", "--force", "--force", "--"],
                )
                .arg(dir)
                .run()
            };
            if remove().is_err() {
                if dir.exists() {
                    std::fs::remove_dir_all(dir)?;
                }
                // Forgets the entry of a folder that is gone; fails when there
                // never was one.
                let _ = remove();
            }
            if let Some(branch) = branch
                && branch_exists(&self.root, branch)?
            {
                Git::new(&self.root, ["branch", "-D", "--"])
                    .arg(branch)
                    .run()?;
            }
            Ok(())
        })
    }
}

/// The commits of local branch `name` that no other branch, tag or
/// remote-tracking branch holds.
pub fn only_on_branch(dir: &Path, name: &str) -> Result<usize> {
    let full = format!("refs/heads/{name}");
    let count = Git::new(dir, ["rev-list", "--count", &full, "--not"])
        .arg(format!("--exclude={name}"))
        .args(&["--branches", "--tags", "--remotes"])
        .run()?
        .text();
    count
        .parse()
        .map_err(|_| Error::Parse(format!("not a commit count: {count:?}")))
}

/// Whether the remote-tracking branch `name` (`origin/x`) is there.
pub fn remote_branch_exists(dir: &Path, name: &str) -> Result<bool> {
    let full = format!("refs/remotes/{name}");
    let out = Git::new(dir, ["rev-parse", "--verify", "--quiet", &full])
        .allow_exit(1)
        .run()?;
    Ok(out.code == 0)
}

/// Whether the local branch `name` is there. One git call, however many
/// branches the repository has.
pub fn branch_exists(dir: &Path, name: &str) -> Result<bool> {
    let full = format!("refs/heads/{name}");
    let out = Git::new(dir, ["rev-parse", "--verify", "--quiet", &full])
        .allow_exit(1)
        .run()?;
    Ok(out.code == 0)
}

fn reject_option_like(value: &str, what: &str) -> Result<()> {
    if value.is_empty() || value.starts_with('-') {
        return Err(Error::InvalidInput(format!("invalid {what}: {value:?}")));
    }
    Ok(())
}

fn validate_branch_name(dir: &Path, name: &str) -> Result<()> {
    reject_option_like(name, "branch name")?;
    match Git::new(dir, ["check-ref-format", "--branch", name]).run() {
        Ok(_) => Ok(()),
        Err(Error::Git { stderr, .. }) => Err(Error::InvalidInput(format!(
            "invalid branch name {name:?}: {stderr}"
        ))),
        Err(e) => Err(e),
    }
}

/// Parses `git worktree list --porcelain` output, with either NUL (`-z`) or newline separators.
pub(crate) fn parse_worktrees(raw: &[u8]) -> Vec<Worktree> {
    let sep = if raw.contains(&0) { 0u8 } else { b'\n' };
    let mut result: Vec<Worktree> = Vec::new();
    let mut current: Option<Worktree> = None;

    let flush = |current: &mut Option<Worktree>, result: &mut Vec<Worktree>| {
        if let Some(mut wt) = current.take() {
            wt.is_main = result.is_empty();
            result.push(wt);
        }
    };

    for token in raw.split(|b| *b == sep) {
        if token.is_empty() {
            flush(&mut current, &mut result);
            continue;
        }
        let line = String::from_utf8_lossy(token);
        let (key, value) = line.split_once(' ').unwrap_or((&line, ""));
        match key {
            "worktree" => {
                flush(&mut current, &mut result);
                current = Some(Worktree {
                    path: PathBuf::from(value),
                    branch: None,
                    head: String::new(),
                    is_main: false,
                    locked: false,
                });
            }
            "HEAD" => {
                if let Some(wt) = current.as_mut() {
                    wt.head = value.to_string();
                }
            }
            "branch" => {
                if let Some(wt) = current.as_mut() {
                    wt.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_string(),
                    );
                }
            }
            "locked" => {
                if let Some(wt) = current.as_mut() {
                    wt.locked = true;
                }
            }
            _ => {}
        }
    }
    flush(&mut current, &mut result);
    result
}

/// Points the worktrees at `dirs` and the repository at `root` at each other
/// again, after the repository moved.
pub fn repair_worktrees(root: &Path, dirs: &[PathBuf]) -> Result<()> {
    let root = absolute(root)?;
    let mut git = Git::new(&root, ["worktree", "repair"]);
    for dir in dirs {
        git = git.arg(dir);
    }
    git.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_newline_format() {
        let raw = b"worktree /r\nHEAD abc\nbranch refs/heads/main\n\nworktree /r-wt\nHEAD def\ndetached\nlocked because\n\n";
        let wts = parse_worktrees(raw);
        assert_eq!(wts.len(), 2);
        assert!(wts[0].is_main && !wts[0].locked);
        assert_eq!(wts[0].branch.as_deref(), Some("main"));
        assert!(!wts[1].is_main && wts[1].locked);
        assert_eq!(wts[1].branch, None);
        assert_eq!(wts[1].head, "def");
    }

    #[test]
    fn parses_nul_format_with_spaces_in_path() {
        let raw = b"worktree /my repo\0HEAD abc\0branch refs/heads/feat/x\0\0worktree /my repo wt\0HEAD abc\0detached\0\0";
        let wts = parse_worktrees(raw);
        assert_eq!(wts[0].path, PathBuf::from("/my repo"));
        assert_eq!(wts[0].branch.as_deref(), Some("feat/x"));
        assert_eq!(wts[1].path, PathBuf::from("/my repo wt"));
    }
}
