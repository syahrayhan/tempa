//! Multi-repo projects: other git repositories linked to a project, such as a
//! backend next to a frontend.
//!
//! A chat on its own worktree gets a worktree of every linked repository too,
//! on the same branch name, next to its main worktree. A chat on the project
//! root works in the linked repositories' own checkouts. Either way the agent
//! is told where they are and may read and write files in them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use perihelion_core::{Project, ProjectId, Thread, ThreadId};
use serde::{Deserialize, Serialize};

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

/// Repositories one project holds at most, as in T3 Code.
pub(crate) const MAX_LINKED: usize = 128;

/// With more repositories than this, a new chat starts with none of them.
const ALL_BY_DEFAULT: usize = 8;

fn left_out_key(thread_id: &ThreadId) -> String {
    format!("thread_repos_left_out.{}", thread_id.as_str())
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
        self.link_resolved(project_id, path, None)
    }

    /// Links a folder [`Engine::code_workspace_folders`] listed, and only while
    /// it still resolves to the path the user was shown.
    pub fn link_shown_repo(&self, project_id: &ProjectId, shown: &Path) -> Result<LinkedRepo> {
        self.link_resolved(project_id, shown, Some(shown))
    }

    fn link_resolved(
        &self,
        project_id: &ProjectId,
        path: &Path,
        shown: Option<&Path>,
    ) -> Result<LinkedRepo> {
        let project = self.project_of(project_id)?;
        let dir = path
            .canonicalize()
            .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        let repo = perihelion_git::Repo::discover(&dir)
            .map_err(|_| Error::Invalid(format!("{} is not a git repository", dir.display())))?;
        let root = repo.root().to_path_buf();
        if let Some(shown) = shown.filter(|shown| *shown != root) {
            return Err(Error::Invalid(format!(
                "{} now leads to {}, which was not shown",
                shown.display(),
                root.display()
            )));
        }
        let own = perihelion_git::Repo::discover(&project.root_path)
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
        if repos.len() >= MAX_LINKED {
            return Err(Error::Invalid(format!(
                "A project holds at most {MAX_LINKED} repositories."
            )));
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
        let thread = self.folder_owner(thread)?;
        let repos = self.linked_repos(&thread.project_id)?;
        let left_out = self.repos_left_out(&thread.id)?;
        Ok(repos
            .into_iter()
            .filter(|repo| !left_out.contains(&repo.root_path))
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

    /// The repositories the chat was told to do without, by their root path.
    pub fn repos_left_out(&self, thread_id: &ThreadId) -> Result<BTreeSet<String>> {
        Ok(self
            .inner
            .store
            .get_setting(&left_out_key(thread_id))?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
    }

    /// Leaves out of the new chat `thread_id` what `from` left out: a chat
    /// made from a chat gets no repository that one dropped. Call before its
    /// worktrees are made.
    pub(crate) fn leave_out_like(&self, thread_id: &ThreadId, from: &ThreadId) -> Result<()> {
        let left_out = self.repos_left_out(from)?;
        if left_out.is_empty() {
            return Ok(());
        }
        self.save_left_out(thread_id, &left_out)
    }

    fn save_left_out(&self, thread_id: &ThreadId, left_out: &BTreeSet<String>) -> Result<()> {
        let json = serde_json::to_string(left_out)
            .map_err(|e| Error::Invalid(format!("repositories of {thread_id}: {e}")))?;
        Ok(self
            .inner
            .store
            .set_setting(&left_out_key(thread_id), &json)?)
    }

    /// Gives the chat `thread_id` the linked repository at `root_path`, or
    /// takes it from a chat that has not started. Returns what went wrong
    /// with a new worktree that is there all the same. Blocking: it runs git.
    ///
    /// # Errors
    /// When git cannot make the worktree, or when taking it away would lose
    /// something that exists only there, or another chat or one of `in_use`
    /// is in it.
    pub fn set_thread_repo(
        &self,
        thread_id: &ThreadId,
        root_path: &str,
        included: bool,
        in_use: &[PathBuf],
    ) -> Result<Option<String>> {
        let thread = self.thread_of(thread_id)?;
        let repo = self
            .linked_repos(&thread.project_id)?
            .into_iter()
            .find(|repo| repo.root_path == root_path)
            .ok_or_else(|| Error::not_found("linked repository", root_path))?;
        let mut left_out = self.repos_left_out(thread_id)?;
        let mut warning = None;
        let main = thread.worktree_path.as_deref().map(Path::new);
        if included {
            if let (Some(main), Some(branch)) = (main, thread.branch.as_deref()) {
                let _use = self.use_folder(main)?;
                let dir = linked_worktree_dir(main, &repo.name);
                if !dir.exists() {
                    let git = perihelion_git::Repo::discover(&repo.root_path)?;
                    git.create_worktree(&dir, branch, None)?;
                    self.remember_worktree(&dir);
                    self.init_worktree_submodules(&thread.project_id, &dir);
                    warning = self.take_worktree_warning(&dir);
                }
            }
            left_out.remove(root_path);
        } else {
            if !self.store().list_items(thread_id)?.is_empty() {
                return Err(Error::Invalid(
                    "This chat has started, so its repositories stay. You can still add one."
                        .into(),
                ));
            }
            // A folder Perihelion did not make is only left out, never removed.
            if let Some(dir) = main.map(|main| linked_worktree_dir(main, &repo.name))
                && self.is_made_worktree(&dir)
            {
                if !perihelion_git::is_removable(&dir)? {
                    return Err(Error::Invalid(format!(
                        "{} holds work that exists only there.",
                        dir.display()
                    )));
                }
                let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
                if self.used_by_another(thread_id, vec![dir.clone()])?
                    || in_use
                        .iter()
                        .any(|path| path.starts_with(&dir) || path.starts_with(&real))
                {
                    return Err(Error::Invalid(format!(
                        "Another chat or a terminal is using {}.",
                        dir.display()
                    )));
                }
                let _claim = self
                    .claim_removal(std::slice::from_ref(&dir))
                    .ok_or_else(|| Error::Invalid("That worktree is in use.".into()))?;
                let git = perihelion_git::Repo::discover(&repo.root_path)?;
                self.remove_worktree_at(&git, &dir, false)?;
            }
            left_out.insert(repo.root_path);
        }
        self.save_left_out(thread_id, &left_out)?;
        Ok(warning)
    }

    /// Makes a worktree of the chat's linked repositories next to `main`, on
    /// `branch`. A repository that can't have one (missing, no commits, the
    /// branch taken) is skipped with a log line; the chat then works in its
    /// main checkout.
    pub(crate) fn create_linked_worktrees(
        &self,
        project: &Project,
        thread_id: &ThreadId,
        main: &Path,
        branch: &str,
    ) {
        let repos = self
            .linked_repos(&project.id)
            .and_then(|repos| Ok((repos, self.repos_left_out(thread_id)?)));
        let (repos, left_out) = match repos {
            Ok(found) => found,
            Err(error) => {
                log::warn!("couldn't read the linked repositories: {error}");
                return;
            }
        };
        for repo in repos {
            if left_out.contains(&repo.root_path) {
                continue;
            }
            let dir = linked_worktree_dir(main, &repo.name);
            let made = perihelion_git::Repo::discover(&repo.root_path).and_then(|git| {
                if git.head_commit()?.is_none() {
                    return Ok(false);
                }
                git.create_worktree(&dir, branch, None)?;
                Ok(true)
            });
            match made {
                Ok(true) => {
                    self.remember_worktree(&dir);
                    self.init_worktree_submodules(&project.id, &dir);
                    log::info!("made worktree {} of {}", dir.display(), repo.name);
                }
                Ok(false) => log::info!("{} has no commits; no worktree made", repo.name),
                Err(error) => log::warn!("no worktree of {}: {error}", repo.name),
            }
        }
    }

    /// Leaves every linked repository out of a new chat when there are too
    /// many to copy without being asked.
    pub(crate) fn leave_out_many_repos(
        &self,
        project: &Project,
        thread_id: &ThreadId,
    ) -> Result<()> {
        let repos = self.linked_repos(&project.id)?;
        if repos.len() <= ALL_BY_DEFAULT {
            return Ok(());
        }
        let all = repos.into_iter().map(|repo| repo.root_path).collect();
        self.save_left_out(thread_id, &all)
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
            // One the user put there is not Perihelion's to remove.
            if !self.is_made_worktree(&dir) {
                continue;
            }
            if !perihelion_git::is_removable(&dir).is_ok_and(|safe| safe) {
                log::info!("kept worktree {} (work only it holds)", dir.display());
                continue;
            }
            if let Err(error) = perihelion_git::Repo::discover(&repo.root_path)
                .map_err(Error::from)
                .and_then(|git| self.remove_worktree_at(&git, &dir, false))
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

/// Whether `repo` is the worktree made for `thread`, not a checkout it shares
/// with the user and other chats.
pub(crate) fn is_own_worktree(thread: &Thread, repo: &ThreadRepo) -> bool {
    let main = thread.worktree_path.as_deref().map(Path::new);
    main.is_some_and(|main| repo.path == linked_worktree_dir(main, &repo.name))
}

/// The names of the worktrees made for `thread` that `repos` no longer has: a
/// repository unlinked since keeps its worktree.
pub(crate) fn unlinked_worktrees(thread: &Thread, repos: &[ThreadRepo]) -> Vec<String> {
    let Some(main) = thread.worktree_path.as_deref().map(Path::new) else {
        return Vec::new();
    };
    let beside = linked_worktree_dir(main, "");
    let beside = beside.file_name().unwrap_or_default().to_string_lossy();
    let folders = main.parent().and_then(|dir| dir.read_dir().ok());
    let mut names: Vec<_> = (folders.into_iter().flatten().flatten())
        .filter(|entry| entry.path().join(".git").exists())
        .filter(|entry| repos.iter().all(|repo| repo.path != entry.path()))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_prefix(&*beside).map(str::to_owned)
        })
        .collect();
    names.sort();
    names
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

#[cfg(test)]
mod thread_tests {
    use super::*;
    use crate::Isolation;

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        }
    }

    #[test]
    fn a_new_chat_drops_and_takes_back_a_repository_but_never_work() {
        let tmp = tempfile::tempdir().unwrap();
        repo(&tmp.path().join("app"));
        repo(&tmp.path().join("api"));
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&tmp.path().join("app")).unwrap();
        let api = engine
            .link_repo(&project.id, &tmp.path().join("api"))
            .unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::Worktree)
            .unwrap();
        let main = PathBuf::from(thread.worktree_path.clone().unwrap());
        let dir = linked_worktree_dir(&main, "api");
        assert!(dir.is_dir());

        std::fs::write(dir.join("note"), "only here").unwrap();
        assert!(
            engine
                .set_thread_repo(&thread.id, &api.root_path, false, &[])
                .is_err()
        );
        assert!(dir.join("note").exists());
        std::fs::remove_file(dir.join("note")).unwrap();

        // A terminal in it, or a fork of the chat, keeps the folder.
        let terminal = [dir.clone()];
        let drop =
            |in_use: &[PathBuf]| engine.set_thread_repo(&thread.id, &api.root_path, false, in_use);
        assert!(drop(&terminal).is_err());
        let fork = engine.fork_thread(&thread.id, None, "fork").unwrap();
        assert!(drop(&[]).is_err());
        assert!(dir.is_dir());
        engine.delete_thread(&fork.id, false).unwrap();

        engine
            .set_thread_repo(&thread.id, &api.root_path, false, &[])
            .unwrap();
        assert!(!dir.exists());
        assert!(engine.thread_repos(&thread).unwrap().is_empty());
        engine
            .set_thread_repo(&thread.id, &api.root_path, true, &[])
            .unwrap();
        assert!(dir.is_dir());
        assert_eq!(engine.thread_repos(&thread).unwrap()[0].path, dir);
    }

    #[test]
    fn a_chat_made_from_a_chat_gets_no_repository_that_one_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        repo(&tmp.path().join("app"));
        repo(&tmp.path().join("api"));
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&tmp.path().join("app")).unwrap();
        let api = engine
            .link_repo(&project.id, &tmp.path().join("api"))
            .unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::Worktree)
            .unwrap();
        engine
            .set_thread_repo(&thread.id, &api.root_path, false, &[])
            .unwrap();

        let fork = engine.fork_thread(&thread.id, None, "fork").unwrap();
        let child = engine
            .create_child_thread(&thread, "part", Isolation::Worktree)
            .unwrap();
        let beside = engine
            .create_worktree_thread(&project.id, "model", Some(&thread.id))
            .unwrap();
        let (carried, _) = engine
            .create_thread_with_changes(&project.id, "changes", Some(&thread.id))
            .unwrap();
        for made in [fork, child, beside, carried] {
            assert!(
                engine.thread_repos(&made).unwrap().is_empty(),
                "{}",
                made.title
            );
            let main = PathBuf::from(made.worktree_path.unwrap());
            assert!(!linked_worktree_dir(&main, "api").exists());
        }
    }

    #[test]
    fn a_submodule_failure_in_a_linked_repository_is_told() {
        let tmp = tempfile::tempdir().unwrap();
        repo(&tmp.path().join("app"));
        let api = tmp.path().join("api");
        repo(&api);
        let gitmodules = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./nowhere\n";
        std::fs::write(api.join(".gitmodules"), gitmodules).unwrap();
        let link = format!("160000,{},sub", "1".repeat(40));
        for args in [
            &["update-index", "--add", "--cacheinfo", link.as_str()][..],
            &["add", ".gitmodules"],
            &["commit", "-q", "-m", "submodule"],
        ] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&api)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .status()
                .unwrap();
            assert!(ok.success(), "{args:?}");
        }
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&tmp.path().join("app")).unwrap();
        engine.link_repo(&project.id, &api).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::Worktree)
            .unwrap();
        let warning = engine.take_worktree_warnings(&thread.id).unwrap();
        assert!(warning.contains("+api"), "{warning}");
        assert_eq!(engine.take_worktree_warnings(&thread.id), None);
    }
}
