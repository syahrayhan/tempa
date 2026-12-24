//! Changing where a chat works: moving it to another project or to none.

use tempa_core::{Project, ProjectId, ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::rewind::is_thread_checkpoint;

impl Engine {
    /// Moves a chat to `target`, or to no project. The conversation stays with
    /// the chat; files, and a worktree the chat had, stay where they are. The
    /// next message runs in the destination folder with a fresh agent session.
    ///
    /// # Errors
    /// While a turn runs, or when the chat is there already.
    pub fn move_thread(&self, thread_id: &ThreadId, target: Option<&ProjectId>) -> Result<Project> {
        let thread = self.thread_of(thread_id)?;
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Err(Error::Invalid(
                "Stop the agent before moving this chat.".into(),
            ));
        }
        let project = match target {
            Some(id) => self.project_of(id)?,
            None => self.scratch_project()?,
        };
        if project.id == thread.project_id {
            return Err(Error::Invalid("The chat is already there.".into()));
        }
        // Claimed before anything changes, so a full disk moves nothing.
        let folder = if self.is_scratch_project(&project) {
            Some(self.claim_scratch_folder(thread_id, &thread.title)?)
        } else {
            None
        };
        self.end_spotlight_of(&thread)?;
        // A rewind must not put the old folder's files into the new one.
        if self.is_repo(&thread)
            && let Ok(workdir) = self.workdir(&thread)
        {
            let _ = tempa_git::prune_checkpoints_where(&workdir, 0, |c| {
                is_thread_checkpoint(&c.label, thread_id)
            });
        }
        let store = &self.inner.store;
        store.move_thread(thread_id, &project.id)?;
        self.set_thread_folder(thread_id, folder.as_deref())?;
        for mut session in store.list_sessions(thread_id)? {
            session.drop_native();
            store.upsert_session(&session)?;
        }
        Ok(project)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::threads::Isolation;

    #[test]
    fn a_moved_chat_works_in_the_new_folder_and_leaves_its_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(&tmp.path().join("data")).unwrap();
        let demo = engine
            .create_demo_project(&tmp.path().join("demo"))
            .unwrap();
        let other = tempfile::tempdir().unwrap();
        let other = engine.add_project(other.path()).unwrap();
        let chat = engine
            .create_thread(&demo.id, "Fix it", Isolation::Worktree)
            .unwrap();
        let worktree = engine.workdir(&chat).unwrap();
        assert!(engine.move_thread(&chat.id, Some(&demo.id)).is_err());

        engine.move_thread(&chat.id, Some(&other.id)).unwrap();
        let chat = engine.thread_of(&chat.id).unwrap();
        assert_eq!(chat.project_id, other.id);
        assert_eq!((&chat.worktree_path, &chat.branch), (&None, &None));
        assert_eq!(engine.workdir(&chat).unwrap(), Path::new(&other.root_path));
        assert!(worktree.is_dir(), "the worktree stays on disk");

        let scratch = engine.move_thread(&chat.id, None).unwrap();
        let chat = engine.thread_of(&chat.id).unwrap();
        assert_eq!(chat.project_id, scratch.id);
        let folder = engine.workdir(&chat).unwrap();
        assert_ne!(folder, Path::new(&scratch.root_path));
        assert!(folder.is_dir());
    }
}
