//! Where a thread that has not started will work. A new worktree is only a
//! note until the first message; [`Engine::make_workspace`] makes it then.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Serialize};
use tempa_core::{Project, ProjectId, Thread, ThreadId, now_ms};

use crate::engine::{Engine, canonical};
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
    /// Made by this attempt: no repository had it before.
    branch: String,
    /// Each repository's root, the project's own first, and the folder this
    /// attempt makes for it. None of them was there before.
    folders: Vec<(String, PathBuf)>,
    /// The run of the app that wrote this.
    run: String,
}

/// Tells a note of this run of the app from one an earlier run left.
static RUN: LazyLock<String> = LazyLock::new(|| ThreadId::generate().to_string());

/// The worktree [`Engine::make_workspace`] made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MadeWorkspace {
    /// The thread, now in its worktree.
    pub thread: Thread,
    /// How many changed files came along, when they were asked for.
    pub carried: Option<usize>,
    /// What an interrupted attempt left that holds work, and so stays.
    pub kept: Vec<String>,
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
        if isolation == Isolation::Worktree && self.can_have_worktree(&project)? {
            self.wait_for_worktree(&thread.id, &project, carry)?;
        }
        Ok(thread)
    }

    /// Notes that `thread_id` gets a new worktree at its first message.
    pub(crate) fn wait_for_worktree(
        &self,
        thread_id: &ThreadId,
        project: &Project,
        carry: bool,
    ) -> Result<()> {
        let from_origin = !carry && self.start_from_remote(&project.id)?;
        let pending = Pending {
            base: self.default_base(Path::new(&project.root_path), carry),
            from_origin,
            carry,
            making: None,
        };
        self.save_pending(thread_id, &pending)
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
            Some(from) => self.pending(from)?,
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
    pub(crate) fn can_have_worktree(&self, project: &Project) -> Result<bool> {
        if self.is_scratch_project(project) {
            return Ok(false);
        }
        match tempa_git::Repo::discover(&project.root_path) {
            Ok(repo) => Ok(repo.head_commit()?.is_some()),
            Err(tempa_git::Error::NotARepository(_)) => Ok(false),
            // Unknown is not "no": the user's choice stays.
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the thread's folder can no longer change: it has messages, or
    /// an agent's session, which is tied to the folder it started in.
    pub fn workspace_locked(&self, thread_id: &ThreadId) -> Result<bool> {
        let store = &self.inner.store;
        Ok(!store.list_items(thread_id)?.is_empty()
            || store
                .list_sessions(thread_id)?
                .iter()
                .any(|session| session.native_session_id.is_some()))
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
        self.inner
            .store
            .get_setting(&key(thread_id))?
            .map(|json| {
                // Never read as "no worktree": the turn would run in the checkout.
                serde_json::from_str(&json)
                    .map_err(|e| Error::Invalid(format!("workspace of {thread_id}: {e}")))
            })
            .transpose()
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
    /// without a `base` gets the default one. A worktree made for this thread
    /// that it leaves goes, unless it holds anything, another thread uses it
    /// or one of `in_use` is in it. Blocking: it runs git.
    ///
    /// # Errors
    /// When the thread has started, the base is no branch of the project, or
    /// the folder is no worktree of it.
    pub fn set_workspace_choice(
        &self,
        thread_id: &ThreadId,
        choice: WorkspaceChoice,
        in_use: &[PathBuf],
    ) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        if self.workspace_locked(thread_id)? {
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
                if !self.can_have_worktree(&project)? {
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
                    // The next send clears it and says what it kept.
                    making: self.pending(thread_id)?.and_then(|old| old.making),
                });
            }
            WorkspaceChoice::Existing { path: wanted, .. } => {
                let found = tempa_git::Repo::discover(root)?
                    .list_worktrees()?
                    .into_iter()
                    .find(|wt| !wt.is_main && canonical(&wt.path) == canonical(Path::new(&wanted)))
                    .filter(|wt| wt.path.is_dir())
                    .ok_or_else(|| {
                        Error::Invalid(format!("{wanted} is not a worktree of this project."))
                    })?;
                (path, branch) = (Some(wanted), found.branch);
            }
        }
        if let Some(old) = thread.worktree_path.as_deref().map(Path::new)
            && path
                .as_deref()
                .is_none_or(|new| canonical(Path::new(new)) != canonical(old))
        {
            self.drop_own_worktree(&thread, old, in_use)?;
        }
        match pending {
            Some(pending) => self.save_pending(thread_id, &pending)?,
            None => {
                // What an interrupted attempt left goes before the note of it.
                self.discard_half_made(&thread)?;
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

    /// Removes the worktree `dir` that `thread` is leaving when it was made
    /// for this thread and nothing would be lost. Its branch stays.
    fn drop_own_worktree(&self, thread: &Thread, dir: &Path, in_use: &[PathBuf]) -> Result<()> {
        if !made_for(&thread.id, dir)
            || !self.is_made_worktree(dir)
            || self.shares_worktree(thread)?
            || in_use
                .iter()
                .any(|used| canonical(used).starts_with(canonical(dir)))
        {
            return Ok(());
        }
        let dirs = self.thread_worktrees(thread)?;
        let Some(_claim) = self.claim_removal(&dirs) else {
            return Ok(());
        };
        match self.remove_main_worktree(thread, dir) {
            Ok(()) => self.remove_linked_worktrees(&thread.project_id, dir),
            // It stays, listed in Settings as a worktree without a chat.
            Err(error) => log::info!("kept worktree {}: {error}", dir.display()),
        }
        Ok(())
    }

    /// What the branch menu's pick does. A thread that has not started moves
    /// to the checkout that already has the branch; otherwise the branch is
    /// checked out where the thread works. Blocking: it runs git.
    pub fn pick_branch(&self, thread_id: &ThreadId, name: &str, in_use: &[PathBuf]) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        if !self.workspace_locked(thread_id)? {
            let project = self.project_of(&thread.project_id)?;
            let repo = tempa_git::Repo::discover(&project.root_path)?;
            let workdir = canonical(&self.workdir(&thread)?);
            let holder = repo
                .list_worktrees()?
                .into_iter()
                .find(|wt| wt.branch.as_deref() == Some(name));
            match holder {
                Some(holder) if canonical(&holder.path) != workdir => {
                    let choice = if holder.is_main {
                        WorkspaceChoice::Current
                    } else {
                        WorkspaceChoice::Existing {
                            path: holder.path.to_string_lossy().into_owned(),
                            branch: None,
                        }
                    };
                    return self.set_workspace_choice(thread_id, choice, in_use);
                }
                // The default branch, picked from a worktree, is the checkout's.
                None if thread.worktree_path.is_some()
                    && repo.default_branch().is_ok_and(|default| default == name) =>
                {
                    self.set_workspace_choice(thread_id, WorkspaceChoice::Current, in_use)?;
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

    /// Takes away what an attempt that never finished left on disk, and
    /// returns what stays because it holds something.
    fn discard_half_made(&self, thread: &Thread) -> Result<Vec<String>> {
        let Some(mut pending) = self.pending(&thread.id)? else {
            return Ok(Vec::new());
        };
        let Some(making) = pending.making.take() else {
            return Ok(Vec::new());
        };
        // Finished but for the note: the folder is the thread's now. Git names
        // it without links in its path.
        let own = thread.worktree_path.as_deref().map(Path::new);
        if own.map(canonical) == Some(canonical(&making.dir)) {
            self.inner.store.delete_setting(&key(&thread.id))?;
            return Ok(Vec::new());
        }
        let kept = self.discard(&making)?;
        self.save_pending(&thread.id, &pending)?;
        Ok(kept)
    }

    /// Removes the folders and branches an attempt made. After a restart the
    /// user may have worked in them: whatever holds anything stays.
    fn discard(&self, making: &Making) -> Result<Vec<String>> {
        let earlier = making.run != *RUN;
        let mut kept = Vec::new();
        for (root, dir) in &making.folders {
            let repo = tempa_git::Repo::discover(root);
            if earlier {
                let held = dir.symlink_metadata().is_ok() && !holds_nothing(dir);
                // Unknown counts as work.
                let commits = repo.as_ref().is_ok_and(|_| {
                    tempa_git::branch_exists(Path::new(root), &making.branch).unwrap_or(true)
                        && tempa_git::only_on_branch(Path::new(root), &making.branch)
                            .map_or(true, |count| count > 0)
                });
                if held || commits {
                    kept.push(if dir.exists() {
                        dir.display().to_string()
                    } else {
                        format!("the branch {} of {root}", making.branch)
                    });
                    continue;
                }
            }
            match repo {
                Ok(repo) => repo.discard_worktree(dir, Some(&making.branch))?,
                Err(error) => log::warn!("couldn't clear {}: {error}", dir.display()),
            }
        }
        if !kept.is_empty() {
            log::info!("kept after an interrupted attempt: {}", kept.join(", "));
        }
        Ok(kept)
    }

    /// Drops the note of a thread that goes or moves, and what it half made.
    /// Returns what stays on disk.
    pub(crate) fn forget_workspace_choice(&self, thread: &Thread) -> Result<Vec<String>> {
        let kept = self.discard_half_made(thread).unwrap_or_else(|error| {
            log::warn!("half made worktree of {}: {error}", thread.id);
            Vec::new()
        });
        self.inner.store.delete_setting(&key(&thread.id))?;
        Ok(kept)
    }

    /// A folder and branch name nothing has: not on disk, not on git's list of
    /// worktrees (missing ones too) and no branch of the project or its linked
    /// repositories. With it, each repository's root and folder.
    fn free_place(&self, project: &Project, thread: &Thread) -> Result<Making> {
        let (dir, branch) = self.worktree_place(project, &thread.id, &thread.title)?;
        let linked = self.linked_repos(&project.id)?;
        let mut listed = Vec::new();
        for root in std::iter::once(&project.root_path).chain(linked.iter().map(|r| &r.root_path)) {
            if let Ok(repo) = tempa_git::Repo::discover(root) {
                listed.extend(repo.list_worktrees()?.iter().map(|wt| canonical(&wt.path)));
            }
        }
        // Resolved through the parent: a missing folder has no path of its own.
        let real = |dir: &Path| match (dir.parent(), dir.file_name()) {
            (Some(parent), Some(name)) => canonical(parent).join(name),
            _ => dir.to_path_buf(),
        };
        let leaf = dir.file_name().unwrap_or_default().to_string_lossy();
        for n in 1..100 {
            let tail = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            let dir = dir.with_file_name(format!("{leaf}{tail}"));
            let branch = format!("{branch}{tail}");
            let mut folders = vec![(project.root_path.clone(), dir.clone())];
            folders.extend(linked.iter().map(|repo| {
                let beside = crate::repos::linked_worktree_dir(&dir, &repo.name);
                (repo.root_path.clone(), beside)
            }));
            let taken = folders.iter().any(|(root, dir)| {
                dir.symlink_metadata().is_ok()
                    || listed.contains(&real(dir))
                    || tempa_git::branch_exists(Path::new(root), &branch).unwrap_or(false)
            });
            if !taken {
                let run = RUN.clone();
                return Ok(Making {
                    dir,
                    branch,
                    folders,
                    run,
                });
            }
        }
        Err(Error::Invalid(format!(
            "No free name for a worktree beside {}.",
            dir.display()
        )))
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
        let kept = self.discard_half_made(&thread)?;
        let Some(mut pending) = self.pending(thread_id)? else {
            return Ok(None);
        };
        let project = self.project_of(&thread.project_id)?;
        if !self.can_have_worktree(&project)? {
            return Err(Error::Invalid(format!(
                "{} is no longer a Git repository with a commit, so no worktree can be made. \
                 Choose Current checkout under the composer to work in the project folder.",
                project.root_path
            )));
        }
        let root = Path::new(&project.root_path);
        let repo = tempa_git::Repo::discover(root)?;
        let base = tempa_git::cancellable(stop.clone(), || self.start_point(root, &pending))?;
        if stop.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        let making = self.free_place(&project, &thread)?;
        let (dir, branch) = (making.dir.clone(), making.branch.clone());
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
                kept,
            })
        });
        match done {
            Ok(made) => {
                self.inner.store.delete_setting(&key(thread_id))?;
                Ok(Some(made))
            }
            Err(error) => {
                if let Err(error) = self.discard(&making) {
                    log::warn!("couldn't clear {}: {error}", making.dir.display());
                } else {
                    pending.making = None;
                    self.save_pending(thread_id, &pending)?;
                }
                Err(error)
            }
        }
    }

    /// The full name of the ref the new branch starts at, `None` for `HEAD`.
    /// Full, because a tag may have the branch's name.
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
                return Ok(Some(format!("refs/remotes/{remote}")));
            }
        }
        if local {
            return Ok(Some(format!("refs/heads/{base}")));
        }
        if tempa_git::remote_branch_exists(root, base)? {
            return Ok(Some(format!("refs/remotes/{base}")));
        }
        Err(Error::Invalid(format!(
            "The branch {base} is no longer there. Pick another one."
        )))
    }
}

/// Whether the worktree at `dir` holds nothing anyone would miss.
fn holds_nothing(dir: &Path) -> bool {
    let ignored = tempa_git::Repo::discover(dir)
        .and_then(|repo| repo.default_branch())
        .and_then(|default| tempa_git::worktree_safety(dir, &default))
        .map(|safety| safety.ignored);
    tempa_git::is_removable(dir).is_ok_and(|yes| yes) && ignored.is_ok_and(|any| !any)
}

/// Whether `dir` was made for the thread `id`: its name ends in the thread's
/// id characters, with the `-2` of a second one.
pub(crate) fn made_for(id: &ThreadId, dir: &Path) -> bool {
    let leaf = dir.file_name().unwrap_or_default().to_string_lossy();
    ends_like(&leaf, id)
}

/// Whether `name` ends in `-<id chars>` or `-<id chars>-<number>`.
pub(crate) fn ends_like(name: &str, id: &ThreadId) -> bool {
    let compact = id.as_str().replace('-', "");
    let suffix = &compact[compact
        .len()
        .saturating_sub(crate::threads::BRANCH_ID_CHARS)..];
    let numbered = name
        .rsplit_once('-')
        .filter(|(_, n)| !n.is_empty() && n.len() < 3 && n.bytes().all(|b| b.is_ascii_digit()));
    let ends = |name: &str| name.ends_with(&format!("-{suffix}"));
    ends(name) || numbered.is_some_and(|(head, _)| ends(head))
}

#[cfg(test)]
mod tests;
