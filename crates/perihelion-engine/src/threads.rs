//! Threads: creation with optional worktree isolation, listing, renaming,
//! archiving, the combined thread view and paged item reads.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use perihelion_core::{
    HandoffRecord, Item, ItemId, Project, ProjectId, ProviderSession, Run, RunStatus, Thread,
    ThreadId, ThreadStatus, now_ms,
};

use crate::engine::{Engine, is_git_repo};
use crate::error::{Error, Result};

/// How a new thread gets its working directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// A fresh git worktree on its own `perihelion/...` branch. Falls back to
    /// [`Isolation::ProjectRoot`] when the project is not a git repository
    /// or has no commits yet.
    Worktree,
    /// Edit the project's main checkout directly.
    ProjectRoot,
}

/// Everything the UI needs to draw one thread.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadView {
    /// The thread itself.
    pub thread: Thread,
    /// The project it belongs to.
    pub project: Project,
    /// All items in chronological order, handoff markers included and the
    /// items of rewound (rolled-back) runs left out.
    pub items: Vec<Item>,
    /// Every turn of the thread in order, for how long each took.
    pub runs: Vec<Run>,
    /// Every provider session of the thread, oldest first.
    pub sessions: Vec<ProviderSession>,
    /// Every recorded handoff, oldest first.
    pub handoffs: Vec<HandoffRecord>,
    /// The session new prompts go to, if any.
    pub active_session: Option<ProviderSession>,
    /// Bookmarked items of the thread, chronological.
    pub bookmarked_items: Vec<ItemId>,
}

/// One page of an item's text, see [`Engine::thread_read`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadReadChunk {
    /// The page, at most `max_chars` characters.
    pub text: String,
    /// Byte offset of the next page, or `None` when the text is exhausted.
    pub next_text_offset: Option<usize>,
}

/// Characters of the thread id that end up in the branch name.
pub(crate) const BRANCH_ID_CHARS: usize = 6;

impl Engine {
    /// Creates a thread in `project_id`. With [`Isolation::Worktree`] the
    /// thread gets the branch `perihelion/<sanitized title>-<6 id chars>` checked
    /// out under `data_dir/worktrees/<project name>/<branch leaf>`.
    pub fn create_thread(
        &self,
        project_id: &ProjectId,
        title: &str,
        isolation: Isolation,
    ) -> Result<Thread> {
        self.create_thread_inner(project_id, title, isolation, false, None, None)
            .map(|(thread, _)| thread)
    }

    /// A new thread in a worktree that starts at `base`: a branch, tag or
    /// commit.
    pub(crate) fn create_thread_at(
        &self,
        project_id: &ProjectId,
        title: &str,
        base: &str,
    ) -> Result<Thread> {
        let project = self.project_of(project_id)?;
        if !self.can_have_worktree(&project)? {
            return Err(Error::Invalid(
                "A new worktree needs a Git repository with a commit.".into(),
            ));
        }
        let root = Path::new(&project.root_path);
        let commit = perihelion_git::commit_of(root, base)?
            .ok_or_else(|| Error::Invalid(format!("There is no branch, tag or commit {base}.")))?;
        let repo = perihelion_git::Repo::discover(root)?;
        let thread = self.create_thread(project_id, title, Isolation::ProjectRoot)?;
        let built = self
            .worktree_place(&project, &thread.id, title)
            .and_then(|(dir, branch)| {
                let dir = self.laid_out_dir(&project, dir);
                let place = (dir.as_path(), branch.as_str());
                let (path, _) =
                    self.build_worktree(&project, &thread.id, &repo, place, Some(&commit), false)?;
                Ok(self.inner.store.modify_thread(&thread.id, |thread| {
                    thread.worktree_path = Some(path.to_string_lossy().into_owned());
                    thread.branch = Some(branch.clone());
                })?)
            });
        if built.is_err() {
            let _ = self.delete_thread(&thread.id, true);
        }
        built
    }

    /// Like [`Engine::create_thread`] with [`Isolation::Worktree`], and then
    /// brings the project checkout's uncommitted changes (edits, staged files
    /// and untracked files that are not ignored) into the new worktree. The
    /// worktree starts from the checkout's `HEAD` so the changes apply, and
    /// the project checkout keeps its changes. Returns the thread and how many
    /// files came along; a project that cannot have a worktree gets a plain
    /// thread and `0`.
    pub fn create_thread_with_changes(
        &self,
        project_id: &ProjectId,
        title: &str,
        from: Option<&ThreadId>,
    ) -> Result<(Thread, usize)> {
        self.create_thread_inner(project_id, title, Isolation::Worktree, true, None, from)
    }

    /// Like [`Engine::create_thread`], for a chat an agent asks for from the
    /// chat `from`.
    pub(crate) fn create_thread_from(
        &self,
        project_id: &ProjectId,
        title: &str,
        isolation: Isolation,
        from: Option<&ThreadId>,
    ) -> Result<Thread> {
        if isolation == Isolation::Worktree {
            self.refuse_agent_layout(project_id, from)?;
        }
        let (thread, _) =
            self.create_thread_inner(project_id, title, isolation, false, None, from)?;
        self.hold_agent_worktree(&thread, from)?;
        if let Some(from) = from {
            self.group_started_thread(from, &thread.id);
        }
        Ok(thread)
    }

    /// A new thread under `parent`, in its project, with `isolation`. The
    /// sidebar and the chat's subagent strip show it as the parent's child.
    pub(crate) fn create_child_thread(
        &self,
        parent: &Thread,
        title: &str,
        isolation: Isolation,
    ) -> Result<Thread> {
        if isolation == Isolation::Worktree {
            self.refuse_agent_layout(&parent.project_id, Some(&parent.id))?;
        }
        let (thread, _) = self.create_thread_inner(
            &parent.project_id,
            title,
            isolation,
            false,
            Some(parent.id.clone()),
            Some(&parent.id),
        )?;
        self.hold_agent_worktree(&thread, Some(&parent.id))?;
        Ok(thread)
    }

    pub(crate) fn create_thread_inner(
        &self,
        project_id: &ProjectId,
        title: &str,
        isolation: Isolation,
        carry: bool,
        parent: Option<ThreadId>,
        from: Option<&ThreadId>,
    ) -> Result<(Thread, usize)> {
        let project = self.project_of(project_id)?;
        let id = ThreadId::generate();
        if let Some(from) = from {
            self.leave_out_like(&id, from)?;
        }
        let (worktree_path, branch, carried) = match isolation {
            Isolation::ProjectRoot => (None, None, 0),
            Isolation::Worktree => {
                self.try_create_worktree(&project, &id, title, carry, parent.as_ref())?
            }
        };
        let now = now_ms();
        let thread = Thread {
            id,
            project_id: project.id.clone(),
            title: title.to_owned(),
            worktree_path: worktree_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            branch,
            parent_thread_id: parent,
            forked_from_item_id: None,
            active_session_id: None,
            status: ThreadStatus::Idle,
            created_at: now,
            updated_at: now,
        };
        // A helper chat works on its parent's files; a chat without a project
        // gets a folder of its own.
        let folder = match &thread.parent_thread_id {
            Some(parent) => self.thread_folder(parent)?,
            None if self.is_scratch_project(&project) => {
                Some(self.claim_scratch_folder(&thread.id, title)?)
            }
            None => None,
        };
        if let Some(path) = &thread.worktree_path {
            self.note_new_worktree(path, false)?;
        }
        if let Err(error) = self.inner.store.insert_thread(&thread) {
            if let Some(path) = &worktree_path {
                self.remove_linked_worktrees(&project.id, path);
                remove_worktree_quietly(&project, path);
            }
            return Err(error.into());
        }
        match &thread.parent_thread_id {
            Some(parent) => self.inherit_runtime_mode(&thread.id, parent)?,
            // Takes the project's default now and keeps it.
            None => self
                .set_chat_runtime_mode(&thread.id, self.default_runtime_mode(&thread.project_id))?,
        }
        if let Some(folder) = &folder {
            self.set_thread_folder(&thread.id, Some(folder))?;
        }
        Ok((thread, carried))
    }

    /// Creates the worktree, or reports `None` when the project cannot have
    /// one (not a git repository, no commits).
    ///
    /// # Errors
    /// Also when git fails: the work would land in the project's checkout.
    fn try_create_worktree(
        &self,
        project: &Project,
        id: &ThreadId,
        title: &str,
        carry: bool,
        parent: Option<&ThreadId>,
    ) -> Result<(Option<PathBuf>, Option<String>, usize)> {
        if !self.can_have_worktree(project)? {
            return Ok((None, None, 0));
        }
        let root = Path::new(&project.root_path);
        let repo = perihelion_git::Repo::discover(root)?;
        let (dir, branch) = self.worktree_place(project, id, title)?;
        let dir = self.laid_out_dir(project, dir);
        // Carried changes are relative to the checkout's HEAD, so the
        // worktree starts there rather than from the remote branch.
        let base = match parent {
            _ if carry => None,
            Some(parent) => self.base_of_chat(parent, &repo)?,
            None => self.remote_base(&project.id, &repo, root),
        };
        let (path, carried) =
            self.build_worktree(project, id, &repo, (&dir, &branch), base.as_deref(), carry)?;
        Ok((Some(path), Some(branch), carried))
    }

    /// The folder and the placeholder branch of a new worktree of thread `id`.
    pub(crate) fn worktree_place(
        &self,
        project: &Project,
        id: &ThreadId,
        title: &str,
    ) -> Result<(PathBuf, String)> {
        let compact = id.as_str().replace('-', "");
        let suffix = &compact[compact.len().saturating_sub(BRANCH_ID_CHARS)..];
        let leaf = format!("{}-{suffix}", perihelion_git::sanitize_branch_name(title));
        let dir = self
            .worktrees_root()?
            .join(path_component(&project.name))
            .join(&leaf);
        Ok((dir, format!("perihelion/{leaf}")))
    }

    /// Checks `branch` out at `dir` and prepares it: the project's copied
    /// files, linked repositories and submodules. Returns its path and how
    /// many changed files came along with `carry`.
    pub(crate) fn build_worktree(
        &self,
        project: &Project,
        id: &ThreadId,
        repo: &perihelion_git::Repo,
        (dir, branch): (&Path, &str),
        base: Option<&str>,
        carry: bool,
    ) -> Result<(PathBuf, usize)> {
        let root = Path::new(&project.root_path);
        // With a layout, the project's command makes every checkout.
        let laid =
            crate::layout::layout_root(dir).is_some() && self.project_layout(project).is_some();
        let path = if laid {
            self.leave_out_many_repos(project, id)?;
            self.lay_out(project, id, (dir, branch), base)?;
            // Git names it without links in its path.
            dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
        } else {
            self.make_worktree(repo, dir, branch, base)?.path
        };
        let carried = if carry {
            match perihelion_git::carry_changes(root, &path) {
                Ok(carried) => carried.files(),
                Err(error) => {
                    remove_worktree_quietly(project, &path);
                    return Err(error.into());
                }
            }
        } else {
            0
        };
        self.prepare_new_worktree(root, &path);
        if !laid {
            self.leave_out_many_repos(project, id)?;
            self.create_linked_worktrees(project, id, &path, branch);
            self.init_worktree_submodules(&project.id, &path);
        }
        Ok((path, carried))
    }

    /// Where a part of the work of chat `id` starts: the branch its folder is
    /// on, whose name linked repositories may know too, or else the commit.
    /// `None` when it works in the checkout `repo`, where a worktree starts
    /// anyway, or in another repository.
    ///
    /// # Errors
    /// Also when the chat's folder is gone: the part would miss its work.
    fn base_of_chat(&self, id: &ThreadId, repo: &perihelion_git::Repo) -> Result<Option<String>> {
        let dir = self.workdir_of(id)?;
        if !dir.is_dir() {
            return Err(Error::Invalid(format!(
                "This chat's folder is gone, so nothing can start from its work: {}",
                dir.display()
            )));
        }
        let shared = crate::layout::common_dir(&dir);
        if shared.is_none() || shared != crate::layout::common_dir(repo.root()) {
            return Ok(None);
        }
        let own = perihelion_git::Repo::discover(&dir)?;
        if own.root() == repo.root() {
            return Ok(None);
        }
        let Some(commit) = own.head_commit()? else {
            return Ok(None);
        };
        Ok(Some(match own.current_branch()? {
            Some(branch) => format!("refs/heads/{branch}"),
            None => commit,
        }))
    }

    /// `origin/<default>` when `start_worktree_from_remote` is on and that
    /// remote branch exists locally; `None` otherwise.
    fn remote_base(
        &self,
        id: &ProjectId,
        repo: &perihelion_git::Repo,
        root: &Path,
    ) -> Option<String> {
        if !self.start_from_remote(id).unwrap_or(false) {
            return None;
        }
        let remote = format!("origin/{}", repo.default_branch().ok()?);
        perihelion_git::remote_branch_exists(root, &remote)
            .is_ok_and(|there| there)
            // Full, because a tag may have that name.
            .then(|| format!("refs/remotes/{remote}"))
    }

    /// The project's threads, most recently updated first. Archived threads
    /// are left out.
    pub fn threads(&self, project_id: &ProjectId) -> Result<Vec<Thread>> {
        Ok(self
            .inner
            .store
            .list_chat_threads(project_id)?
            .into_iter()
            .filter(|t| t.status != ThreadStatus::Archived)
            .collect())
    }

    /// Changes a thread's title. The branch name does not change.
    pub fn rename_thread(&self, thread_id: &ThreadId, title: &str) -> Result<()> {
        self.inner.store.modify_thread(thread_id, |thread| {
            thread.title = title.to_owned();
            thread.updated_at = now_ms();
        })?;
        Ok(())
    }

    /// Archives a thread (it disappears from [`Engine::threads`] but keeps
    /// its history). With `remove_worktree` the thread's worktree directory
    /// is removed too, unless another live thread (a fork) still uses it; the
    /// branch is kept.
    ///
    /// # Errors
    /// With `remove_worktree`, when the worktree could not be removed or holds
    /// something that exists only there. The thread is not archived then.
    pub fn archive_thread(&self, thread_id: &ThreadId, remove_worktree: bool) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        if self.has_running_tasks(thread_id) {
            return Err(Error::Invalid(format!(
                "Thread {thread_id} has running delegated tasks. Wait for them or cancel them \
                 before archiving."
            )));
        }
        self.end_spotlight_of(&thread)?;
        if remove_worktree
            && let Some(main) = &thread.worktree_path
            && !self.shares_worktree(&thread)?
        {
            let main = Path::new(main);
            // The user's own worktree is left as it is.
            if self.is_made_worktree(main) {
                self.remove_main_worktree(&thread, main)?;
            }
            self.remove_linked_worktrees(&thread.project_id, main);
        }
        self.unwatch_all(thread_id);
        {
            let _stops = crate::delegation::stop_lock();
            self.end_plans(thread_id)?;
        }
        // Removing the worktree takes a while; the row may have changed.
        self.inner.store.modify_thread(thread_id, |thread| {
            thread.status = ThreadStatus::Archived;
            thread.updated_at = now_ms();
        })?;
        Ok(())
    }

    /// Restores an archived thread to [`ThreadStatus::Idle`].
    pub fn unarchive_thread(&self, thread_id: &ThreadId) -> Result<()> {
        self.inner.store.modify_thread(thread_id, |thread| {
            thread.status = ThreadStatus::Idle;
            thread.updated_at = now_ms();
        })?;
        Ok(())
    }

    /// Takes an archive back: the chat returns with the status and age it had,
    /// so a settled or failed one stays so.
    pub fn undo_archive(
        &self,
        thread_id: &ThreadId,
        status: ThreadStatus,
        updated_at: i64,
    ) -> Result<()> {
        self.inner.store.modify_thread(thread_id, |thread| {
            thread.status = status;
            thread.updated_at = updated_at;
        })?;
        Ok(())
    }

    /// The project's archived threads, most recently updated first.
    pub fn archived_threads(&self, project_id: &ProjectId) -> Result<Vec<Thread>> {
        Ok(self
            .inner
            .store
            .list_chat_threads(project_id)?
            .into_iter()
            .filter(|t| t.status == ThreadStatus::Archived)
            .collect())
    }

    /// Permanently deletes a thread and all its runs, items, sessions and
    /// handoffs. With `remove_worktree`, also removes its git worktree if no
    /// other live thread shares it. A worktree that holds something that
    /// exists only there is left on disk untouched, and deleting the thread
    /// still succeeds. Returns the worktrees that stay for that reason.
    pub fn delete_thread(
        &self,
        thread_id: &ThreadId,
        remove_worktree: bool,
    ) -> Result<Vec<PathBuf>> {
        let thread = self.thread_of(thread_id)?;
        // Its subagents' histories are part of it. They have no worktree,
        // checkpoint or watch of their own, so all go in one write.
        let mut below = Vec::new();
        let mut above = vec![thread_id.clone()];
        while let Some(parent) = above.pop() {
            for subagent in self.inner.store.subagents_of(&parent)? {
                above.push(subagent.thread_id.clone());
                below.push(subagent.thread_id);
            }
        }
        if !below.is_empty() {
            self.inner.store.delete_threads(&below)?;
            for id in &below {
                self.forget_answer_files(id);
            }
        }
        self.end_spotlight_of(&thread)?;
        self.unwatch_all(thread_id);
        // The app stops their turns; here they are only taken off the queue.
        if let Err(error) = self.stop_delegated_tasks(thread_id) {
            log::warn!("couldn't stop the delegated tasks of {thread_id}: {error}");
        }
        self.release_devices_of(vec![thread_id.clone()]);
        self.inner
            .store
            .delete_setting(&crate::linked::link_key(thread_id))?;
        self.forget_tool_repo(thread_id)?;
        let half_made = self.forget_workspace_choice(&thread)?;
        // The chat's run checkpoints can't be rewound to any more.
        self.forget_repo_checkpoints(&thread);
        if self.is_repo(&thread)
            && let Ok(workdir) = self.workdir(&thread)
        {
            let _ = perihelion_git::prune_checkpoints_where(&workdir, 0, |c| {
                crate::rewind::is_thread_checkpoint(&c.label, thread_id)
            });
        }
        let mut kept: Vec<PathBuf> = half_made.into_iter().map(PathBuf::from).collect();
        if remove_worktree
            && let Some(main) = &thread.worktree_path
            && !self.shares_worktree(&thread)?
        {
            let main = Path::new(main);
            let mut held = None;
            if self.is_made_worktree(main)
                && let Err(error) = self.remove_main_worktree(&thread, main)
            {
                log::warn!("kept worktree {}: {error}", main.display());
                if let Error::FolderHeld { root, names } = error {
                    held = Some((root, names));
                }
            }
            match held {
                // The whole folder stays, so that `remove` can run later.
                Some((root, names)) => {
                    kept.extend(names.iter().map(|name| root.join(name)));
                    kept.push(root);
                }
                None => self.remove_linked_worktrees(&thread.project_id, main),
            }
            kept.extend(self.made_thread_worktrees(&thread)?);
        }
        self.inner.store.delete_thread(thread_id)?;
        self.sweep_kept_files();
        self.forget_answer_files(thread_id);
        Ok(kept)
    }

    /// Whether another live thread works in one of `thread`'s worktrees: a
    /// fork, or a chat of any project that was given that folder.
    pub fn shares_worktree(&self, thread: &Thread) -> Result<bool> {
        self.used_by_another(&thread.id, self.thread_worktrees(thread)?)
    }

    /// Whether a live thread other than `thread_id` has one of `dirs`, or a
    /// folder in one, as its own: as its workdir or a linked repository.
    pub(crate) fn used_by_another(&self, thread_id: &ThreadId, dirs: Vec<PathBuf>) -> Result<bool> {
        // A chosen folder is stored without links in its path.
        let real = |dir: PathBuf| dir.canonicalize().unwrap_or(dir);
        let dirs: Vec<PathBuf> = dirs.into_iter().map(real).collect();
        if dirs.is_empty() {
            return Ok(false);
        }
        for project in self.inner.store.list_projects()? {
            for other in self.inner.store.list_chat_threads(&project.id)? {
                if other.id == *thread_id || other.status == ThreadStatus::Archived {
                    continue;
                }
                let linked = self.thread_repos(&other)?.into_iter().map(|repo| repo.path);
                let mut folders = linked.chain([self.workdir(&other)?]).map(real);
                if folders.any(|folder| dirs.iter().any(|dir| folder.starts_with(dir))) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The worktrees of `thread` that Perihelion made: the only ones it removes.
    pub fn made_thread_worktrees(&self, thread: &Thread) -> Result<Vec<PathBuf>> {
        let mut dirs = self.thread_worktrees(thread)?;
        dirs.retain(|dir| self.is_made_worktree(dir));
        Ok(dirs)
    }

    /// The chat's worktree when Perihelion did not make it, so it always stays.
    pub fn users_worktree(&self, thread_id: &ThreadId) -> Result<Option<PathBuf>> {
        let thread = self.thread_of(thread_id)?;
        Ok(thread
            .worktree_path
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir() && !self.is_made_worktree(dir)))
    }

    /// Removes `thread`'s worktree `main`, or fails when it holds something
    /// that exists only there.
    pub(crate) fn remove_main_worktree(&self, thread: &Thread, main: &Path) -> Result<()> {
        self.run_layout_remove(main)?;
        if !main.exists() {
            return Ok(());
        }
        // Unknown counts as work: never remove what cannot be looked at.
        if !perihelion_git::is_removable(main).is_ok_and(|yes| yes) {
            return Err(Error::Invalid(
                "The worktree is locked or holds work that exists only there.".into(),
            ));
        }
        let project = self.project_of(&thread.project_id)?;
        let repo = perihelion_git::Repo::discover(&project.root_path)?;
        self.remove_worktree_at(&repo, main, false)?;
        Ok(())
    }

    /// The chat whose folder `thread` works in: itself, or for a subagent the
    /// first one above it that is no subagent. A subagent keeps no folder of
    /// its own, so it follows that chat and never counts as using it.
    pub fn folder_owner<'a>(&self, thread: &'a Thread) -> Result<Cow<'a, Thread>> {
        let mut owner = Cow::Borrowed(thread);
        while let Some(parent) = owner.parent_thread_id.clone()
            && self.inner.store.subagent(&owner.id)?.is_some()
        {
            owner = Cow::Owned(self.thread_of(&parent)?);
        }
        Ok(owner)
    }

    /// The directory the thread works in: its worktree, its own folder, or
    /// the project root.
    pub fn workdir(&self, thread: &Thread) -> Result<PathBuf> {
        let thread = self.folder_owner(thread)?;
        if let Some(path) = &thread.worktree_path {
            return Ok(PathBuf::from(path));
        }
        match self.thread_folder(&thread.id)? {
            Some(folder) => Ok(folder),
            None => Ok(PathBuf::from(
                self.project_of(&thread.project_id)?.root_path,
            )),
        }
    }

    /// The thread with everything needed to render it.
    pub fn thread_view(&self, thread_id: &ThreadId) -> Result<ThreadView> {
        let store = &self.inner.store;
        let thread = self.thread_of(thread_id)?;
        let project = self.project_of(&thread.project_id)?;
        let sessions = store.list_sessions(thread_id)?;
        let active_session = thread
            .active_session_id
            .as_ref()
            .and_then(|id| sessions.iter().find(|s| &s.id == id))
            .cloned();
        Ok(ThreadView {
            // Rewound turns are gone from the thread as far as anyone can see.
            items: store
                .list_items(thread_id)?
                .into_iter()
                .filter(|item| item.run_status != Some(RunStatus::RolledBack))
                .collect(),
            runs: store.list_runs(thread_id)?,
            handoffs: store.list_handoffs(thread_id)?,
            bookmarked_items: store.list_bookmarked_items_for_thread(thread_id)?,
            thread,
            project,
            sessions,
            active_session,
        })
    }

    /// Flips the bookmark on an item and returns whether it is now
    /// bookmarked. Fails when the item does not exist.
    pub fn toggle_item_bookmark(&self, item_id: &ItemId) -> Result<bool> {
        Ok(self.inner.store.toggle_item_bookmark(item_id, now_ms())?)
    }

    /// Reads one page of an item's text, so an agent can recover items a
    /// handoff left out. `text_offset` is a byte offset (the value of a
    /// previous [`ThreadReadChunk::next_text_offset`], or 0); an offset inside
    /// a multi-byte character moves forward to the next character boundary.
    /// The page holds at most `max_chars` characters (at least one).
    ///
    /// Fails when the item does not exist or belongs to another thread.
    pub fn thread_read(
        &self,
        thread_id: &ThreadId,
        item_id: &ItemId,
        max_chars: usize,
        text_offset: usize,
    ) -> Result<ThreadReadChunk> {
        let item = self
            .inner
            .store
            .get_item(item_id)?
            .filter(|item| &item.thread_id == thread_id)
            .ok_or_else(|| Error::not_found("item", item_id))?;
        Ok(page_text(&item.text, max_chars, text_offset))
    }

    /// The setting key that flags a pending merge-back on a thread.
    fn merge_key(thread_id: &ThreadId) -> String {
        format!("merge_back_pending:{thread_id}")
    }

    pub(crate) fn merge_back_pending(&self, thread_id: &ThreadId) -> Result<bool> {
        Ok(self
            .inner
            .store
            .get_setting(&Self::merge_key(thread_id))?
            .as_deref()
            == Some("1"))
    }

    pub(crate) fn set_merge_back_pending(&self, thread_id: &ThreadId, pending: bool) -> Result<()> {
        Ok(self
            .inner
            .store
            .set_setting(&Self::merge_key(thread_id), if pending { "1" } else { "0" })?)
    }

    /// Whether the thread's work directory is a git repository.
    pub(crate) fn is_repo(&self, thread: &Thread) -> bool {
        self.workdir(thread).is_ok_and(|dir| is_git_repo(&dir))
    }
}

/// Slices `text` into one page; see [`Engine::thread_read`].
pub(crate) fn page_text(text: &str, max_chars: usize, text_offset: usize) -> ThreadReadChunk {
    let mut start = text_offset.min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let rest = &text[start..];
    let end = rest
        .char_indices()
        .nth(max_chars.max(1))
        .map_or(rest.len(), |(index, _)| index);
    ThreadReadChunk {
        text: rest[..end].to_owned(),
        next_text_offset: (end < rest.len()).then_some(start + end),
    }
}

/// A project name made safe to use as one path component.
fn path_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '\0') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "project".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn remove_worktree_quietly(project: &Project, path: &Path) {
    if let Ok(repo) = perihelion_git::Repo::discover(&project.root_path)
        && let Err(error) = repo.remove_worktree(path, true)
    {
        log::warn!("could not clean up worktree {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> (tempfile::TempDir, Engine, Project) {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine
            .create_demo_project(&tmp.path().join("demo"))
            .unwrap();
        (tmp, engine, project)
    }

    #[test]
    fn delete_thread_keeps_dirty_worktree_but_deletes_row() {
        let (_tmp, engine, project) = demo();
        let thread = engine
            .create_thread(&project.id, "dirty", Isolation::Worktree)
            .unwrap();
        let wt = PathBuf::from(thread.worktree_path.as_deref().unwrap());
        std::fs::write(wt.join("scratch.txt"), "precious").unwrap();
        engine.delete_thread(&thread.id, true).unwrap();
        assert!(engine.thread_view(&thread.id).is_err());
        assert_eq!(
            std::fs::read_to_string(wt.join("scratch.txt")).unwrap(),
            "precious"
        );
    }

    #[test]
    fn create_thread_with_changes_brings_uncommitted_work_along() {
        let (_tmp, engine, project) = demo();
        let root = PathBuf::from(&project.root_path);
        let tracked = perihelion_git::Repo::discover(&root).map(|_| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["ls-files"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(str::to_owned)
        });
        let Ok(Some(tracked)) = tracked else {
            eprintln!("skipping: demo project is not a git repository");
            return;
        };
        let edited = format!(
            "{}\ncarried edit\n",
            std::fs::read_to_string(root.join(&tracked)).unwrap()
        );
        std::fs::write(root.join(&tracked), &edited).unwrap();
        std::fs::write(root.join("new-note.txt"), "untracked\n").unwrap();

        let (thread, carried) = engine
            .create_thread_with_changes(&project.id, "carry", None)
            .unwrap();
        assert_eq!(carried, 2);
        let wt = PathBuf::from(thread.worktree_path.as_deref().unwrap());
        assert_ne!(wt, root);
        assert_eq!(std::fs::read_to_string(wt.join(&tracked)).unwrap(), edited);
        assert_eq!(
            std::fs::read_to_string(wt.join("new-note.txt")).unwrap(),
            "untracked\n"
        );
        // The project checkout keeps its changes.
        assert_eq!(
            std::fs::read_to_string(root.join(&tracked)).unwrap(),
            edited
        );
        assert!(root.join("new-note.txt").exists());

        // Carrying again copies the same changes into another worktree.
        let (plain, carried) = engine
            .create_thread_with_changes(&project.id, "nothing", None)
            .unwrap();
        assert!(plain.worktree_path.is_some());
        assert_eq!(carried, 2);
    }

    #[test]
    fn archive_unarchive_and_remove_project() {
        let (_tmp, engine, project) = demo();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        engine.archive_thread(&thread.id, false).unwrap();
        assert!(engine.threads(&project.id).unwrap().is_empty());
        assert_eq!(engine.archived_threads(&project.id).unwrap().len(), 1);
        engine.unarchive_thread(&thread.id).unwrap();
        assert!(engine.archived_threads(&project.id).unwrap().is_empty());
        assert_eq!(engine.threads(&project.id).unwrap().len(), 1);
        engine.remove_project(&project.id).unwrap();
        assert!(engine.thread_view(&thread.id).is_err());
        assert!(Path::new(&project.root_path).exists());
        assert!(engine.remove_project(&project.id).is_err());
    }

    #[test]
    fn pages_cover_multibyte_text_exactly() {
        let text = "aé日本語🎉z";
        let mut offset = 0;
        let mut collected = String::new();
        let mut pages = 0;
        loop {
            let chunk = page_text(text, 2, offset);
            assert!(chunk.text.chars().count() <= 2);
            collected.push_str(&chunk.text);
            pages += 1;
            match chunk.next_text_offset {
                Some(next) => {
                    assert!(text.is_char_boundary(next));
                    assert!(next > offset);
                    offset = next;
                }
                None => break,
            }
        }
        assert_eq!(collected, text);
        assert_eq!(pages, 4);
    }

    #[test]
    fn offsets_inside_a_character_move_forward() {
        let chunk = page_text("é!", 5, 1);
        assert_eq!(chunk.text, "!");
        assert_eq!(chunk.next_text_offset, None);
        let past_end = page_text("abc", 5, 99);
        assert_eq!(past_end.text, "");
        assert_eq!(past_end.next_text_offset, None);
    }

    #[test]
    fn zero_max_chars_still_makes_progress() {
        let chunk = page_text("ab", 0, 0);
        assert_eq!(chunk.text, "a");
        assert_eq!(chunk.next_text_offset, Some(1));
    }

    #[test]
    fn project_names_become_one_path_component() {
        assert_eq!(path_component("my/project"), "my-project");
        assert_eq!(path_component(".."), "project");
        assert_eq!(path_component("fine name"), "fine name");
    }

    #[test]
    fn toggle_item_bookmark_flips_and_shows_in_thread_view() {
        let (_tmp, engine, project) = demo();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        let item = Item {
            id: ItemId::generate(),
            thread_id: thread.id.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: perihelion_core::ItemKind::UserMessage,
            text: "mark me".into(),
            detail: None,
            status: perihelion_core::ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        };
        engine.store().insert_item(&item).unwrap();

        assert!(
            engine
                .thread_view(&thread.id)
                .unwrap()
                .bookmarked_items
                .is_empty()
        );
        assert!(engine.toggle_item_bookmark(&item.id).unwrap());
        assert_eq!(
            engine.thread_view(&thread.id).unwrap().bookmarked_items,
            vec![item.id.clone()]
        );
        assert!(!engine.toggle_item_bookmark(&item.id).unwrap());
        assert!(
            engine
                .thread_view(&thread.id)
                .unwrap()
                .bookmarked_items
                .is_empty()
        );
        assert!(engine.toggle_item_bookmark(&ItemId::generate()).is_err());
    }
}
