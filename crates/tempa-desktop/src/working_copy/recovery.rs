//! Unsaved text that could not go into its file is written to the app's data folder, so
//! closing a view or quitting never drops it. Each entry is one file: a JSON line naming
//! the document, then the text itself, readable by hand.

use std::path::{Path, PathBuf};

use gpui_kit::{App, BorrowAppContext as _, Global, SharedString};
use serde::{Deserialize, Serialize};

use super::FileKey;

#[derive(Serialize, Deserialize)]
struct Header {
    root: PathBuf,
    path: String,
}

/// Where entries go, and the last thing to tell the user.
#[derive(Default)]
pub(crate) struct Recovery {
    dir: Option<PathBuf>,
    pub(crate) notice: Option<SharedString>,
}

impl Global for Recovery {}

/// Points recovery at `dir` and says so when an earlier run left text there.
pub(crate) fn init(dir: PathBuf, cx: &mut App) {
    let kept = entries(&dir).count();
    let recovery = cx.default_global::<Recovery>();
    if kept > 0 {
        recovery.notice = Some(
            format!(
                "Tempa kept unsaved text for {kept} {}. Open the file and press Edit to \
                 restore it. Copies are in {}.",
                if kept == 1 { "file" } else { "files" },
                dir.display()
            )
            .into(),
        );
    }
    recovery.dir = Some(dir);
}

/// Every entry in `dir`, oldest first.
fn entries(dir: &Path) -> impl Iterator<Item = (PathBuf, Header, String)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    files.sort();
    files.into_iter().filter_map(|file| {
        let raw = std::fs::read_to_string(&file).ok()?;
        let (header, text) = raw.split_once('\n')?;
        let header = serde_json::from_str(header).ok()?;
        Some((file, header, text.to_string()))
    })
}

/// The newest text kept for `key` that differs from what the file holds.
pub(super) fn find(key: &FileKey, disk: &str, cx: &App) -> Option<(PathBuf, String)> {
    let dir = cx.try_global::<Recovery>()?.dir.clone()?;
    let mut found = None;
    for (file, header, text) in entries(&dir) {
        if header.root == key.root && header.path == key.path {
            if text == disk {
                remove(Some(&file));
            } else {
                found = Some((file, text));
            }
        }
    }
    found
}

fn write(dir: &Path, key: &FileKey, text: &str) -> std::io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    std::fs::create_dir_all(dir)?;
    let same = entries(dir).find(|(_, header, kept)| {
        header.root == key.root && header.path == key.path && kept == text
    });
    if let Some((file, ..)) = same {
        return Ok(file);
    }
    let header = serde_json::to_string(&Header {
        root: key.root.clone(),
        path: key.path.clone(),
    })?;
    let file = dir.join(format!(
        "{:020}-{}-{}.txt",
        tempa_core::now_ms(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(
        &mut options.open(&file)?,
        format!("{header}\n{text}").as_bytes(),
    )?;
    Ok(file)
}

/// Keeps `text` for `key` and tells the user where it went.
pub(super) fn keep(key: &FileKey, text: &str, cx: &mut App) -> Option<PathBuf> {
    let Some(dir) = cx.try_global::<Recovery>().and_then(|r| r.dir.clone()) else {
        log::warn!("couldn't keep unsaved text: no recovery folder");
        return None;
    };
    let written = write(&dir, key, text);
    let notice = match &written {
        Ok(file) => format!(
            "Couldn't save {}. Your text is kept in {}; open the file and press Edit to \
             restore it.",
            key.path,
            file.display()
        ),
        Err(error) => format!(
            "Couldn't save {} or keep a copy of your text: {error}",
            key.path
        ),
    };
    cx.update_global::<Recovery, _>(|recovery, _| recovery.notice = Some(notice.into()));
    written.ok()
}

pub(super) fn remove(file: Option<&Path>) {
    if let Some(file) = file
        && std::fs::remove_file(file).is_err()
        && file.exists()
    {
        log::warn!("couldn't remove a recovered draft");
    }
}
