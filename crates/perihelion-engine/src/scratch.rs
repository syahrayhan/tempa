//! Chats without a project. They belong to one "No project" entry rooted at
//! `data_dir/scratch`, and each works in its own folder below it. Deleting
//! such a chat leaves its folder on disk.

use std::path::{Path, PathBuf};

use perihelion_core::{Project, Thread, ThreadId};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// The name of the project that holds chats without one.
pub const SCRATCH_PROJECT_NAME: &str = "No project";

/// The store's key for the folder a chat works in instead of its project's
/// root. `perihelion-store` drops it with the chat.
fn folder_key(thread_id: &ThreadId) -> String {
    format!("thread_folder.{thread_id}")
}

impl Engine {
    fn scratch_root(&self) -> PathBuf {
        let root = self.data_dir().join("scratch");
        root.canonicalize().unwrap_or(root)
    }

    /// Scratch folders inside a repository would show that repository's
    /// branch and changes, so there are none when the data folder is in one.
    pub fn scratch_available(&self) -> bool {
        *self
            .inner
            .scratch_available
            .get_or_init(|| perihelion_git::Repo::discover(self.data_dir()).is_err())
    }

    pub fn is_scratch_project(&self, project: &Project) -> bool {
        Path::new(&project.root_path) == self.scratch_root()
    }

    /// The "No project" entry, made on first use.
    ///
    /// # Errors
    /// When the data folder is inside a git repository, or can't be written.
    pub fn scratch_project(&self) -> Result<Project> {
        if !self.scratch_available() {
            return Err(Error::Invalid(
                "Chats without a project are unavailable because Perihelion's data folder is inside \
                 a Git repository."
                    .into(),
            ));
        }
        let root = self.data_dir().join("scratch");
        std::fs::create_dir_all(&root)
            .map_err(|e| Error::io(format!("creating {}", root.display()), e))?;
        let mut project = self.add_project(&root)?;
        if project.name != SCRATCH_PROJECT_NAME {
            project.name = SCRATCH_PROJECT_NAME.to_string();
            self.inner.store.upsert_project(&project)?;
        }
        Ok(project)
    }

    /// Makes an empty folder for the chat: `<date>-<title>-<id>`.
    pub(crate) fn claim_scratch_folder(&self, id: &ThreadId, title: &str) -> Result<PathBuf> {
        let compact = id.as_str().replace('-', "");
        let suffix = &compact[compact.len().saturating_sub(8)..];
        let name = format!(
            "{}-{}-{suffix}",
            jiff::Timestamp::now()
                .to_zoned_datetime(jiff::tz::TimeZone::system())
                .date(),
            crate::projects::project_folder_name(title),
        );
        let folder = self.scratch_root().join(name);
        std::fs::create_dir_all(&folder)
            .map_err(|e| Error::io(format!("creating {}", folder.display()), e))?;
        Ok(folder)
    }

    /// The folder the chat works in when it isn't its project's root or a
    /// worktree.
    pub(crate) fn thread_folder(&self, id: &ThreadId) -> Result<Option<PathBuf>> {
        Ok(self
            .inner
            .store
            .get_setting(&folder_key(id))?
            .map(PathBuf::from))
    }

    pub(crate) fn set_thread_folder(&self, id: &ThreadId, folder: Option<&Path>) -> Result<()> {
        match folder {
            Some(folder) => self
                .inner
                .store
                .set_setting(&folder_key(id), &folder.to_string_lossy())?,
            None => {
                self.inner.store.delete_setting(&folder_key(id))?;
            }
        }
        Ok(())
    }

    /// Makes the folder of a chat without a project into a project, where it
    /// is, and moves the chat there. A new project takes the chat's title.
    ///
    /// # Errors
    /// When the chat has a project already, or its folder is gone.
    pub fn turn_into_project(&self, thread_id: &ThreadId, title: Option<&str>) -> Result<Project> {
        self.refuse_subagent(thread_id)?;
        let thread: Thread = self.thread_of(thread_id)?;
        let not_scratch = || Error::Invalid("This chat already has a project.".into());
        if !self.is_scratch_project(&self.project_of(&thread.project_id)?) {
            return Err(not_scratch());
        }
        let folder = self.thread_folder(thread_id)?.ok_or_else(not_scratch)?;
        let known: Vec<_> = self.projects()?.into_iter().map(|p| p.id).collect();
        let mut project = self.add_project(&folder)?;
        // A project that was there already keeps its name.
        if !known.contains(&project.id)
            && let Some(title) = title.map(str::trim).filter(|title| !title.is_empty())
        {
            project.name = title.to_string();
            self.inner.store.upsert_project(&project)?;
        }
        // The folder is the same, so the agent's session carries on.
        self.inner.store.move_thread(thread_id, &project.id)?;
        self.set_thread_folder(thread_id, None)?;
        Ok(project)
    }
}

#[cfg(test)]
mod tests {
    use crate::threads::Isolation;

    use super::*;

    #[test]
    fn a_chat_without_a_project_gets_a_folder_that_outlives_it() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.scratch_project().unwrap();
        assert_eq!(project.name, SCRATCH_PROJECT_NAME);
        assert_eq!(engine.scratch_project().unwrap().id, project.id);

        let one = engine
            .create_thread(&project.id, "Try an idea", Isolation::Worktree)
            .unwrap();
        let two = engine
            .create_thread(&project.id, "Try an idea", Isolation::ProjectRoot)
            .unwrap();
        let folder = engine.workdir(&one).unwrap();
        assert_ne!(folder, engine.workdir(&two).unwrap());
        assert!(folder.is_dir() && folder.starts_with(data.path().canonicalize().unwrap()));
        assert!(folder.to_string_lossy().contains("-try-an-idea-"));
        assert_eq!(one.worktree_path, None, "it is not a worktree");

        // A fork works on the same files.
        let fork = engine.fork_thread(&one.id, None, "Fork").unwrap();
        assert_eq!(engine.workdir(&fork).unwrap(), folder);

        std::fs::write(folder.join("note.txt"), "kept").unwrap();
        engine.archive_thread(&one.id, true).unwrap();
        engine.delete_thread(&one.id, true).unwrap();
        assert!(folder.join("note.txt").exists());
        assert_eq!(engine.thread_folder(&one.id).unwrap(), None);
    }

    #[test]
    fn a_scratch_folder_turns_into_a_project_in_place() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let scratch = engine.scratch_project().unwrap();
        let chat = engine
            .create_thread(&scratch.id, "New chat", Isolation::ProjectRoot)
            .unwrap();
        let folder = engine.workdir(&chat).unwrap();

        let project = engine.turn_into_project(&chat.id, Some("Parser")).unwrap();
        assert_eq!(project.name, "Parser");
        assert_eq!(Path::new(&project.root_path), folder);
        let chat = engine.thread_of(&chat.id).unwrap();
        assert_eq!(chat.project_id, project.id);
        assert_eq!(engine.workdir(&chat).unwrap(), folder);
        assert!(engine.turn_into_project(&chat.id, None).is_err());
    }

    #[test]
    fn turning_into_a_project_that_exists_keeps_its_name() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let scratch = engine.scratch_project().unwrap();
        let chat = engine
            .create_thread(&scratch.id, "New chat", Isolation::ProjectRoot)
            .unwrap();
        let mut known = engine.add_project(&engine.workdir(&chat).unwrap()).unwrap();
        known.name = "Kept".into();
        engine.inner.store.upsert_project(&known).unwrap();

        let project = engine.turn_into_project(&chat.id, Some("Parser")).unwrap();
        assert_eq!((project.id, project.name.as_str()), (known.id, "Kept"));
    }

    #[test]
    fn git_is_asked_once_whether_scratch_chats_are_available() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(&tmp.path().join("data")).unwrap();
        assert!(engine.scratch_available());
        perihelion_git::init_repository(tmp.path()).unwrap();
        assert!(engine.scratch_available());
    }

    #[test]
    fn a_data_folder_inside_a_repository_has_no_scratch_chats() {
        let repo = tempfile::tempdir().unwrap();
        perihelion_git::init_repository(repo.path()).unwrap();
        let engine = Engine::open(&repo.path().join("data")).unwrap();
        assert!(!engine.scratch_available());
        assert!(engine.scratch_project().is_err());
    }
}
