//! Changing where a chat works: moving it to another project or to none, and
//! finding it a folder again when its own is gone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use perihelion_core::{Project, ProjectId, Thread, ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::linked_worktree_dir;
use crate::rewind::is_thread_checkpoint;
use crate::threads::Isolation;

/// Set once a chat's folder has changed: a checkpoint that does not say where
/// it was taken can't be trusted from then on. `perihelion-store` drops it with the
/// chat.
pub(crate) fn moved_key(thread_id: &ThreadId) -> String {
    format!("thread_moved.{thread_id}")
}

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

fn is_busy(thread: &Thread) -> bool {
    matches!(
        thread.status,
        ThreadStatus::Running | ThreadStatus::NeedsApproval
    )
}

impl Engine {
    /// Whether the chat works in its project's own folder, not in a worktree
    /// or a folder of its own.
    pub fn uses_project_folder(&self, thread_id: &ThreadId) -> Result<bool> {
        let thread = self.thread_of(thread_id)?;
        let thread = self.folder_owner(&thread)?;
        Ok(thread.worktree_path.is_none() && self.thread_folder(&thread.id)?.is_none())
    }

    /// The project's chats that work in its own folder.
    pub fn project_folder_chats(&self, project_id: &ProjectId) -> Result<Vec<Thread>> {
        let mut chats = Vec::new();
        for thread in self.inner.store.list_chat_threads(project_id)? {
            if thread.worktree_path.is_none() && self.thread_folder(&thread.id)?.is_none() {
                chats.push(thread);
            }
        }
        Ok(chats)
    }

    /// Points a project, and every chat that uses its folder, at `path`, and
    /// reconnects the worktrees of a repository that was moved there. Returns
    /// what could not be reconnected. Runs git, so call it off the UI thread.
    ///
    /// # Errors
    /// While one of those chats runs a turn, or another project has the folder.
    pub fn change_project_folder(
        &self,
        project_id: &ProjectId,
        path: &Path,
    ) -> Result<Option<String>> {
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
        let chats = self.project_folder_chats(project_id)?;
        if chats.iter().any(is_busy) {
            return Err(Error::Invalid(
                "Stop the agents in this project before changing its folder.".into(),
            ));
        }
        project.root_path = folder;
        self.inner.store.upsert_project(&project)?;
        for chat in &chats {
            self.restart_sessions(&chat.id)?;
        }
        self.repair_worktrees(&project)
    }

    /// A moved repository's worktrees still point at its old path, and so do
    /// those of the repositories inside it.
    fn repair_worktrees(&self, project: &Project) -> Result<Option<String>> {
        let found = self.scan_repositories(&project.id);
        if let Err(error) = found.and_then(|found| self.apply_discovered(&project.id, &found)) {
            log::warn!("couldn't look for repositories: {error}");
        }
        let mains: BTreeSet<PathBuf> = self
            .inner
            .store
            .list_threads(&project.id)?
            .into_iter()
            .filter_map(|thread| thread.worktree_path.map(PathBuf::from))
            .collect();
        let mut repos = vec![(
            PathBuf::from(&project.root_path),
            mains.iter().cloned().collect::<Vec<_>>(),
        )];
        for repo in self.linked_repos(&project.id)? {
            let dirs = mains
                .iter()
                .map(|main| linked_worktree_dir(main, &repo.name))
                .collect();
            repos.push((PathBuf::from(repo.root_path), dirs));
        }
        let mut failed = Vec::new();
        for (root, mut dirs) in repos {
            dirs.retain(|dir| dir.is_dir());
            if !dirs.is_empty()
                && let Err(error) = perihelion_git::repair_worktrees(&root, &dirs)
            {
                failed.push(error.to_string());
            }
        }
        Ok((!failed.is_empty()).then(|| {
            format!(
                "The project folder changed, but its worktrees could not be repaired: {}",
                failed.join("; ")
            )
        }))
    }

    /// Drops the chat's run checkpoints: they are of a folder it is leaving.
    /// Their refs live in the project's repository, so they go even when the
    /// chat's worktree is gone.
    fn forget_checkpoints(&self, thread: &Thread) -> Result<()> {
        self.forget_repo_checkpoints(thread);
        let dir = match self.workdir(thread) {
            Ok(dir) if dir.is_dir() => dir,
            _ => PathBuf::from(self.project_of(&thread.project_id)?.root_path),
        };
        // Not a repository: there are no checkpoints.
        let _ = perihelion_git::prune_checkpoints_where(&dir, 0, |c| {
            is_thread_checkpoint(&c.label, &thread.id)
        });
        Ok(())
    }

    /// Gives one chat a folder of the user's choice in place of the one it
    /// had. A worktree it had is left as it is.
    pub fn choose_chat_folder(&self, thread_id: &ThreadId, path: &Path) -> Result<()> {
        let folder = chosen_folder(path)?;
        let thread = self.idle_thread(thread_id)?;
        self.forget_checkpoints(&thread)?;
        // A folder the user picks replaces a worktree not made yet.
        self.forget_workspace_choice(&thread)?;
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
        self.refuse_subagent(thread_id)?;
        let thread = self.thread_of(thread_id)?;
        if is_busy(&thread) {
            return Err(Error::Invalid(
                "Stop the agent before moving this chat.".into(),
            ));
        }
        Ok(thread)
    }

    /// The agent's own session is tied to the folder it started in, and so is the
    /// repository its tools were given for.
    /// Lets go of what tied `thread` to the folder it worked in, so the next
    /// message runs elsewhere with a fresh agent session.
    pub(crate) fn leave_folder(&self, thread: &Thread) -> Result<()> {
        self.end_spotlight_of(thread)?;
        self.forget_checkpoints(thread)?;
        self.restart_sessions(&thread.id)
    }

    fn restart_sessions(&self, thread_id: &ThreadId) -> Result<()> {
        self.forget_tool_repo(thread_id)?;
        let store = &self.inner.store;
        for mut session in store.list_sessions(thread_id)? {
            session.drop_native();
            store.upsert_session(&session)?;
        }
        store.set_setting(&moved_key(thread_id), "1")?;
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
        // A chat not started takes the new project's default. Asked first, so
        // a failure moves nothing.
        let waits = self.inner.store.list_items(thread_id)?.is_empty()
            && self.default_isolation(&project.id) == Isolation::Worktree
            && self.can_have_worktree(&project)?;
        self.end_spotlight_of(&thread)?;
        self.forget_checkpoints(&thread)?;
        // What the old project's choice half made goes with it.
        let told = self.forget_workspace_choice(&thread)?;
        let store = &self.inner.store;
        store.move_thread(thread_id, &project.id)?;
        self.set_thread_folder(thread_id, folder.as_deref())?;
        self.restart_sessions(thread_id)?;
        if waits {
            self.wait_for_worktree(thread_id, &project, false, told)?;
        }
        Ok(project)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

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
