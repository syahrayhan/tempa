//! Committing helpers.

use std::path::{Component, Path};

use crate::git::{Git, NETWORK_TIMEOUT, absolute, head_sha};
use crate::{Error, Result};

/// Stages everything (`git add -A`) and commits it, returning the new commit's SHA.
///
/// Uses the user's git configuration (identity, signing, hooks). Use
/// [`is_protected_branch`](crate::is_protected_branch) beforehand to warn about committing to
/// `main`.
///
/// # Errors
/// [`Error::NothingToCommit`] when the work tree matches `HEAD`; [`Error::InvalidInput`] for an
/// empty message.
pub fn commit_all(worktree: &Path, message: &str) -> Result<String> {
    if message.trim().is_empty() {
        return Err(Error::InvalidInput("empty commit message".to_string()));
    }
    let dir = absolute(worktree)?;
    Git::new(&dir, ["add", "-A"]).run()?;
    let staged = Git::new(&dir, ["diff", "--cached", "--quiet"])
        .allow_exit(1)
        .run()?;
    if staged.code == 0 {
        return Err(Error::NothingToCommit);
    }
    Git::new(&dir, ["commit", "--quiet", "-m"])
        .arg(message)
        .run()?;
    head_sha(&dir)?.ok_or_else(|| Error::Parse("HEAD is missing after commit".to_string()))
}

fn check_path(path: &str) -> Result<()> {
    if path.is_empty() || path.contains('\0') {
        return Err(Error::InvalidInput(format!("invalid path: {path:?}")));
    }
    Ok(())
}

/// Stages one path (`git add -- <path>`); a deleted file stages its removal.
pub fn stage_file(dir: &Path, path: &str) -> Result<()> {
    check_path(path)?;
    let dir = absolute(dir)?;
    Git::new(&dir, ["add", "--"]).arg(path).run()?;
    Ok(())
}

/// Removes one path from the index, keeping the work tree file.
///
/// Uses `git reset HEAD -- <path>`, or `git rm --cached` when the repository has no commit yet.
pub fn unstage_file(dir: &Path, path: &str) -> Result<()> {
    check_path(path)?;
    let dir = absolute(dir)?;
    if head_sha(&dir)?.is_some() {
        Git::new(&dir, ["reset", "--quiet", "HEAD", "--"])
            .arg(path)
            .run()?;
    } else {
        Git::new(&dir, ["rm", "--cached", "-r", "--quiet", "--"])
            .arg(path)
            .run()?;
    }
    Ok(())
}

/// Throws away the work tree changes of one path. This cannot be undone.
///
/// A tracked path is restored from the index (`git checkout -- <path>`). An untracked file is
/// deleted, an untracked directory is cleaned with `git clean`. Paths must be relative to `dir`,
/// without `..` and not inside `.git`, and must resolve to a location inside the work tree.
///
/// # Errors
/// [`Error::InvalidInput`] for unsafe paths or a path that does not exist.
pub fn discard_file(dir: &Path, path: &str) -> Result<()> {
    check_path(path)?;
    let rel = Path::new(path);
    let unsafe_component = rel.components().any(|c| match c {
        Component::Normal(n) => n == ".git",
        Component::CurDir => false,
        _ => true,
    });
    if unsafe_component {
        return Err(Error::InvalidInput(format!("unsafe path: {path:?}")));
    }
    let dir = absolute(dir)?;
    let tracked = Git::new(&dir, ["ls-files", "--error-unmatch", "--"])
        .arg(path)
        .allow_exit(1)
        .run()?
        .code
        == 0;
    if tracked {
        Git::new(&dir, ["checkout", "--"]).arg(path).run()?;
        return Ok(());
    }

    let target = dir.join(rel);
    let root = Git::new(&dir, ["rev-parse", "--show-toplevel"])
        .run()?
        .text();
    let root = std::fs::canonicalize(root)?;
    let parent = target
        .parent()
        .ok_or_else(|| Error::InvalidInput(format!("unsafe path: {path:?}")))?;
    let parent = std::fs::canonicalize(parent)
        .map_err(|_| Error::InvalidInput(format!("path not found: {path:?}")))?;
    if !parent.starts_with(&root) {
        return Err(Error::InvalidInput(format!(
            "path outside work tree: {path:?}"
        )));
    }
    // Do not follow a final symlink: removing it must not touch its target.
    let meta = std::fs::symlink_metadata(&target)
        .map_err(|_| Error::InvalidInput(format!("path not found: {path:?}")))?;
    if meta.is_dir() {
        Git::new(&dir, ["clean", "--quiet", "-f", "-d", "--"])
            .arg(path)
            .run()?;
    } else {
        std::fs::remove_file(&target)?;
    }
    Ok(())
}

/// Commits what is currently staged (no `git add`) and returns the new commit's SHA.
///
/// # Errors
/// [`Error::NothingToCommit`] when the index matches `HEAD`; [`Error::InvalidInput`] for an
/// empty message.
pub fn commit_staged(dir: &Path, message: &str) -> Result<String> {
    if message.trim().is_empty() {
        return Err(Error::InvalidInput("empty commit message".to_string()));
    }
    let dir = absolute(dir)?;
    let staged = Git::new(&dir, ["diff", "--cached", "--quiet"])
        .allow_exit(1)
        .run()?;
    if staged.code == 0 {
        return Err(Error::NothingToCommit);
    }
    Git::new(&dir, ["commit", "--quiet", "-m"])
        .arg(message)
        .run()?;
    head_sha(&dir)?.ok_or_else(|| Error::Parse("HEAD is missing after commit".to_string()))
}

/// Pushes the current branch without forcing and returns git's porcelain summary.
///
/// With an upstream configured it pushes to that remote branch. Without one it runs
/// `git push -u origin <branch>`. A non-fast-forward push fails; it is never forced.
///
/// # Errors
/// [`Error::InvalidInput`] on a detached `HEAD` or an upstream on the local repository
/// itself; [`Error::Git`] when the push is rejected or fails.
pub fn push_branch(dir: &Path) -> Result<String> {
    let dir = absolute(dir)?;
    let head = Git::new(&dir, ["symbolic-ref", "--quiet", "--short", "HEAD"])
        .allow_exit(1)
        .run()?;
    if head.code != 0 {
        return Err(Error::InvalidInput(
            "cannot push a detached HEAD".to_string(),
        ));
    }
    let branch = head.text();
    let config = |key: &str| -> Result<String> {
        Ok(Git::new(&dir, ["config", "--get"])
            .arg(format!("branch.{branch}.{key}"))
            .allow_exit(1)
            .run()?
            .text())
    };
    let (remote, merge) = (config("remote")?, config("merge")?);
    let out = if remote.is_empty() || merge.is_empty() {
        Git::new(&dir, ["push", "--porcelain", "-u", "origin"])
            .arg(&branch)
            .timeout(NETWORK_TIMEOUT)
            .run()?
    } else if remote == "." {
        return Err(Error::InvalidInput(format!(
            "branch {branch} tracks a local branch; nothing to push"
        )));
    } else {
        Git::new(&dir, ["push", "--porcelain"])
            .arg(&remote)
            .arg(format!("refs/heads/{branch}:{merge}"))
            .timeout(NETWORK_TIMEOUT)
            .run()?
    };
    Ok(out.text())
}

/// How many commits `HEAD` has that its upstream branch lacks; `None` when the branch has no
/// upstream yet (or `HEAD` is detached), so it has never been pushed.
pub fn commits_ahead_of_upstream(dir: &Path) -> Result<Option<u32>> {
    let dir = absolute(dir)?;
    let upstream = Git::new(
        &dir,
        [
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .allow_exit(128)
    .run()?;
    if upstream.code != 0 || upstream.text().is_empty() {
        return Ok(None);
    }
    let count = Git::new(&dir, ["rev-list", "--count", "@{upstream}..HEAD"])
        .run()?
        .text();
    count
        .parse()
        .map(Some)
        .map_err(|_| Error::Parse(format!("bad rev-list count: {count:?}")))
}

/// Subjects of the commits on `HEAD` since it left `base`, oldest first, at most `limit`.
///
/// # Errors
/// [`Error::InvalidInput`] when `base` is empty or starts with `-`.
pub fn commit_subjects_since(dir: &Path, base: &str, limit: usize) -> Result<Vec<String>> {
    if base.is_empty() || base.starts_with('-') {
        return Err(Error::InvalidInput(format!("invalid ref: {base:?}")));
    }
    let dir = absolute(dir)?;
    let merge_base = Git::new(&dir, ["merge-base", "HEAD", base]).run()?.text();
    let log = Git::new(&dir, ["log", "--reverse", "--format=%s"])
        .arg(format!("{merge_base}..HEAD"))
        .run()?
        .text();
    let mut subjects: Vec<String> = log
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if subjects.len() > limit {
        subjects.drain(..subjects.len() - limit);
    }
    Ok(subjects)
}

/// Fetches `origin` and prunes remote-tracking branches that no longer exist there.
pub fn fetch_origin(dir: &Path) -> Result<()> {
    let dir = absolute(dir)?;
    Git::new(&dir, ["fetch", "--quiet", "--prune", "origin"])
        .timeout(NETWORK_TIMEOUT)
        .run()?;
    Ok(())
}
