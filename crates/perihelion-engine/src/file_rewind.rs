//! Whether "Edit from here" may put a chat's files back, and with which
//! checkpoint. A restore overwrites the whole folder, so it is for a chat that
//! has the folder to itself.

use std::path::{Path, PathBuf};

use perihelion_core::{ItemId, ItemKind, Thread, ThreadStatus};
use perihelion_git::Checkpoint;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::rewind::run_checkpoint_label;

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Engine {
    /// The newest checkpoint taken in `workdir` before run `ordinal`.
    pub(crate) fn run_checkpoint(
        &self,
        thread: &Thread,
        workdir: &Path,
        ordinal: u32,
    ) -> Result<Option<Checkpoint>> {
        let label = run_checkpoint_label(&thread.id, ordinal);
        let unmoved = self
            .inner
            .store
            .get_setting(&crate::workspace_folder::moved_key(&thread.id))?
            .is_none();
        Ok(perihelion_git::list_checkpoints(workdir)
            .map_err(|error| Error::Invalid(format!("could not read checkpoints: {error}")))?
            .into_iter()
            // One taken in another folder would overwrite this one with it.
            .filter(|checkpoint| {
                checkpoint.label == label && checkpoint.taken_in(workdir).unwrap_or(unmoved)
            })
            .max_by_key(|checkpoint| checkpoint.created_at_ms))
    }

    /// The other chats, of any project, that work in the folder of `thread`:
    /// in it, in a folder of it or above it, as their folder or as a linked
    /// repository. A subagent of this chat that has stopped does not count. An
    /// archived one counts when it was in the folder: what it left is there.
    pub(crate) fn folder_peers(&self, thread: &Thread) -> Result<Vec<Thread>> {
        let folder = canonical(&self.workdir(thread)?);
        let mut peers = Vec::new();
        for project in self.inner.store.list_projects()? {
            for other in self.inner.store.list_threads(&project.id)? {
                let stopped_subagent = other.parent_thread_id.as_ref() == Some(&thread.id)
                    && other.forked_from_item_id.is_none()
                    && !matches!(
                        other.status,
                        ThreadStatus::Running | ThreadStatus::NeedsApproval
                    );
                if other.id == thread.id || stopped_subagent {
                    continue;
                }
                let linked = self.thread_repos(&other)?.into_iter().map(|repo| repo.path);
                let mut dirs = linked.chain([self.workdir(&other)?]).map(|d| canonical(&d));
                let live = other.status != ThreadStatus::Archived;
                if dirs.any(|dir| dir.starts_with(&folder) || (live && folder.starts_with(&dir))) {
                    peers.push(other);
                }
            }
        }
        Ok(peers)
    }

    /// Why the files can't be put back to before the message `item_id`, in
    /// words for the user; `None` when they can. Blocking: it runs git.
    pub fn file_rewind_blocker(
        &self,
        thread_id: &perihelion_core::ThreadId,
        item_id: &ItemId,
    ) -> Result<Option<&'static str>> {
        let thread = self.thread_of(thread_id)?;
        let item = self
            .inner
            .store
            .get_item(item_id)?
            .filter(|item| item.thread_id == thread.id && item.kind == ItemKind::UserMessage)
            .ok_or_else(|| Error::not_found("message", item_id))?;
        Ok(if !self.is_repo(&thread) {
            Some("Files can't be reverted: this folder is not a git repository.")
        } else if thread.worktree_path.is_none() {
            Some("Files can't be reverted: this chat does not have a worktree of its own.")
        } else if !self.folder_peers(&thread)?.is_empty() {
            Some("Files can't be reverted: another chat works in this folder.")
        } else if self
            .run_checkpoint(&thread, &self.workdir(&thread)?, item.run_ordinal)?
            .is_none()
        {
            Some("Files can't be reverted: there is no checkpoint for this message.")
        } else {
            None
        })
    }
}
