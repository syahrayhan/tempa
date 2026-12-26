//! Threads: creating, forking, renaming, archiving and removing chats.

use super::*;
use perihelion_engine::{PullNow, TurnStatus};

impl Workspace {
    /// Creates a chat in `project` and opens it. `prepare` runs first, off the
    /// UI thread, and yields the project: creating a worktree checks files out,
    /// which takes a while in a large repository.
    pub(super) fn create_chat(
        &mut self,
        context: &'static str,
        prepare: impl FnOnce(&Engine) -> perihelion_engine::Result<ProjectId> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_chat_with(context, prepare, None, window, cx);
    }

    /// Like [`Self::create_chat`]; `isolation` overrides the default-worktree setting.
    pub(super) fn create_chat_with(
        &mut self,
        context: &'static str,
        prepare: impl FnOnce(&Engine) -> perihelion_engine::Result<ProjectId> + Send + 'static,
        isolation: Option<Isolation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_chat_inner(context, prepare, isolation, false, window, cx);
    }

    /// Creates the chat; with `carry` it gets a worktree that brings the
    /// project checkout's uncommitted changes along.
    fn create_chat_inner(
        &mut self,
        context: &'static str,
        prepare: impl FnOnce(&Engine) -> perihelion_engine::Result<ProjectId> + Send + 'static,
        isolation: Option<Isolation>,
        carry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.creating {
            if self.stand_in.is_some() {
                self.asked = Some(Box::new(move |this, window, cx| {
                    this.create_chat_inner(context, prepare, isolation, carry, window, cx)
                }));
            }
            return;
        }
        self.creating = true;
        self.watch_submodules(cx);
        cx.notify();
        let shown_pick = self.composer_pick();
        let shown_chat = self
            .open
            .as_ref()
            .map(|open| (open.thread.id.clone(), open.project.id.clone()));
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let project_id = prepare(&engine)?;
                    let isolation =
                        isolation.unwrap_or_else(|| engine.default_isolation(&project_id));
                    // A worktree is only noted: the first message makes it.
                    let from = shown_chat
                        .as_ref()
                        .filter(|(_, shown)| carry && *shown == project_id)
                        .map(|(chat, _)| chat);
                    let thread = engine.create_unstarted_thread(
                        &project_id,
                        UNTITLED,
                        isolation,
                        carry,
                        from,
                    )?;
                    let defaults_error = engine.snapshot_new_chat_project_default(&thread).err();
                    Ok::<_, perihelion_engine::Error>((thread, defaults_error))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.creating = false;
                this.reload_projects();
                let stand_in = this.stand_in.take();
                if let Ok((thread, Some(_))) = &result {
                    this.thread_models.insert(
                        thread.id.clone(),
                        ChatModelChoice {
                            agent_id: "codex@unresolved-project-default".into(),
                            model: None,
                            options: Default::default(),
                        },
                    );
                }
                if let Some(ask) = this.asked.take() {
                    // The chat nobody asked for waits as the next new one there.
                    return ask(this, window, cx);
                }
                match result {
                    Ok((thread, defaults_error)) => {
                        if let Some(pick) = this.carried_pick.take() {
                            this.thread_models.insert(thread.id.clone(), pick);
                        }
                        if let Some(mode) = this.carried_mode.take()
                            && let Err(error) = this.engine.set_chat_runtime_mode(&thread.id, mode)
                        {
                            this.fail("Couldn't save the chat's permissions", error);
                        }
                        if let Some(stand_in) = stand_in {
                            this.show_stand_in(&thread, stand_in, window, cx);
                        } else {
                            this.open_thread(&thread.id, window, cx);
                            this.fall_back(window, cx);
                            if this.open.is_none() {
                                this.go_home(window, cx);
                            }
                            if !this.creating {
                                this.land_moving_draft(window, cx);
                            }
                        }
                        if this.open.as_ref().is_none_or(|o| o.thread.id != thread.id) {
                            return cx.notify();
                        }
                        if let Some(error) = defaults_error {
                            this.fail("Couldn't apply chat defaults", error);
                        }
                        if carry {
                            this.notice = Some(carry_note(&this.engine, &thread.id).into());
                        }
                        if this.panel == Panel::Chat {
                            this.composer
                                .update(cx, |state, cx| state.focus(window, cx));
                        }
                    }
                    Err(error) => {
                        // The composer is this chat's again.
                        let moving = this.moving_draft.take();
                        let stays = this
                            .open
                            .as_ref()
                            .is_some_and(|open| moving.as_ref() == Some(&open.thread.id));
                        let own_agent = (this.agents.iter())
                            .position(|agent| agent.provider_scope() == shown_pick.agent_id);
                        if this.carried_pick.take().is_some()
                            && stays
                            && let Some(ix) = own_agent
                        {
                            this.agent_ix = ix;
                            this.selected_model = shown_pick.model;
                            this.selected_options = shown_pick.options;
                        }
                        this.carried_mode = None;
                        this.show_chat_modes();
                        this.fall_back(window, cx);
                        // Words in a chat that is gone would be out of sight.
                        this.moving_draft = moving.filter(|id| this.listed(id).is_none());
                        // One try, so that it ends when none can be made.
                        if this.open.is_none() && stand_in.is_none() {
                            this.go_home(window, cx);
                        }
                        if !this.creating {
                            this.land_moving_draft(window, cx);
                        }
                        this.fail(context, error)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn new_thread(
        &mut self,
        project_id: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Already looking at an empty chat of this project: just refocus it.
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.project.id == *project_id && self.open_is_new(open))
            && self.current_draft(cx).label().is_none()
        {
            self.panel = Panel::Chat;
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
            return;
        }
        // Reuse a chat nothing was written in instead of piling up empty ones.
        if let Some(existing) = self.empty_idle_thread(project_id) {
            self.open_thread(&existing, window, cx);
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
            return;
        }
        let project_id = project_id.clone();
        self.create_chat(
            "Couldn't create the chat",
            move |_| Ok(project_id),
            window,
            cx,
        );
    }

    /// The most recent chat of `project_id` with nothing in it, not even a draft.
    pub(super) fn empty_idle_thread(&self, project_id: &ProjectId) -> Option<ThreadId> {
        let open = self.open.as_ref().map(|open| &open.thread.id);
        self.projects
            .iter()
            .find(|entry| entry.project.id == *project_id)?
            .threads
            .iter()
            .filter(|thread| {
                self.is_unsent(thread)
                    // One started in a group is that group's.
                    && self.group_of(&thread.id).is_none()
                    && Some(&thread.id) != open
                    && self.waiting_draft(&thread.id).is_none()
                    && !self.dictates_in(&thread.id)
            })
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| thread.id.clone())
    }

    /// "New chat": in the one project the sidebar is filtered to, else in the
    /// only one, else in the one the user picks.
    pub(super) fn start_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let [one] = self.scoped_projects()[..] {
            let project = one.project.id.clone();
            return self.new_thread(&project, window, cx);
        }
        let open = self
            .projects
            .iter()
            .filter(|entry| !entry.scratch && !entry.meta.archived);
        if open.count() > 1 {
            self.open_project_picker(window, cx);
        } else {
            self.new_chat(window, cx);
        }
    }

    /// A chat in the project of the open one.
    pub(super) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = self
            .open
            .as_ref()
            .map(|open| open.project.id.clone())
            .or_else(|| {
                let mut listed = self.projects.iter().filter(|entry| !entry.meta.archived);
                listed.next().map(|entry| entry.project.id.clone())
            });
        match project_id {
            Some(project_id) => self.new_thread(&project_id, window, cx),
            None => self.open_folder(window, cx),
        }
    }

    pub(super) fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_folder_with(None, window, cx);
    }

    /// Asks for a folder and starts a chat there, with the unsent message of
    /// the chat `draft` when one is named.
    pub(super) fn open_folder_with(
        &mut self,
        draft: Option<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.creating && this.stand_in.is_none() {
                    return;
                }
                if draft.is_some() {
                    this.moving_draft = draft;
                }
                this.create_chat(
                    "Couldn't open the folder",
                    move |engine| Ok(engine.add_project(&path)?.id),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    pub(super) fn open_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.data_dir.join("demo-project");
        self.create_chat(
            "Couldn't create the demo project",
            move |engine| {
                let project = if dir.join(".git").exists() {
                    engine.add_project(&dir)?
                } else {
                    engine.create_demo_project(&dir)?
                };
                Ok(project.id)
            },
            window,
            cx,
        );
    }

    pub(super) fn fork(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fork_at(None, window, cx);
    }

    /// Forks the open thread, up to `from_item` or whole.
    pub(super) fn fork_at(
        &mut self,
        from_item: Option<&ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        // The fork would write in the folder while its files are put back.
        if self.rewinding.contains(&open.thread.id) {
            self.notice = Some("Wait until the files are back.".into());
            cx.notify();
            return;
        }
        let title = format!("{} (fork)", open.thread.title);
        match self.engine.fork_thread(&open.thread.id, from_item, &title) {
            Ok(thread) => {
                self.engine
                    .group_started_thread(&open.thread.id, &thread.id);
                self.reload_projects();
                self.open_thread(&thread.id, window, cx);
            }
            Err(error) => {
                self.fail("Couldn't fork the thread", error);
                cx.notify();
            }
        }
    }

    /// Forks any thread of the sidebar by opening it first.
    pub(super) fn fork_thread_id(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_thread(thread_id, window, cx);
        match &self.open {
            Some(open) if open.thread.id == *thread_id => {
                if open.running.is_some() || open.items.is_empty() {
                    self.notice = Some("Only an idle thread with messages can be forked.".into());
                    cx.notify();
                } else {
                    self.fork(window, cx);
                }
            }
            _ => cx.notify(),
        }
    }

    pub(super) fn merge_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        match self.engine.merge_back(&open.thread.id) {
            Ok(merge) => {
                self.reload_projects();
                self.open_thread(&merge.parent_thread_id, window, cx);
                self.notice = Some(
                    format!(
                        "Merged {} {} back into this thread.",
                        merge.items_added,
                        if merge.items_added == 1 {
                            "item"
                        } else {
                            "items"
                        }
                    )
                    .into(),
                );
            }
            Err(error) => self.fail_and_keep("Couldn't merge back", error),
        }
        cx.notify();
    }

    pub(super) fn toggle_delegate_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        self.panel = Panel::Chat;
        self.delegate_bar_open = !self.delegate_bar_open;
        if self.delegate_bar_open {
            self.compare_bar_open = false;
            self.delegate_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.delegate_input
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// Forks the open thread into a child, switches to it and sends the task.
    pub(super) fn delegate_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.delegate_input.read(cx).value().trim().to_string();
        let Some(open) = &self.open else { return };
        if task.is_empty() {
            return;
        }
        let title = format!("Subagent: {}", title_from(&task));
        match self.engine.fork_thread(&open.thread.id, None, &title) {
            Ok(child) => {
                self.delegate_bar_open = false;
                self.reload_projects();
                self.open_thread(&child.id, window, cx);
                self.composer
                    .update(cx, |state, cx| state.set_value(task, window, cx));
                self.send(window, cx);
            }
            Err(error) => self.fail("Couldn't delegate to a subagent", error),
        }
        cx.notify();
    }

    /// [`Self::toggle_pin`], asking first when "Unpin confirmation" is on.
    pub(super) fn request_toggle_pin(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pinned = self
            .settings
            .pinned_threads
            .iter()
            .any(|id| id == thread_id.as_str());
        if !pinned || !self.settings.confirm_unpin {
            return self.toggle_pin(thread_id, cx);
        }
        let title = self.thread_title(thread_id);
        let (owner, id) = (cx.weak_entity(), thread_id.clone());
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, id) = (owner.clone(), id.clone());
            alert
                .title(format!("Unpin thread \"{title}\"?"))
                .description("This will move the thread out of your pinned section.")
                .ok_text("Unpin")
                .confirm()
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.toggle_pin(&id, cx));
                    true
                })
        });
    }

    pub(super) fn toggle_pin(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        let before = self.settings.placement(thread_id.as_str());
        match self.engine.toggle_pin_thread(thread_id.as_str()) {
            Ok(settings) => {
                let pinned = settings
                    .pinned_threads
                    .iter()
                    .any(|id| id == thread_id.as_str());
                let verb = if pinned { "Pinned" } else { "Unpinned" };
                self.settings = settings;
                let revert = undo::Revert::Place(thread_id.clone(), before);
                self.offer_undo(verb, revert, cx);
            }
            Err(error) => self.fail("Couldn't pin the thread", error),
        }
        cx.notify();
    }

    /// Moves a chat to Settled, or brings it back to the active list.
    pub(super) fn settle_thread(
        &mut self,
        thread_id: &ThreadId,
        settled: bool,
        cx: &mut Context<Self>,
    ) {
        self.settle_all(std::slice::from_ref(thread_id), settled, cx);
    }

    /// [`Self::settle_thread`] for several chats, with one Undo for all.
    pub(super) fn settle_all(&mut self, ids: &[ThreadId], settled: bool, cx: &mut Context<Self>) {
        for group in self.open_last(ids) {
            // Asked once the others moved, so it does not lead to one of them.
            let onward = settled.then(|| self.onward(&group[0], true)).flatten();
            let mut sidebar = self.settings.clone();
            let reverts: Vec<_> = group
                .iter()
                .map(|id| {
                    if settled {
                        self.engine.unwatch_all(id);
                    }
                    let before = sidebar.placement(id.as_str());
                    // Settling unpins, so the next chat's place among the pins moves up.
                    sidebar.pinned_threads.retain(|other| other != id.as_str());
                    undo::Revert::Place(id.clone(), before)
                })
                .collect();
            let listed: Vec<_> = group.iter().map(|id| id.as_str()).collect();
            match self.engine.settle_threads(&listed, settled) {
                Ok(settings) => {
                    self.settings = settings;
                    if settled {
                        self.offer_undos("Settled", reverts, cx);
                    } else {
                        group.iter().for_each(|id| self.undo.forget(id));
                    }
                    if let Some(onward) = onward {
                        self.go_onward(onward, cx);
                    }
                }
                Err(error) => self.fail("Couldn't settle the thread", error),
            }
        }
        cx.notify();
    }

    /// `ids` in two goes, the chat on screen on its own at the end.
    pub(super) fn open_last(&self, ids: &[ThreadId]) -> Vec<Vec<ThreadId>> {
        let open = self.open.as_ref().map(|open| &open.thread.id);
        let (shown, others): (Vec<_>, Vec<_>) =
            ids.iter().cloned().partition(|id| Some(id) == open);
        [others, shown]
            .into_iter()
            .filter(|group| !group.is_empty())
            .collect()
    }

    /// Keeps the window title on the open chat and what it is doing, whether
    /// or not the window is being drawn.
    pub(super) fn watch_window_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.observe_in(&cx.entity(), window, |this, _, window, cx| {
            let title = this.window_title();
            if title != this.window_title {
                window.set_window_title(&title);
                this.window_title = title;
            }
            this.announce(cx);
            this.save_unseen();
        })
        .detach();
    }

    /// `project / chat`, as in T3 Code. "Screen reader window title" puts the
    /// status and the chat first, since a screen reader reads from the start.
    fn window_title(&self) -> String {
        let (Some(open), Some((thread, status))) = (&self.open, self.open_turn_status()) else {
            return "Perihelion".to_owned();
        };
        let (title, project) = (&thread.title, &open.project.name);
        if !self.settings.screen_reader_window_title {
            return format!("{project} / {title}");
        }
        match status {
            TurnStatus::Approval => format!("Needs approval: {title} - {project}"),
            TurnStatus::Working => format!("Working: {title} - {project}"),
            TurnStatus::Idle => format!("{title} - {project}"),
        }
    }

    /// Lets a chat follow the automatic settle rules, or never settle by itself.
    pub(super) fn set_auto_settle(
        &mut self,
        thread_id: &ThreadId,
        follow: bool,
        cx: &mut Context<Self>,
    ) {
        match self.engine.set_auto_settle(thread_id.as_str(), follow) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't change auto-settle", error),
        }
        cx.notify();
    }

    /// Settles a chat whose pull request merged or closed.
    pub(super) fn settle_for_pr(&mut self, thread_id: &ThreadId, pull: &PullNow) {
        let at_work = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .any(|thread| thread.id == *thread_id && self.terminal_at_work(thread));
        if at_work {
            return;
        }
        match self.engine.settle_for_pr(thread_id, pull) {
            Ok(Some(settings)) => {
                self.settings = settings;
                self.undo.forget(thread_id);
            }
            Ok(None) => {}
            Err(error) => self.fail("Couldn't settle the thread", error),
        }
    }

    /// Whether back and forward may go to `id`. Not to a chat archived or
    /// deleted since, nor to the one on screen: deleting a chat can open the one
    /// visited before it.
    pub(super) fn visitable(&self, id: &ThreadId) -> bool {
        self.open.as_ref().map(|open| &open.thread.id) != Some(id)
            && self
                .projects
                .iter()
                .any(|entry| entry.threads.iter().any(|thread| thread.id == *id))
    }

    /// Opens the chat visited before (`back`) or after the one on screen.
    pub(super) fn visit_history(
        &mut self,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut before, mut after) = (
            std::mem::take(&mut self.visited_before),
            std::mem::take(&mut self.visited_after),
        );
        let (from, to) = if back {
            (&mut before, &mut after)
        } else {
            (&mut after, &mut before)
        };
        while from.last().is_some_and(|id| !self.visitable(id)) {
            from.pop();
        }
        if let Some(target) = from.pop() {
            to.extend(self.open.as_ref().map(|open| open.thread.id.clone()));
            self.open_thread(&target, window, cx);
        }
        self.visited_before = before;
        self.visited_after = after;
        cx.notify();
    }

    pub(super) fn start_rename(
        &mut self,
        thread_id: ThreadId,
        in_header: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == thread_id)
            .map(|thread| thread.title.clone())
            .unwrap_or_default();
        self.renaming_thread = Some(thread_id);
        self.renaming_in_header = in_header;
        self.rename_input
            .update(cx, |state, cx| state.set_value(title, window, cx));
        self.rename_input
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(thread_id) = self.renaming_thread.take() else {
            return;
        };
        let title = self.rename_input.read(cx).value().trim().to_string();
        if !title.is_empty() {
            match self.engine.rename_thread(&thread_id, &title) {
                Ok(()) => {
                    if let Some(open) = &mut self.open
                        && open.thread.id == thread_id
                    {
                        open.thread.title = title;
                    }
                    self.reload_projects();
                }
                Err(error) => self.fail("Couldn't rename the thread", error),
            }
        }
        cx.notify();
    }

    /// Starts a chat in `project_id` with an explicit isolation choice.
    pub(super) fn new_chat_isolated(
        &mut self,
        project_id: &ProjectId,
        isolation: Isolation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_id = project_id.clone();
        self.create_chat_with(
            "Couldn't create the chat",
            move |_| Ok(project_id),
            Some(isolation),
            window,
            cx,
        );
    }

    /// A new worktree chat that brings the project checkout's uncommitted
    /// changes along; the checkout keeps them too.
    pub(super) fn new_chat_with_changes(
        &mut self,
        project_id: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_id = project_id.clone();
        self.create_chat_inner(
            "Couldn't bring your changes into a new worktree",
            move |_| Ok(project_id),
            Some(Isolation::Worktree),
            true,
            window,
            cx,
        );
    }

    pub(super) fn restore_thread(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        self.undo.forget(thread_id);
        match self.engine.unarchive_thread(thread_id) {
            Ok(()) => self.reload_projects(),
            Err(error) => self.fail("Couldn't restore the thread", error),
        }
        self.sync_archived(cx);
        cx.notify();
    }

    /// Removes a project (and its chat history) from Perihelion; disk files stay.
    pub(super) fn remove_project(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doomed: HashSet<ThreadId> = self
            .projects
            .iter()
            .filter(|entry| entry.project.id == project_id)
            .flat_map(|entry| entry.threads.iter().map(|thread| thread.id.clone()))
            .chain(
                self.archived
                    .iter()
                    .filter(|(project, _)| project.id == project_id)
                    .map(|(_, thread)| thread.id.clone()),
            )
            .collect();
        let busy = doomed.iter().any(|id| self.preparing.contains(id))
            || self
                .live
                .values()
                .any(|live| doomed.contains(&live.thread_id) && live.recorder.is_some());
        if busy {
            self.notice = Some("Stop the agents before removing this project.".into());
            cx.notify();
            return;
        }
        if let Err(error) = self.engine.remove_project(&project_id) {
            self.fail("Couldn't remove the project", error);
            cx.notify();
            return;
        }
        let (engine, id) = (self.engine.clone(), project_id.clone());
        cx.background_spawn(async move {
            if let Err(error) = engine.forget_project_servers(&id) {
                log::warn!("couldn't remove the MCP servers of a project: {error}");
            }
        })
        .detach();
        let keys: Vec<String> = self
            .live
            .iter()
            .filter(|(_, live)| doomed.contains(&live.thread_id))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(live) = self.live.remove(&key) {
                live.connection.shutdown();
            }
        }
        self.drop_side_chats(|thread_id| doomed.contains(thread_id));
        self.drop_right_panels(|thread_id| doomed.contains(thread_id));
        self.drop_split(|thread_id| doomed.contains(thread_id));
        self.drop_popouts(|thread_id| doomed.contains(thread_id), cx);
        self.forget_chats(|thread_id| doomed.contains(thread_id));
        self.collapsed_projects.remove(&project_id);
        self.reload_projects();
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.project.id == project_id)
        {
            if self.panel == Panel::Chat {
                self.close_last_chat(window, cx);
                self.go_home(window, cx);
            } else {
                self.open_behind_page(window, cx);
            }
        }
        self.drafts.retain(|id, _| !doomed.contains(id));
        self.spare_drafts.retain(|id, _| !doomed.contains(id));
        cx.notify();
    }

    /// Archives (`delete == false`) or deletes a thread off the UI thread.
    pub(super) fn remove_thread(
        &mut self,
        thread_id: ThreadId,
        delete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let removal = match self.start_removal(thread_id, delete, window, cx) {
            Ok(removal) => removal,
            Err(refused) => {
                self.notice = refused.or_else(|| self.notice.take());
                cx.notify();
                return;
            }
        };
        cx.spawn_in(window, async move |this, cx| {
            let outcome = removal.await;
            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(Some(said)) => this.notice = Some(said.into()),
                    Ok(None) => {}
                    Err(error) => {
                        let what = if delete {
                            "Couldn't delete the thread"
                        } else {
                            "Couldn't archive the thread"
                        };
                        this.fail(what, error)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// [`Self::remove_thread`] for a caller that says what came of it: the note
    /// about what stays on disk, or why it failed. `Err` when it did not start,
    /// with the reason unless it was said already.
    pub(super) fn start_removal(
        &mut self,
        thread_id: ThreadId,
        delete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<gpui_kit::Task<Result<Option<String>, String>>, Option<SharedString>> {
        let busy = self.preparing.contains(&thread_id)
            || self
                .live
                .values()
                .any(|live| live.thread_id == thread_id && live.recorder.is_some());
        if busy {
            return Err(Some("Stop the agent before removing this thread.".into()));
        }
        // Nothing works in the folders that go, nor starts there meanwhile.
        let hold = match delete.then(|| self.hold_worktrees_of(&thread_id, cx)) {
            // Why is in `notice`, or was shown as an error.
            Some(None) => return Err(self.notice.take()),
            hold => hold.flatten(),
        };
        // A folder another chat shares was not taken, so it stays, also when
        // that chat goes meanwhile.
        let takes_folder = hold.as_ref().is_some_and(|hold| !hold.taken.is_empty());
        let engine = self.engine.clone();
        let target = thread_id.clone();
        let was_open = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread_id);
        Ok(cx.spawn_in(window, async move |this, cx| {
            let (before, note, warned, stopped, result) = cx
                .background_spawn(async move {
                    // What an undone archive puts back.
                    let before = engine.store().get_thread(&target).ok().flatten();
                    let note = delete
                        .then(|| sidebar::local_only_note(&engine, &target))
                        .flatten();
                    // Ahead of the delete, which would leave their turns unnamed.
                    let stopped = if delete {
                        engine.stop_delegated_tasks(&target)
                    } else {
                        Ok(Vec::new())
                    };
                    let result = if delete {
                        engine.delete_thread(&target, takes_folder)
                    } else {
                        engine.archive_thread(&target, false).map(|()| Vec::new())
                    };
                    // What the project's `remove` command made the app do.
                    let warned = before
                        .as_ref()
                        .filter(|_| delete)
                        .and_then(|thread| thread.worktree_path.as_ref())
                        .and_then(|dir| engine.take_worktree_warning(std::path::Path::new(dir)));
                    (before, note, warned, stopped, result)
                })
                .await;
            if let Some(hold) = hold {
                hold.release(cx);
            }
            this.update_in(cx, |this, window, cx| {
                this.stop_children(&thread_id, stopped, cx);
                let outcome = match result {
                    Ok(kept) => {
                        this.thread_removed(&thread_id, window, cx);
                        // Said here too, for those who turned the question off.
                        let said = sidebar::after_delete(note, &kept);
                        let said: Vec<_> = said.into_iter().chain(warned).collect();
                        if delete {
                            this.drop_right_panels(|gone| *gone == thread_id);
                            this.drafts.remove(&thread_id);
                            this.spare_drafts.remove(&thread_id);
                        } else if let Some(before) = before {
                            let revert = undo::Revert::Archive(
                                thread_id.clone(),
                                was_open,
                                before.status,
                                before.updated_at,
                            );
                            this.offer_undo("Archived", revert, cx);
                        }
                        Ok((!said.is_empty()).then(|| said.join(" ")))
                    }
                    Err(error) => Err(error.to_string()),
                };
                this.sync_archived(cx);
                cx.notify();
                outcome
            })
            .unwrap_or(Ok(None))
        }))
    }

    pub(super) fn thread_removed(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys: Vec<String> = self
            .live
            .iter()
            .filter(|(_, live)| &live.thread_id == thread_id)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(live) = self.live.remove(&key) {
                live.connection.shutdown();
            }
        }
        self.drop_side_chats(|gone| gone == thread_id);
        self.drop_split(|gone| gone == thread_id);
        self.drop_popouts(|gone| gone == thread_id, cx);
        // An archived chat keeps what waits in it, so that Undo brings it back.
        if matches!(self.engine.store().get_thread(thread_id), Ok(Some(_))) {
            self.resumes.remove(thread_id);
        } else {
            self.forget_chats(|gone| gone == thread_id);
        }
        self.reload_projects();
        if self
            .open
            .as_ref()
            .is_none_or(|open| &open.thread.id != thread_id)
        {
            return;
        }
        self.leave_removed(window, cx);
    }

    /// The open chat went and no other is left.
    pub(super) fn close_last_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.park_open_draft(cx);
        self.open = None;
        self.review = None;
        self.panel = Panel::Chat;
        // The palette lists the chat it was opened over.
        if self.palette.take().is_some() {
            self.focus_content(window, cx);
        }
    }

    pub(super) fn agent_label(&self, provider: &str, model: &str) -> SharedString {
        self.agents
            .iter()
            .find(|agent| agent.provider == provider && agent.model == model)
            .map(|agent| agent.label.clone().into())
            .unwrap_or_else(|| format!("{provider} {model}").into())
    }
}

/// What a chat asked to bring the checkout's changes along is told.
fn carry_note(engine: &Engine, thread_id: &ThreadId) -> &'static str {
    match engine.workspace_choice(thread_id) {
        Ok(WorkspaceChoice::NewWorktree { .. }) => {
            "Your uncommitted changes go into the new worktree when you send."
        }
        _ => "This project can't have a worktree, so the chat works in the project folder.",
    }
}

/// What a new worktree chat brought along, or why it brought nothing.
pub(super) fn carried_notice(carried: usize, thread: &Thread) -> String {
    match (carried, thread.worktree_path.is_some()) {
        (_, false) => {
            "This project can't have a worktree, so the chat works in the project folder.".into()
        }
        (0, true) => "No uncommitted changes to bring, so the worktree starts clean.".into(),
        (1, true) => {
            "Brought 1 changed file into the new worktree. Your checkout still has it.".into()
        }
        (n, true) => format!(
            "Brought {n} changed files into the new worktree. Your checkout still has them."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn the_window_title_leads_with_what_the_chat_is_doing(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let project = cx.update(|app| owner.read(app).projects[0].project.name.clone());
        let mut title = |status: ThreadStatus, spoken: bool| {
            cx.update_window(window, |_, _, app| {
                owner.update(app, |view, cx| {
                    view.settings.screen_reader_window_title = spoken;
                    for entry in &mut view.projects {
                        for thread in &mut entry.threads {
                            assert_eq!(thread.id, ids[0]);
                            thread.status = status;
                        }
                    }
                    cx.notify();
                });
            })
            .unwrap();
            cx.run_until_parked();
            // The test platform keeps no title; this is what was last set.
            cx.update(|app| owner.read(app).window_title.clone())
        };
        for (status, spoken, expected) in [
            (ThreadStatus::Running, false, format!("{project} / One")),
            (
                ThreadStatus::Running,
                true,
                format!("Working: One - {project}"),
            ),
            (
                ThreadStatus::NeedsApproval,
                true,
                format!("Needs approval: One - {project}"),
            ),
            (ThreadStatus::Idle, true, format!("One - {project}")),
        ] {
            assert_eq!(title(status, spoken), expected);
        }
    }

    #[test]
    fn carried_notice_counts_files() {
        let mut thread = Thread {
            id: ThreadId::generate(),
            project_id: ProjectId::generate(),
            title: "t".into(),
            worktree_path: Some("/wt".into()),
            branch: Some("perihelion/t".into()),
            parent_thread_id: None,
            forked_from_item_id: None,
            active_session_id: None,
            status: ThreadStatus::Idle,
            created_at: 0,
            updated_at: 0,
        };
        assert!(carried_notice(0, &thread).contains("starts clean"));
        assert!(carried_notice(1, &thread).contains("1 changed file "));
        assert!(carried_notice(3, &thread).contains("3 changed files"));
        thread.worktree_path = None;
        assert!(carried_notice(3, &thread).contains("project folder"));
    }
}
