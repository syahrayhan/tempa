//! Spotlight a worktree chat: show its work in the project's own checkout,
//! where a dev server or IDE that runs from the project folder can see it,
//! and take it back out. One chat per project can be spotlit at a time.
//!
//! The record of what was applied lives in the store, and the patch beside
//! the worktrees in the data directory, so ending a spotlight works after a
//! restart too.

use std::path::{Path, PathBuf};

use perihelion_core::{ProjectId, ThreadId};
use perihelion_git::SpotlightRecord;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// The chat spotlit in a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spotlight {
    pub thread_id: ThreadId,
    /// Files the spotlight shows in the project folder.
    pub files: usize,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    thread_id: ThreadId,
    base: String,
    patched: usize,
    copied: Vec<String>,
    #[serde(default)]
    copied_fingerprints: Vec<String>,
}

fn key(project_id: &ProjectId) -> String {
    format!("spotlight:{project_id}")
}

impl Engine {
    fn spotlight_patch_path(&self, project_id: &ProjectId) -> PathBuf {
        self.inner
            .data_dir
            .join("spotlight")
            .join(format!("{project_id}.patch"))
    }

    fn stored_spotlight(&self, project_id: &ProjectId) -> Result<Option<Stored>> {
        let Some(raw) = self.inner.store.get_setting(&key(project_id))? else {
            return Ok(None);
        };
        if raw.is_empty() {
            return Ok(None);
        }
        Ok(serde_json::from_str(&raw).ok())
    }

    /// The chat spotlit in `project_id`, if any.
    pub fn spotlight(&self, project_id: &ProjectId) -> Result<Option<Spotlight>> {
        Ok(self.stored_spotlight(project_id)?.map(|stored| Spotlight {
            thread_id: stored.thread_id,
            files: stored.patched + stored.copied.len(),
        }))
    }

    /// Shows the work of the worktree chat `thread_id` in its project folder,
    /// ending any other spotlight in that project first. The project folder
    /// must have no uncommitted changes of its own.
    pub fn start_spotlight(&self, thread_id: &ThreadId) -> Result<Spotlight> {
        let _use = self.use_thread_folder(thread_id)?;
        let thread = self.thread_of(thread_id)?;
        let Some(worktree) = thread.worktree_path.clone() else {
            return Err(Error::Invalid(
                "only a chat with its own worktree can be spotlit".into(),
            ));
        };
        let project = self.project_of(&thread.project_id)?;
        self.end_spotlight(&project.id)?;

        let record =
            perihelion_git::spotlight_on(Path::new(&worktree), Path::new(&project.root_path))?;
        let patch_path = self.spotlight_patch_path(&project.id);
        let saved = patch_path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&patch_path, &record.patch));
        if let Err(error) = saved {
            // Without the patch on disk the spotlight could not be ended later.
            let _ = perihelion_git::spotlight_off(Path::new(&project.root_path), &record);
            return Err(Error::io("saving the spotlight", error));
        }
        let stored = Stored {
            thread_id: thread_id.clone(),
            base: record.base.clone(),
            patched: record.patched,
            copied: record.copied.clone(),
            copied_fingerprints: record.copied_fingerprints.clone(),
        };
        let raw = serde_json::to_string(&stored).map_err(|e| Error::Invalid(e.to_string()))?;
        self.inner.store.set_setting(&key(&project.id), &raw)?;
        Ok(Spotlight {
            thread_id: thread_id.clone(),
            files: record.files(),
        })
    }

    /// Takes the spotlight in `project_id` back out of the project folder.
    /// Does nothing when nothing is spotlit.
    pub fn end_spotlight(&self, project_id: &ProjectId) -> Result<()> {
        let Some(stored) = self.stored_spotlight(project_id)? else {
            return Ok(());
        };
        let project = self.project_of(project_id)?;
        let patch_path = self.spotlight_patch_path(project_id);
        let patch = match std::fs::read(&patch_path) {
            Ok(patch) => patch,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(Error::io("reading the spotlight", error)),
        };
        let record = SpotlightRecord {
            base: stored.base,
            patch,
            patched: stored.patched,
            copied: stored.copied,
            copied_fingerprints: stored.copied_fingerprints,
        };
        let kept = perihelion_git::spotlight_off(Path::new(&project.root_path), &record).map_err(|error| {
            Error::Invalid(format!(
                "couldn't take the spotlight out of the project folder, probably because a spotlit file was edited there: {error}"
            ))
        })?;
        if !kept.is_empty() {
            log::info!(
                "kept {} spotlit file(s) edited in the project folder: {}",
                kept.len(),
                kept.join(", ")
            );
        }
        self.inner.store.set_setting(&key(project_id), "")?;
        let _ = std::fs::remove_file(&patch_path);
        Ok(())
    }

    /// Ends the spotlight of `thread`'s project when `thread` is the chat
    /// spotlit, so archiving or deleting it leaves the project folder clean.
    pub(crate) fn end_spotlight_of(&self, thread: &perihelion_core::Thread) -> Result<()> {
        match self.spotlight(&thread.project_id)? {
            Some(spot) if spot.thread_id == thread.id => self.end_spotlight(&thread.project_id),
            _ => Ok(()),
        }
    }

    /// Ends and restarts the spotlight in `project_id`, to show the chat's
    /// latest work.
    pub fn refresh_spotlight(&self, project_id: &ProjectId) -> Result<Option<Spotlight>> {
        let Some(current) = self.spotlight(project_id)? else {
            return Ok(None);
        };
        self.start_spotlight(&current.thread_id).map(Some)
    }
}
