//! Whether "Edit from here" may put a chat's files back, and with which
//! checkpoint. A restore overwrites the whole folder, so it is for a chat that
//! has the folder to itself.

use std::path::{Path, PathBuf};

use perihelion_core::{ItemId, ItemKind, Thread, ThreadStatus};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::is_own_worktree;
use crate::rewind::{find_checkpoint, run_checkpoint_label};

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Engine {
    /// Whether the chat has always been in the folder it is in now.
    pub(crate) fn keeps_its_folder(&self, thread: &Thread) -> Result<bool> {
        let moved = crate::workspace_folder::moved_key(&thread.id);
        Ok(self.inner.store.get_setting(&moved)?.is_none())
    }

    /// The other chats, of any project, that work in the folder of `thread` or
    /// in its own worktree of a linked repository: in it, in a folder of it or
    /// above it, as their folder or as a linked repository. A subagent of this
    /// chat that has stopped does not count. An archived one counts when it was
    /// in the folder: what it left is there.
    pub(crate) fn folder_peers(&self, thread: &Thread) -> Result<Vec<Thread>> {
        let own = self.thread_repos(thread)?.into_iter();
        let own = own.filter(|repo| is_own_worktree(thread, repo));
        let folders: Vec<_> = (own.map(|repo| repo.path))
            .chain([self.workdir(thread)?])
            .map(|dir| canonical(&dir))
            .collect();
        let mut peers = Vec::new();
        for project in self.inner.store.list_projects()? {
            for other in self.inner.store.list_chat_threads(&project.id)? {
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
                let shared = |dir: &PathBuf, folder: &PathBuf| {
                    dir.starts_with(folder) || (live && folder.starts_with(dir))
                };
                if dirs.any(|dir| folders.iter().any(|folder| shared(&dir, folder))) {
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
        } else if find_checkpoint(
            &self.workdir(&thread)?,
            &run_checkpoint_label(&thread.id, item.run_ordinal),
            self.keeps_its_folder(&thread)?,
        )?
        .is_none()
        {
            Some("Files can't be reverted: there is no checkpoint for this message.")
        } else {
            None
        })
    }
}
