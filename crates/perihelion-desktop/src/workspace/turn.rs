//! Turns: composer submit, slash commands, agent events, models and modes.

use super::*;
use perihelion_engine::folder_check_applies;

/// The `(id, label)` pairs a session config lists.
fn listed_models(config: Option<SessionConfig>) -> Vec<(String, String)> {
    let mut models = Vec::<(String, String)>::new();
    let mut push = |id: &str, label: &str| {
        if id != "default" && !id.is_empty() && !models.iter().any(|(known, _)| known == id) {
            models.push((id.into(), label.into()));
        }
    };
    if let Some(config) = config {
        for model in config.available_models {
            push(&model.id, &model.name);
        }
        for option in config.config_options.iter().filter(|o| is_model_option(o)) {
            for value in &option.options {
                push(&value.value, &value.name);
            }
        }
    }
    models
}

mod picks;
pub(super) use picks::{LatePicks, Picking};
mod plan_hold;
use picks::Pick;
pub(super) use plan_hold::{ModeState, PromptGate, is_mode_failure};
use plan_hold::{mode_switch, request_mode};

#[cfg(test)]
mod account_tests;
#[cfg(test)]
mod option_tests;
#[cfg(test)]
mod prompt_tests;
#[cfg(test)]
mod question_tests;
#[cfg(test)]
mod send_tests;
#[cfg(test)]
mod subagent_tests;

/// The model, options, attachments and MCP servers a turn starts with.
type TurnInput = (
    Option<String>,
    Vec<(String, String)>,
    Vec<PromptBlock>,
    Vec<perihelion_acp::McpServerSpec>,
    // A command that waits for the session to confirm plan mode.
    bool,
    // The plan mode of the turn.
    InteractionMode,
    // The agent's provider.
    String,
    // What goes back to the composer if the message is withheld.
    Option<ComposerDraft>,
);

impl Workspace {
    /// Whether a turn is being planned for the open thread.
    pub(super) fn preparing_open(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| self.preparing.contains(&open.thread.id))
    }

    pub(super) fn turn_running(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.running.is_some())
    }

    /// Enter (or the shortcut the setting picks) in the composer: runs a
    /// complete slash command, otherwise sends the message.
    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.holding_send() || self.dictation_takes_send(dictation::SendAs::Submit, cx) {
            return;
        }
        let text = self.composer.read(cx).value().trim().to_string();
        // Commands work whether or not the menu is shown: the setting only
        // hides the list of suggestions.
        // A workflow the user named wins over a built-in of the same name.
        if let Some((workflow, args)) =
            perihelion_engine::match_workflow(&self.settings.workflows, &text)
        {
            let prompt = workflow.expand(&args);
            let name = workflow.name.clone();
            self.run_workflow_here(prompt, window, cx);
            if let Some(open) = &self.open
                && let Err(error) = self.engine.record_workflow_run(&name, &open.thread.id)
            {
                log::warn!("listing a workflow run: {error}");
            }
            return;
        }
        if let Some((command, args)) = slash_parse(&text) {
            self.run_slash(command, &args, window, cx);
            return;
        }
        if !self.settings.queue_follow_ups && self.can_steer(&text) {
            self.steer(window, cx);
        } else {
            self.send(window, cx);
        }
    }

    /// Sends a workflow's prompt in the open thread, as if typed: it queues
    /// behind a running turn and keeps any attached files.
    pub(super) fn run_workflow_here(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if prompt.trim().is_empty() || self.dictation_refuses_prompt(cx) {
            return;
        }
        // A workflow is its own generated prompt, not an implicit send of
        // the quote selected for an ordinary reply.
        let reply = self.reply_draft.take();
        // Pending review comments belong to the user's next message, not to this one.
        let comments = self
            .review_comments
            .update(cx, |list, _| std::mem::take(list));
        self.composer
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        self.send(window, cx);
        self.reply_draft = reply;
        self.review_comments.update(cx, |list, cx| {
            *list = comments;
            cx.notify();
        });
        cx.notify();
    }

    /// Sends or queues the composer's message. `false` when it stays unsent.
    pub(super) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dictation_takes_send(dictation::SendAs::Submit, cx) {
            return false;
        }
        // Workflows, commands and review comments send from outside the
        // composer, which a subagent's chat does not show.
        if (self.open.as_ref()).is_some_and(|open| self.viewing_subagent(open)) {
            self.notice =
                Some("This subagent is read-only. Message the parent thread instead.".into());
            cx.notify();
            return false;
        }
        let mut draft = self.current_draft(cx);
        // A comment still being typed stays in its box.
        draft.boxes.clear();
        if !draft.says_something()
            || self.preparing_open()
            || self.holding_send()
            || !self.check_reply_draft(&draft, cx)
            || self.still_attaching(cx)
            || self.refuses_long_message(&draft, cx)
            || self.refuses_attachments(&draft.files, cx)
        {
            return false;
        }
        if self.several_models_unknown() {
            self.notice = Some("Still reading the project. Send again in a moment.".into());
            cx.notify();
            return false;
        }
        if self.several_models().is_none() && self.compact_before_send(&draft, window, cx) {
            self.clear_composer(window, cx);
            return true;
        }
        let Some(open) = &self.open else {
            return false;
        };
        if open.running.is_some() {
            let thread = open.thread.id.clone();
            let fresh = self.fresh_session_due(&thread);
            let id = self.queue.push_draft(thread, draft);
            if fresh {
                self.queue.mark_fresh(id);
            }
            self.clear_composer(window, cx);
            return true;
        }
        if self.several_models().is_some() {
            self.send_to_models(draft, window, cx);
            return true;
        }
        // Small images also travel as image blocks when the agent supports them;
        // keeping `@path` for all attachments ensures a clean fallback otherwise.
        let (images, _) = split_images(&draft.files, &open.workdir);
        let started = self.start_turn(TurnMessage::Composer(draft), images, window, cx);
        if started {
            self.clear_composer(window, cx);
        }
        started
    }

    /// Sends the next queued follow-up if its thread is on screen and idle.
    pub(super) fn dispatch_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        if open.running.is_some()
            || self.preparing.contains(&thread_id)
            // It goes out once the chat is in its worktree.
            || self.engine.worktree_handoff_pending(&thread_id)
        {
            return;
        }
        let Some(item) = self.queue.pop_next(&thread_id) else {
            return;
        };
        let workdir = open.workdir.clone();
        let held = item.agent.as_ref().and_then(|agent| {
            self.engine
                .agent_write_refusal(agent, &thread_id)
                .or_else(|| {
                    let provider = &self.agents.get(self.agent_ix)?.provider;
                    self.engine
                        .agent_turn_refusal(Some(agent), &thread_id, provider)
                })
        });
        if let Some(reason) = held {
            self.notice = Some(reason.into());
            self.queue.put_back(item);
            self.queue.pause(thread_id);
            cx.notify();
            return;
        }
        if !self.check_reply_draft(&item.draft, cx) {
            self.queue.put_back(item);
            self.queue.pause(thread_id);
            return;
        }
        let (images, _) = split_images(&item.draft.files, &workdir);
        if !self.start_turn(
            TurnMessage::Queued(item.draft.clone(), item.fresh),
            images,
            window,
            cx,
        ) {
            // Keep the words: the agent can't take them right now.
            self.queue.put_back(item);
        }
        cx.notify();
    }

    /// Runs `dispatch_queued` once the current update ends: events arrive
    /// without a window, which starting a turn needs.
    pub(super) fn dispatch_queued_soon(&mut self, cx: &mut Context<Self>) {
        let handle = self.window_handle;
        let this = cx.entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| this.dispatch_queued(window, cx))
            });
        });
    }

    /// Starts a turn on the open thread with `text`. Returns `false`, with a
    /// notice, when no agent can take it.
    pub(super) fn start_turn(
        &mut self,
        text: impl Into<TurnMessage>,
        images: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(open) = &self.open else {
            return false;
        };
        // The composer's picks are the next draft's: nothing here sends with them.
        if self.holding_send() {
            return false;
        }
        if self.blocked_named_scope.is_some() {
            self.notice = Some(
                "This chat’s named account is disconnected. Choose an account before sending."
                    .into(),
            );
            cx.notify();
            return false;
        }
        if !self.active_project_default_is_available() {
            self.notice = Some(
                "The saved project account or model is unavailable. Choose an account before sending.".into(),
            );
            cx.notify();
            return false;
        }
        let Some(choice) = self.agents.get(self.agent_ix).cloned() else {
            return false;
        };
        let target = TurnTarget {
            thread_id: open.thread.id.clone(),
            workdir: open.workdir.clone(),
            model: self.selected_model.clone(),
            options: self
                .selected_options
                .iter()
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect(),
        };
        self.launch_turn(target, choice, text, images, window, cx)
    }

    /// Starts a turn of `choice` on `target`, which need not be on screen.
    /// Returns `false`, with a notice, when the agent isn't installed.
    pub(super) fn launch_turn(
        &mut self,
        target: TurnTarget,
        choice: AgentChoice,
        text: impl Into<TurnMessage>,
        images: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let message: TurnMessage = text.into();
        if let TurnMessage::Typed(typed) = &message
            && self.refuses_long_text(typed, cx)
        {
            return false;
        }
        // Also covers a chat whose folder is being changed.
        if self.preparing.contains(&target.thread_id) {
            self.notice = Some("This chat is busy. Try again in a moment.".into());
            cx.notify();
            return false;
        }
        if self.held_by_cleanup(&target.workdir, cx) {
            return false;
        }
        if !self.check_folder(&target.thread_id, &target.workdir) {
            self.notice = Some(
                "Workspace folder missing. Restore it or choose another before sending.".into(),
            );
            cx.notify();
            return false;
        }
        if !choice.enabled {
            self.notice = Some(perihelion_engine::disabled_message(&choice.label).into());
            cx.notify();
            return false;
        }
        if !choice.available {
            self.notice = Some(
                format!(
                    "{} isn't installed on this machine. Pick another agent.",
                    choice.label
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        if choice.needs_account {
            self.notice = Some(
                format!(
                    "{} runs on its own Perihelion account. Add and sign in to one in Settings → Providers.",
                    choice.label
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        // The first message of a chat that waits for a worktree makes it.
        match self.engine.workspace_choice(&target.thread_id) {
            Ok(WorkspaceChoice::NewWorktree { .. }) => {
                return self.make_then_launch(target, choice, message, images, window, cx);
            }
            Ok(_) => {}
            // Unknown is not "the project folder".
            Err(error) => {
                self.fail("Couldn't read where the chat works", &error);
                cx.notify();
                return false;
            }
        }
        // A new worktree's action starts before its first turn.
        if let Ok(Some(action)) = self.engine.take_worktree_action(&target.thread_id) {
            self.launch_after_action(action, target, choice, message, images, window, cx);
            return true;
        }
        let task = match &message {
            TurnMessage::Task(dispatch) => Some(dispatch.clone()),
            _ => None,
        };
        // Said to the engine, which refuses what a stop has ended.
        let mut context = perihelion_engine::UserMessageContext::default();
        match &message {
            TurnMessage::CarryOn(_) => context = context.carrying_on(),
            TurnMessage::Request { asked, .. } => context = context.answering(asked.clone()),
            _ => {}
        }
        let compaction = match &message {
            TurnMessage::Compact(why) => Some(*why),
            _ => None,
        };
        let own = task.is_none() && compaction.is_none();
        self.idle_compaction
            .note_turn(&target.thread_id, compaction.is_some());
        if own {
            self.notice = None;
        }
        // A message of the user's own replaces a planned resume.
        if own
            && self
                .resumes
                .get(&target.thread_id)
                .is_some_and(|resume| !resume.fired)
        {
            self.resumes.remove(&target.thread_id);
            // Gone even if this message's turn does not start.
            self.engine.set_continuing(&target.thread_id, false);
        }
        // A pause is over once nothing waits behind it.
        if own && !self.queue.has(&target.thread_id) {
            self.queue.resume(&target.thread_id);
        }

        // Each (provider, model) pair is its own session; a model switch needs a
        // fresh native session, so the old one doesn't count as alive.
        let TurnTarget {
            thread_id,
            workdir,
            model,
            options,
        } = target;
        let turn_choice = choice.with_model(model.clone().unwrap_or_else(|| choice.model.clone()));
        let key = live_key(&thread_id, &choice);
        let fresh = match &message {
            TurnMessage::Composer(_) => self.fresh_session_due(&thread_id),
            TurnMessage::Queued(_, fresh) | TurnMessage::Request { fresh, .. } => *fresh,
            TurnMessage::Task(dispatch) => {
                dispatch.task.destination == perihelion_engine::TaskDestination::FreshSession
            }
            _ => false,
        };
        if fresh {
            self.end_thread_agents(&thread_id);
        }
        // OpenCode takes a stricter mode only by starting again, and Claude a changed GitHub
        // account.
        let chat_mode = self.engine.chat_runtime_mode(&thread_id);
        if self.live.get(&key).is_some_and(|live| {
            plan_hold::acts_unasked(live, chat_mode)
                || (live.recorder.is_none()
                    && self.engine.github_login_changed(live.connection.pid()))
        }) && let Some(live) = self.live.remove(&key)
        {
            live.connection.shutdown();
        }
        let existing = self.live.get(&key);
        let native_alive =
            existing.is_some_and(|live| live.native.is_some() && live.model == model);
        let needs_connection = existing.is_none();
        let quota_revision = self.quota_profile_revision;
        let typed = message.is_typed();
        let (mut text, editable, follow_on_send) = message.into_parts();
        // Sharing may have been turned off since the chips were picked.
        if editable.is_some() && !self.settings.share_chats_with_agents {
            text = references::without_chat_reading(text);
        }
        if fresh {
            context = context.with_fresh_session();
        }
        if let Some(why) = compaction {
            context = context.with_idle_compaction(why);
        }
        if let Some(reply) = editable.as_ref().and_then(|draft| draft.reply.as_ref()) {
            if reply.thread != thread_id {
                self.notice = Some("The reply belongs to a different chat.".into());
                cx.notify();
                return false;
            }
            context = context.with_reply_to(reply.source.clone());
        }
        let offered = if typed {
            self.agent_commands(&thread_id, &choice)
        } else {
            Vec::new()
        };
        let interaction_mode = self.interaction_for(&thread_id);
        // Before anything is sent: a planning turn that can't be noted could
        // have another chat work outside plan mode.
        if let Err(error) = self
            .engine
            .record_chat_interaction(&thread_id, interaction_mode, typed)
        {
            self.fail("Couldn't save the chat's mode", error);
            cx.notify();
            return false;
        }
        // A planned resume goes with the agent of the user's own turn.
        if own || !self.resumes.contains_key(&thread_id) {
            self.last_runs.insert(
                thread_id.clone(),
                last_run::LastRun {
                    scope: choice.provider_scope(),
                    model: model.clone(),
                    options: options.clone(),
                    interaction: interaction_mode,
                },
            );
        }
        let provider = choice.provider.clone();
        // A running session is put back in the chat's mode: the selectors may
        // have changed while another agent was picked. A command also waits for
        // plan mode's answer, see `plan_hold`.
        if native_alive
            && let Some(live) = self.live.get_mut(&key)
            && let Some(native) = live.native.clone()
            && let Some(config) = &live.session_config
            && let Some(mode) = mode_switch(
                &live.provider,
                self.engine.chat_runtime_mode(&live.thread_id),
                interaction_mode,
                config,
            )
        {
            // A failure shows when the message is sent.
            let _ = request_mode(live, &native, mode);
        }
        let engine = self.engine.clone();
        let claim = task.clone();
        // A cleanup took the chat's worktree: this message makes it again.
        let restore = !workdir.is_dir();
        // The agent must work in this thread's checkout whatever is on screen
        // by the time it starts, so the folder travels with the request.
        self.preparing.insert(thread_id.clone());
        self.late_picks.remove(&key);
        // Sending in the open chat reads it, as in T3 Code.
        if self.open.as_ref().is_some_and(|o| o.thread.id == thread_id) {
            self.unseen.remove(&thread_id);
        }
        if restore {
            self.watch_submodules(cx);
        }
        // Follow the send now, not when async planning finishes: a later
        // marker click or wheel gesture must win, even as streaming starts.
        if follow_on_send && self.open.as_ref().is_some_and(|o| o.thread.id == thread_id) {
            self.scroll_anim = None;
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Tail);
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let planned = thread_id.clone();
            let retry_folder = workdir.clone();
            let agent_dir = workdir.clone();
            let message = text.clone();
            let selected = editable
                .as_ref()
                .map(composer_attachments::AttachmentSelection::from_draft);
            let outcome = cx
                .background_spawn(async move {
                    // Refused before anything is made for it.
                    engine.check_agent_on(&planned, &turn_choice)?;
                    if restore {
                        engine.restore_worktree(&planned)?;
                    }
                    // A (re)started agent first tries to bring the thread's
                    // stored native session back, so the turn need not hand
                    // the whole thread over again.
                    let _profile_use = engine.preflight_supported_prompt(&turn_choice)?;
                    // Skills are read from disk, so one runs before any
                    // session has listed it.
                    let (draft, command) = if compaction.is_some() {
                        (message, true)
                    } else if typed && message.starts_with(['/', '$']) {
                        let skills = engine.skills(&turn_choice, &agent_dir);
                        agent_commands::as_agent_command(
                            &turn_choice.provider,
                            &skills,
                            &offered,
                            message,
                        )
                    } else {
                        (message, false)
                    };
                    let planning = interaction_mode == InteractionMode::Plan;
                    let guarded =
                        command && planning && agent_commands::blocked_in_plan_mode(&draft);
                    let draft = if command {
                        context = context.as_agent_command();
                        if planning {
                            context = context.with_downgrade_prefix(PLAN_PREFIX);
                        }
                        draft
                    } else {
                        with_plan_prefix(&as_plain_message(typed, draft), interaction_mode)
                    };
                    let mut native_alive = native_alive;
                    let bound_quota = needs_connection
                        .then(|| account_quota::LiveQuota::bind(&turn_choice, &engine))
                        .flatten();
                    // Read once, for a restore and a new session alike.
                    let mut mcp = None;
                    let connection = if needs_connection {
                        // The agent sees the thread's PERIHELION_PORT and friends, so
                        // the servers it starts use the worktree's own ports.
                        let connection = engine.connect_thread(&planned, &turn_choice, &agent_dir);
                        if !fresh && let Ok((agent, _)) = &connection {
                            native_alive = engine
                                .restore_native_session(
                                    &planned,
                                    &turn_choice,
                                    agent,
                                    &agent_dir,
                                    &mut mcp,
                                )
                                .is_some();
                        }
                        Some(connection)
                    } else {
                        None
                    };
                    // Without its session the whole history would be sent again.
                    if compaction.is_some() && !native_alive {
                        return Err(perihelion_engine::Error::Invalid(
                            "the agent session could not be resumed".into(),
                        ));
                    }
                    if let Some(selected) = selected {
                        context = context.with_captures(selected.captures.clone());
                        let (files, more) = selected.record(&agent_dir);
                        context = context.with_sent_attachments(files, more);
                    }
                    // A scheduled run is recorded as its turn begins, ahead
                    // of what may wait for the user, such as the Keychain.
                    let plan = match &claim {
                        Some(dispatch) => engine.begin_task_turn(
                            dispatch,
                            &planned,
                            &turn_choice,
                            &draft,
                            native_alive,
                            context,
                        )?,
                        None => engine.begin_turn_with_context(
                            &planned,
                            &turn_choice,
                            &draft,
                            native_alive,
                            context,
                        )?,
                    };
                    let blocks = encode_images(&images);
                    // Before the servers' secrets are read for nothing.
                    engine.end_stopped_turn(&plan)?;
                    // A new session takes the MCP servers. Reading their
                    // secrets happens here, off the UI thread.
                    let opens = needs_connection || plan.needs_new_native_session || !native_alive;
                    let mut mcp = if opens {
                        mcp.unwrap_or_else(|| engine.mcp_launch_of_chat(&planned))
                    } else {
                        Default::default()
                    };
                    if opens {
                        engine.offer_gateway(&mut mcp, &planned, &turn_choice, &agent_dir);
                        engine.offer_forge_tools(&mut mcp.servers, &planned);
                        engine.offer_browser_tools(&mut mcp, &planned);
                        engine.offer_device_tools(&mut mcp, &planned);
                        engine.offer_html_render(&mut mcp.servers);
                        engine.offer_secret_requests(&mut mcp, &planned);
                        engine.name_caller_chat(&mut mcp.servers, &planned);
                    }
                    let own_server = opens
                        .then(|| engine.hands_own_server(&turn_choice, &agent_dir, &mcp.servers));
                    // Stop may have come while the servers were read.
                    engine.end_stopped_turn(&plan)?;
                    // A command that carries history goes as an ordinary message.
                    let held = guarded && plan.prompt_text.starts_with(['/', '$']);
                    Ok::<_, perihelion_engine::Error>((
                        plan,
                        connection,
                        blocks,
                        bound_quota,
                        (mcp, own_server),
                        held,
                    ))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&thread_id);
                match outcome {
                    Ok((plan, connection, blocks, bound_quota, (mcp, own_server), held)) => {
                        // The engine forgot any cut-off turn when this one began.
                        this.interrupted.remove(&thread_id);
                        // A held command must be able to come back.
                        let draft = editable.clone().or_else(|| {
                            (held && own).then(|| ComposerDraft {
                                text,
                                ..ComposerDraft::default()
                            })
                        });
                        let started = this.turn_started(
                            key.clone(),
                            plan,
                            connection,
                            workdir,
                            (
                                model,
                                options,
                                blocks,
                                mcp.servers,
                                held,
                                interaction_mode,
                                provider,
                                draft,
                            ),
                            cx,
                        );
                        if started && !mcp.problems.is_empty() {
                            this.notice = Some(mcp.problems.join(" ").into());
                        }
                        if let Some(dispatch) = &task {
                            this.task_turn_started(dispatch, &thread_id, started, cx);
                        }
                        if !started {
                            // What waited for the compaction goes without it.
                            if compaction.is_some() {
                                this.dispatch_queued_soon(cx);
                            }
                            if own {
                                this.resume_failed(&thread_id, cx);
                                if let Some(draft) = editable {
                                    this.recover_draft(&thread_id, draft, window, cx);
                                }
                            }
                        } else if let Some(live) = this.live.get_mut(&key) {
                            if let Some(own) = own_server {
                                live.mcp.own_server = own;
                                live.mcp.bridge = mcp.bridge;
                            }
                            if let Some(bound) = bound_quota
                                && this.quota_profile_revision == quota_revision
                            {
                                live.quota = Some(bound);
                            }
                            this.ask_for_plan(&key, cx);
                        }
                    }
                    Err(error) if compaction.is_some() => {
                        log::warn!("compacting an idle chat: {error}");
                        this.dispatch_queued_soon(cx);
                    }
                    Err(error) => {
                        let reason = error.to_string();
                        this.engine.agent_turn_failed(&thread_id, &reason);
                        this.ask_about_scripts_again(&thread_id, &error, cx);
                        this.fail_about(&thread_id, "Couldn't start the turn", error);
                        // Offer another folder when the worktree stays gone.
                        if restore && !retry_folder.is_dir() {
                            this.missing_folder = Some(thread_id.clone());
                        }
                        this.reload_open_thread();
                        this.reload_projects();
                        this.notify_thread(
                            &thread_id,
                            NoticeKind::Failed,
                            "couldn't start its turn",
                            cx,
                        );
                        if let Some(dispatch) = &task {
                            this.task_run_failed(dispatch, &reason, cx);
                        } else if !this.resume_failed(&thread_id, cx) {
                            // A resume that failed has its card, not a draft.
                            let draft = editable.unwrap_or(ComposerDraft {
                                text,
                                ..ComposerDraft::default()
                            });
                            this.recover_draft(&thread_id, draft, window, cx);
                        }
                    }
                }
                if restore && let Some(warning) = this.engine.take_worktree_warnings(&thread_id) {
                    this.notice = Some(warning.into());
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    pub(super) fn turn_started(
        &mut self,
        key: String,
        plan: TurnPlan,
        connection: Option<
            perihelion_engine::Result<(AgentConnection, async_channel::Receiver<AgentEvent>)>,
        >,
        workdir: PathBuf,
        (mut model, mut options, images, mcp, held, interaction, provider, draft): TurnInput,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut recorder = self.engine.recorder(&plan);
        // A prediction belongs to the turn before this one.
        self.next_prompt.forget(&plan.thread_id);
        for warning in &plan.warnings {
            log::warn!("turn planning: {warning}");
        }

        // A new chat takes its title from the first prompt, on screen or not.
        let stored = self.engine.store().get_thread(&plan.thread_id);
        if let Ok(Some(thread)) = stored
            && thread.title == UNTITLED
        {
            let title = title_from(&plan.user_item.text);
            if self.engine.rename_thread(&plan.thread_id, &title).is_ok() {
                if let Some(open) = &mut self.open
                    && open.thread.id == plan.thread_id
                {
                    open.thread.title = title.clone();
                }
                let message = plan.user_item.text.clone();
                self.write_names(plan.thread_id.clone(), title, message, cx);
            }
        }
        // Show what planning added: the user's message and any handoff marker.
        if let Some(open) = &mut self.open
            && open.thread.id == plan.thread_id
        {
            for item in &plan.new_items {
                let ix = upsert(&mut open.items, item.clone());
                open.transcript.changed(ix);
            }
        }

        let late = self.late_picks.remove(&key);
        let reconnected = connection.is_some();
        // Events a restored session already queued (its config and start).
        let mut queued = None;
        match connection {
            Some(Ok((connection, events))) => {
                self.generation += 1;
                let generation = self.generation;
                if !plan.needs_new_native_session {
                    queued = Some((generation, events.clone()));
                }
                let workdir = self.engine.workdir_of(&plan.thread_id).unwrap_or_default();
                self.live.insert(
                    key.clone(),
                    Live {
                        quota: None,
                        connection,
                        generation,
                        thread_id: plan.thread_id.clone(),
                        native: None,
                        recorder: None,
                        stop_requested: false,
                        pending_prompt: None,
                        picking: None,
                        held_for_plan: false,
                        submitted_draft: None,
                        pending_images: Vec::new(),
                        answered: HashSet::new(),
                        provider,
                        mcp: Default::default(),
                        tool_changes: HashMap::new(),
                        tool_subjects: HashMap::new(),
                        push_hook: None,
                        workdir: workdir.clone(),
                        session_config: None,
                        mode: ModeState::default(),
                        model: None,
                        options: Vec::new(),
                    },
                );
                let event_key = key.clone();
                cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        let alive = this
                            .update(cx, |this, cx| {
                                this.on_agent_event(&event_key, generation, event, cx)
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                })
                .detach();
            }
            Some(Err(error)) => {
                recorder.finish_if_needed();
                self.fail("Couldn't start the agent", error);
                self.reload_open_thread();
                self.reload_projects();
                self.notify_thread(
                    &plan.thread_id,
                    NoticeKind::Failed,
                    "couldn't start its agent",
                    cx,
                );
                return false;
            }
            None => {}
        }

        let Some(live) = self.live.get_mut(&key) else {
            // The agent exited between sending and planning.
            recorder.finish_if_needed();
            self.fail(
                "Couldn't start the turn",
                "the agent stopped. Send again to restart it.",
            );
            self.reload_open_thread();
            self.reload_projects();
            self.notify_thread(
                &plan.thread_id,
                NoticeKind::Failed,
                "couldn't start its turn",
                cx,
            );
            return false;
        };
        live.recorder = Some(recorder);
        live.stop_requested = false;
        live.answered.clear();
        // What the composer shows by now.
        if let Some(late) = late {
            late.apply(&mut model, &mut options);
        }
        live.model = model;
        live.options = options;
        live.mode.interaction = interaction;
        if let Some((generation, events)) = queued {
            // A session brought back may not list its options again: these
            // stand in, without a claim on which model it runs now.
            if let Some(mut config_options) = self.kept_options(&key)
                && let Some(live) = self.live.get_mut(&key)
            {
                for option in config_options.iter_mut().filter(|o| is_model_option(o)) {
                    option.current_value.clear();
                }
                live.session_config = Some(SessionConfig {
                    config_options,
                    ..SessionConfig::default()
                });
            }
            // Apply the restored session's mode, model and options now, before
            // the prompt goes out, as for a new session.
            while let Ok(event) = events.try_recv() {
                self.on_agent_event(&key, generation, event, cx);
            }
        }
        let Some(live) = self.live.get_mut(&key) else {
            // The restarted agent exited while its session came back.
            self.fail(
                "Couldn't start the turn",
                "the agent stopped. Send again to restart it.",
            );
            self.reload_open_thread();
            self.reload_projects();
            return false;
        };
        live.held_for_plan = held;
        // A session that was running takes no new picks unless they are asked.
        if !reconnected && !plan.needs_new_native_session && live.native.is_some() {
            self.confirm_picks(&key, cx);
        }
        let Some(live) = self.live.get_mut(&key) else {
            return false;
        };
        // Set before anything can refuse the message and put it back.
        live.submitted_draft = draft;
        let planning = live.session_config.as_ref().is_some_and(in_plan_mode);
        // A running session must be in a mode no looser than the chat's.
        let gate = match (&live.native, plan.needs_new_native_session) {
            (Some(_), false) => self.gate_of(&key),
            _ => PromptGate::Send,
        };
        let Some(live) = self.live.get_mut(&key) else {
            return false;
        };
        let must_wait = matches!(gate, PromptGate::Wait | PromptGate::Refuse(_));
        let sent = match (&live.native, plan.needs_new_native_session) {
            (Some(_), false) if (held && !planning) || must_wait || live.picking.is_some() => {
                live.pending_prompt = Some(plan.prompt_text.clone());
                live.pending_images = images;
                Ok(())
            }
            (Some(native), false) => {
                live.held_for_plan = false;
                let result = send_prompt(&live.connection, native, &plan.prompt_text, &images);
                if result.is_ok()
                    && let Some(recorder) = live.recorder.as_mut()
                {
                    recorder.prompt_dispatched(native);
                }
                result
            }
            _ => {
                live.native = None;
                live.picking = None;
                if let Some(config) = &mut live.session_config {
                    config.config_options.clear();
                }
                live.pending_prompt = Some(plan.prompt_text.clone());
                live.pending_images = images;
                live.connection.new_session_with_mcp(workdir, &mcp)
            }
        };
        let started = sent.is_ok();
        if let Err(error) = sent {
            if let Some(mut live) = self.live.remove(&key)
                && let Some(mut recorder) = live.recorder.take()
            {
                recorder.finish_if_needed();
            }
            self.fail("Couldn't reach the agent", error);
            self.reload_open_thread();
            self.notify_thread(
                &plan.thread_id,
                NoticeKind::Failed,
                "couldn't reach its agent",
                cx,
            );
        } else if let Some(open) = &mut self.open
            && open.thread.id == plan.thread_id
        {
            open.transcript.changed(open.items.len().saturating_sub(1));
            open.running = Some(key.clone());
            open.thread.status = ThreadStatus::Running;
            open.keep_reader_in_turn(&self.transcript_scroll);
        }
        self.right.note(&plan.thread_id);
        self.reload_projects();
        match gate {
            PromptGate::Tell(said) if started => self.notice = Some(said.into()),
            PromptGate::Refuse(reason) if started => {
                self.withdraw_prompt(&key, Some(reason), cx);
            }
            _ => {}
        }
        // A restored session's picks are refused before its prompt waits.
        if started
            && let Some(Picking::Refused(why)) =
                self.live.get(&key).and_then(|l| l.picking.as_ref())
        {
            let why = why.clone();
            self.abandon_unpicked(&key, Some(why), cx);
        }
        started
    }

    pub(super) fn on_agent_event(
        &mut self,
        key: &str,
        generation: u64,
        event: AgentEvent,
        cx: &mut Context<Self>,
    ) {
        // Events are routed by key, and a restarted agent reuses its key: the
        // generation tells a dead process's last words from the live one's.
        let Some(live) = self
            .live
            .get_mut(key)
            .filter(|live| live.generation == generation)
        else {
            return;
        };
        if let AgentEvent::AssistantImage { session_id, .. } = &event
            && (live.native.as_ref() != Some(session_id) || live.stop_requested)
        {
            return;
        }
        if let AgentEvent::SessionStarted { session_id } = &event {
            live.native = Some(session_id.clone());
            // The session's config arrives before this event, so the mode and
            // the picks are applied now, ahead of the first prompt.
            let switch = live.session_config.as_ref().and_then(|c| {
                mode_switch(
                    &live.provider,
                    self.engine.chat_runtime_mode(&live.thread_id),
                    live.mode.interaction,
                    c,
                )
            });
            if let Some(mode) = switch {
                let _ = request_mode(live, session_id, mode);
            }
        }
        self.step_picks(key, &event, cx);
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        if let AgentEvent::PromptSuggested { session_id, text } = &event {
            // One made for an earlier turn can still arrive while the next runs.
            if live.recorder.is_none() && live.native.as_ref() == Some(session_id) {
                let predicted = text.clone().map(|text| next_prompt::Predicted {
                    text,
                    key: key.to_owned(),
                    generation,
                    session: session_id.clone(),
                });
                let thread = live.thread_id.clone();
                self.next_prompt.set(thread, predicted);
                cx.notify();
            }
            return;
        }
        if let AgentEvent::CommandsUpdated { commands, .. } = &event {
            let thread = live.thread_id.clone();
            self.remember_commands(&thread, key, commands);
            cx.notify();
            return;
        }
        live.mode.on_event(&event, live.session_config.as_mut());
        let in_turn = live.recorder.is_some();
        let mut changes = Vec::new();
        let mut subagents = Vec::new();
        let mut finished = false;
        if let Some(recorder) = live.recorder.as_mut() {
            recorder.stop_requested(live.stop_requested);
            changes = recorder.apply(&event);
            subagents = recorder.take_subagent_changes();
            finished = recorder.is_finished();
        }
        let mut notice = None;
        let mut unsent = None;
        let mut remembered = None;
        match &event {
            AgentEvent::SessionStarted { .. } if live.connection.asks_first() => {
                notice = Some(plan_hold::SUBAGENTS_REFUSED.into());
            }
            // The session never started, so no result will follow this error.
            AgentEvent::Error { .. }
                if live.native.is_none() && live.pending_prompt.take().is_some() =>
            {
                if std::mem::take(&mut live.held_for_plan) {
                    if !live.stop_requested {
                        self.queue.pause(live.thread_id.clone());
                    }
                    notice = Some(plan_hold::ENDED.into());
                }
                unsent = live.submitted_draft.take();
                if let Some(recorder) = live.recorder.as_mut() {
                    recorder.finish_if_needed();
                    finished = true;
                }
            }
            AgentEvent::SessionConfig { session_id, config } => {
                let mut config = config.clone();
                if config.config_options.is_empty()
                    && live.native.is_none()
                    && let Some(kept) = live.session_config.take()
                {
                    config.config_options = kept.config_options;
                }
                live.session_config = Some(config.clone());
                if let Some(mode) = mode_switch(
                    &live.provider,
                    self.engine.chat_runtime_mode(&live.thread_id),
                    live.mode.interaction,
                    &config,
                ) {
                    let _ = request_mode(live, session_id, mode);
                }
                remembered = Some(config);
            }
            AgentEvent::ConfigOptionsUpdated {
                session_id,
                config_options,
            } if live
                .native
                .as_ref()
                .is_none_or(|native| native == session_id) =>
            {
                let config = live.session_config.get_or_insert_default();
                config.config_options = config_options.clone();
                // Modes first offered now: the chat's is applied before the
                // next prompt goes.
                if config.adopt_mode_option()
                    && let Some(mode) = mode_switch(
                        &live.provider,
                        self.engine.chat_runtime_mode(&live.thread_id),
                        live.mode.interaction,
                        config,
                    )
                {
                    let _ = request_mode(live, session_id, mode);
                }
            }
            AgentEvent::ModeUpdated {
                session_id,
                mode_id,
            } if live
                .native
                .as_ref()
                .is_none_or(|native| native == session_id) =>
            {
                if let Some(config) = &mut live.session_config {
                    config.current_mode_id = Some(mode_id.clone());
                }
            }
            AgentEvent::ToolPaths {
                tool_call_id,
                kind,
                paths,
                commands,
                named,
            } => {
                live.tool_changes
                    .entry(tool_call_id.clone())
                    .or_default()
                    .add(*kind, paths.as_deref(), named);
                live.tool_subjects
                    .entry(tool_call_id.clone())
                    .or_default()
                    .add(*kind, commands, named, &live.workdir);
            }
            AgentEvent::McpCall {
                tool_call_id,
                server,
                tool,
            } => {
                live.mcp
                    .calls
                    .insert(tool_call_id.clone(), (server.clone(), tool.clone()));
            }
            AgentEvent::McpUnavailable { server } => {
                live.mcp.replaced |= server == perihelion_engine::MCP_SERVER_NAME;
            }
            AgentEvent::McpApproval {
                tool_call_id,
                named,
            } => {
                live.mcp
                    .approvals
                    .insert(tool_call_id.clone(), named.clone());
            }
            AgentEvent::PermissionRequest {
                request_id,
                tool_call_id,
                title,
                options,
                ..
            } => {
                // The mark holds for this one request.
                let approval = live.mcp.approvals.remove(tool_call_id);
                let own_tool = McpRequest {
                    own_server: live.mcp.own_server && !live.mcp.replaced,
                    approval: approval.as_ref(),
                    call: live.mcp.calls.get(tool_call_id),
                }
                .own_tool(&live.provider);
                let allow_once = options
                    .iter()
                    .find(|option| option.kind == PermissionKind::AllowOnce);
                let kept = own_tool
                    .as_deref()
                    .filter(|tool| {
                        self.engine
                            .tool_is_approved(&live.thread_id, &live.provider, tool)
                    })
                    .and(allow_once)
                    .map(|option| PermissionDecision::Selected(option.id.clone()));
                let opens_pr = own_tool.as_deref() == Some("pull_request_create")
                    || title.contains("pull_request_create");
                if let Some(tool) = own_tool.filter(|_| allow_once.is_some()) {
                    live.mcp.offers.insert(request_id.clone(), tool);
                }
                let change = live.tool_changes.get(tool_call_id);
                // These files are asked about whatever the mode and the
                // allow rules say.
                let protected =
                    change.is_some_and(|change| change.touches_protected(&live.workdir));
                let edit_inside =
                    folder_check_applies(&live.provider, live.session_config.as_ref())
                        && change.is_some_and(|change| {
                            change.is_edit_inside(&live.workdir, live.connection.extra_roots())
                        });
                let rules = self
                    .engine
                    .permission_rules(&self.settings.permission_rules);
                let ruled = live
                    .tool_subjects
                    .get(tool_call_id)
                    .and_then(|subject| decide_permission(&rules, subject));
                // Asked after Stop: nothing approves it, and no card waits.
                let stopped = live.stop_requested;
                let decision = match &ruled {
                    _ if stopped => Some(PermissionDecision::Cancelled),
                    Some(hit) if hit.action == RuleAction::Deny => {
                        rule_decision(hit.action, options)
                    }
                    _ if protected => None,
                    Some(hit) => rule_decision(hit.action, options),
                    None => kept.or_else(|| {
                        mode_permission(
                            self.engine.chat_runtime_mode(&live.thread_id),
                            self.engine.reviews_own_permissions(&live.provider),
                            edit_inside,
                            options,
                        )
                        .map(PermissionDecision::Selected)
                    }),
                };
                if decision.is_none()
                    && self.engine.chat_runtime_mode(&live.thread_id) != RuntimeMode::FullAccess
                {
                    push_hooks::name_push_hook(
                        live,
                        key,
                        request_id,
                        tool_call_id,
                        title,
                        opens_pr,
                        cx,
                    );
                }
                if let Some(decision) = decision
                    && (live
                        .connection
                        .respond_permission(request_id, decision)
                        .is_ok()
                        // The connection may have cancelled it already.
                        || stopped)
                {
                    live.answered.insert(request_id.clone());
                    if let Some(hit) =
                        ruled.filter(|hit| !stopped && hit.action == RuleAction::Deny)
                    {
                        notice = Some(format!(
                            "Refused \"{}\" because of your rule \"{}\".",
                            hit.subject, hit.rule
                        ));
                    }
                }
            }
            AgentEvent::AuthRequired { .. } => {
                let agent = self
                    .agents
                    .iter()
                    .find(|choice| live_key(&live.thread_id, choice) == key);
                let label = agent.map_or("the agent", |agent| agent.label.as_str());
                let from_registry = agent.is_some_and(|a| {
                    a.id.starts_with(perihelion_engine::REGISTRY_PROVIDER_PREFIX)
                });
                notice = Some(if from_registry {
                    format!(
                        "Sign-in required for {label}. Open Settings → Providers → ACP Registry and press Sign in."
                    )
                } else {
                    format!("Sign-in required for {label}. Open Settings → Providers.")
                });
            }
            // ACP reports a rejected session/prompt request as this specific
            // stop reason; unrelated tool/config errors must not restore input.
            AgentEvent::PromptFinished { stop_reason, .. } if stop_reason == "error" => {
                unsent = live.submitted_draft.take();
            }
            AgentEvent::Exited { .. } => {
                if live.pending_prompt.take().is_some() {
                    unsent = live.submitted_draft.take();
                }
                if std::mem::take(&mut live.held_for_plan) {
                    let reason = if live.stop_requested {
                        plan_hold::STOPPED
                    } else {
                        self.queue.pause(live.thread_id.clone());
                        plan_hold::ENDED
                    };
                    notice = Some(reason.into());
                }
                if let Some(recorder) = live.recorder.as_mut() {
                    recorder.finish_if_needed();
                    finished = true;
                }
            }
            _ => {}
        }
        // The prompt goes once the session exists. A command sent in plan mode
        // also waits until the session says it is planning.
        let mut refused = None;
        let mut unpicked = None;
        let mut send = None;
        if let Some(Picking::Refused(why)) = &live.picking
            && live.native.is_some()
            && live.pending_prompt.is_some()
        {
            unpicked = Some(why.clone());
        } else if let Some(session_id) = live.native.clone()
            && live.pending_prompt.is_some()
            && live.picking.is_none()
        {
            let gate = if live.held_for_plan {
                plan_hold::plan_gate(
                    live.mode.interaction == InteractionMode::Plan,
                    live.session_config.as_ref(),
                    live.mode.refused,
                )
            } else {
                Some(Ok(()))
            };
            match gate {
                None => {}
                Some(Err(reason)) => refused = Some(reason),
                Some(Ok(())) => send = Some(session_id),
            }
        }
        // The mode is checked last, on what the session says now.
        let mut blocked = None;
        if let Some(session_id) = send {
            let gate = self.gate_of(key);
            let Some(live) = self.live.get_mut(key) else {
                return;
            };
            match gate {
                PromptGate::Wait => {}
                PromptGate::Refuse(reason) => blocked = Some(reason),
                gate => {
                    if let PromptGate::Tell(said) = gate {
                        notice = Some(said);
                    }
                    live.held_for_plan = false;
                    let prompt = live.pending_prompt.take().unwrap_or_default();
                    let images = std::mem::take(&mut live.pending_images);
                    match send_prompt(&live.connection, &session_id, &prompt, &images) {
                        Ok(()) => {
                            if let Some(recorder) = live.recorder.as_mut() {
                                recorder.prompt_dispatched(&session_id);
                            }
                        }
                        Err(error) => {
                            unsent = live.submitted_draft.take();
                            notice = Some(format!("Couldn't reach the agent: {error}"));
                            if let Some(recorder) = live.recorder.as_mut() {
                                recorder.finish_if_needed();
                                finished = true;
                            }
                        }
                    }
                }
            }
        }
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        // Agent shutdown after the person's own Stop is not a failure alert.
        let notification = (!live.stop_requested)
            .then(|| live.recorder.as_ref().and_then(TurnRecorder::outcome))
            .flatten()
            .and_then(NoticeKind::from_outcome);
        let finished_turn = finished
            .then(|| live.recorder.as_ref().map(TurnRecorder::run_ordinal))
            .flatten();
        if finished {
            live.submitted_draft = None;
            live.recorder = None;
            live.tool_changes.clear();
            live.mcp.calls.clear();
            live.mcp.approvals.clear();
            live.mcp.offers.clear();
            live.tool_subjects.clear();
        }
        let permission = live.permission();
        let needs_approval =
            permission.is_some() && matches!(event, AgentEvent::PermissionRequest { .. });
        let thread_id = live.thread_id.clone();
        let closed = live.connection.is_closed();
        let generation = live.generation;
        let asked = self.sync_questions(key, cx).is_some();
        if let AgentEvent::QuestionCompleted { request_id } = &event {
            let asker = asking::Asker::Turn(key.to_owned(), generation);
            self.link_completed(&asker, request_id, cx);
        }
        // A turn that ends after the agent was shut down leaves no one for the
        // next message, which starts a new agent.
        if matches!(event, AgentEvent::Exited { .. }) || (finished && closed) {
            self.live.remove(key);
        }
        if let Some(draft) = unsent {
            self.recover_draft_later(thread_id.clone(), draft, cx);
        }
        if let Some(config) = remembered {
            self.remember_config(key, &config);
        }
        if let Some(notice) = notice {
            self.notice_about(&thread_id, notice);
        }
        if !in_turn {
            if let AgentEvent::Question { request_id, .. } = &event {
                // No turn waits for it, so nothing could show the answer.
                if let Some(live) = self.live.get(key) {
                    let _ = live.connection.respond_question(request_id, None);
                }
                self.notice_about(&thread_id, "Dismissed a question asked after its turn.");
                cx.notify();
            } else if let AgentEvent::PermissionRequest { request_id, .. } = &event {
                // A subagent can outlive its turn; no card is left to show this.
                if let Some(live) = self.live.get(key)
                    && !live.answered.contains(request_id)
                {
                    let _ = live
                        .connection
                        .respond_permission(request_id, PermissionDecision::Cancelled);
                    self.notice_about(&thread_id, "Refused a request asked after its turn.");
                    cx.notify();
                }
            } else if let AgentEvent::Error { message } = &event {
                // A second refusal must not hide why a command was not sent.
                let told = self.notice.as_deref().is_some_and(|notice| {
                    notice == plan_hold::NOT_SWITCHED || notice.starts_with(plan_hold::NOT_SENT)
                });
                if told && plan_hold::is_mode_failure(message) {
                    return;
                }
                self.error_about(&thread_id, message.clone());
                cx.notify();
            } else if matches!(
                event,
                AgentEvent::SessionConfig { .. }
                    | AgentEvent::ConfigOptionsUpdated { .. }
                    | AgentEvent::ModeUpdated { .. }
            ) {
                cx.notify();
            }
            return;
        }

        self.show_subagents(&event, subagents);
        let mut approval_changed = false;
        for split in self.panes_of(&thread_id) {
            for change in &changes {
                upsert(&mut split.items, change.item.clone());
            }
            split.scroll_to_bottom();
        }
        if let Some(open) = &mut self.open
            && open.thread.id == thread_id
        {
            for change in changes {
                let ix = upsert(&mut open.items, change.item);
                open.transcript.changed(ix);
            }
            // Only the agent running this turn owns the turn's state.
            if open.running.as_deref() == Some(key) {
                approval_changed = open.permission.is_some() != permission.is_some();
                open.permission = permission;
                if finished {
                    open.transcript.changed(open.items.len().saturating_sub(1));
                    open.running = None;
                    open.permission = None;
                    open.keep_reader_in_turn(&self.transcript_scroll);
                }
            }
            // Native tail-follow pauses while the reader is in earlier history.
        } else {
            // Off screen, the sidebar is the only place the state shows.
            approval_changed = true;
        }
        if needs_approval {
            self.notify_thread(&thread_id, NoticeKind::Approval, "needs your approval", cx);
        }
        if asked {
            self.notify_thread(&thread_id, NoticeKind::Input, "asks a question", cx);
        }
        if finished {
            self.reload_open_thread();
            if self
                .split
                .as_ref()
                .is_some_and(|split| split.thread.id == thread_id)
            {
                self.reload_split();
            }
            self.reload_popouts();
            self.reload_projects();
            self.refresh_side_data(cx);
            if let Some((review, _)) = &self.review {
                review.update(cx, |review, cx| review.refresh(cx));
            }
            self.refresh_compare_strip(cx);
            // A compaction of an idle chat asks for nothing.
            let compacted = self.idle_compaction.finished(&thread_id);
            let scheduled = finished_turn.filter(|turn| self.is_task_turn(&thread_id, *turn));
            if compacted {
            } else if let Some(turn) = scheduled {
                self.end_task_turn(thread_id.clone(), turn, notification, cx);
            } else {
                if let Some((kind, what)) = notification {
                    self.notify_thread(&thread_id, kind, what, cx);
                }
                self.mark_unseen(&thread_id, cx);
            }
            if let Some(ordinal) = finished_turn {
                self.open_changes_after_turn(&thread_id, ordinal, cx);
            }
            if self.queue.has(&thread_id) {
                self.dispatch_queued_soon(cx);
            }
            let limited =
                !compacted && self.handle_usage_limit(&thread_id, scheduled.is_some(), cx);
            if !compacted && !limited && !self.queue.is_paused(&thread_id) {
                self.after_turn(&thread_id, cx);
            }
        } else if asked
            || matches!(
                event,
                AgentEvent::QuestionWithdrawn { .. } | AgentEvent::PermissionWithdrawn { .. }
            )
            || approval_changed
                && matches!(
                    event,
                    AgentEvent::PermissionRequest { .. } | AgentEvent::ToolCallUpdate { .. }
                )
        {
            self.reload_projects();
        }
        cx.notify();
        if let Some(reason) = blocked {
            self.withdraw_prompt(key, Some(reason), cx);
        }
        if let Some(reason) = refused {
            self.drop_held_command(key, reason, cx);
        }
        if let Some(why) = unpicked {
            self.abandon_unpicked(key, Some(why), cx);
        }
    }

    /// Posts an automatic system notification without changing in-app state.
    pub(super) fn notify_thread(
        &mut self,
        thread_id: &ThreadId,
        kind: NoticeKind,
        what: &str,
        cx: &mut Context<Self>,
    ) {
        let title = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == *thread_id)
            .map(|thread| thread.title.clone())
            .unwrap_or_else(|| UNTITLED.to_owned());
        let body = format!("{title} {what}");
        let foreground = crate::notifications::app_in_foreground(cx);
        // T3 tells of the other chats inside the app while it has the focus.
        if let Some(heading) = kind.heading()
            && self.settings.in_app_notifications
            && foreground
            && !self.chats_on_screen().contains(thread_id)
            && !self.popout_focused(thread_id, cx)
        {
            let detail = if kind == NoticeKind::Failed {
                body.clone()
            } else {
                title
            };
            self.alert_thread(thread_id, kind, heading, detail, cx);
        }
        if crate::notifications::deliver(cx, &self.engine, &self.settings, kind, &body) {
            crate::dock_badge::add(thread_id, foreground, cx);
        }
    }

    /// Re-reads the open thread's record, items and sessions from the store.
    pub(super) fn reload_open_thread(&mut self) {
        let Some(open) = &mut self.open else { return };
        if let Ok(view) = self.engine.thread_view(&open.thread.id) {
            open.thread = view.thread;
            open.sessions = view.sessions;
            open.runs = view.runs;
            if open.running.is_none() {
                open.items = view.items;
                open.transcript.changed(0);
            }
        }
    }

    /// The Stop button: ends the turn and holds this thread's queued
    /// follow-ups until the user sends one.
    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        if self.stop_making() {
            return;
        }
        if let Some(open) = &self.open
            && open.running.is_some()
        {
            self.queue.pause(open.thread.id.clone());
            // Stopping the agent also pauses its goal.
            if let Some(goal) = self.goals.get_mut(&open.thread.id) {
                goal.paused = true;
            }
        }
        // Stop also ends the chat's watches and what it delegated.
        if let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) {
            self.end_app_plans(&chat, cx);
            self.engine.unwatch_all(&chat);
            self.stop_delegated(&chat, cx);
        }
        self.stop_turn(cx);
    }

    /// Cancels the open thread's running turn.
    pub(super) fn stop_turn(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.open.as_ref().and_then(|open| open.running.clone()) else {
            return;
        };
        if let Some(open) = &self.open {
            self.engine.stop_browser_requests(&open.thread.id);
        }
        // Nothing was sent yet, so there is nothing to cancel.
        let unpicked = self.live.get(&key).is_some_and(|l| l.picking.is_some());
        self.drop_held_command(&key, plan_hold::STOPPED, cx);
        if unpicked {
            self.abandon_unpicked(&key, None, cx);
        } else {
            self.withdraw_prompt(&key, None, cx);
        }
        let running = self.open.as_ref().is_some_and(|o| o.running.is_some());
        if running && let Some(live) = self.live.get_mut(&key) {
            match &live.native {
                Some(native) => match live.connection.cancel(native) {
                    Ok(()) => live.stop_requested = true,
                    Err(error) => {
                        live.stop_requested = false;
                        self.notice = Some(format!("Couldn't stop the agent: {error}").into());
                    }
                },
                // No session to cancel yet: end the process, which fails the turn.
                None => {
                    live.connection.shutdown();
                    live.stop_requested = true;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn answer_permission(&mut self, option_id: Option<String>, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        let (Some(key), Some(permission)) = (&open.running, open.permission.take()) else {
            return;
        };
        if let Some(live) = self.live.get_mut(key) {
            let offered = live.mcp.offers.remove(&permission.request_id);
            let option_id = match (option_id, offered) {
                (Some(id), Some(tool)) if id == ALWAYS_ALLOW => {
                    if let Err(error) =
                        self.engine
                            .approve_tool(&live.thread_id, &live.provider, &tool)
                    {
                        self.notice = Some(format!("Couldn't keep the approval: {error}").into());
                    }
                    // Runs this call once; the agent keeps nothing of its own.
                    live.recorder
                        .as_ref()
                        .and_then(|recorder| {
                            recorder
                                .permissions()
                                .find(|pending| pending.request_id == permission.request_id)
                        })
                        .and_then(|pending| {
                            pending
                                .options
                                .iter()
                                .find(|option| option.kind == PermissionKind::AllowOnce)
                        })
                        .map(|option| option.id.clone())
                }
                (option_id, _) => option_id,
            };
            let decision = match option_id {
                Some(id) => PermissionDecision::Selected(id),
                None => PermissionDecision::Cancelled,
            };
            // The recorder keeps the request until the agent moves on; remember
            // the answer so the buttons don't come back in between.
            live.answered.insert(permission.request_id.clone());
            if let Err(error) = live
                .connection
                .respond_permission(&permission.request_id, decision)
            {
                self.notice = Some(format!("Couldn't send your answer: {error}").into());
            }
            // Another subagent may be waiting behind the one just answered.
            open.permission = live.permission();
        }
        cx.notify();
    }

    /// The running agent for the open thread and the picked provider, if any.
    pub(super) fn active_live(&self) -> Option<&Live> {
        let open = self.open.as_ref()?;
        let choice = self.agents.get(self.agent_ix)?;
        self.live.get(&live_key(&open.thread.id, choice))
    }

    /// The model the next turn runs on, as shown in the composer.
    pub(super) fn active_model(&self) -> Option<String> {
        resolve_active_model(
            self.selected_model.as_ref(),
            self.agents.get(self.agent_ix),
            self.composer_config(),
        )
    }

    /// The config the composer shows: the chat's live agent's, else the last
    /// one this provider reported anywhere.
    pub(super) fn composer_config(&self) -> Option<&SessionConfig> {
        self.active_live()
            .and_then(|live| live.session_config.as_ref())
            .or_else(|| {
                let choice = self.agents.get(self.agent_ix)?;
                self.known_configs
                    .get(&self.config_scope(choice))
                    .or_else(|| self.known_configs.get(&catalog_scope(choice)))
            })
    }

    fn config_scope(&self, choice: &AgentChoice) -> String {
        match &self.open {
            Some(open) => live_key(&open.thread.id, choice),
            None => live_key(&"no-thread", choice),
        }
    }

    /// Session configs include current options, not just a catalog: scope the
    /// cache by originating thread and account, including background probes.
    pub(super) fn remember_config(&mut self, provider: &str, config: &SessionConfig) {
        if self.known_configs.get(provider) == Some(config) {
            return;
        }
        if let Ok(json) = serde_json::to_string(config)
            && let Err(error) = self
                .engine
                .store()
                .set_setting(&model_cache_key(provider), &json)
        {
            log::warn!("saving {provider} model list: {error}");
        }
        self.known_configs
            .insert(provider.to_owned(), config.clone());
    }

    /// Makes sure the picked agent's model list is known before its first
    /// turn: from the store, else by asking the agent once in the background.
    /// Only agents whose preset has no models of its own are asked.
    pub(super) fn ensure_model_list(&mut self, cx: &mut Context<Self>) {
        if self.blocked_named_scope.is_some() {
            return;
        }
        self.load_models(self.agent_ix, cx);
    }

    /// The options the session under `key` last listed.
    pub(super) fn kept_options(&self, key: &str) -> Option<Vec<perihelion_acp::ConfigOption>> {
        let known = self.known_configs.get(key).cloned().or_else(|| {
            let raw = self.engine.store().get_setting(&model_cache_key(key));
            serde_json::from_str(&raw.ok().flatten()?).ok()
        })?;
        Some(known.config_options).filter(|options| !options.is_empty())
    }

    /// Reads the model lists kept from earlier sessions of this agent.
    pub(super) fn load_kept_models(&mut self, agent: usize) {
        let Some(choice) = self.agents.get(agent) else {
            return;
        };
        for scope in [self.config_scope(choice), catalog_scope(choice)] {
            if !self.known_configs.contains_key(&scope)
                && let Ok(Some(raw)) = self.engine.store().get_setting(&model_cache_key(&scope))
                && let Ok(config) = serde_json::from_str::<SessionConfig>(&raw)
            {
                self.known_configs.insert(scope, config);
            }
        }
    }

    /// Makes sure this agent's models are known, starting it for a moment to
    /// ask when they aren't.
    pub(super) fn load_models(&mut self, agent: usize, cx: &mut Context<Self>) {
        self.load_kept_models(agent);
        let Some(choice) = self.agents.get(agent).cloned() else {
            return;
        };
        // Restore a real chat's last options only in that chat. A probe opens
        // a fresh scratch session, so its defaults can be shared by this
        // account's chats but never by another account.
        let thread_scope = self.config_scope(&choice);
        let provider = catalog_scope(&choice);
        if self.known_configs.contains_key(&thread_scope)
            || self.known_configs.contains_key(&provider)
            || self.probing_models.contains(&provider)
        {
            return;
        }
        // Ids the user added say nothing about what the agent offers.
        let scope = choice.provider_scope();
        let custom = self.settings.custom_models_of(&scope);
        let preset_has_models = choice
            .models
            .iter()
            .any(|m| m.id != "default" && !custom.contains(&m.id));
        if preset_has_models || !choice.available || choice.needs_account || self.off_here(&choice)
        {
            return;
        }
        self.probing_models.insert(provider.clone());
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let config = cx
                .background_spawn(async move { probe_session_config(&engine, &choice) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.probing_models.remove(&provider);
                match config {
                    Some(config) => this.remember_config(&provider, &config),
                    None => log::warn!("{provider} reported no model list"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Models to offer: what the live agent reports, then the preset's list.
    pub(super) fn model_choices(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut push = |id: &str, label: &str| {
            if !out.iter().any(|(known, _)| known == id) {
                out.push((id.to_string(), label.to_string()));
            }
        };
        if let Some(config) = self.composer_config() {
            for model in &config.available_models {
                push(&model.id, &model.name);
            }
            for option in config.config_options.iter().filter(|o| is_model_option(o)) {
                for choice in &option.options {
                    push(&choice.value, &choice.name);
                }
                if !option.current_value.is_empty() {
                    push(&option.current_value, &option.current_value);
                }
            }
        }
        if let Some(choice) = self.agents.get(self.agent_ix) {
            for model in &choice.models {
                push(&model.id, &model.label);
            }
            push(&choice.model, &model_label(&choice.model));
        }
        out
    }

    /// Model suggestions for Project defaults. Use only the account catalog,
    /// never another account or this chat's live options; never start a probe.
    pub(super) fn project_models(&self, choice: &AgentChoice) -> Vec<(String, String)> {
        let scope = catalog_scope(choice);
        let stored = || {
            self.engine
                .store()
                .get_setting(&model_cache_key(&scope))
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str::<SessionConfig>(&raw).ok())
        };
        listed_models(self.known_configs.get(&scope).cloned().or_else(stored))
    }

    /// The models an agent named in a session or probe of this run, or in one
    /// [`Self::load_kept_models`] read.
    pub(super) fn known_models(&self, choice: &AgentChoice) -> Vec<(String, String)> {
        listed_models(self.known_configs.get(&catalog_scope(choice)).cloned())
    }

    /// Effort / thinking style options for the picked provider.
    pub(super) fn option_specs(&self) -> Vec<OptionSpec> {
        let mut out: Vec<OptionSpec> = Vec::new();
        let live = self.composer_config();
        for option in live
            .into_iter()
            .flat_map(|config| config.config_options.iter())
            .filter(|option| is_tuning_option(&option.id, option.category.as_deref()))
        {
            out.push(in_t3_words(OptionSpec {
                id: option.id.clone(),
                label: option.name.clone(),
                // A pick the agent doesn't offer now was not applied.
                current: self
                    .selected_options
                    .get(&option.id)
                    .filter(|value| offers(option, value))
                    .unwrap_or(&option.current_value)
                    .clone(),
                values: option
                    .options
                    .iter()
                    .map(|choice| (choice.value.clone(), choice.name.clone()))
                    .collect(),
            }));
        }
        // The preset's options only stand in until the agent reports its own:
        // their ids differ from the agent's (OpenCode: `variant` vs its
        // thinking option), so mixing both shows the same choice twice.
        if let Some(choice) = self.agents.get(self.agent_ix).filter(|_| live.is_none()) {
            for option in &choice.options {
                if out.iter().any(|spec| spec.id == option.id)
                    || !is_tuning_option(&option.id, None)
                {
                    continue;
                }
                out.push(in_t3_words(OptionSpec {
                    id: option.id.clone(),
                    label: option.label.clone(),
                    current: self
                        .selected_options
                        .get(&option.id)
                        .cloned()
                        .unwrap_or_else(|| option.default.clone()),
                    values: option
                        .values
                        .iter()
                        .map(|v| (v.clone(), v.clone()))
                        .collect(),
                }));
            }
        }
        out
    }

    /// The composer picks kept for `thread_id`: this run's, else the stored ones.
    pub(super) fn saved_chat_pick(&self, thread_id: &ThreadId) -> Option<ChatModelChoice> {
        self.thread_models.get(thread_id).cloned().or_else(|| {
            let raw = self.engine.store().get_setting(&chat_pick_key(thread_id));
            decode_chat_pick(&raw.ok()??)
        })
    }

    /// Keeps the open chat's agent, model and options for that chat alone,
    /// in memory and in the store, so other chats keep their own.
    pub(super) fn save_chat_pick(&mut self) {
        let Some(thread_id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let choice = self.composer_pick();
        self.keep_chat_pick(thread_id, choice);
    }

    /// Keeps `choice` as `thread_id`'s pick, in memory and in the store.
    pub(super) fn keep_chat_pick(&mut self, thread_id: ThreadId, choice: ChatModelChoice) {
        if let Err(error) = self
            .engine
            .store()
            .set_setting(&chat_pick_key(&thread_id), &encode_chat_pick(&choice))
        {
            log::warn!("saving the chat's model pick: {error}");
        }
        self.thread_models.insert(thread_id, choice);
    }

    pub(super) fn select_agent(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.agents.get(ix).is_none() {
            return;
        }
        let was_blocked = self.blocked_named_scope.take().is_some();
        if was_blocked || ix != self.agent_ix {
            // Model ids and option values belong to one provider.
            self.agent_ix = ix;
            self.selected_model = None;
            self.selected_options.clear();
            self.ensure_model_list(cx);
            if !self.carry_pick() {
                self.drop_resume();
                self.save_chat_pick();
            }
        }
        cx.notify();
    }

    /// Keeps the agent and model the user just picked as the defaults for new
    /// chats, so the pick survives a restart.
    pub(super) fn remember_pick(&mut self) {
        // Don't turn one project's picked model into another project's default.
        if self.open.as_ref().is_some_and(|open| {
            self.engine
                .project_defaults(&open.project.id)
                .map_or(true, |d| d.chat.is_some())
                || self
                    .engine
                    .new_chat_project_default(&open.thread.id)
                    .map_or(true, |d| d.is_some())
        }) {
            return;
        }
        let Some(agent) = self.agents.get(self.agent_ix) else {
            return;
        };
        // The scope stays the same whether the menu lists one account or several.
        let (provider, model) = (Some(agent.provider_scope()), self.selected_model.clone());
        self.settings.default_provider_id = provider.clone();
        self.settings.default_model_id = model.clone();
        if let Err(error) = self.engine.update_settings(|settings| {
            settings.default_provider_id = provider;
            settings.default_model_id = model;
        }) {
            self.fail("Couldn't save the setting", error);
        }
    }

    pub(super) fn select_model(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.holding_send() && self.active_model().as_ref() != Some(&id) {
            self.drop_resume();
        }
        self.selected_model = Some(id.clone());
        if self.carry_pick() {
            cx.notify();
            return;
        }
        self.save_chat_pick();
        if self.record_pick(Pick::Model(id.clone())) {
            cx.notify();
            return;
        }
        let result = self.active_live().and_then(|live| {
            let native = live.native.as_ref()?;
            let option = live
                .session_config
                .as_ref()
                .and_then(|config| config.config_options.iter().find(|o| is_model_option(o)))
                .map(|option| option.id.clone());
            Some(match option {
                Some(option) => live.connection.set_config_option(native, option, &id),
                None => live.connection.set_model(native, &id),
            })
        });
        // The pick still applies to the next session when the live one refuses.
        if let Some(Err(error)) = result {
            self.fail("The agent couldn't switch model now", error);
        }
        cx.notify();
    }

    pub(super) fn select_option(&mut self, id: String, value: String, cx: &mut Context<Self>) {
        self.selected_options.insert(id.clone(), value.clone());
        if self.carry_pick() {
            cx.notify();
            return;
        }
        if self.record_pick(Pick::Option(id.clone(), value.clone())) {
            self.save_chat_pick();
            cx.notify();
            return;
        }
        let result = self.active_live().and_then(|live| {
            let native = live.native.as_ref()?;
            Some(live.connection.set_config_option(native, &id, &value))
        });
        if let Some(Err(error)) = result {
            self.fail("The agent couldn't change that option now", error);
        }
        self.save_chat_pick();
        cx.notify();
    }

    pub(in crate::workspace) fn set_runtime_mode(
        &mut self,
        mode: RuntimeMode,
        cx: &mut Context<Self>,
    ) {
        // The sent chat keeps its mode: this pick is the next draft's.
        if self.holding_send() {
            self.carried_mode = Some(mode);
            self.runtime_mode = mode;
            cx.notify();
            return;
        }
        // Saved first: what runs answers from the saved mode, so the selector
        // must not show another.
        if let Some(open) = &self.open
            && let Err(error) = self.engine.set_chat_runtime_mode(&open.thread.id, mode)
        {
            self.fail("Couldn't save the chat's permissions", error);
            cx.notify();
            return;
        }
        self.runtime_mode = mode;
        self.push_mode_to_live();
        cx.notify();
    }

    pub(super) fn set_interaction_mode(&mut self, mode: InteractionMode, cx: &mut Context<Self>) {
        self.interaction_mode = mode;
        // The reply in progress moves with the switch, see `push_mode_to_live`.
        let holding = self.holding_send();
        if let Some(open) = self
            .open
            .as_ref()
            .filter(|open| !holding && open.running.is_some())
            && let Err(error) = self
                .engine
                .record_chat_interaction(&open.thread.id, mode, true)
        {
            self.fail("Couldn't save the chat's mode", error);
        }
        if mode != InteractionMode::Plan
            && !holding
            && let Some(key) = self.open.as_ref().and_then(|o| o.running.clone())
        {
            self.drop_held_command(&key, plan_hold::TURNED_OFF, cx);
        }
        self.persist_modes();
        self.push_mode_to_live();
        cx.notify();
    }

    pub(super) fn persist_modes(&mut self) {
        let interaction = self.interaction_mode;
        self.settings.interaction_mode = interaction;
        if let Err(error) = self.engine.update_settings(|settings| {
            settings.interaction_mode = interaction;
        }) {
            self.fail("Couldn't save the setting", error);
        }
    }

    /// Gives the open chat the modes the composer shows, and asks its agent to
    /// switch to them.
    pub(super) fn push_mode_to_live(&mut self) {
        // The composer already belongs to the next draft.
        if self.holding_send() {
            return;
        }
        let Some(open) = &self.open else { return };
        if let Some(run) = self.last_runs.get_mut(&open.thread.id) {
            run.interaction = self.interaction_mode;
        }
        let picked = self.agents.get(self.agent_ix);
        let Some(key) = open
            .running
            .clone()
            .or_else(|| picked.map(|choice| live_key(&open.thread.id, choice)))
        else {
            return;
        };
        let Some(live) = self.live.get_mut(&key) else {
            return;
        };
        live.mode.interaction = self.interaction_mode;
        if live.recorder.is_some() && plan_hold::acts_unasked(live, self.runtime_mode) {
            self.notice = Some(
                "This reply keeps Full access until it ends or you stop it. The new mode applies \
                 from the next message."
                    .into(),
            );
        }
        let (Some(native), Some(config)) = (live.native.clone(), &live.session_config) else {
            return;
        };
        if let Some(mode) = mode_switch(
            &live.provider,
            self.runtime_mode,
            self.interaction_mode,
            config,
        ) {
            // Muse fixes a session's permissions for the reply that runs.
            if live.recorder.is_some() && live.provider == "muse" {
                self.notice = Some(
                    "This reply keeps its mode until it ends or you stop it. The new mode applies \
                     from the next message."
                        .into(),
                );
            }
            if let Err(error) = request_mode(live, &native, mode) {
                self.fail("The agent couldn't switch mode now", error);
            }
        }
    }

    /// Clears the composer and carries out a slash command.
    pub(super) fn run_slash(
        &mut self,
        command: SlashCommand,
        args: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sends = match command {
            SlashCommand::Goal
            | SlashCommand::Spec
            | SlashCommand::Tour
            | SlashCommand::Multitask => true,
            SlashCommand::Plan | SlashCommand::Default => !args.trim().is_empty(),
            _ => false,
        };
        if sends && self.dictation_refuses_prompt(cx) {
            return;
        }
        self.suggestion_menu.dismissed = None;
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        match command {
            SlashCommand::Plan | SlashCommand::Default => {
                let mode = if command == SlashCommand::Plan {
                    InteractionMode::Plan
                } else {
                    InteractionMode::Default
                };
                self.set_interaction_mode(mode, cx);
                // `/plan fix the login bug` switches, then sends the rest.
                if !args.trim().is_empty() && self.open.is_some() {
                    let message = args.trim().to_string();
                    self.composer
                        .update(cx, |state, cx| state.set_value(message, window, cx));
                    self.send(window, cx);
                }
            }
            SlashCommand::Review => self.open_review(window, cx),
            SlashCommand::Goal => self.start_goal(args, window, cx),
            SlashCommand::Spec => self.run_spec(args, window, cx),
            SlashCommand::Tour => {
                if self.open.is_some() {
                    let prompt = perihelion_engine::tour_prompt(args);
                    self.composer
                        .update(cx, |state, cx| state.set_value(prompt, window, cx));
                    self.send(window, cx);
                } else {
                    self.notice = Some("Open a chat to tour its changes.".into());
                }
            }
            SlashCommand::CrossReview => self.cross_review(args, window, cx),
            SlashCommand::Import => match self.open.as_ref().map(|o| o.thread.project_id.clone()) {
                Some(project_id) => self.start_import(&project_id, args, window, cx),
                None => {
                    self.notice =
                        Some("Open a chat in the project to import sessions into.".into());
                }
            },
            SlashCommand::Memory => {
                if self.open.is_some() {
                    self.panel = Panel::Memory;
                    self.refresh_side_data(cx);
                }
            }
            SlashCommand::Remember => {
                let note = args.trim();
                if note.is_empty() {
                    if self.open.is_some() {
                        self.panel = Panel::Memory;
                        self.refresh_side_data(cx);
                        self.memory_text
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                } else {
                    // The memory outlives the chips.
                    let written = cite::written_out(note, &self.attached_references);
                    let cites = self.take_cites(note);
                    self.save_memory(
                        written,
                        Some((format!("/remember {note}"), cites)),
                        false,
                        window,
                        cx,
                    );
                }
            }
            SlashCommand::Explorer => self.toggle_file_explorer(window, cx),
            SlashCommand::Terminal => self.toggle_terminal(window, cx),
            SlashCommand::Settings => self.open_settings(window, cx),
            SlashCommand::UsageLimits => self.show_usage_limits(window, cx),
            SlashCommand::Fork => self.fork(window, cx),
            SlashCommand::Push => self.push_branch(cx),
            SlashCommand::New => self.new_chat(window, cx),
            SlashCommand::Delegate => self.toggle_delegate_bar(window, cx),
            SlashCommand::Compare => self.open_compare_bar(args, window, cx),
            SlashCommand::Clear => self.arm_fresh_session(cx),
            SlashCommand::Rename => {
                if let Some(open) = &self.open {
                    let id = open.thread.id.clone();
                    self.start_rename(id, true, window, cx);
                }
            }
            SlashCommand::Export => self.export_thread(cx),
            SlashCommand::Model => self.slash_model(args, cx),
            SlashCommand::Agent => self.slash_agent(args, cx),
            SlashCommand::Btw => self.slash_btw(args, window, cx),
            SlashCommand::Multitask => self.slash_multitask(args, window, cx),
            SlashCommand::Ship => self.slash_ship(args, window, cx),
            SlashCommand::Update => self.update_from_base(window, cx),
            SlashCommand::Continue => self.slash_continue(window, cx),
        }
        cx.notify();
    }

    /// Writes the open thread as Markdown to `~/Downloads` and says where.
    fn export_thread(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            self.notice = Some("Open a chat to export it.".into());
            return;
        };
        let markdown = export_thread_markdown(&open.thread.title, &open.items);
        let slug = export_slug(&open.thread.title);
        let dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("Downloads");
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(&dir)?;
                    let mut n = 1usize;
                    loop {
                        let name = if n == 1 {
                            format!("perihelion-{slug}.md")
                        } else {
                            format!("perihelion-{slug}-{n}.md")
                        };
                        let candidate = dir.join(name);
                        match std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&candidate)
                        {
                            Ok(mut file) => {
                                use std::io::Write as _;
                                file.write_all(markdown.as_bytes())?;
                                return Ok::<PathBuf, std::io::Error>(candidate);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                n += 1;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(path) => this.notice = Some(format!("Saved {}", path.display()).into()),
                    Err(error) => this.fail("Couldn't export the thread", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `/model`: opens the picker, or switches to the model `query` names.
    fn slash_model(&mut self, query: &str, cx: &mut Context<Self>) {
        let choices = self.model_choices();
        if query.is_empty() {
            self.open_model_menu(cx);
        } else if let Some(id) = pick_by_name(&choices, query) {
            self.select_model(id, cx);
            self.remember_pick();
        } else {
            self.notice =
                Some(format!("No model matches \"{query}\". Type /model to see them.").into());
        }
    }

    /// `/agent`: lists the providers, or switches to the one `query` names.
    fn slash_agent(&mut self, query: &str, cx: &mut Context<Self>) {
        let choices: Vec<(String, String)> = self
            .agents
            .iter()
            .filter(|agent| agent.available && !self.off_here(agent))
            .map(|agent| (agent.id.clone(), agent.label.to_string()))
            .collect();
        if query.is_empty() {
            let names: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
            self.notice = Some(
                format!(
                    "Available agents: {}. Switch with /agent <name>.",
                    names.join(", ")
                )
                .into(),
            );
        } else if let Some(id) = pick_by_name(&choices, query)
            && let Some(ix) = self.agents.iter().position(|agent| agent.id == id)
        {
            self.select_agent(ix, cx);
            self.remember_pick();
        } else {
            self.notice =
                Some(format!("No agent matches \"{query}\". Type /agent to list them.").into());
        }
    }

    /// Asks for files to attach to the next message.
    pub(super) fn attach_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let origin = open.thread.id.clone();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            // Elsewhere a folder chooser can't also pick files.
            directories: cfg!(target_os = "macos"),
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            // A picker can finish after switching chats or deleting its origin.
            let _ = this.update(cx, |this, cx| {
                this.attach_to_draft(&origin, &paths, &workdir, false, cx)
            });
        })
        .detach();
    }

    /// Stars or unstars a model in the model picker.
    pub(super) fn toggle_favorite_model(&mut self, key: &str, cx: &mut Context<Self>) {
        match self.engine.toggle_favorite_model(key) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't save the favorite", error),
        }
        cx.notify();
    }
}

/// Key of a running agent in `Workspace::live`: `<thread id>:<agent id>`, plus
/// `@<account id>` when the agent runs on a Perihelion account, so switching the
/// provider's account never reuses a connection signed in to the previous one.
pub(super) fn live_key(thread_id: &impl std::fmt::Display, choice: &AgentChoice) -> String {
    format!("{thread_id}:{}", choice.provider_scope())
}

/// A scratch probe's default catalog, never the current options of a real chat.
pub(super) fn catalog_scope(choice: &AgentChoice) -> String {
    format!("catalog:{}", choice.provider_scope())
}

/// The models last reported for the instance `scope`, from the store.
pub(crate) fn kept_models(engine: &Engine, scope: &str) -> Vec<(String, String)> {
    let key = model_cache_key(&format!("catalog:{scope}"));
    let stored = engine.store().get_setting(&key).ok().flatten();
    listed_models(stored.and_then(|raw| serde_json::from_str::<SessionConfig>(&raw).ok()))
}

/// Store key for the model options reported by one origin.
fn model_cache_key(provider: &str) -> String {
    format!("model_cache_v2:{provider}")
}

/// Starts `choice` in a scratch folder, opens a session, and returns the
/// models and options it reports, then stops it. `None` after 30 seconds.
/// Blocks, so call it off the UI thread.
fn probe_session_config(engine: &Engine, choice: &AgentChoice) -> Option<SessionConfig> {
    let dir = std::env::temp_dir();
    let (connection, events) = engine.connect(choice, &dir).ok()?;
    let found = connection.new_session(dir).ok().and_then(|()| {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            match events.try_recv() {
                Ok(AgentEvent::SessionConfig { config, .. }) => return Some(config),
                // The session is up and no config came first: there is none.
                Ok(AgentEvent::SessionStarted { .. }) => return None,
                Ok(_) => {}
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(async_channel::TryRecvError::Closed) => return None,
            }
        }
        None
    });
    connection.shutdown();
    found
}

/// Store key for one chat's composer picks.
pub(super) fn chat_pick_key(thread_id: &ThreadId) -> String {
    format!("chat_model:{thread_id}")
}

fn encode_chat_pick(choice: &ChatModelChoice) -> String {
    serde_json::json!({
        "agent_id": choice.agent_id,
        "model": choice.model,
        "options": choice.options,
    })
    .to_string()
}

/// `None` for anything unreadable: the chat then falls back to its session.
fn decode_chat_pick(raw: &str) -> Option<ChatModelChoice> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    Some(ChatModelChoice {
        agent_id: value.get("agent_id")?.as_str()?.to_owned(),
        model: value
            .get("model")
            .and_then(|model| model.as_str())
            .map(str::to_owned),
        options: value
            .get("options")
            .and_then(|options| options.as_object())
            .map(|options| {
                options
                    .iter()
                    .filter_map(|(id, v)| Some((id.clone(), v.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod chat_pick_tests {
    use super::*;

    #[test]
    fn chat_picks_round_trip_and_reject_garbage() {
        let choice = ChatModelChoice {
            agent_id: "opencode".into(),
            model: Some("opencode/hy4-flash-free".into()),
            options: HashMap::from([("effort".to_owned(), "high".to_owned())]),
        };
        let back = decode_chat_pick(&encode_chat_pick(&choice)).unwrap();
        assert_eq!(back.agent_id, "opencode");
        assert_eq!(back.model.as_deref(), Some("opencode/hy4-flash-free"));
        assert_eq!(back.options.get("effort").map(String::as_str), Some("high"));
        let no_model = ChatModelChoice {
            model: None,
            ..choice
        };
        assert_eq!(
            decode_chat_pick(&encode_chat_pick(&no_model))
                .unwrap()
                .model,
            None
        );
        assert!(decode_chat_pick("{oops").is_none());
        assert!(decode_chat_pick("{}").is_none());
    }
}
