//! Copies of attached files that may not last, kept for a saved draft or a
//! stashed prompt for as long as its row names them.
//!
//! A row is always written before its folder is made, and the sweep lists the
//! folders before it reads the rows, so it never takes one being written.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use perihelion_core::ThreadId;

use crate::{Engine, Error, Result, SavedComposerDraft, SavedFile, sha256, stash};

const DRAFT_ROWS: &str = "composer_draft:v1:";
const SPARE_ROWS: &str = "composer_draft:v1:spares:";

/// Where drafts keep their copies: a folder for each path.
fn drafts_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("draft-files")
}

/// Links or copies `source` to `to`, which appears whole or not at all.
fn keep(source: &Path, to: &Path) -> std::io::Result<()> {
    let written = source.metadata()?;
    if let Ok(kept) = to.metadata()
        && kept.len() == written.len()
        && kept.modified()? >= written.modified()?
    {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part = to.with_extension("part");
    let _ = std::fs::remove_file(&part);
    // A link takes no time and no room. It can't cross filesystems.
    std::fs::hard_link(source, &part).or_else(|_| std::fs::copy(source, &part).map(|_| ()))?;
    std::fs::rename(&part, to)
}

/// The name the app gives a recording, alone in a folder named by an id.
const RECORDING: &str = "recording.wav";
/// How old a recording no draft names must be before it is swept.
const RECORDING_KEPT: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Whether `path` is a recording the app wrote under `root`, with no link
/// anywhere on the way.
fn is_recording(root: &Path, path: &Path) -> bool {
    let Some(folder) = path.parent() else {
        return false;
    };
    let is = |path: &Path, dir: bool| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|found| if dir { found.is_dir() } else { found.is_file() })
    };
    path.file_name().is_some_and(|name| name == RECORDING)
        && folder.parent() == Some(root)
        && folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| uuid::Uuid::try_parse(name).is_ok())
        && is(root, true)
        && is(folder, true)
        && is(path, false)
}

/// Removes `path` if it is a recording the app wrote under `root`; any other
/// file stays.
pub fn remove_recording(root: &Path, path: &Path) {
    if !is_recording(root, path) || std::fs::remove_file(path).is_err() {
        return;
    }
    if let Some(folder) = path.parent() {
        // Only an empty folder goes.
        let _ = std::fs::remove_dir(folder);
    }
}

/// Puts back, from `dir`, each file that has gone from where it was. One
/// failure does not stop the rest.
pub(crate) fn put_back(dir: &Path, files: &[SavedFile]) -> Result<()> {
    let mut failed = Ok(());
    for file in files {
        let Some(copy) = &file.copy else { continue };
        if file.path.exists() {
            continue;
        }
        let put = file
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::copy(dir.join(copy), &file.path));
        if let Err(error) = put {
            failed = Err(Error::io(
                format!("restoring {}", file.path.display()),
                error,
            ));
        }
    }
    failed
}

impl Engine {
    /// What a saved draft records of an attached file; `lasting` asks for a
    /// copy of one that may not last.
    pub fn draft_file(&self, path: PathBuf, lasting: bool) -> SavedFile {
        let copy = lasting
            .then(|| {
                let folder = sha256::hex(&sha256::digest(path.to_string_lossy().as_bytes()));
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                format!("{folder}/{name}")
            })
            // A folder is attached as its path. One already gone keeps the
            // copy made of it earlier.
            .filter(|copy| path.is_file() || drafts_dir(&self.inner.data_dir).join(copy).is_file());
        SavedFile {
            path,
            copy,
            snap: None,
        }
    }

    /// Saves a chat's unsent message with copies of its files.
    pub fn save_composer_draft(&self, thread: &ThreadId, draft: &SavedComposerDraft) -> Result<()> {
        let old = self.inner.store.saved_composer_draft(thread).ok().flatten();
        self.drafts_under_policy();
        self.inner.store.save_composer_draft(thread, draft)?;
        self.keep_draft_files(old.as_slice(), std::slice::from_ref(draft))
    }

    /// Saves the drafts waiting behind a chat's unsent one.
    pub fn save_spare_composer_drafts(
        &self,
        thread: &ThreadId,
        drafts: &[SavedComposerDraft],
    ) -> Result<()> {
        let old = self.inner.store.spare_composer_drafts(thread);
        self.drafts_under_policy();
        self.inner
            .store
            .save_spare_composer_drafts(thread, drafts)?;
        self.keep_draft_files(&old.unwrap_or_default(), drafts)
    }

    /// The store asks the saved settings whether drafts are kept; a managed policy can
    /// say it instead of them.
    fn drafts_under_policy(&self) {
        let on = self.managed_policy().is_some()
            && self.settings().is_ok_and(|s| s.recover_composer_drafts);
        self.inner
            .store
            .drafts_by_policy
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn keep_draft_files(
        &self,
        old: &[SavedComposerDraft],
        new: &[SavedComposerDraft],
    ) -> Result<()> {
        let dir = drafts_dir(&self.inner.data_dir);
        let mut kept = HashSet::new();
        let mut copied = Ok(());
        for file in new.iter().flat_map(|draft| &draft.files) {
            let Some(copy) = &file.copy else { continue };
            kept.insert(copy);
            if file.path.is_file()
                && let Err(error) = keep(&file.path, &dir.join(copy))
            {
                copied = Err(Error::io(format!("copying {}", file.path.display()), error));
            }
        }
        // Sent, emptied or removed: what nothing names any more goes.
        let dropped = old
            .iter()
            .flat_map(|draft| &draft.files)
            .any(|file| file.copy.as_ref().is_some_and(|copy| !kept.contains(copy)));
        if dropped {
            self.sweep_kept_files();
        }
        copied
    }

    /// Puts back the files of a saved draft that have gone.
    pub fn restore_draft_files(&self, draft: &SavedComposerDraft) -> Result<()> {
        put_back(&drafts_dir(&self.inner.data_dir), &draft.files)
    }

    /// Removes the folders of copies that no draft and no stashed prompt names.
    pub(crate) fn sweep_kept_files(&self) {
        let folders = |dir: PathBuf| -> Vec<(String, PathBuf)> {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                    )
                })
                .collect()
        };
        // Folders first, rows after.
        let drafts = folders(drafts_dir(&self.inner.data_dir));
        let stashes = folders(self.inner.data_dir.join("stash"));
        if drafts.is_empty() && stashes.is_empty() {
            return;
        }
        let remove = |listed: Vec<(String, PathBuf)>, named: HashSet<String>| {
            for (name, path) in listed {
                if !named.contains(&name) {
                    let _ = std::fs::remove_dir_all(path);
                }
            }
        };
        if let Some(named) = self.folders_drafts_name() {
            remove(drafts, named);
        }
        if let Ok(rows) = self.inner.store.settings_with_prefix(stash::PREFIX) {
            let named = rows
                .iter()
                .filter_map(|(key, _)| key.strip_prefix(stash::PREFIX))
                .map(str::to_owned)
                .collect();
            remove(stashes, named);
        }
    }

    /// Removes the recordings under `root` that no saved draft names and that
    /// are older than a day: what a crash or a lapsed undo left behind.
    pub fn sweep_recordings(&self, root: &Path) {
        let Some(named) = self.saved_drafts().map(|drafts| {
            drafts
                .into_iter()
                .flat_map(|draft| draft.files)
                .map(|file| file.path)
                .collect::<HashSet<_>>()
        }) else {
            return;
        };
        for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path().join(RECORDING);
            let old = std::fs::symlink_metadata(&path)
                .and_then(|found| found.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > RECORDING_KEPT));
            if old && !named.contains(&path) {
                remove_recording(root, &path);
            }
        }
    }

    /// `None` when a row can't be read: nothing it may name is removed then.
    fn saved_drafts(&self) -> Option<Vec<SavedComposerDraft>> {
        let mut saved = Vec::new();
        for (key, value) in self.inner.store.settings_with_prefix(DRAFT_ROWS).ok()? {
            let drafts: Vec<SavedComposerDraft> = if key.starts_with(SPARE_ROWS) {
                serde_json::from_str(&value).ok()?
            } else {
                vec![serde_json::from_str(&value).ok()?]
            };
            saved.extend(drafts);
        }
        Some(saved)
    }

    fn folders_drafts_name(&self) -> Option<HashSet<String>> {
        let named = self
            .saved_drafts()?
            .into_iter()
            .flat_map(|draft| draft.files)
            .filter_map(|file| Some(file.copy?.split_once('/')?.0.to_owned()))
            .collect();
        Some(named)
    }
}

#[cfg(test)]
mod tests {
    use crate::Isolation;

    use super::*;

    #[test]
    fn a_draft_keeps_its_files_until_it_no_longer_names_them() {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("pasted.txt");
        std::fs::write(&file, "kept").unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let mut settings = engine.settings().unwrap();
        settings.recover_composer_drafts = true;
        engine.save_settings(&settings).unwrap();
        let project = engine.add_project(project.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let draft = SavedComposerDraft {
            files: vec![engine.draft_file(file.clone(), true)],
            ..Default::default()
        };
        engine.save_composer_draft(&thread, &draft).unwrap();
        std::fs::remove_file(&file).unwrap();
        // Saved again with the file gone, the copy stays named.
        assert_eq!(engine.draft_file(file.clone(), true), draft.files[0]);
        drop(engine);

        let engine = Engine::open(data.path()).unwrap();
        engine.restore_draft_files(&draft).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
        let copies = drafts_dir(data.path());
        let count = || std::fs::read_dir(&copies).unwrap().count();
        assert_eq!(count(), 1);
        engine
            .save_composer_draft(&thread, &SavedComposerDraft::default())
            .unwrap();
        assert_eq!(count(), 0);
        assert!(file.exists(), "only Perihelion's copy goes");
    }

    #[test]
    fn a_draft_saved_before_it_had_files_still_reads() {
        let draft: SavedComposerDraft =
            serde_json::from_str(r#"{"text":"a","reply":null}"#).unwrap();
        assert!(draft.files.is_empty());
    }

    #[test]
    fn what_no_row_names_is_swept_at_start() {
        let data = tempfile::tempdir().unwrap();
        drop(Engine::open(data.path()).unwrap());
        let stray = data.path().join("stash").join("left-by-a-crash");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("0-a.txt"), "a").unwrap();
        let engine = Engine::open(data.path()).unwrap();
        assert!(!stray.exists());
        drop(engine);
    }

    #[test]
    fn only_the_apps_old_recordings_that_no_draft_names_are_swept() {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .update_settings(|s| s.recover_composer_drafts = true)
            .unwrap();
        let project = engine.add_project(project.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let day_old = std::time::SystemTime::now() - RECORDING_KEPT * 2;
        let write = |folder: &str, name: &str, old: bool| {
            let path = root.path().join(folder).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = std::fs::File::create(&path).unwrap();
            if old {
                file.set_modified(day_old).unwrap();
            }
            path
        };
        let id = || uuid::Uuid::now_v7().to_string();
        let left = write(&id(), RECORDING, true);
        let drafted = write(&id(), RECORDING, true);
        let new = write(&id(), RECORDING, false);
        let other_name = write(&id(), "notes.wav", true);
        let other_folder = write("mine", RECORDING, true);
        // A link to a file elsewhere is left alone, and so is what it names.
        let target = elsewhere.path().join(RECORDING);
        std::fs::File::create(&target)
            .unwrap()
            .set_modified(day_old)
            .unwrap();
        let linked = root.path().join(id());
        #[cfg(unix)]
        std::os::unix::fs::symlink(elsewhere.path(), &linked).unwrap();
        let draft = SavedComposerDraft {
            files: vec![SavedFile {
                snap: None,
                path: drafted.clone(),
                copy: None,
            }],
            ..Default::default()
        };
        engine.save_composer_draft(&thread, &draft).unwrap();
        engine.sweep_recordings(root.path());
        assert!(!left.exists() && !left.parent().unwrap().exists());
        for kept in [&drafted, &new, &other_name, &other_folder, &target] {
            assert!(kept.exists(), "{}", kept.display());
        }
    }
}
