//! Where a thread that has not started will work. A new worktree is only a
//! note until the first message; [`Engine::make_workspace`] makes it then.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use perihelion_core::{Project, ProjectId, Thread, ThreadId, now_ms};
use serde::{Deserialize, Serialize};

use crate::engine::{Engine, canonical};
use crate::error::{Error, Result};
use crate::threads::{BRANCH_ID_CHARS, Isolation};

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
    /// What interrupted attempts left and the user has not been told of.
    #[serde(default)]
    kept: Vec<String>,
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
        let project = self.project_of(project_id)?;
        // Asked before anything is made: a chat must not land in the checkout
        // because this failed.
        let waits = isolation == Isolation::Worktree && self.can_have_worktree(&project)?;
        let thread = self.create_picked_thread(project_id, title, Isolation::ProjectRoot, from)?;
        if waits && let Err(error) = self.wait_for_worktree(&thread.id, &project, carry, Vec::new())
        {
            let _ = self.delete_thread(&thread.id, true);
            return Err(error);
        }
        Ok(thread)
    }

    /// A new chat where `from` works, and so on its branch: in its worktree,
    /// in a folder of its own, or in the project's checkout.
    pub fn create_thread_beside(&self, from: &ThreadId, title: &str) -> Result<Thread> {
        let from = self.thread_of(from)?;
        // A new chat beside a subagent works where its owner does.
        let from = self.folder_owner(&from)?.into_owned();
        let project_id = &from.project_id;
        let thread =
            self.create_unstarted_thread(project_id, title, Isolation::ProjectRoot, false, None)?;
        let Some(path) = from.worktree_path else {
            let Some(folder) = self.thread_folder(&from.id)? else {
                return Ok(thread);
            };
            // Without a project the new chat was given an empty folder.
            let unused = self.thread_folder(&thread.id)?;
            self.set_thread_folder(&thread.id, Some(&folder))?;
            if let Some(unused) = unused {
                let _ = std::fs::remove_dir(unused);
            }
            return Ok(thread);
        };
        let branch = from.branch;
        let worktree = WorkspaceChoice::Existing { path, branch };
        if let Err(error) = self.set_workspace_choice(&thread.id, worktree, &[]) {
            let _ = self.delete_thread(&thread.id, true);
            return Err(error);
        }
        self.thread_of(&thread.id)
    }

    /// A chat the user asks for, made from the chat `from`.
    fn create_picked_thread(
        &self,
        project_id: &ProjectId,
        title: &str,
        isolation: Isolation,
        from: Option<&ThreadId>,
    ) -> Result<Thread> {
        self.create_thread_inner(project_id, title, isolation, false, None, from)
            .map(|(thread, _)| thread)
    }

    /// Notes that `thread_id` gets a new worktree at its first message.
    pub(crate) fn wait_for_worktree(
        &self,
        thread_id: &ThreadId,
        project: &Project,
        carry: bool,
        kept: Vec<String>,
    ) -> Result<()> {
        let from_origin = !carry && self.start_from_remote(&project.id)?;
        let pending = Pending {
            base: self.default_base(Path::new(&project.root_path), carry),
            from_origin,
            carry,
            making: None,
            kept,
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
            return self.create_picked_thread(project_id, title, Isolation::Worktree, from);
        };
        let thread = self.create_picked_thread(project_id, title, Isolation::ProjectRoot, from)?;
        // What the chat they come from has to be told is not this one's.
        (pending.making, pending.kept) = (None, Vec::new());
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
        let root = Path::new(&project.root_path);
        // One that can't be read, or leads nowhere, is there too.
        let has_git = |dir: &Path| {
            let found = dir.join(".git").symlink_metadata();
            !found.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        match perihelion_git::Repo::discover(root) {
            Ok(repo) => Ok(repo.head_commit()?.is_some()),
            // A linked worktree whose repository is away is one all the same.
            Err(perihelion_git::Error::NotARepository(_)) if !has_git(root) => Ok(false),
            // Git may not be installed: a plain folder has no worktrees anyway.
            Err(_) if root.is_dir() && !root.ancestors().any(has_git) => Ok(false),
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
        let repo = perihelion_git::Repo::discover(root).ok()?;
        if carry {
            return repo.current_branch().ok()?;
        }
        let name = repo.default_branch().ok()?;
        if perihelion_git::branch_exists(root, &name).ok()? {
            return Some(name);
        }
        let remote = format!("origin/{name}");
        perihelion_git::remote_branch_exists(root, &remote)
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
        let thread = self.folder_owner(&thread)?.into_owned();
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
    ///
    /// Returns what interrupted attempts left, when the user has to be told
    /// now: a new worktree's note tells it after the send instead.
    pub fn set_workspace_choice(
        &self,
        thread_id: &ThreadId,
        choice: WorkspaceChoice,
        in_use: &[PathBuf],
    ) -> Result<Vec<String>> {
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
                        if !perihelion_git::list_branches(root)?
                            .iter()
                            .any(|b| b.name == name)
                        {
                            return Err(Error::Invalid(format!("There is no branch {name}.")));
                        }
                        Some(name)
                    }
                    None => self.default_base(root, false),
                };
                let (making, kept) = self
                    .pending(thread_id)?
                    .map_or_else(Default::default, |old| (old.making, old.kept));
                pending = Some(Pending {
                    base,
                    from_origin,
                    carry: false,
                    // The next send clears it and says what it kept.
                    making,
                    kept,
                });
            }
            WorkspaceChoice::Existing { path: wanted, .. } => {
                let found = perihelion_git::Repo::discover(root)?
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
        let told = match pending {
            Some(pending) => {
                self.save_pending(thread_id, &pending)?;
                Vec::new()
            }
            None => {
                // What an interrupted attempt left goes before the note of it.
                let kept = self.discard_half_made(&thread)?;
                self.inner.store.delete_setting(&key(thread_id))?;
                kept
            }
        };
        self.inner.store.modify_thread(thread_id, |thread| {
            thread.worktree_path = path.clone();
            thread.branch = branch.clone();
            thread.updated_at = now_ms();
        })?;
        Ok(told)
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
    ///
    /// Returns the same as [`Engine::set_workspace_choice`].
    pub fn pick_branch(
        &self,
        thread_id: &ThreadId,
        name: &str,
        in_use: &[PathBuf],
    ) -> Result<Vec<String>> {
        let thread = self.thread_of(thread_id)?;
        let mut told = Vec::new();
        if !self.workspace_locked(thread_id)? {
            let project = self.project_of(&thread.project_id)?;
            let repo = perihelion_git::Repo::discover(&project.root_path)?;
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
                    told =
                        self.set_workspace_choice(thread_id, WorkspaceChoice::Current, in_use)?;
                }
                _ => {}
            }
        }
        self.checkout_branch(thread_id, name)?;
        Ok(told)
    }

    /// The marks the branch menu puts on branches: the default one, and those
    /// another worktree has checked out.
    pub fn branch_marks(&self, thread_id: &ThreadId) -> Result<(Option<String>, Vec<String>)> {
        let workdir = self.workdir_of(thread_id)?;
        let repo = perihelion_git::Repo::discover(&workdir)?;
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
    /// returns everything the thread's note says stays.
    fn discard_half_made(&self, thread: &Thread) -> Result<Vec<String>> {
        let Some(mut pending) = self.pending(&thread.id)? else {
            return Ok(Vec::new());
        };
        let Some(making) = pending.making.take() else {
            return Ok(pending.kept);
        };
        // Finished but for the note: the folder is the thread's now. Git names
        // it without links in its path.
        let own = thread.worktree_path.as_deref().map(Path::new);
        if own.map(canonical) == Some(canonical(&making.dir)) {
            self.inner.store.delete_setting(&key(&thread.id))?;
            return Ok(pending.kept);
        }
        pending.kept.extend(self.discard(&making));
        self.save_pending(&thread.id, &pending)?;
        Ok(pending.kept)
    }

    /// Removes the folders and branches an attempt made. After a restart the
    /// user may have worked in them: whatever holds anything stays, as does
    /// whatever cannot be taken away. Returns what stays.
    fn discard(&self, making: &Making) -> Vec<String> {
        let earlier = making.run != *RUN;
        let branch = &making.branch;
        let mut kept = Vec::new();
        // A layout's command ran in these: it may have left work at any time.
        let laid = crate::layout::layout_root(&making.dir);
        for (root, dir) in &making.folders {
            let root_path = Path::new(root);
            let cleared = perihelion_git::Repo::discover(root).and_then(|repo| {
                if (earlier || laid.is_some()) && holds_work(root_path, dir, branch) {
                    return Ok(false);
                }
                repo.discard_worktree(dir, Some(branch))?;
                Ok(true)
            });
            match cleared {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => log::warn!("couldn't clear {}: {error}", dir.display()),
            }
            if std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some()) {
                // Listed with the other worktrees, to be removed from there.
                if dir.join(".git").is_file() {
                    if let Err(error) = perihelion_git::unlock_initializing(dir) {
                        log::warn!("couldn't unlock {}: {error}", dir.display());
                    }
                    self.remember_worktree(dir);
                }
                kept.push(dir.display().to_string());
            } else if perihelion_git::branch_exists(root_path, branch).unwrap_or(true) {
                kept.push(format!("the branch {branch} of {root}"));
            }
        }
        if let Some(laid) = laid {
            // Only when empty.
            let _ = std::fs::remove_dir(laid);
        }
        if !kept.is_empty() {
            log::info!("kept after an interrupted attempt: {}", kept.join(", "));
        }
        kept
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
            if let Ok(repo) = perihelion_git::Repo::discover(root) {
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
            let flat = dir.with_file_name(format!("{leaf}{tail}"));
            let dir = self.laid_out_dir(project, flat.clone());
            let branch = format!("{branch}{tail}");
            let mut folders = vec![(project.root_path.clone(), dir.clone())];
            folders.extend(linked.iter().map(|repo| {
                let beside = crate::repos::linked_worktree_dir(&dir, &repo.name);
                (repo.root_path.clone(), beside)
            }));
            let taken = folders.iter().any(|(root, dir)| {
                flat.symlink_metadata().is_ok()
                    || dir.symlink_metadata().is_ok()
                    || listed.contains(&real(dir))
                    || perihelion_git::branch_exists(Path::new(root), &branch).unwrap_or(false)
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
        self.discard_half_made(&thread)?;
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
        let repo = perihelion_git::Repo::discover(root)?;
        let base = perihelion_git::cancellable(stop.clone(), || self.start_point(root, &pending))?;
        if stop.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        let making = self.free_place(&project, &thread)?;
        let (dir, branch) = (making.dir.clone(), making.branch.clone());
        pending.making = Some(making.clone());
        self.save_pending(thread_id, &pending)?;

        let built = perihelion_git::cancellable(stop.clone(), || {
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
                kept: pending.kept.clone(),
            })
        });
        match done {
            Ok(made) => {
                self.inner.store.delete_setting(&key(thread_id))?;
                if let Some(path) = &made.thread.worktree_path {
                    self.note_new_worktree(path, false)?;
                }
                Ok(Some(made))
            }
            Err(error) => {
                pending.kept.extend(self.discard(&making));
                pending.making = None;
                self.save_pending(thread_id, &pending)?;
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
        let local = perihelion_git::branch_exists(root, base)?;
        if pending.from_origin {
            let remote = match perihelion_git::list_branches(root)?
                .into_iter()
                .find(|b| b.name == base)
            {
                Some(found) if found.is_remote => base.to_owned(),
                Some(found) => found.upstream.unwrap_or(format!("origin/{base}")),
                None => format!("origin/{base}"),
            };
            if remote.starts_with("origin/")
                && let Err(error) = perihelion_git::fetch_origin(root)
            {
                log::warn!("couldn't fetch before starting from {remote}: {error}");
            }
            if perihelion_git::remote_branch_exists(root, &remote)? {
                return Ok(Some(format!("refs/remotes/{remote}")));
            }
        }
        if local {
            return Ok(Some(format!("refs/heads/{base}")));
        }
        if perihelion_git::remote_branch_exists(root, base)? {
            return Ok(Some(format!("refs/remotes/{base}")));
        }
        Err(Error::Invalid(format!(
            "The branch {base} is no longer there. Pick another one."
        )))
    }
}

/// Whether what an attempt of an earlier run left holds anything that would
/// be missed. Unknown counts as work.
fn holds_work(root: &Path, dir: &Path, branch: &str) -> bool {
    let folder = dir.is_symlink()
        || (dir.symlink_metadata().is_ok()
            && !perihelion_git::holds_only_checkout(dir).is_ok_and(|yes| yes));
    let commits = perihelion_git::branch_exists(root, branch).unwrap_or(true)
        && perihelion_git::only_on_branch(root, branch).map_or(true, |count| count > 0);
    folder || commits
}

/// Whether `dir` was made for the thread `id`: its name ends in the thread's
/// id characters, with the `-2` of a second one.
pub(crate) fn made_for(id: &ThreadId, dir: &Path) -> bool {
    let leaf = dir.file_name().unwrap_or_default().to_string_lossy();
    ends_like(&leaf, id)
}

/// Whether the last part of `name` is one Perihelion gives the thread `id`.
pub(crate) fn ends_like(name: &str, id: &ThreadId) -> bool {
    let compact = id.as_str().replace('-', "");
    let suffix = &compact[compact.len().saturating_sub(BRANCH_ID_CHARS)..];
    name.rsplit('/').next().and_then(made_suffix) == Some(suffix)
}

/// The thread id characters in the name of a folder or branch Perihelion makes:
/// `<slug>-<6 hex>`, with `-2` to `-99` behind it for a later one and
/// `+<repository>` for a linked one. `None` for a name of any other form.
pub(crate) fn made_suffix(name: &str) -> Option<&str> {
    let name = name.split_once('+').map_or(name, |(own, _)| own);
    let name = match name.rsplit_once('-') {
        Some((head, n))
            if n.len() <= 2 && !n.starts_with('0') && n.parse::<u8>().is_ok_and(|n| n >= 2) =>
        {
            head
        }
        _ => name,
    };
    let (slug, id) = name.rsplit_once('-')?;
    let slug_like = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (!slug.is_empty()
        && slug.bytes().all(slug_like)
        && id.len() == BRANCH_ID_CHARS
        && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(id)
}

#[cfg(test)]
mod tests;
