//! Unsaved text that could not go into its file is written to the app's data folder, so
//! closing a view or quitting never drops it. Each entry is one file: a JSON line naming
//! the document, then the text itself, readable by hand.

use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};

use gpui_kit::{App, AppContext as _, BorrowAppContext as _, Global, SharedString};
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
    cx.default_global::<Recovery>().dir = Some(dir.clone());
    // Reading the folder takes longer the more it holds: not on the UI thread.
    cx.spawn(async move |cx| {
        let (kept, partial, dir) = cx
            .background_spawn(async move { (headers(&dir).len(), incomplete(&dir).len(), dir) })
            .await;
        let notice = match (kept, partial) {
            (0, 0) => return,
            (0, _) => format!(
                "Perihelion found unsaved text it did not finish keeping. Open Recovered edits to \
                 delete it. It is in {}.",
                dir.display()
            ),
            _ => format!(
                "Perihelion kept unsaved text for {kept} {}. Open Recovered edits to copy or delete \
                 it, or open a file and press Edit to restore it. Copies are in {}.",
                if kept == 1 { "file" } else { "files" },
                dir.display()
            ),
        };
        cx.update(|cx| {
            cx.update_global::<Recovery, _>(|recovery, _| recovery.notice = Some(notice.into()));
        });
    })
    .detach();
}

/// Where entries are kept, once [`init`] ran.
pub(super) fn dir(cx: &App) -> Option<PathBuf> {
    cx.try_global::<Recovery>()?.dir.clone()
}

/// The files in `dir` with the extension `ext`, oldest first.
fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|file| file.extension().is_some_and(|found| found == ext))
        .collect();
    files.sort();
    files
}

/// Every entry in `dir`, oldest first, reading only the line that names each one.
fn headers(dir: &Path) -> Vec<(PathBuf, Header)> {
    files(dir, "txt")
        .into_iter()
        .filter_map(|file| {
            let mut line = String::new();
            std::io::BufReader::new(std::fs::File::open(&file).ok()?)
                .read_line(&mut line)
                .ok()?;
            let header = serde_json::from_str(line.strip_suffix('\n')?).ok()?;
            Some((file, header))
        })
        .collect()
}

/// The text an entry holds.
pub(super) fn text(file: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(file).ok()?;
    Some(raw.split_once('\n')?.1.to_string())
}

/// One kept text, as the list of recovered edits shows it.
pub(super) struct Entry {
    pub file: PathBuf,
    /// The file the text belongs to, which may be gone. For an incomplete copy, the copy.
    pub path: PathBuf,
    pub kept_ms: u64,
    /// Left by a run that died while writing it: never offered as text, only to delete.
    pub incomplete: bool,
}

/// Entries are named by the time they were kept.
fn kept_ms(file: &Path) -> u64 {
    file.file_name()
        .and_then(|name| name.to_str()?.split('-').next()?.parse().ok())
        .unwrap_or_default()
}

/// The half-written copies in `dir`. They may hold secrets, so they are listed too.
pub(super) fn incomplete(dir: &Path) -> Vec<Entry> {
    files(dir, "part")
        .into_iter()
        .map(|file| Entry {
            kept_ms: kept_ms(&file),
            path: file.clone(),
            file,
            incomplete: true,
        })
        .collect()
}

pub(super) fn list(dir: &Path) -> Vec<Entry> {
    headers(dir)
        .into_iter()
        .map(|(file, header)| Entry {
            kept_ms: kept_ms(&file),
            path: header.root.join(header.path),
            file,
            incomplete: false,
        })
        .collect()
}

/// The newest text kept for `key` that differs from what the file holds.
pub(super) fn find(dir: &Path, key: &FileKey, disk: &str) -> Option<(PathBuf, String)> {
    let mut found = None;
    for (file, header) in headers(dir) {
        if header.root == key.root
            && header.path == key.path
            && let Some(kept) = text(&file)
        {
            if kept == disk {
                remove(Some(&file));
            } else {
                found = Some((file, kept));
            }
        }
    }
    found
}

/// Writes `file` whole or not at all: half a copy must never be offered as the user's text.
fn write_whole(file: &Path, contents: &[u8]) -> std::io::Result<()> {
    let part = file.with_extension("part");
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&part)
        .and_then(|mut out| out.write_all(contents).and_then(|()| out.sync_all()))
        .and_then(|()| std::fs::rename(&part, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

fn write(dir: &Path, key: &FileKey, new: &str) -> std::io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    std::fs::create_dir_all(dir)?;
    let same = headers(dir).into_iter().find(|(file, header)| {
        header.root == key.root && header.path == key.path && text(file).as_deref() == Some(new)
    });
    if let Some((file, _)) = same {
        return Ok(file);
    }
    let header = serde_json::to_string(&Header {
        root: key.root.clone(),
        path: key.path.clone(),
    })?;
    let file = dir.join(format!(
        "{:020}-{}-{}.txt",
        perihelion_core::now_ms(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    write_whole(&file, format!("{header}\n{new}").as_bytes())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_leaves_nothing_to_restore() {
        let dir = tempfile::tempdir().unwrap();
        // A folder is in the way, so the finished copy cannot take its name.
        let file = dir.path().join("1.txt");
        std::fs::create_dir(&file).unwrap();
        std::fs::write(file.join("x"), "").unwrap();
        assert!(write_whole(&file, b"text").is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        // Half a copy from a run that died is not offered.
        std::fs::write(
            dir.path().join("2.part"),
            "{\"root\":\"/r\",\"path\":\"p\"}\nha",
        )
        .unwrap();
        assert!(list(dir.path()).is_empty());
    }

    #[test]
    fn listing_reads_only_the_line_that_names_an_entry() {
        let dir = tempfile::tempdir().unwrap();
        // Reading the whole entry as text would fail on these bytes.
        std::fs::write(
            dir.path().join("1.txt"),
            b"{\"root\":\"/r\",\"path\":\"p\"}\n\xff",
        )
        .unwrap();
        assert_eq!(list(dir.path()).len(), 1);
    }

    #[test]
    fn lists_what_is_kept_even_for_a_file_that_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let key = FileKey {
            root: "/gone".into(),
            path: "a.txt".into(),
        };
        let file = write(dir.path(), &key, "one\ntwo").unwrap();
        assert_eq!(write(dir.path(), &key, "one\ntwo").unwrap(), file);
        let [entry] = &list(dir.path())[..] else {
            panic!("one entry");
        };
        assert_eq!(entry.path, Path::new("/gone/a.txt"));
        assert!(entry.kept_ms > 0);
        assert_eq!(text(&entry.file).unwrap(), "one\ntwo");
    }
}
