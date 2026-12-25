//! Where a thread that has not started will work. A new worktree is only a
//! note until the first message; [`Engine::make_workspace`] makes it then.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tempa_core::{Project, ProjectId, Thread, ThreadId, now_ms};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::threads::Isolation;

/// What a thread that has not started will work in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceChoice {
    /// The project's checkout.
    Current,
    /// A worktree made at the first message from `base`.
    NewWorktree {
        /// The branch it starts from; `None` for the checkout's `HEAD`.
        base: Option<String>,
        /// Start at the latest commit of the base's remote branch.
        from_origin: bool,
    },
    /// A worktree of the project that is already there.
    Existing {
        /// Its folder.
        path: String,
        /// Its branch.
        branch: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    base: Option<String>,
    from_origin: bool,
    /// Bring the checkout's uncommitted changes along.
    carry: bool,
    /// Written before git is asked, so a crash leaves nothing unknown.
    #[serde(default)]
    making: Option<Making>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Making {
    dir: PathBuf,
    branch: String,
    /// The repositories, the project's own first, that did not have `branch`.
    fresh: Vec<String>,
}

/// The worktree [`Engine::make_workspace`] made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MadeWorkspace {
    /// The thread, now in its worktree.
    pub thread: Thread,
    /// How many changed files came along, when they were asked for.
    pub carried: Option<usize>,
}

fn key(thread_id: &ThreadId) -> String {
    format!("workspace:{thread_id}")
}

fn stopped() -> Error {
    Error::Invalid("Stopped before the worktree was ready.".into())
}

impl Engine {
    /// A new thread of `project_id`. With [`Isolation::Worktree`] nothing is
    /// made on disk yet; `carry` notes that the checkout's changes go along.
    pub fn create_unstarted_thread(
        &self,
        project_id: &ProjectId,
        title: &str,
        isolation: Isolation,
        carry: bool,
        from: Option<&ThreadId>,
    ) -> Result<Thread> {
        let thread = self.create_thread_from(project_id, title, Isolation::ProjectRoot, from)?;
        let project = self.project_of(project_id)?;
        if isolation == Isolation::Worktree && self.can_have_worktree(&project) {
            let from_origin = !carry && self.start_from_remote(project_id)?;
            let pending = Pending {
                base: self.default_base(Path::new(&project.root_path), carry),
                from_origin,
                carry,
                making: None,
            };
            self.save_pending(&thread.id, &pending)?;
        }
        Ok(thread)
    }

    /// A thread in a worktree made now, from the base picked in the chat
    /// `from` when that one still waits for its own.
    pub(crate) fn create_thread_like(
        &self,
        project_id: &ProjectId,
        title: &str,
        from: Option<&ThreadId>,
    ) -> Result<Thread> {
        let picked = match from {
            Some(from) => self.pending(from)?.filter(|pending| !pending.carry),
            None => None,
        };
        let Some(mut pending) = picked else {
            return self.create_thread_from(project_id, title, Isolation::Worktree, from);
        };
        let thread = self.create_thread_from(project_id, title, Isolation::ProjectRoot, from)?;
        pending.making = None;
        let made = self
            .save_pending(&thread.id, &pending)
            .and_then(|()| self.make_workspace(&thread.id, &Arc::default()));
        match made {
            Ok(made) => Ok(made.map_or(thread, |made| made.thread)),
            Err(error) => {
                let _ = self.delete_thread(&thread.id, true);
                Err(error)
            }
        }
    }

    /// Whether the project is a git repository with a commit to start from.
    fn can_have_worktree(&self, project: &Project) -> bool {
        !self.is_scratch_project(project)
            && tempa_git::Repo::discover(&project.root_path)
                .and_then(|repo| repo.head_commit())
                .is_ok_and(|head| head.is_some())
    }

    /// The branch a new worktree starts from until the user picks one: the
    /// default branch, or the checked out one when carried changes need it.
    fn default_base(&self, root: &Path, carry: bool) -> Option<String> {
        let repo = tempa_git::Repo::discover(root).ok()?;
        if carry {
            return repo.current_branch().ok()?;
        }
        let name = repo.default_branch().ok()?;
        if tempa_git::branch_exists(root, &name).ok()? {
            return Some(name);
        }
        let remote = format!("origin/{name}");
        tempa_git::remote_branch_exists(root, &remote)
            .ok()?
            .then_some(remote)
    }

    fn pending(&self, thread_id: &ThreadId) -> Result<Option<Pending>> {
        Ok(self
            .inner
            .store
            .get_setting(&key(thread_id))?
            .and_then(|json| serde_json::from_str(&json).ok()))
    }

    fn save_pending(&self, thread_id: &ThreadId, pending: &Pending) -> Result<()> {
        let json = serde_json::to_string(pending)
            .map_err(|e| Error::Invalid(format!("workspace of {thread_id}: {e}")))?;
        Ok(self.inner.store.set_setting(&key(thread_id), &json)?)
    }

    /// What the thread will work in, or works in.
    pub fn workspace_choice(&self, thread_id: &ThreadId) -> Result<WorkspaceChoice> {
        if let Some(pending) = self.pending(thread_id)? {
            return Ok(WorkspaceChoice::NewWorktree {
                base: pending.base,
                from_origin: pending.from_origin,
            });
        }
        let thread = self.thread_of(thread_id)?;
        Ok(match thread.worktree_path {
            Some(path) => WorkspaceChoice::Existing {
                path,
                branch: thread.branch,
            },
            None => WorkspaceChoice::Current,
        })
    }

    /// Changes where a thread that has not started will work. A new worktree
    /// without a `base` gets the default one. Blocking: it runs git.
    ///
    /// # Errors
    /// When the thread has messages, the base is no branch of the project, or
    /// the folder is no worktree of it.
    pub fn set_workspace_choice(
        &self,
        thread_id: &ThreadId,
        choice: WorkspaceChoice,
    ) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        if !self.inner.store.list_items(thread_id)?.is_empty() {
            return Err(Error::Invalid(
                "This chat has started, so its workspace stays.".into(),
            ));
        }
        let project = self.project_of(&thread.project_id)?;
        let root = Path::new(&project.root_path);
        let (mut path, mut branch, mut pending) = (None, None, None);
        match choice {
            WorkspaceChoice::Current => {}
            WorkspaceChoice::NewWorktree { base, from_origin } => {
                if !self.can_have_worktree(&project) {
                    return Err(Error::Invalid(
                        "A new worktree needs a Git repository with a commit.".into(),
                    ));
                }
                let base = match base {
                    Some(name) => {
                        if !tempa_git::list_branches(root)?
                            .iter()
                            .any(|b| b.name == name)
                        {
                            return Err(Error::Invalid(format!("There is no branch {name}.")));
                        }
                        Some(name)
                    }
                    None => self.default_base(root, false),
                };
                pending = Some(Pending {
                    base,
                    from_origin,
                    carry: false,
                    making: None,
                });
            }
            WorkspaceChoice::Existing { path: wanted, .. } => {
                let real = |path: &Path| path.canonicalize().ok();
                let found = tempa_git::Repo::discover(root)?
                    .list_worktrees()?
                    .into_iter()
                    .find(|wt| !wt.is_main && real(&wt.path) == real(Path::new(&wanted)))
                    .filter(|wt| wt.path.is_dir())
                    .ok_or_else(|| {
                        Error::Invalid(format!("{wanted} is not a worktree of this project."))
                    })?;
                (path, branch) = (Some(wanted), found.branch);
            }
        }
        // What an interrupted attempt left goes before the note of it does.
        self.discard_half_made(&thread)?;
        match pending {
            Some(pending) => self.save_pending(thread_id, &pending)?,
            None => {
                self.inner.store.delete_setting(&key(thread_id))?;
            }
        }
        self.inner.store.modify_thread(thread_id, |thread| {
            thread.worktree_path = path.clone();
            thread.branch = branch.clone();
            thread.updated_at = now_ms();
        })?;
        Ok(())
    }

    /// What the branch menu's pick does. A thread that has not started moves
    /// to the checkout that already has the branch; otherwise the branch is
    /// checked out where the thread works. Blocking: it runs git.
    pub fn pick_branch(&self, thread_id: &ThreadId, name: &str) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        if self.inner.store.list_items(thread_id)?.is_empty() {
            let project = self.project_of(&thread.project_id)?;
            let repo = tempa_git::Repo::discover(&project.root_path)?;
            let real = |dir: &Path| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
            let workdir = real(&self.workdir(&thread)?);
            let holder = repo
                .list_worktrees()?
                .into_iter()
                .find(|wt| wt.branch.as_deref() == Some(name));
            match holder {
                Some(holder) if real(&holder.path) != workdir => {
                    let choice = if holder.is_main {
                        WorkspaceChoice::Current
                    } else {
                        WorkspaceChoice::Existing {
                            path: holder.path.to_string_lossy().into_owned(),
                            branch: None,
                        }
                    };
                    return self.set_workspace_choice(thread_id, choice);
                }
                // The default branch, picked from a worktree, is the checkout's.
                None if thread.worktree_path.is_some()
                    && repo.default_branch().is_ok_and(|default| default == name) =>
                {
                    self.set_workspace_choice(thread_id, WorkspaceChoice::Current)?;
                }
                _ => {}
            }
        }
        self.checkout_branch(thread_id, name)
    }

    /// The marks the branch menu puts on branches: the default one, and those
    /// another worktree has checked out.
    pub fn branch_marks(&self, thread_id: &ThreadId) -> Result<(Option<String>, Vec<String>)> {
        let workdir = self.workdir_of(thread_id)?;
        let repo = tempa_git::Repo::discover(&workdir)?;
        let real = |dir: &Path| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let own = real(&workdir);
        let held = repo
            .list_worktrees()?
            .into_iter()
            .filter(|wt| real(&wt.path) != own)
            .filter_map(|wt| wt.branch)
            .collect();
        Ok((repo.default_branch().ok(), held))
    }

    /// The worktree of the project's latest other thread, for "Previous
    /// worktree": its folder and branch.
    pub fn previous_worktree(
        &self,
        project_id: &ProjectId,
        current: Option<&str>,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .threads(project_id)?
            .into_iter()
            .filter(|thread| {
                thread
                    .worktree_path
                    .as_deref()
                    .is_some_and(|path| Some(path) != current && Path::new(path).is_dir())
            })
            .max_by_key(|thread| thread.updated_at)
            .and_then(|thread| Some((thread.worktree_path?, thread.branch))))
    }

    /// Takes away what an attempt that never finished left on disk.
    fn discard_half_made(&self, thread: &Thread) -> Result<()> {
        let Some(mut pending) = self.pending(&thread.id)? else {
            return Ok(());
        };
        let Some(making) = pending.making.take() else {
            return Ok(());
        };
        // Finished but for the note: the folder is the thread's now. Git names
        // it without links in its path.
        let real = |dir: &Path| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let own = thread
            .worktree_path
            .as_deref()
            .map(|dir| real(Path::new(dir)));
        if own == Some(real(&making.dir)) {
            self.inner.store.delete_setting(&key(&thread.id))?;
            return Ok(());
        }
        self.discard(&thread.project_id, &making)?;
        self.save_pending(&thread.id, &pending)
    }

    fn discard(&self, project_id: &ProjectId, making: &Making) -> Result<()> {
        let project = self.project_of(project_id)?;
        let branch_of = |root: &str| {
            (making.fresh.iter().any(|fresh| fresh == root)).then_some(making.branch.as_str())
        };
        for repo in self.linked_repos(project_id)? {
            let dir = crate::repos::linked_worktree_dir(&making.dir, &repo.name);
            if let Ok(git) = tempa_git::Repo::discover(&repo.root_path) {
                git.discard_worktree(&dir, branch_of(&repo.root_path))?;
            }
        }
        let git = tempa_git::Repo::discover(&project.root_path)?;
        git.discard_worktree(&making.dir, branch_of(&project.root_path))?;
        Ok(())
    }

    /// Drops the note of a thread that goes, and what it half made.
    pub(crate) fn forget_workspace_choice(&self, thread: &Thread) -> Result<()> {
        if let Err(error) = self.discard_half_made(thread) {
            log::warn!("half made worktree of {}: {error}", thread.id);
        }
        self.inner.store.delete_setting(&key(&thread.id))?;
        Ok(())
    }

    /// Makes the worktree a thread waits for, before its first message goes to
    /// an agent. `None` when it waits for none. Setting `stop` ends it, and
    /// then no folder and no branch stay. Blocking: it runs git.
    ///
    /// # Errors
    /// When git cannot make it. Nothing stays on disk and the thread still
    /// waits for it, so the message can be sent again.
    pub fn make_workspace(
        &self,
        thread_id: &ThreadId,
        stop: &Arc<AtomicBool>,
    ) -> Result<Option<MadeWorkspace>> {
        let thread = self.thread_of(thread_id)?;
        if self.pending(thread_id)?.is_none() {
            return Ok(None);
        }
        self.discard_half_made(&thread)?;
        let Some(mut pending) = self.pending(thread_id)? else {
            return Ok(None);
        };
        let project = self.project_of(&thread.project_id)?;
        // The repository went since the choice: the chat works in the folder.
        if !self.can_have_worktree(&project) {
            self.inner.store.delete_setting(&key(thread_id))?;
            return Ok(None);
        }
        let root = Path::new(&project.root_path);
        let repo = tempa_git::Repo::discover(root)?;
        let (dir, branch) = self.worktree_place(&project, thread_id, &thread.title)?;
        let base = tempa_git::cancellable(stop.clone(), || self.start_point(root, &pending))?;
        if stop.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        if dir.exists() {
            return Err(Error::Invalid(format!(
                "{} is already there. Move it away and send again.",
                dir.display()
            )));
        }
        let mut roots = vec![project.root_path.clone()];
        roots.extend(
            self.linked_repos(&project.id)?
                .into_iter()
                .map(|r| r.root_path),
        );
        roots.retain(|root| !tempa_git::branch_exists(Path::new(root), &branch).unwrap_or(true));
        let making = Making {
            dir: dir.clone(),
            branch: branch.clone(),
            fresh: roots,
        };
        pending.making = Some(making.clone());
        self.save_pending(thread_id, &pending)?;

        let built = tempa_git::cancellable(stop.clone(), || {
            self.build_worktree(
                &project,
                thread_id,
                &repo,
                (&dir, &branch),
                base.as_deref(),
                pending.carry,
            )
        });
        let built = match built {
            _ if stop.load(Ordering::Relaxed) => Err(stopped()),
            built => built,
        };
        let done = built.and_then(|(path, carried)| {
            let path_text = path.to_string_lossy().into_owned();
            let thread = self.inner.store.modify_thread(thread_id, |thread| {
                thread.worktree_path = Some(path_text.clone());
                thread.branch = Some(branch.clone());
                thread.updated_at = now_ms();
            })?;
            Ok(MadeWorkspace {
                thread,
                carried: pending.carry.then_some(carried),
            })
        });
        match done {
            Ok(made) => {
                self.inner.store.delete_setting(&key(thread_id))?;
                Ok(Some(made))
            }
            Err(error) => {
                if let Err(error) = self.discard(&project.id, &making) {
                    log::warn!("couldn't clear {}: {error}", making.dir.display());
                } else {
                    pending.making = None;
                    self.save_pending(thread_id, &pending)?;
                }
                Err(error)
            }
        }
    }

    /// The ref the new branch starts at, `None` for `HEAD`.
    fn start_point(&self, root: &Path, pending: &Pending) -> Result<Option<String>> {
        // Carried changes are relative to the checkout's HEAD.
        let Some(base) = pending.base.as_deref().filter(|_| !pending.carry) else {
            return Ok(None);
        };
        let local = tempa_git::branch_exists(root, base)?;
        if pending.from_origin {
            let remote = match tempa_git::list_branches(root)?
                .into_iter()
                .find(|b| b.name == base)
            {
                Some(found) if found.is_remote => base.to_owned(),
                Some(found) => found.upstream.unwrap_or(format!("origin/{base}")),
                None => format!("origin/{base}"),
            };
            if remote.starts_with("origin/")
                && let Err(error) = tempa_git::fetch_origin(root)
            {
                log::warn!("couldn't fetch before starting from {remote}: {error}");
            }
            if tempa_git::remote_branch_exists(root, &remote)? {
                return Ok(Some(remote));
            }
        }
        if local || tempa_git::remote_branch_exists(root, base)? {
            return Ok(Some(base.to_owned()));
        }
        Err(Error::Invalid(format!(
            "The branch {base} is no longer there. Pick another one."
        )))
    }
}

#[cfg(test)]
mod tests;
