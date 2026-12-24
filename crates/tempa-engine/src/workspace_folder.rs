//! Changing where a chat works: moving it to another project or to none, and
//! finding it a folder again when its own is gone.

use std::path::{Path, PathBuf};

use tempa_core::{Project, ProjectId, Thread, ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::rewind::is_thread_checkpoint;

/// The folder a user picked, resolved.
fn chosen_folder(path: &Path) -> Result<PathBuf> {
    let folder = path
        .canonicalize()
        .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
    if !folder.is_dir() {
        return Err(Error::Invalid(format!(
            "not a directory: {}",
            folder.display()
        )));
    }
    Ok(folder)
}

impl Engine {
    /// Whether the chat works in its project's own folder, not in a worktree
    /// or a folder of its own.
    pub fn uses_project_folder(&self, thread_id: &ThreadId) -> Result<bool> {
        let thread = self.thread_of(thread_id)?;
        Ok(thread.worktree_path.is_none() && self.thread_folder(thread_id)?.is_none())
    }

    /// Points a project, and every chat that uses its folder, at `path`.
    pub fn change_project_folder(&self, project_id: &ProjectId, path: &Path) -> Result<()> {
        let folder = chosen_folder(path)?.to_string_lossy().into_owned();
        let mut project = self.project_of(project_id)?;
        if self
            .projects()?
            .iter()
            .any(|other| other.id != project.id && other.root_path == folder)
        {
            return Err(Error::Invalid(
                "Another project already uses that folder.".into(),
            ));
        }
        project.root_path = folder;
        Ok(self.inner.store.upsert_project(&project)?)
    }

    /// Gives one chat a folder of the user's choice in place of the one it
    /// had. A worktree it had is left as it is.
    pub fn choose_chat_folder(&self, thread_id: &ThreadId, path: &Path) -> Result<()> {
        let folder = chosen_folder(path)?;
        let thread = self.idle_thread(thread_id)?;
        let store = &self.inner.store;
        store.move_thread(thread_id, &thread.project_id)?;
        self.set_thread_folder(thread_id, Some(&folder))?;
        self.restart_sessions(thread_id)
    }

    /// Takes the chat out of its project into an empty folder of its own. A
    /// chat without a project gets a fresh folder.
    pub fn continue_without_project(&self, thread_id: &ThreadId) -> Result<()> {
        let thread = self.idle_thread(thread_id)?;
        if !self.is_scratch_project(&self.project_of(&thread.project_id)?) {
            return self.move_thread(thread_id, None).map(drop);
        }
        let folder = self.claim_scratch_folder(thread_id, &thread.title)?;
        self.set_thread_folder(thread_id, Some(&folder))?;
        self.restart_sessions(thread_id)
    }

    fn idle_thread(&self, thread_id: &ThreadId) -> Result<Thread> {
        let thread = self.thread_of(thread_id)?;
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Err(Error::Invalid(
                "Stop the agent before moving this chat.".into(),
            ));
        }
        Ok(thread)
    }

    /// The agent's own session is tied to the folder it started in.
    fn restart_sessions(&self, thread_id: &ThreadId) -> Result<()> {
        let store = &self.inner.store;
        for mut session in store.list_sessions(thread_id)? {
            session.drop_native();
            store.upsert_session(&session)?;
        }
        Ok(())
    }

    /// Moves a chat to `target`, or to no project. The conversation stays with
    /// the chat; files, and a worktree the chat had, stay where they are. The
    /// next message runs in the destination folder with a fresh agent session.
    ///
    /// # Errors
    /// While a turn runs, or when the chat is there already.
    pub fn move_thread(&self, thread_id: &ThreadId, target: Option<&ProjectId>) -> Result<Project> {
        let thread = self.idle_thread(thread_id)?;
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
        self.restart_sessions(thread_id)?;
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

    #[test]
    fn a_missing_folder_can_be_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(&tmp.path().join("data")).unwrap();
        let old = tmp.path().join("old");
        let new = tmp.path().join("new");
        std::fs::create_dir(&old).unwrap();
        std::fs::create_dir(&new).unwrap();
        let project = engine.add_project(&old).unwrap();
        let chat = engine
            .create_thread(&project.id, "Fix it", Isolation::ProjectRoot)
            .unwrap();
        std::fs::remove_dir(&old).unwrap();
        assert!(engine.uses_project_folder(&chat.id).unwrap());
        assert!(!engine.workdir(&chat).unwrap().is_dir());

        engine.change_project_folder(&project.id, &new).unwrap();
        assert_eq!(engine.workdir(&chat).unwrap(), new.canonicalize().unwrap());

        let own = tmp.path().join("own");
        std::fs::create_dir(&own).unwrap();
        engine.choose_chat_folder(&chat.id, &own).unwrap();
        assert_eq!(engine.workdir(&chat).unwrap(), own.canonicalize().unwrap());
        assert!(!engine.uses_project_folder(&chat.id).unwrap());

        engine.continue_without_project(&chat.id).unwrap();
        let moved = engine.thread_of(&chat.id).unwrap();
        let first = engine.workdir(&moved).unwrap();
        std::fs::remove_dir(&first).unwrap();
        engine.continue_without_project(&chat.id).unwrap();
        assert!(engine.workdir(&moved).unwrap().is_dir());
        assert!(own.is_dir(), "the chosen folder is never removed");
    }
}
