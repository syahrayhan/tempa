//! Committing helpers.

use std::path::{Component, Path};

use crate::git::{
    Git, NETWORK_TIMEOUT, TempIndex, absolute, head_branch, head_sha, head_tree, index_entries,
    uncancellable,
};
use crate::repo::Repo;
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
    let tree = head_tree(&dir)?;
    let before = TempIndex::new(&dir, true)?;
    // A failed `add` writes nothing, so there is nothing to put back after one.
    Git::new(&dir, ["add", "-A"]).run()?;
    let added = uncancellable(|| index_entries(&dir))?;
    let committed = commit_index(&dir, message);
    // No commit was made, so what `add` staged goes back too.
    if committed.is_err()
        && let Err(error) = uncancellable(|| before.restore(&dir, &added, tree.as_deref()))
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
            Ok(Landed::Ours(sha)) => Ok(sha),
            // Git was stopped, so it never said whether that commit is the one asked for.
            Ok(Landed::Unproven(commit)) if matches!(error, Error::Io(_)) => {
                Err(Error::UnprovenCommit { commit })
            }
            _ => Err(error),
        },
    }
}

/// What a commit that did not report success left on `HEAD`.
enum Landed {
    /// `HEAD` did not move.
    Nothing,
    /// The commit of the message on top of the old `HEAD`, by its SHA.
    Ours(String),
    /// A commit that may be someone else's, by its short id and subject.
    Unproven(String),
}

fn landed(dir: &Path, before: Option<&str>, message: &str) -> Result<Landed> {
    let Some(head) = head_sha(dir)? else {
        return Ok(Landed::Nothing);
    };
    if before == Some(head.as_str()) {
        return Ok(Landed::Nothing);
    }
    let commit = Git::new(dir, ["log", "-1", "--format=%h %s%x00%P%x00%B"])
        .arg(&head)
        .run()?
        .raw_text();
    // Hooks may add to the message, so ours only has to be in it.
    let wanted = Git::new(dir, ["stripspace"]).stdin(message).run()?.text();
    let mut fields = commit.splitn(3, '\0');
    let (title, parents, body) = (fields.next(), fields.next(), fields.next());
    let ours = parents.and_then(|p| p.split_whitespace().next()) == before
        && body.is_some_and(|body| body.contains(&wanted));
    Ok(if ours {
        Landed::Ours(head)
    } else {
        Landed::Unproven(title.unwrap_or_default().to_string())
    })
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
    let Some(branch) = head_branch(&dir)? else {
        return Err(Error::InvalidInput(
            "cannot push a detached HEAD".to_string(),
        ));
    };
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
            // Full refs: a tag of the same name makes the short one ambiguous.
            .arg(format!("refs/heads/{branch}:refs/heads/{branch}"))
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

/// Fast-forwards the default branch checked out at `dir` to what was fetched.
/// `false` when it is left alone: another branch or none, no upstream, nothing
/// new, commits of its own, or any change in the checkout. Never merges,
/// rebases, stashes or runs a hook.
pub fn auto_pull(dir: &Path) -> Result<bool> {
    let dir = absolute(dir)?;
    let repo = Repo::discover(&dir)?;
    let Some(branch) = repo.current_branch()? else {
        return Ok(false);
    };
    if branch != repo.default_branch()? {
        return Ok(false);
    }
    let changes = Git::new(&dir, ["status", "--porcelain", "--untracked-files=normal"]).run()?;
    if !changes.stdout.is_empty() {
        return Ok(false);
    }
    // Exit 128: the branch tracks nothing.
    let counts = Git::new(
        &dir,
        ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    )
    .allow_exit(128)
    .run()?;
    let counts = counts.text();
    let mut counts = counts.split_whitespace();
    let (Some("0"), Some(behind)) = (counts.next(), counts.next()) else {
        return Ok(false);
    };
    if behind == "0" {
        return Ok(false);
    }
    // No hooks: what was just fetched would run unasked. No mergeoptions: with
    // `--squash` there the changes would end up staged and `HEAD` behind.
    let options = format!("branch.{branch}.mergeoptions=");
    Git::new(
        &dir,
        [
            "-c",
            &options,
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "merge.autostash=false",
            "merge",
            "--ff-only",
            "--no-squash",
            "--no-overwrite-ignore",
            "--quiet",
            "@{upstream}",
        ],
    )
    .run()?;
    Ok(true)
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
        add_hook(dir.path(), hook, body);
        std::fs::write(dir.path().join("staged.txt"), "a").unwrap();
        std::fs::write(dir.path().join("loose.txt"), "b").unwrap();
        stage_file(dir.path(), "staged.txt").unwrap();
        dir
    }

    fn add_hook(dir: &Path, hook: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let script = dir.join("hooks").join(hook);
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Commits everything and cancels once the hook runs.
    fn commit_and_cancel(dir: &Path) -> Result<String> {
        cancel_commit_of(dir, "change")
    }

    fn cancel_commit_of(dir: &Path, message: &str) -> Result<String> {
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
            crate::cancellable(cancel.clone(), || commit_all(dir, message))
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

    /// A terminal or an agent commits what was staged while the hook waits.
    #[test]
    fn a_failed_commit_leaves_the_index_alone_after_someone_else_committed_it() {
        for exit in [1, 0] {
            let dir = repo(
                "pre-commit",
                &format!("[ \"$INNER\" ] && exit 0\nINNER=1 git commit -q -m other\nexit {exit}"),
            );
            assert!(commit_all(dir.path(), "change").is_err(), "exit {exit}");
            assert_eq!(subject(dir.path()), "other");
            let status = Git::new(dir.path(), ["status", "--porcelain"])
                .run()
                .unwrap()
                .text();
            assert_eq!(status, "", "exit {exit}");
        }
    }

    fn assert_unproven(dir: &Path, result: Result<String>, subject: &str) {
        let short = Git::new(dir, ["rev-parse", "--short", "HEAD"])
            .run()
            .unwrap()
            .text();
        assert_eq!(
            result.unwrap_err().to_string(),
            format!(
                "Stopped. A new commit is on this branch: {short} {subject}. \
                 Check whether it is yours."
            )
        );
    }

    #[test]
    fn a_stopped_commit_with_a_rewritten_message_is_not_called_cancelled() {
        let dir = repo("post-commit", HANG);
        add_hook(dir.path(), "commit-msg", "echo reworded > \"$1\"");
        let result = commit_and_cancel(dir.path());
        assert_unproven(dir.path(), result, "reworded");
        assert_eq!(staged(dir.path()), "");
    }

    #[test]
    fn a_stopped_commit_with_a_stripped_message_is_not_called_cancelled() {
        let dir = repo("post-commit", HANG);
        Git::new(dir.path(), ["config", "commit.cleanup", "strip"])
            .run()
            .unwrap();
        let result = cancel_commit_of(dir.path(), "change\n\n#12 is fixed");
        assert_unproven(dir.path(), result, "change");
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

    #[test]
    fn the_branchs_merge_options_do_not_change_an_automatic_pull() {
        let dir = tempfile::tempdir().unwrap();
        let git = |at: &str, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path().join(at))
                .args(["-c", "user.name=T", "-c", "user.email=t@e"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git("", &["init", "-q", "-b", "main", "origin"]);
        git("origin", &["commit", "-q", "--allow-empty", "-m", "one"]);
        git("", &["clone", "-q", "origin", "clone"]);
        std::fs::write(dir.path().join("origin/two"), "2").unwrap();
        git("origin", &["add", "two"]);
        git("origin", &["commit", "-qm", "two"]);
        git("clone", &["fetch", "-q"]);
        git("clone", &["config", "branch.main.mergeoptions", "--squash"]);
        assert!(auto_pull(&dir.path().join("clone")).unwrap());
        assert_eq!(git("clone", &["status", "--porcelain"]), "");
        assert_eq!(
            git("clone", &["rev-parse", "HEAD"]),
            git("origin", &["rev-parse", "HEAD"])
        );
    }
}
