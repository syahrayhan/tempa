//! Shadow checkpoints: snapshots of the work tree stored as commits under
//! `refs/perihelion/checkpoints/<n>`.
//!
//! Creating or restoring a checkpoint never touches the user's index, `HEAD` or branches. The
//! `refs/perihelion/` namespace is shared by all worktrees of a repository.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::changes::{DiffRange, diff_range};
use crate::git::{Git, TempIndex, absolute, head_sha, snapshot_tree};
use crate::{Error, Result};

const REF_PREFIX: &str = "refs/perihelion/checkpoints/";
/// Those made when the app was called Tempa: listed, restored and pruned with the others.
const OLD_REF_PREFIX: &str = "refs/tempa/checkpoints/";
const IDENTITY_NAME: &str = "Perihelion";
const IDENTITY_EMAIL: &str = "perihelion@localhost";
const MODE_GITLINK: &str = "160000";

/// A saved snapshot of the work tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// The full SHA of the checkpoint commit.
    pub id: String,
    /// The ref that keeps the commit alive, `refs/perihelion/checkpoints/<n>`.
    pub reference: String,
    /// The label given at creation (newlines replaced by spaces).
    pub label: String,
    /// Creation time in milliseconds since the Unix epoch (second precision).
    pub created_at_ms: u64,
    /// The folder it was taken in; `None` for one made before it was recorded.
    #[serde(default)]
    pub folder: Option<String>,
}

const FOLDER_TRAILER: &str = "Perihelion-Folder: ";
const OLD_FOLDER_TRAILER: &str = "Tempa-Folder: ";

fn folder_name(dir: &Path) -> String {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    dir.to_string_lossy().into_owned()
}

impl Checkpoint {
    /// Whether it was taken in `dir`; `None` when its folder was not recorded.
    pub fn taken_in(&self, dir: &Path) -> Option<bool> {
        self.folder
            .as_deref()
            .map(|folder| folder == folder_name(dir))
    }
}

/// Snapshots the work tree (tracked, modified and untracked files, honouring ignore rules).
///
/// Uses a temporary `GIT_INDEX_FILE`, `git add -A`, `git write-tree` and `git commit-tree`
/// with a fixed `Perihelion <perihelion@localhost>` identity, so it works without any git user
/// configuration. The commit's parent is `HEAD` when it exists.
pub fn create_checkpoint(worktree: &Path, label: &str) -> Result<Checkpoint> {
    let dir = absolute(worktree)?;
    let tree = snapshot_tree(&dir)?;
    let label = label.replace(['\r', '\n'], " ");
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let date = format!("{secs} +0000");

    let mut git = Git::new(&dir, ["commit-tree", &tree]);
    if let Some(parent) = head_sha(&dir)? {
        git = git.arg("-p").arg(parent);
    }
    let commit = git
        .arg("-m")
        .arg(&label)
        .arg("-m")
        .arg(format!("{FOLDER_TRAILER}{}", folder_name(&dir)))
        .config("commit.gpgsign=false")
        .env("GIT_AUTHOR_NAME", IDENTITY_NAME)
        .env("GIT_AUTHOR_EMAIL", IDENTITY_EMAIL)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", IDENTITY_NAME)
        .env("GIT_COMMITTER_EMAIL", IDENTITY_EMAIL)
        .env("GIT_COMMITTER_DATE", &date)
        .run()?
        .text();

    // `update-ref` with an empty old value fails when the ref exists; retry with the next number
    // so that concurrent creators do not overwrite each other.
    let mut n = next_number(&list_checkpoints(&dir)?);
    let mut last_err = None;
    for _ in 0..8 {
        let reference = format!("{REF_PREFIX}{n}");
        match Git::new(&dir, ["update-ref", &reference, &commit, ""]).run() {
            Ok(_) => {
                return Ok(Checkpoint {
                    id: commit,
                    reference,
                    label,
                    created_at_ms: secs * 1000,
                    folder: Some(folder_name(&dir)),
                });
            }
            Err(e @ Error::Git { .. }) => {
                last_err = Some(e);
                n += 1;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| Error::Parse("could not allocate a checkpoint ref".to_string())))
}

/// Lists all checkpoints of the repository, oldest first.
pub fn list_checkpoints(worktree: &Path) -> Result<Vec<Checkpoint>> {
    let dir = absolute(worktree)?;
    let out = Git::new(
        &dir,
        [
            "for-each-ref",
            "--format=%(objectname)%00%(refname)%00%(creatordate:unix)%00%(contents:subject)%00%(contents:body)%00",
            REF_PREFIX,
            OLD_REF_PREFIX,
        ],
    )
    .run()?;
    let mut numbered: Vec<(u64, Checkpoint)> = Vec::new();
    let text = out.raw_text();
    let mut parts = text.split('\0');
    while let Some(id) = parts.next().map(|id| id.trim_start_matches('\n')) {
        if id.is_empty() {
            break;
        }
        let (Some(reference), Some(date), Some(label), Some(body)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::Parse(format!("bad for-each-ref record: {id:?}")));
        };
        let Some(n) = number(reference) else {
            continue;
        };
        numbered.push((
            n,
            Checkpoint {
                id: id.to_string(),
                reference: reference.to_string(),
                label: label.to_string(),
                created_at_ms: date.parse::<u64>().unwrap_or(0) * 1000,
                folder: body
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix(FOLDER_TRAILER)
                            .or_else(|| line.strip_prefix(OLD_FOLDER_TRAILER))
                    })
                    .map(str::to_owned),
            },
        ));
    }
    numbered.sort_by_key(|(n, _)| *n);
    // Tempa, still in use, counts without looking at the new refs, so between the two the time
    // decides.
    let (old, new): (Vec<_>, Vec<_>) = numbered
        .into_iter()
        .map(|(_, c)| c)
        .partition(|c| c.reference.starts_with(OLD_REF_PREFIX));
    let mut old = old.into_iter().peekable();
    let mut all = Vec::new();
    for checkpoint in new {
        while let Some(earlier) = old.next_if(|c| c.created_at_ms <= checkpoint.created_at_ms) {
            all.push(earlier);
        }
        all.push(checkpoint);
    }
    all.extend(old);
    Ok(all)
}

fn number(reference: &str) -> Option<u64> {
    let number = reference
        .strip_prefix(REF_PREFIX)
        .or_else(|| reference.strip_prefix(OLD_REF_PREFIX))?;
    number.parse().ok()
}

fn next_number(existing: &[Checkpoint]) -> u64 {
    existing
        .iter()
        .filter_map(|c| number(&c.reference))
        .max()
        .map_or(1, |m| m + 1)
}

/// Deletes the oldest checkpoint refs so that only the `keep_latest` newest remain, and returns
/// how many were deleted. The commits become unreachable and are collected by `git gc`.
pub fn prune_old_checkpoints(dir: &Path, keep_latest: usize) -> Result<usize> {
    let dir = absolute(dir)?;
    let all = list_checkpoints(&dir)?;
    let excess = all.len().saturating_sub(keep_latest);
    for c in &all[..excess] {
        Git::new(&dir, ["update-ref", "-d", &c.reference]).run()?;
    }
    Ok(excess)
}

/// Like [`prune_old_checkpoints`], but only among the checkpoints `matches` selects: the
/// oldest of those are deleted so that `keep_latest` remain, and every other checkpoint is
/// left alone. Use it to prune one chat's checkpoints without touching other chats' ones in the
/// same repository.
pub fn prune_checkpoints_where(
    dir: &Path,
    keep_latest: usize,
    matches: impl Fn(&Checkpoint) -> bool,
) -> Result<usize> {
    let dir = absolute(dir)?;
    let selected: Vec<Checkpoint> = list_checkpoints(&dir)?
        .into_iter()
        .filter(|c| matches(c))
        .collect();
    let excess = selected.len().saturating_sub(keep_latest);
    for c in &selected[..excess] {
        Git::new(&dir, ["update-ref", "-d", &c.reference]).run()?;
    }
    Ok(excess)
}

/// Finds a checkpoint by full SHA or by a unique prefix of at least 7 characters.
pub(crate) fn resolve(dir: &Path, id: &str) -> Result<Checkpoint> {
    let all = list_checkpoints(dir)?;
    let mut matches = all
        .into_iter()
        .filter(|c| c.id == id || (id.len() >= 7 && c.id.starts_with(id)));
    match (matches.next(), matches.next()) {
        (Some(c), None) => Ok(c),
        _ => Err(Error::CheckpointNotFound(id.to_string())),
    }
}

/// Makes the work tree match the checkpoint `id`, including removing files created after it.
///
/// Only files whose content differs from the snapshot are rewritten. Ignored files are left
/// alone. `HEAD`, the current branch and the real index are not modified, so a file that was
/// staged after the checkpoint stays in the index even though it disappears from disk.
///
/// # Errors
/// [`Error::CheckpointNotFound`] for an unknown id.
pub fn restore_checkpoint(worktree: &Path, id: &str) -> Result<()> {
    let dir = absolute(worktree)?;
    let checkpoint = resolve(&dir, id)?;
    let root = crate::Repo::discover(&dir)?.root().to_path_buf();
    let target_tree = Git::new(&root, ["rev-parse", &format!("{}^{{tree}}", checkpoint.id)])
        .run()?
        .text();
    let current_tree = snapshot_tree(&root)?;

    let diff = Git::new(
        &root,
        [
            "diff-tree",
            "-r",
            "--no-renames",
            "--raw",
            "-z",
            "--no-ext-diff",
            &current_tree,
            &target_tree,
        ],
    )
    .run()?;
    let mut to_write: Vec<Vec<u8>> = Vec::new();
    let mut to_delete: Vec<String> = Vec::new();
    let mut tokens: Vec<&[u8]> = diff.stdout.split(|b| *b == 0).collect();
    if tokens.last().is_some_and(|t| t.is_empty()) {
        tokens.pop();
    }
    let mut it = tokens.into_iter();
    while let Some(meta) = it.next() {
        let path = it
            .next()
            .ok_or_else(|| Error::Parse("truncated diff-tree output".to_string()))?;
        let meta = String::from_utf8_lossy(meta);
        // ":<old mode> <new mode> <old sha> <new sha> <status>"
        let fields: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, _, _, status] = fields[..] else {
            return Err(Error::Parse(format!("bad diff-tree record: {meta:?}")));
        };
        if old_mode == MODE_GITLINK || new_mode == MODE_GITLINK {
            continue; // Submodules are not managed by checkpoints.
        }
        if status.starts_with('D') {
            to_delete.push(String::from_utf8_lossy(path).into_owned());
        } else {
            to_write.push(path.to_vec());
        }
    }

    if let Some(rel) = to_delete.iter().find(|rel| {
        Path::new(rel)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    }) {
        return Err(Error::Parse(format!("unsafe path in tree: {rel:?}")));
    }
    // Write before deleting: a write that fails then has cost no file. Only
    // what stands in the way of a written path goes first, so that a file can
    // turn into a directory and vice versa, or change the case of its name.
    // The disk says which names are one file to it, whatever their case or
    // Unicode form.
    let id = |rel: &str| file_id(&root.join(rel));
    let written: Vec<_> = to_write
        .iter()
        .map(|path| String::from_utf8_lossy(path))
        .collect();
    let folders: BTreeSet<&str> = written.iter().flat_map(|path| parents(path)).collect();
    let folders: BTreeSet<_> = folders.into_iter().filter_map(id).collect();
    let written: BTreeSet<_> = written.iter().filter_map(|path| id(path)).collect();
    // shortcut: a folder renamed only in case keeps the new case, as git writes
    // into the folder that is there; rename folders first if that matters.
    let (first, last): (Vec<_>, Vec<_>) = to_delete.into_iter().partition(|rel| {
        id(rel).is_some_and(|own| written.contains(&own) || folders.contains(&own))
            || parents(rel).any(|parent| id(parent).is_some_and(|own| written.contains(&own)))
    });
    for rel in &first {
        delete(&root, rel)?;
    }

    if !to_write.is_empty() {
        let idx = TempIndex::new(&root, false)?;
        idx.git(&root, ["read-tree", &target_tree]).run()?;
        let mut stdin = Vec::new();
        for p in &to_write {
            stdin.extend_from_slice(p);
            stdin.push(0);
        }
        idx.git(&root, ["checkout-index", "-f", "-z", "--stdin"])
            .stdin(stdin)
            .run()?;
    }
    for rel in &last {
        delete(&root, rel)?;
    }
    Ok(())
}

/// Which file `path` names: two spellings the disk takes for one give the same.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

/// Which file `path` names: Windows gives back the names as they are stored.
#[cfg(not(unix))]
fn file_id(path: &Path) -> Option<std::path::PathBuf> {
    fs::canonicalize(path).ok()
}

/// The folders `path`, with `/` between names, lies in.
fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(at, _)| &path[..at])
}

/// Removes the file `rel` under `root`, and the folders this empties.
fn delete(root: &Path, rel: &str) -> Result<()> {
    let rel = Path::new(rel);
    match fs::remove_file(root.join(rel)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut parent = rel.parent();
    while let Some(p) = parent.filter(|p| !p.as_os_str().is_empty()) {
        // `remove_dir` only succeeds on empty directories.
        if fs::remove_dir(root.join(p)).is_err() {
            break;
        }
        parent = p.parent();
    }
    Ok(())
}

/// Unified patch from checkpoint `id` to the current work tree.
///
/// # Errors
/// [`Error::CheckpointNotFound`] for an unknown id.
pub fn diff_since_checkpoint(worktree: &Path, id: &str) -> Result<String> {
    diff_range(worktree, DiffRange::Checkpoint(id), false)
}
