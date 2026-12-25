//! Bringing a feature branch up to date with its base: merge the base in, list what
//! conflicts, and finish the merge once the conflicts are resolved.

use std::path::Path;

use crate::git::{Git, NETWORK_TIMEOUT, absolute, head_sha};
use crate::{Error, Result};

/// What merging the base branch in did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseMerge {
    /// The branch already had everything the base has.
    UpToDate,
    /// The base merged in cleanly; the new merge commit.
    Merged { commit: String },
    /// The merge stopped on conflicts in these files and is still in progress.
    Conflicts { files: Vec<String> },
}

/// Whether a merge is in progress (`MERGE_HEAD` exists).
pub fn merge_in_progress(dir: &Path) -> Result<bool> {
    let dir = absolute(dir)?;
    let out = Git::new(&dir, ["rev-parse", "--quiet", "--verify", "MERGE_HEAD"])
        .allow_exit(1)
        .run()?;
    Ok(out.code == 0)
}

/// Files git still lists as unmerged.
pub fn conflicted_files(dir: &Path) -> Result<Vec<String>> {
    let dir = absolute(dir)?;
    let out = Git::new(&dir, ["diff", "--name-only", "--diff-filter=U"]).run()?;
    Ok(out
        .text()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Files that still hold conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`) compared with
/// `HEAD`, staged or not, so a file someone `git add`ed without resolving still counts.
pub fn files_with_conflict_markers(dir: &Path) -> Result<Vec<String>> {
    let dir = absolute(dir)?;
    if head_sha(&dir)?.is_none() {
        return Ok(Vec::new());
    }
    // Exit 2 means `--check` found problems; whitespace errors are reported too.
    let out = Git::new(&dir, ["diff", "--check", "HEAD"])
        .allow_exit(2)
        .run()?;
    let mut files: Vec<String> = Vec::new();
    for line in out.text().lines() {
        if !line.contains("leftover conflict marker") {
            continue;
        }
        // `path:line: leftover conflict marker`
        let Some((path, _)) = line.rsplit_once(": leftover conflict marker") else {
            continue;
        };
        let path = path.rsplit_once(':').map_or(path, |(path, _)| path);
        if !files.iter().any(|known| known == path) {
            files.push(path.to_owned());
        }
    }
    Ok(files)
}

/// The ref to merge for `base`: `origin/<base>` when the remote has it (after a fetch),
/// otherwise the local branch.
fn base_ref(dir: &Path, base: &str) -> Result<String> {
    let has_origin = Git::new(dir, ["remote", "get-url", "origin"])
        .allow_exit(2)
        .run()?
        .code
        == 0;
    if has_origin {
        Git::new(dir, ["fetch", "--quiet", "origin"])
            .timeout(NETWORK_TIMEOUT)
            .run()?;
        let remote = format!("refs/remotes/origin/{base}");
        let found = Git::new(dir, ["rev-parse", "--quiet", "--verify"])
            .arg(&remote)
            .allow_exit(1)
            .run()?;
        if found.code == 0 {
            return Ok(format!("origin/{base}"));
        }
    }
    let local = format!("refs/heads/{base}");
    let found = Git::new(dir, ["rev-parse", "--quiet", "--verify"])
        .arg(&local)
        .allow_exit(1)
        .run()?;
    if found.code == 0 {
        Ok(base.to_owned())
    } else {
        Err(Error::InvalidInput(format!("no branch named {base}")))
    }
}

/// Merges the base branch (`origin/<base>` when the remote has it) into the checked-out
/// branch. On conflicts the merge stays in progress, for someone to resolve and finish with
/// [`finish_merge`] (or `git merge --abort`). A merge already in progress reports its
/// conflicts without merging again.
///
/// # Errors
/// [`Error::InvalidInput`] for a bad base name, uncommitted changes to tracked files, or a
/// base branch that doesn't exist; git's error when the fetch or merge fails otherwise.
pub fn merge_base_in(dir: &Path, base: &str) -> Result<BaseMerge> {
    if base.is_empty() || base.starts_with('-') {
        return Err(Error::InvalidInput(format!(
            "invalid base branch: {base:?}"
        )));
    }
    let dir = absolute(dir)?;
    if merge_in_progress(&dir)? {
        let mut files = conflicted_files(&dir)?;
        for file in files_with_conflict_markers(&dir)? {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        return Ok(BaseMerge::Conflicts { files });
    }
    let dirty = Git::new(&dir, ["status", "--porcelain", "--untracked-files=no"]).run()?;
    if !dirty.text().trim().is_empty() {
        return Err(Error::InvalidInput(
            "commit or stash the uncommitted changes before merging the base branch".to_owned(),
        ));
    }
    let target = base_ref(&dir, base)?;
    let before = head_sha(&dir)?;
    let merged = Git::new(&dir, ["merge", "--no-edit", "--no-ff", "--quiet"])
        .arg(&target)
        .allow_exit(1)
        .run()?;
    if merged.code != 0 {
        let files = conflicted_files(&dir)?;
        if files.is_empty() {
            if merge_in_progress(&dir)? {
                let _ = Git::new(&dir, ["merge", "--abort"]).run();
            }
            return Err(Error::Git {
                command: format!("merge {target}"),
                status: Some(merged.code),
                stderr: merged.raw_text(),
            });
        }
        return Ok(BaseMerge::Conflicts { files });
    }
    let after = head_sha(&dir)?;
    match after {
        Some(commit) if after != before => Ok(BaseMerge::Merged { commit }),
        _ => Ok(BaseMerge::UpToDate),
    }
}

/// Stages everything and commits the merge in progress with git's own message.
///
/// # Errors
/// [`Error::InvalidInput`] when no merge is in progress or a file still has conflicts or
/// conflict markers.
pub fn finish_merge(dir: &Path) -> Result<String> {
    let dir = absolute(dir)?;
    if !merge_in_progress(&dir)? {
        return Err(Error::InvalidInput("no merge in progress".to_owned()));
    }
    let mut left = conflicted_files(&dir)?;
    for file in files_with_conflict_markers(&dir)? {
        if !left.contains(&file) {
            left.push(file);
        }
    }
    if !left.is_empty() {
        return Err(Error::InvalidInput(format!(
            "conflicts are left in {}",
            left.join(", ")
        )));
    }
    Git::new(&dir, ["add", "-A"]).run()?;
    Git::new(&dir, ["commit", "--quiet", "--no-edit"]).run()?;
    head_sha(&dir)?.ok_or_else(|| Error::Parse("HEAD is missing after commit".to_string()))
}
