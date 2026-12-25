//! What `create` left in a chat's folder beside the checkouts, which `remove`
//! may take with it for as long as it stays as it was.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::entries;
use crate::engine::Engine;
use crate::error::Result;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Made {
    File { bytes: usize, sha256: String },
    Folder,
    Link(PathBuf),
}

/// By name in the chat's folder.
pub(super) type Left = BTreeMap<String, Made>;

/// What `path` is now. Links are not followed, and a pipe is never opened.
pub(super) fn state(path: &Path) -> Option<Made> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.is_dir() {
        Some(Made::Folder)
    } else if meta.is_symlink() {
        std::fs::read_link(path).ok().map(Made::Link)
    } else if meta.is_file() {
        // shortcut: read whole, so a file of several GB beside the checkouts
        // costs that much memory for a moment; hash it in parts then.
        let data = std::fs::read(path).ok()?;
        Some(Made::File {
            bytes: data.len(),
            sha256: crate::sha256::hex(&data),
        })
    } else {
        None
    }
}

fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// What to remember once `create` ended: of `now`, what the run made (it was
/// not `there`), and what an earlier run left that was still as recorded when
/// this one started (`was`). What the user changed since keeps its old record,
/// and what was never recorded stays unrecorded.
pub(super) fn record(
    previous: &Left,
    there: &BTreeSet<PathBuf>,
    was: &BTreeMap<PathBuf, Made>,
    now: &BTreeSet<PathBuf>,
) -> Left {
    now.iter()
        .filter_map(|path| {
            let name = name(path);
            let before = previous.get(&name);
            let ours = !there.contains(path) || (before.is_some() && was.get(path) == before);
            let made = match ours {
                true => state(path),
                false => before.cloned(),
            };
            Some((name, made?))
        })
        .collect()
}

/// Whether `dir` has nothing in it but what Finder puts anywhere.
fn is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| {
        entries.all(|entry| entry.is_ok_and(|entry| is_finders(&entry.path())))
    })
}

fn is_finders(path: &Path) -> bool {
    path.file_name() == Some(".DS_Store".as_ref())
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn may_go(path: &Path, made: Option<&Made>) -> bool {
    let folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    if is_finders(path) || (folder && is_empty(path)) {
        return true;
    }
    match made {
        // Build output, as inside a checkout, unless a repository is in it.
        Some(Made::Folder) => {
            folder && perihelion_git::holds_repository(path).is_ok_and(|holds| !holds)
        }
        Some(made) => state(path).as_ref() == Some(made),
        None => false,
    }
}

/// The names in `root`, besides the `checkouts`, that `remove` must not take.
pub(super) fn holding(
    root: &Path,
    checkouts: &[(PathBuf, PathBuf)],
    left: &Left,
) -> Result<Vec<String>> {
    Ok(entries(root)?
        .iter()
        .filter(|path| checkouts.iter().all(|(_, dir)| dir != *path))
        .filter(|path| !may_go(path, left.get(&name(path))))
        .map(|path| name(path))
        .collect())
}

impl Engine {
    fn left_key(root: &Path) -> String {
        let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        format!("layout_made:{}", real.display())
    }

    /// Nothing for a folder without a record, so that all in it counts.
    pub(super) fn layout_left(&self, root: &Path) -> Result<Left> {
        let text = self.inner.store.get_setting(&Self::left_key(root))?;
        Ok(text
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    pub(super) fn set_layout_left(&self, root: &Path, left: &Left) -> Result<()> {
        let text = serde_json::to_string(left).unwrap_or_default();
        self.inner.store.set_setting(&Self::left_key(root), &text)?;
        Ok(())
    }
}
