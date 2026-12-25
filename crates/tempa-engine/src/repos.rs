//! Multi-repo projects: other git repositories linked to a project, such as a
//! backend next to a frontend.
//!
//! A chat on its own worktree gets a worktree of every linked repository too,
//! on the same branch name, next to its main worktree. A chat on the project
//! root works in the linked repositories' own checkouts. Either way the agent
//! is told where they are and may read and write files in them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempa_core::{Project, ProjectId, Thread};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// A repository linked to a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedRepo {
    /// Short name, unique within the project: the folder name.
    pub name: String,
    /// Absolute path of the repository's main checkout.
    pub root_path: String,
    /// Found inside the project folder, so it leaves the list when it goes.
    #[serde(default)]
    pub discovered: bool,
}

/// A linked repository as one chat sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRepo {
    pub name: String,
    /// Where the chat works in it: its own worktree, or the main checkout.
    pub path: PathBuf,
}

fn settings_key(project_id: &ProjectId) -> String {
    format!("project_repos.{}", project_id.as_str())
}

impl Engine {
    /// The repositories linked to the project, in the order they were linked.
    pub fn linked_repos(&self, project_id: &ProjectId) -> Result<Vec<LinkedRepo>> {
        let Some(json) = self.inner.store.get_setting(&settings_key(project_id))? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&json)
            .map_err(|e| Error::Invalid(format!("linked repositories of {project_id}: {e}")))
    }

    pub(crate) fn save_linked_repos(
        &self,
        project_id: &ProjectId,
        repos: &[LinkedRepo],
    ) -> Result<()> {
        let json = serde_json::to_string(repos)
            .map_err(|e| Error::Invalid(format!("linked repositories: {e}")))?;
        Ok(self
            .inner
            .store
            .set_setting(&settings_key(project_id), &json)?)
    }

    /// Links the git repository at `path` to the project. Linking one that is
    /// already linked returns it unchanged.
    ///
    /// # Errors
    /// When `path` is not inside a git repository, or is the project's own
    /// repository.
    pub fn link_repo(&self, project_id: &ProjectId, path: &Path) -> Result<LinkedRepo> {
        let project = self.project_of(project_id)?;
        let dir = path
            .canonicalize()
            .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        let repo = tempa_git::Repo::discover(&dir)
            .map_err(|_| Error::Invalid(format!("{} is not a git repository", dir.display())))?;
        let root = repo.root().to_path_buf();
        let own = tempa_git::Repo::discover(&project.root_path)
            .map(|repo| repo.root().to_path_buf())
            .unwrap_or_else(|_| PathBuf::from(&project.root_path));
        if root == own {
            return Err(Error::Invalid(format!(
                "{} is this project's own repository",
                root.display()
            )));
        }
        let root_path = root.to_string_lossy().into_owned();
        self.set_repo_hidden(project_id, &root_path, false)?;
        let mut repos = self.linked_repos(project_id)?;
        if let Some(existing) = repos.iter().find(|repo| repo.root_path == root_path) {
            return Ok(existing.clone());
        }
        let base = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repo".to_owned());
        let name = unique_name(&base, &project.name, &repos);
        let linked = LinkedRepo {
            name,
            root_path,
            discovered: false,
        };
        repos.push(linked.clone());
        self.save_linked_repos(project_id, &repos)?;
        Ok(linked)
    }

    /// Unlinks a repository. Nothing on disk is touched: worktrees chats
    /// already made of it stay where they are.
    pub fn unlink_repo(&self, project_id: &ProjectId, root_path: &str) -> Result<()> {
        let mut repos = self.linked_repos(project_id)?;
        let before = repos.len();
        repos.retain(|repo| repo.root_path != root_path);
        if repos.len() == before {
            return Err(Error::not_found("linked repository", root_path));
        }
        self.set_repo_hidden(project_id, root_path, true)?;
        self.save_linked_repos(project_id, &repos)
    }

    /// The linked repositories as `thread` sees them: the worktree made for
    /// it when there is one, otherwise the repository's main checkout. A chat
    /// in a worktree never gets the checkout of a repository that was only
    /// discovered: nothing asked for it to be changed from there.
    pub fn thread_repos(&self, thread: &Thread) -> Result<Vec<ThreadRepo>> {
        let repos = self.linked_repos(&thread.project_id)?;
        Ok(repos
            .into_iter()
            .filter_map(|repo| {
                let own = thread
                    .worktree_path
                    .as_deref()
                    .map(|main| linked_worktree_dir(Path::new(main), &repo.name))
                    .filter(|dir| dir.is_dir());
                if own.is_none() && repo.discovered && thread.worktree_path.is_some() {
                    return None;
                }
                Some(ThreadRepo {
                    path: own.unwrap_or_else(|| PathBuf::from(&repo.root_path)),
                    name: repo.name,
                })
            })
            .collect())
    }

    /// Makes a worktree of every linked repository next to `main`, on
    /// `branch`. A repository that can't have one (missing, no commits, the
    /// branch taken) is skipped with a log line; the chat then works in its
    /// main checkout.
    pub(crate) fn create_linked_worktrees(&self, project: &Project, main: &Path, branch: &str) {
        let repos = match self.linked_repos(&project.id) {
            Ok(repos) => repos,
            Err(error) => {
                log::warn!("couldn't read the linked repositories: {error}");
                return;
            }
        };
        for repo in repos {
            let dir = linked_worktree_dir(main, &repo.name);
            let made = tempa_git::Repo::discover(&repo.root_path).and_then(|git| {
                if git.head_commit()?.is_none() {
                    return Ok(false);
                }
                git.create_worktree(&dir, branch, None)?;
                self.remember_worktree(&dir);
                Ok(true)
            });
            match made {
                Ok(true) => log::info!("made worktree {} of {}", dir.display(), repo.name),
                Ok(false) => log::info!("{} has no commits; no worktree made", repo.name),
                Err(error) => log::warn!("no worktree of {}: {error}", repo.name),
            }
        }
    }

    /// The folders of `thread`'s worktree and of the ones
    /// [`Engine::create_linked_worktrees`] made next to it, as far as they are
    /// on disk.
    pub fn thread_worktrees(&self, thread: &Thread) -> Result<Vec<PathBuf>> {
        let Some(main) = thread.worktree_path.as_deref().map(PathBuf::from) else {
            return Ok(Vec::new());
        };
        let linked = self.linked_repos(&thread.project_id)?;
        let mut dirs: Vec<PathBuf> = linked
            .iter()
            .map(|repo| linked_worktree_dir(&main, &repo.name))
            .collect();
        dirs.insert(0, main);
        dirs.retain(|dir| dir.exists());
        Ok(dirs)
    }

    /// Removes the worktrees [`Engine::create_linked_worktrees`] made next to
    /// `main`. One that holds something that exists only there is kept.
    pub(crate) fn remove_linked_worktrees(&self, project_id: &ProjectId, main: &Path) {
        let Ok(repos) = self.linked_repos(project_id) else {
            return;
        };
        for repo in repos {
            let dir = linked_worktree_dir(main, &repo.name);
            if !dir.exists() {
                continue;
            }
            if !tempa_git::is_removable(&dir).is_ok_and(|safe| safe) {
                log::info!("kept worktree {} (work only it holds)", dir.display());
                continue;
            }
            if let Err(error) = tempa_git::Repo::discover(&repo.root_path)
                .and_then(|git| git.remove_worktree(&dir, false))
            {
                log::warn!("kept worktree {}: {error}", dir.display());
            }
        }
    }
}

/// Where the worktree of linked repository `name` goes for a chat whose main
/// worktree is `main`: beside it, as `<main>+<name>`.
pub(crate) fn linked_worktree_dir(main: &Path, name: &str) -> PathBuf {
    let leaf = main
        .file_name()
        .map(|leaf| leaf.to_string_lossy().into_owned())
        .unwrap_or_default();
    main.with_file_name(format!("{leaf}+{name}"))
}

/// `base`, or `base-2`, `base-3`... when the project or another linked
/// repository already has that name.
pub(crate) fn unique_name(base: &str, project: &str, repos: &[LinkedRepo]) -> String {
    let base: String = base
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '+' | '\0') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let taken = |name: &str| name == project || repos.iter().any(|repo| repo.name == name);
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|name| !taken(name))
        .unwrap_or(base)
}

/// The note that tells an agent about the other repositories it may work in.
pub fn repos_note(repos: &[ThreadRepo]) -> String {
    if repos.is_empty() {
        return String::new();
    }
    let mut note = String::from(
        "## Other repositories in this project\n\nThis project spans more than one repository. Besides the working directory, you may read and change these:",
    );
    for repo in repos {
        note.push_str(&format!("\n- {}: {}", repo.name, repo.path.display()));
    }
    note.push_str("\n\nCommit changes in each repository you touch on its own.");
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_worktrees_sit_beside_the_main_one() {
        let main = Path::new("/data/worktrees/app/fix-login-ab12");
        assert_eq!(
            linked_worktree_dir(main, "api"),
            PathBuf::from("/data/worktrees/app/fix-login-ab12+api")
        );
    }

    #[test]
    fn names_stay_unique() {
        let repos = vec![LinkedRepo {
            name: "api".into(),
            root_path: "/a/api".into(),
            discovered: false,
        }];
        assert_eq!(unique_name("api", "app", &repos), "api-2");
        assert_eq!(unique_name("app", "app", &repos), "app-2");
        assert_eq!(unique_name("web", "app", &repos), "web");
        assert_eq!(unique_name("a+b", "app", &repos), "a-b");
    }

    #[test]
    fn the_note_lists_every_repository() {
        assert_eq!(repos_note(&[]), "");
        let note = repos_note(&[ThreadRepo {
            name: "api".into(),
            path: PathBuf::from("/w/api"),
        }]);
        assert!(note.contains("- api: /w/api"), "{note}");
    }
}
