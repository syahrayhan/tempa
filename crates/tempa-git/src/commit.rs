//! Committing helpers.

use std::path::{Component, Path};

use crate::git::{
    Git, NETWORK_TIMEOUT, TempIndex, absolute, head_sha, index_entries, uncancellable,
};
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
    let before = TempIndex::new(&dir, true)?;
    // A failed `add` writes nothing, so there is nothing to put back after one.
    Git::new(&dir, ["add", "-A"]).run()?;
    let added = uncancellable(|| index_entries(&dir))?;
    let committed = commit_index(&dir, message);
    // No commit was made, so what `add` staged goes back too.
    if committed.is_err()
        && let Err(error) = uncancellable(|| before.restore(&dir, &added))
    {
        log::warn!("couldn't restore the index after a failed commit: {error}");
    }
    committed
}

/// Commits what is staged.
fn commit_index(dir: &Path, message: &str) -> Result<String> {
    let staged = Git::new(dir, ["diff", "--cached", "--quiet"])
        .allow_exit(1)
        .run()?;
    if staged.code == 0 {
        return Err(Error::NothingToCommit);
    }
    let before = head_sha(dir)?;
    let run = Git::new(dir, ["commit", "--quiet", "-m"])
        .arg(message)
        .run();
    match run {
        Ok(_) => uncancellable(|| head_sha(dir))?
            .ok_or_else(|| Error::Parse("HEAD is missing after commit".to_string())),
        // A cancel or timeout can arrive after git wrote the commit.
        Err(error) => match uncancellable(|| landed(dir, before.as_deref(), message)) {
            Ok(Some(sha)) => Ok(sha),
            _ => Err(error),
        },
    }
}

/// `HEAD`, when it is the commit of `message` on top of `before`. Anyone else's commit that
/// arrived meanwhile is not.
fn landed(dir: &Path, before: Option<&str>, message: &str) -> Result<Option<String>> {
    let Some(head) = head_sha(dir)? else {
        return Ok(None);
    };
    let commit = Git::new(dir, ["log", "-1", "--format=%P%x00%B"])
        .arg(&head)
        .run()?
        .raw_text();
    // Hooks may add to the message, so ours only has to be in it.
    let wanted = Git::new(dir, ["stripspace"]).stdin(message).run()?.text();
    let ours = commit.split_once('\0').is_some_and(|(parents, body)| {
        parents.split_whitespace().next() == before && body.contains(&wanted)
    });
    Ok(ours.then_some(head))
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
    commit_index(&absolute(dir)?, message)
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Leaves a marker and hangs.
    const HANG: &str = "touch .git/hook-ran\nexec sleep 30";
    /// Puts someone else's commit on the branch.
    const OTHER_COMMIT: &str =
        "git update-ref HEAD $(git commit-tree -p HEAD -m other 'HEAD^{tree}')";

    /// A repository with `staged.txt` in the index, `loose.txt` not, and a `hook` that
    /// runs `body`.
    fn repo(hook: &str, body: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q", "-b", "feature"][..],
            &["config", "user.name", "T"],
            &["config", "user.email", "t@e"],
            &["config", "commit.gpgsign", "false"],
            &["config", "core.hooksPath", "hooks"],
            &["commit", "-q", "--allow-empty", "-m", "initial"],
        ] {
            Git::new(dir.path(), args).run().unwrap();
        }
        std::fs::create_dir(dir.path().join("hooks")).unwrap();
        let script = dir.path().join("hooks").join(hook);
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("staged.txt"), "a").unwrap();
        std::fs::write(dir.path().join("loose.txt"), "b").unwrap();
        stage_file(dir.path(), "staged.txt").unwrap();
        dir
    }

    /// Commits everything and cancels once the hook runs.
    fn commit_and_cancel(dir: &Path) -> Result<String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let marker = dir.join(".git/hook-ran");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..1000 {
                    if marker.exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                cancel.store(true, Ordering::Relaxed);
            });
            crate::cancellable(cancel.clone(), || commit_all(dir, "change"))
        })
    }

    fn staged(dir: &Path) -> String {
        Git::new(dir, ["diff", "--cached", "--name-only"])
            .run()
            .unwrap()
            .text()
    }

    #[test]
    fn a_cancelled_commit_leaves_the_index_as_it_was() {
        let dir = repo("pre-commit", HANG);
        let head = head_sha(dir.path()).unwrap();
        assert!(commit_and_cancel(dir.path()).is_err());
        assert_eq!(head_sha(dir.path()).unwrap(), head);
        assert_eq!(staged(dir.path()), "staged.txt");
    }

    #[test]
    fn a_commit_that_finished_is_not_reported_as_cancelled() {
        let dir = repo("post-commit", HANG);
        let sha = commit_and_cancel(dir.path()).unwrap();
        assert_eq!(head_sha(dir.path()).unwrap(), Some(sha));
        assert_eq!(staged(dir.path()), "");
    }

    fn subject(dir: &Path) -> String {
        Git::new(dir, ["log", "-1", "--format=%s"])
            .run()
            .unwrap()
            .text()
    }

    #[test]
    fn a_rejected_commit_is_an_error_when_another_one_lands() {
        let dir = repo("pre-commit", &format!("{OTHER_COMMIT}\nexit 1"));
        assert!(matches!(
            commit_all(dir.path(), "change"),
            Err(Error::Git { .. })
        ));
        assert_eq!(subject(dir.path()), "other");
        assert_eq!(staged(dir.path()), "staged.txt");
    }

    #[test]
    fn a_cancelled_commit_is_not_taken_for_another_one() {
        let dir = repo("pre-commit", &format!("{OTHER_COMMIT}\n{HANG}"));
        assert!(commit_and_cancel(dir.path()).is_err());
        assert_eq!(subject(dir.path()), "other");
        assert_eq!(staged(dir.path()), "staged.txt");
    }

    #[test]
    fn staging_done_during_the_commit_is_kept() {
        let dir = repo(
            "pre-commit",
            "echo late > late.txt\ngit add late.txt\nexit 1",
        );
        assert!(commit_all(dir.path(), "change").is_err());
        assert_eq!(
            staged(dir.path()),
            "hooks/pre-commit\nlate.txt\nloose.txt\nstaged.txt"
        );
    }

    #[test]
    fn the_index_is_not_written_under_someone_elses_lock() {
        let dir = repo("pre-commit", "touch .git/index.lock\nexit 1");
        assert!(matches!(
            commit_all(dir.path(), "change"),
            Err(Error::Git { .. })
        ));
        assert!(dir.path().join(".git/index.lock").exists());
        assert_eq!(
            staged(dir.path()),
            "hooks/pre-commit\nloose.txt\nstaged.txt"
        );
    }
}
