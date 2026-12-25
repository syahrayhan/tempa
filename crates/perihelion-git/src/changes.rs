//! Working-tree change listing and unified diffs.
//!
//! All functions compare the *work tree* (tracked, modified and untracked files, honouring
//! ignore rules) with `HEAD`. They do so by staging the work tree into a throwaway index and
//! diffing the resulting tree, so the user's real index is never modified. This also gives
//! rename detection for files that are not staged. Each call hashes changed files, so very large
//! trees make polling expensive.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::git::{Git, absolute, diff_base, empty_tree, head_sha, snapshot_tree};
use crate::repo::Repo;
use crate::{Error, Result, checkpoint};

/// What happened to a file relative to `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// A new file that is staged in the real index.
    Added,
    /// Content or mode changed (also used for type changes).
    Modified,
    /// The file was removed.
    Deleted,
    /// The file moved (and possibly changed); see [`FileChange::old_path`].
    Renamed,
    /// A new file that git does not track yet and is not ignored.
    Untracked,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    /// Repository-relative path using `/` separators (lossy UTF-8).
    pub path: String,
    /// The previous path for [`ChangeKind::Renamed`].
    pub old_path: Option<String>,
    /// What happened to the file.
    pub kind: ChangeKind,
    /// Added lines (0 for binary files).
    pub additions: u32,
    /// Removed lines (0 for binary files).
    pub deletions: u32,
    /// True when git treats the file as binary.
    pub binary: bool,
}

/// Lists changes of the work tree at `worktree` (any directory inside it) against `HEAD`.
///
/// Untracked text files count all their lines as additions. The result is sorted by path.
/// On a repository without commits everything counts as added or untracked.
pub fn status(worktree: &Path) -> Result<Vec<FileChange>> {
    let dir = absolute(worktree)?;
    let base = diff_base(&dir)?;
    let tree = snapshot_tree(&dir)?;

    let name_status = Git::new(
        &dir,
        [
            "diff-tree",
            "-r",
            "-M",
            "--name-status",
            "-z",
            "--no-ext-diff",
            &base,
            &tree,
        ],
    )
    .run()?;
    let entries = parse_name_status(&name_status.stdout)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let numstat = Git::new(
        &dir,
        [
            "diff-tree",
            "-r",
            "-M",
            "--numstat",
            "-z",
            "--no-ext-diff",
            &base,
            &tree,
        ],
    )
    .run()?;
    let counts = parse_numstat(&numstat.stdout)?;

    // New files that are in the real index are "added"; the rest are "untracked".
    let staged_added: HashSet<String> = if entries.iter().any(|e| e.status == 'A') {
        let out = Git::new(
            &dir,
            [
                "diff",
                "--cached",
                "--name-only",
                "-z",
                "--diff-filter=A",
                "--no-renames",
            ],
        )
        .run()?;
        split_nul(&out.stdout).map(lossy).collect()
    } else {
        HashSet::new()
    };

    let mut changes: Vec<FileChange> = entries
        .into_iter()
        .map(|e| {
            let (additions, deletions, binary) =
                counts.get(&e.path).copied().unwrap_or((0, 0, false));
            let kind = match e.status {
                'A' if staged_added.contains(&e.path) => ChangeKind::Added,
                'A' => ChangeKind::Untracked,
                'D' => ChangeKind::Deleted,
                'R' => ChangeKind::Renamed,
                _ => ChangeKind::Modified,
            };
            FileChange {
                path: e.path,
                old_path: e.old_path,
                kind,
                additions,
                deletions,
                binary,
            }
        })
        .collect();
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(changes)
}

/// Unified patch for one path of the work tree against `HEAD`.
///
/// Works for modified, added, untracked and deleted files; untracked files appear as new files.
/// The path is repository-relative (an absolute path inside the work tree is accepted). Because
/// the diff is limited to this single path, a rename shows up as an addition or a deletion
/// here; use [`diff_all`] to see renames. Returns an empty string when the path is unchanged.
pub fn diff_file(worktree: &Path, path: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&diff_file_bytes(worktree, path)?).into_owned())
}

/// [`diff_file`] as git wrote it, with bytes that are not UTF-8 untouched.
pub(crate) fn diff_file_bytes(worktree: &Path, path: &str) -> Result<Vec<u8>> {
    if path.is_empty() {
        return Err(Error::InvalidInput("empty path".to_string()));
    }
    let root = Repo::discover(worktree)?.root().to_path_buf();
    let rel = Path::new(path)
        .strip_prefix(&root)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(path);
    let base = diff_base(&root)?;
    let tree = snapshot_tree(&root)?;
    Ok(diff_command(&root, &base, &tree, Some(rel), false)
        .run()?
        .stdout)
}

/// The text `path` has at `HEAD`, or `None` when `HEAD` has no file there (a new file, or a
/// repository without commits). Bytes that are not UTF-8 are read lossily.
///
/// The path is repository-relative (an absolute path inside the work tree is accepted).
pub fn head_text(worktree: &Path, path: &str) -> Result<Option<String>> {
    if path.is_empty() {
        return Err(Error::InvalidInput("empty path".to_string()));
    }
    let root = Repo::discover(worktree)?.root().to_path_buf();
    let rel = Path::new(path)
        .strip_prefix(&root)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(path);
    if head_sha(&root)?.is_none() {
        return Ok(None);
    }
    let spec = format!("HEAD:{rel}");
    let blob = Git::new(&root, ["rev-parse", "--verify", "--quiet", spec.as_str()])
        .allow_exit(1)
        .allow_exit(128)
        .run()?;
    if blob.code != 0 {
        return Ok(None);
    }
    let id = blob.text();
    let kind = Git::new(&root, ["cat-file", "-t", id.as_str()])
        .run()?
        .text();
    if kind != "blob" {
        return Ok(None);
    }
    Ok(Some(
        Git::new(&root, ["cat-file", "blob", id.as_str()])
            .run()?
            .raw_text(),
    ))
}

/// Which change [`diff_range`] describes.
#[derive(Debug, Clone, Copy)]
pub enum DiffRange<'a> {
    /// The work tree against `HEAD`.
    Uncommitted,
    /// The work tree against the checkpoint with this id.
    Checkpoint(&'a str),
    /// What changed from the first checkpoint to the second.
    Checkpoints(&'a str, &'a str),
    /// Everything since `HEAD` left this base: commits plus uncommitted and untracked work.
    BranchBase(&'a str),
    /// What this commit changed against its first parent (everything, for a root commit).
    Commit(&'a str),
}

/// Unified patch of `range`, with rename detection. `ignore_whitespace` hides edits that only
/// change whitespace (`git diff -w`); such a patch is for reading, not for applying.
///
/// # Errors
/// [`Error::InvalidInput`] for an empty or option-like base, or a commit id that is not
/// hexadecimal.
pub fn diff_range(
    worktree: &Path,
    range: DiffRange<'_>,
    ignore_whitespace: bool,
) -> Result<String> {
    let dir = absolute(worktree)?;
    let (from, to) = match range {
        DiffRange::Uncommitted => (diff_base(&dir)?, snapshot_tree(&dir)?),
        DiffRange::Checkpoint(id) => (checkpoint::resolve(&dir, id)?.id, snapshot_tree(&dir)?),
        DiffRange::Checkpoints(from, to) => (
            checkpoint::resolve(&dir, from)?.id,
            checkpoint::resolve(&dir, to)?.id,
        ),
        DiffRange::BranchBase(base) => {
            if base.is_empty() || base.starts_with('-') {
                return Err(Error::InvalidInput(format!("invalid ref: {base:?}")));
            }
            let merge_base = Git::new(&dir, ["merge-base", "HEAD", base]).run()?.text();
            (merge_base, snapshot_tree(&dir)?)
        }
        DiffRange::Commit(id) => {
            if id.len() < 4 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(Error::InvalidInput(format!("invalid commit: {id:?}")));
            }
            let parent = Git::new(&dir, ["rev-parse", "--verify", "--quiet"])
                .arg(format!("{id}^1"))
                .allow_exit(1)
                .run()?;
            let parent = if parent.code == 0 {
                parent.text()
            } else {
                empty_tree(&dir)?
            };
            (parent, id.to_string())
        }
    };
    Ok(diff_command(&dir, &from, &to, None, ignore_whitespace)
        .run()?
        .raw_text())
}

/// Unified patch for every change of the work tree against `HEAD`, with rename detection.
pub fn diff_all(worktree: &Path) -> Result<String> {
    diff_range(worktree, DiffRange::Uncommitted, false)
}

/// Unified patch between two refs (`git diff from_ref to_ref`), with rename detection.
///
/// # Errors
/// [`Error::InvalidInput`] when a ref is empty or starts with `-`.
pub fn diff_between(worktree: &Path, from_ref: &str, to_ref: &str) -> Result<String> {
    for r in [from_ref, to_ref] {
        if r.is_empty() || r.starts_with('-') {
            return Err(Error::InvalidInput(format!("invalid ref: {r:?}")));
        }
    }
    let dir = absolute(worktree)?;
    patch_between(&dir, from_ref, to_ref)
}

/// Runs a deterministic `git diff <a> <b>` between two tree-ish values.
pub(crate) fn patch_between(dir: &Path, a: &str, b: &str) -> Result<String> {
    Ok(diff_command(dir, a, b, None, false).run()?.raw_text())
}

fn diff_command<'a>(
    dir: &'a Path,
    a: &str,
    b: &str,
    path: Option<&str>,
    ignore_whitespace: bool,
) -> Git<'a> {
    let mut git = Git::new(
        dir,
        [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            "--unified=3",
            "--inter-hunk-context=0",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ],
    );
    if ignore_whitespace {
        git = git.arg("--ignore-all-space");
    }
    git = git.arg(a).arg(b).arg("--");
    if let Some(p) = path {
        git = git.arg(p);
    }
    git
}

struct NameStatus {
    status: char,
    old_path: Option<String>,
    path: String,
}

fn split_nul(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut parts: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    if parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts.into_iter()
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn parse_name_status(raw: &[u8]) -> Result<Vec<NameStatus>> {
    let mut tokens = split_nul(raw);
    let mut entries = Vec::new();
    while let Some(status) = tokens.next() {
        let letter = status
            .first()
            .map(|b| *b as char)
            .ok_or_else(|| Error::Parse("empty status token".to_string()))?;
        let missing = || Error::Parse("truncated --name-status output".to_string());
        if matches!(letter, 'R' | 'C') {
            let old = tokens.next().ok_or_else(missing)?;
            let new = tokens.next().ok_or_else(missing)?;
            entries.push(NameStatus {
                status: letter,
                old_path: Some(lossy(old)),
                path: lossy(new),
            });
        } else {
            let path = tokens.next().ok_or_else(missing)?;
            entries.push(NameStatus {
                status: letter,
                old_path: None,
                path: lossy(path),
            });
        }
    }
    Ok(entries)
}

/// Parses `--numstat -z` into `path -> (additions, deletions, binary)`, keyed by the new path.
fn parse_numstat(raw: &[u8]) -> Result<HashMap<String, (u32, u32, bool)>> {
    let mut tokens = split_nul(raw);
    let mut map = HashMap::new();
    while let Some(token) = tokens.next() {
        let text = lossy(token);
        let mut parts = text.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(Error::Parse(format!("bad --numstat record: {text:?}")));
        };
        let path = if path.is_empty() {
            // Rename: the next two tokens are the old and the new path.
            let _old = tokens.next();
            lossy(
                tokens
                    .next()
                    .ok_or_else(|| Error::Parse("truncated --numstat output".to_string()))?,
            )
        } else {
            path.to_string()
        };
        let binary = add == "-" && del == "-";
        let parse = |s: &str| s.parse::<u32>().unwrap_or(0);
        map.insert(path, (parse(add), parse(del), binary));
    }
    Ok(map)
}

/// The branch a work tree's work is measured against: `origin/<default>` when that remote
/// branch is known, else the local default branch (see [`crate::Repo::default_branch`]).
/// `None` when `HEAD` is on the default branch itself, is detached, or no default is known.
pub fn branch_base(worktree: &Path) -> Result<Option<String>> {
    let dir = absolute(worktree)?;
    let repo = Repo::discover(&dir)?;
    let Some(current) = repo.current_branch()? else {
        return Ok(None);
    };
    let Ok(default) = repo.default_branch() else {
        return Ok(None);
    };
    if current == default {
        return Ok(None);
    }
    for (reference, name) in [
        (
            format!("refs/remotes/origin/{default}"),
            format!("origin/{default}"),
        ),
        (format!("refs/heads/{default}"), default.clone()),
    ] {
        let found = Git::new(&dir, ["rev-parse", "--verify", "--quiet", &reference])
            .allow_exit(1)
            .run()?;
        if found.code == 0 {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Unified patch of everything the current branch changed since it left `base`: the commits
/// since their merge base plus uncommitted and untracked work, with rename detection.
///
/// # Errors
/// [`Error::InvalidInput`] when `base` is empty or starts with `-`; a git error when the two
/// have no common history.
pub fn diff_since_branch_base(worktree: &Path, base: &str) -> Result<String> {
    diff_range(worktree, DiffRange::BranchBase(base), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_name_status_with_rename() {
        let raw = b"M\0src/a.rs\0R090\0old name.txt\0new name.txt\0D\0gone\0";
        let e = parse_name_status(raw).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[1].status, 'R');
        assert_eq!(e[1].old_path.as_deref(), Some("old name.txt"));
        assert_eq!(e[1].path, "new name.txt");
        assert!(parse_name_status(b"R100\0only-one\0").is_err());
    }

    #[test]
    fn parses_numstat_with_rename_and_binary() {
        let raw = b"3\t1\tsrc/a.rs\0-\t-\timg.png\x000\t0\t\0old\0new\0";
        let m = parse_numstat(raw).unwrap();
        assert_eq!(m["src/a.rs"], (3, 1, false));
        assert_eq!(m["img.png"], (0, 0, true));
        assert_eq!(m["new"], (0, 0, false));
    }
}
