//! The side chat (`/btw`, Cmd+;): a quick question about the open thread,
//! answered in a panel beside the chat by a separate, read-only agent process
//! while the thread's own agent keeps working. Nothing said there is stored
//! or added to the thread; closing the panel's chat ends that process.

use super::*;
use perihelion_core::ReplyContext;
use perihelion_engine::{SideGate, side_chat_gate};

/// One line of the side chat.
pub(super) enum SideEntry {
    /// What the user asked.
    Question(String),
    /// The side agent's answer, streamed.
    Answer(String),
    /// A tool call, a turned-down request or an error, shown small.
    Note(String),
}

/// The last message of `items`, which a side chat without a quoted passage is opened from.
fn last_message(items: &[Item]) -> Option<ItemId> {
    (items.iter().rev())
        .find(|item| ReplyContext::can_reply_to(item))
        .map(|item| item.id.clone())
}

/// The side chat about one thread.
pub(super) struct SideChat {
    /// The agent answering, as the panel names it.
    agent_label: String,
    // Only the new named Codex/Claude workflow carries this binding.
    supported: Option<AgentChoice>,
    profile_use: Option<perihelion_engine::ProviderProfileUse>,
    /// The side agent; `None` until it starts and after it exits.
    connection: Option<AgentConnection>,
    /// Tells this process's events from an earlier one's.
    generation: u64,
    /// The side agent's session, once started.
    native: Option<String>,
    /// The prompt to send as soon as the session is confirmed read-only.
    pending: Option<String>,
    /// The agent's provider and the modes its session reported.
    provider: String,
    config: Option<SessionConfig>,
    /// The read-only mode was asked for and not confirmed yet.
    switching: bool,
    /// The agent turned the switch down.
    mode_failed: bool,
    /// What each tool call is about, for permission rules.
    subjects: HashMap<String, perihelion_engine::RequestSubject>,
    /// The folder the side agent works in.
    workdir: PathBuf,
    /// A question is being answered.
    busy: bool,
    entries: Vec<SideEntry>,
    tool_kinds: HashMap<String, ToolKind>,
    /// Model the side chat was started with (`None`: the agent's own).
    model: Option<String>,
    scroll: ScrollHandle,
    /// What the side agent asks, the oldest first.
    cards: Vec<asking::Card>,
}

impl SideChat {
    fn new(agent_label: String) -> SideChat {
        SideChat {
            agent_label,
            supported: None,
            profile_use: None,
            connection: None,
            generation: 0,
            native: None,
            pending: None,
            provider: String::new(),
            config: None,
            switching: false,
            mode_failed: false,
            subjects: HashMap::new(),
            workdir: PathBuf::new(),
            busy: false,
            entries: Vec::new(),
            tool_kinds: HashMap::new(),
            model: None,
            scroll: ScrollHandle::new(),
            cards: Vec::new(),
        }
    }

    /// One whose question is being answered.
    #[cfg(test)]
    pub(super) fn asking() -> SideChat {
        let mut chat = SideChat::new(String::new());
        chat.busy = true;
        chat
    }

    pub(super) fn pid(&self) -> Option<u32> {
        self.connection.as_ref().map(AgentConnection::pid)
    }

    /// A question is being answered.
    pub(super) fn busy(&self) -> bool {
        self.busy
    }

    fn note(&mut self, text: impl Into<String>) {
        self.entries.push(SideEntry::Note(text.into()));
    }

    /// Sends the waiting question once the session is confirmed read-only,
    /// asking for that mode first. It is never sent otherwise.
    fn send_pending(&mut self) {
        let (Some(connection), Some(native)) = (self.connection.clone(), self.native.clone())
        else {
            return;
        };
        if self.pending.is_none() {
            return;
        }
        match side_chat_gate(&self.provider, self.config.as_ref()) {
            SideGate::Send => {
                if let Some(prompt) = self.pending.take()
                    && let Err(error) = connection.prompt(&native, &prompt)
                {
                    self.busy = false;
                    self.note(format!("Couldn't reach the side agent: {error}"));
                }
                return;
            }
            SideGate::Switch(mode) if !self.mode_failed => {
                if self.switching || connection.set_mode(&native, mode).is_ok() {
                    self.switching = true;
                    return;
                }
            }
            _ => {}
        }
        self.pending = None;
        self.busy = false;
        self.note(format!(
            "Not sent: {} could not be put in a read-only mode.",
            self.agent_label
        ));
    }

    /// The answer to a permission request. A deny rule beats the read-only
    /// kinds, and says so.
    fn decide(
        &self,
        rules: &str,
        tool_call_id: &str,
        options: &[PermissionOption],
    ) -> (PermissionDecision, Option<String>) {
        let (rules, _) = parse_permission_rules(rules);
        let denied = self
            .subjects
            .get(tool_call_id)
            .and_then(|subject| decide_permission(&rules, subject))
            .filter(|hit| hit.action == RuleAction::Deny);
        let kind = self.tool_kinds.get(tool_call_id).copied();
        let decision =
            perihelion_engine::side_chat_permission(kind.filter(|_| denied.is_none()), options);
        let said = denied.map(|hit| {
            format!(
                "Refused \"{}\" because of your rule \"{}\".",
                hit.subject, hit.rule
            )
        });
        (decision, said)
    }
}

type SideStart = (
    String,
    AgentConnection,
    async_channel::Receiver<AgentEvent>,
    Option<perihelion_engine::ProviderProfileUse>,
);

impl Workspace {
    /// Shows or hides the side chat of the open thread. Hiding keeps the
    /// conversation; the panel's close button ends it.
    pub(super) fn toggle_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_surface(Surface::SideChat, window, cx);
    }

    /// `/btw` with a question asks it; `/btw` alone opens the side chat.
    pub(super) fn slash_btw(
        &mut self,
        question: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.is_none() {
            return;
        }
        self.open_surface(Surface::SideChat, window, cx);
        let question = question.trim();
        if question.is_empty() {
            return;
        }
        let asked = cite::written_out(question, &self.attached_references);
        if self.ask_side_question(asked, cx) {
            self.take_cites(question);
        } else {
            // What was typed stays for another try. Not in the side chat's own
            // input: that has one line and would join the question's lines.
            self.composer.update(cx, |state, cx| {
                state.set_value(format!("/btw {question}"), window, cx)
            });
        }
    }

    /// Enter or the Ask button in the side chat's input.
    pub(super) fn ask_from_side_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.side_chat_input.read(cx).value().trim().to_string();
        let thread = self.open.as_ref().map(|open| open.thread.id.clone());
        let quote = thread
            .as_ref()
            .and_then(|thread| self.side_quotes.get(thread))
            .map(|quote| super::side_actions::block_quote(quote));
        let question = match quote {
            Some(quote) => format!("{quote}\n\n{typed}").trim_end().to_string(),
            None => typed,
        };
        if question.is_empty() {
            return;
        }
        if self.ask_side_question(question, cx) {
            if let Some(thread) = thread {
                self.side_quotes.remove(&thread);
            }
            self.side_chat_input
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    /// Whether the open thread's side chat is answering a question.
    pub(super) fn side_chat_busy(&self) -> bool {
        self.open
            .as_ref()
            .and_then(|open| self.side_chats.get(&open.thread.id))
            .is_some_and(|chat| chat.busy)
    }

    /// Asks `question` in the open thread's side chat, starting the side agent
    /// with the thread's context when it isn't running. Returns whether the
    /// question went out.
    pub(super) fn ask_side_question(&mut self, question: String, cx: &mut Context<Self>) -> bool {
        if self.open.is_none() || self.refuses_long_text(&question, cx) {
            return false;
        }
        let Some(open) = &self.open else { return false };
        if self.blocked_named_scope.is_some() || !self.active_project_default_is_available() {
            self.notice = Some("This chat’s named account is disconnected. Choose an account before asking a side question.".into());
            cx.notify();
            return false;
        }
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        let last = last_message(&open.items);
        if self.side_chat_busy() {
            self.notice = Some("The side chat is still answering. Ask again after that.".into());
            cx.notify();
            return false;
        }
        if self.held_by_cleanup(&workdir, cx) {
            return false;
        }
        // Opened by `/btw` or the panel: from where the thread stood then.
        if !self.side_chats.contains_key(&thread_id)
            && let Some(last) = last
        {
            self.side_sources.entry(thread_id.clone()).or_insert(last);
        }

        let supported = self
            .side_chats
            .get(&thread_id)
            .and_then(|c| c.supported.clone());
        if let Some(bound) = &supported
            && !self
                .agents
                .iter()
                .any(|c| c.provider_scope() == bound.provider_scope() && c.launch == bound.launch)
        {
            self.notice = Some(
                "This side chat’s named account changed or disconnected. No question was sent."
                    .into(),
            );
            cx.notify();
            return false;
        }

        // Also for a side agent that already runs: the project may have turned
        // its provider off since.
        let running = (self.side_chats.get(&thread_id))
            .filter(|chat| chat.connection.is_some())
            .and_then(|chat| self.agents.iter().find(|a| a.provider == chat.provider));
        if let Some(choice) = supported
            .as_ref()
            .or(running)
            .or_else(|| self.agents.get(self.agent_ix))
            && let Err(error) = self.engine.check_agent_on(&thread_id, choice)
        {
            self.notice = Some(error.to_string().into());
            cx.notify();
            return false;
        }

        // A running side agent answers follow-ups in the same session.
        if let Some(chat) = self.side_chats.get_mut(&thread_id)
            && chat.connection.is_some()
            && chat.native.is_some()
        {
            if let Some(bound) = supported.clone() {
                let engine = self.engine.clone();
                let Some(connection) = chat.connection.clone() else {
                    return false;
                };
                let generation = chat.generation;
                chat.busy = true;
                cx.spawn(async move |this, cx| {
                    let picked = bound.clone();
                    let result = cx.background_spawn(async move { engine.preflight_supported_prompt(&picked) }).await;
                    let _ = this.update(cx, |this, cx| {
                        let current = this.agents.iter().any(|a| a.provider_scope() == bound.provider_scope() && a.launch == bound.launch);
                        let Some(chat) = this.side_chats.get_mut(&thread_id)
                            .filter(|c| c.generation == generation && c.connection.is_some()) else { return };
                        if current && let Ok(Some(lease)) = result {
                            chat.profile_use = Some(lease);
                            chat.entries.push(SideEntry::Question(question.clone()));
                            chat.pending = Some(question);
                            chat.send_pending();
                            if !chat.busy {
                                chat.profile_use = None;
                            }
                        } else {
                            connection.shutdown();
                            chat.connection = None;
                            chat.native = None;
                            chat.busy = false;
                            chat.note("The side chat’s named account is unavailable. No question was sent.");
                        }
                        chat.scroll.scroll_to_bottom();
                        cx.notify();
                    });
                }).detach();
                cx.notify();
                return true;
            }
            chat.entries.push(SideEntry::Question(question.clone()));
            chat.busy = true;
            chat.pending = Some(question);
            chat.send_pending();
            chat.scroll.scroll_to_bottom();
            cx.notify();
            return true;
        }

        let Some(choice) = supported.or_else(|| self.agents.get(self.agent_ix).cloned()) else {
            return false;
        };
        if !choice.enabled {
            self.notice = Some(perihelion_engine::disabled_message(&choice.label).into());
            cx.notify();
            return false;
        }
        if !choice.available || choice.needs_account {
            self.notice = Some(
                format!(
                    "{} can't answer side questions until it's set up. Pick another agent.",
                    choice.label
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        let model = self.selected_model.clone();
        let choice = choice.with_model(model.clone().unwrap_or_else(|| choice.model.clone()));
        let supported = (choice.account_id().is_some()
            && perihelion_engine::supported_named_provider(&choice.provider))
        .then(|| choice.clone());
        let start_generation = supported.as_ref().map(|_| {
            self.generation += 1;
            self.generation
        });
        let chat = self
            .side_chats
            .entry(thread_id.clone())
            .or_insert_with(|| SideChat::new(choice.label.clone()));
        chat.agent_label = choice.label.clone();
        chat.supported = supported;
        if let Some(generation) = start_generation {
            chat.generation = generation;
        }
        chat.model = model;
        chat.provider = choice.provider.clone();
        chat.workdir = workdir.clone();
        chat.entries.push(SideEntry::Question(question.clone()));
        chat.busy = true;
        chat.scroll.scroll_to_bottom();
        cx.notify();

        let engine = self.engine.clone();
        let planned = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let lease = engine.preflight_supported_prompt(&choice)?;
                    // The thread as it is now, the running turn included.
                    let prompt = engine.side_chat_prompt(&planned, &question)?;
                    let (connection, events) =
                        engine.connect_side_chat(&planned, &choice, &workdir)?;
                    connection.new_session(workdir)?;
                    Ok::<_, perihelion_engine::Error>((prompt, connection, events, lease))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.side_agent_started(thread_id, start_generation, outcome, cx)
            });
        })
        .detach();
        true
    }

    fn side_agent_started(
        &mut self,
        thread_id: ThreadId,
        expected: Option<u64>,
        outcome: perihelion_engine::Result<SideStart>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self
            .side_chats
            .get_mut(&thread_id)
            .filter(|c| expected.is_none_or(|g| c.generation == g))
        else {
            // Closed while the agent was starting.
            if let Ok((_, connection, _, _)) = outcome {
                connection.shutdown();
            }
            return;
        };
        match outcome {
            Ok((prompt, connection, events, lease)) => {
                let generation = expected.unwrap_or_else(|| {
                    self.generation += 1;
                    self.generation
                });
                chat.profile_use = lease;
                chat.connection = Some(connection);
                chat.generation = generation;
                chat.native = None;
                chat.pending = Some(prompt);
                chat.config = None;
                chat.switching = false;
                chat.mode_failed = false;
                chat.subjects.clear();
                chat.tool_kinds.clear();
                cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        let thread_id = thread_id.clone();
                        let alive = this
                            .update(cx, |this, cx| {
                                this.on_side_event(&thread_id, generation, event, cx)
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                chat.busy = false;
                chat.note(format!("Couldn't start the side chat: {error}"));
            }
        }
        cx.notify();
    }

    fn on_side_event(
        &mut self,
        thread_id: &ThreadId,
        generation: u64,
        event: AgentEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self
            .side_chats
            .get_mut(thread_id)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        let Some(connection) = chat.connection.clone() else {
            return;
        };
        match event {
            AgentEvent::Question {
                request_id,
                session_id,
                message,
                elicitation,
            } => {
                let question = perihelion_engine::PendingQuestion {
                    request_id,
                    session_id,
                    message,
                    elicitation: *elicitation,
                };
                let asker = asking::Asker::Side(thread_id.clone());
                let card = self.new_card(asker, thread_id, question, cx);
                if let Some(chat) = self.side_chats.get_mut(thread_id) {
                    chat.cards.push(card);
                }
                return cx.notify();
            }
            AgentEvent::QuestionCompleted { request_id } => {
                let asker = asking::Asker::Side(thread_id.clone());
                return self.link_completed(&asker, &request_id, cx);
            }
            AgentEvent::QuestionWithdrawn { request_id } => {
                let (gone, kept) = std::mem::take(&mut chat.cards)
                    .into_iter()
                    .partition::<Vec<_>, _>(|card| card.request == request_id);
                chat.cards = kept;
                self.keep_drafts(thread_id, &gone, cx);
                return cx.notify();
            }
            AgentEvent::SessionConfig { session_id, config } => {
                chat.config = Some(config.clone());
                if let Some(model) = chat.model.as_deref().filter(|model| *model != "default")
                    && let Some(option) = config.config_options.iter().find(|o| is_model_option(o))
                    && option.current_value != model
                {
                    let _ = connection.set_config_option(&session_id, &option.id, model);
                }
            }
            AgentEvent::SessionStarted { .. }
                if chat.supported.as_ref().is_some_and(|bound| {
                    chat.profile_use.is_none()
                        || !self.agents.iter().any(|a| {
                            a.provider_scope() == bound.provider_scope() && a.launch == bound.launch
                        })
                }) =>
            {
                chat.pending = None;
                chat.busy = false;
                chat.connection = None;
                chat.native = None;
                chat.generation = chat.generation.wrapping_add(1);
                chat.note("The side chat’s named account is unavailable. No question was sent.");
                connection.shutdown();
            }
            AgentEvent::SessionStarted { session_id } => {
                chat.native = Some(session_id);
                chat.send_pending();
            }
            AgentEvent::ConfigOptionsUpdated { config_options, .. } => {
                let config = chat.config.get_or_insert_default();
                config.config_options = config_options;
                config.adopt_mode_option();
            }
            AgentEvent::ModeUpdated { mode_id, .. } => {
                if let Some(config) = &mut chat.config {
                    config.current_mode_id = Some(mode_id);
                }
                // Another mode than the one asked for: the answer is still due.
                if side_chat_gate(&chat.provider, chat.config.as_ref()) == SideGate::Send {
                    chat.switching = false;
                    chat.send_pending();
                }
            }
            AgentEvent::Error { message } if turn::is_mode_failure(&message) => {
                chat.mode_failed = true;
                chat.note(message);
                chat.send_pending();
            }
            AgentEvent::ToolPaths {
                tool_call_id,
                kind,
                commands,
                named,
                ..
            } => {
                chat.subjects.entry(tool_call_id).or_default().add(
                    kind,
                    &commands,
                    &named,
                    &chat.workdir,
                );
            }
            AgentEvent::MessageChunk { text, .. } => match chat.entries.last_mut() {
                Some(SideEntry::Answer(answer)) => answer.push_str(&text),
                _ => chat.entries.push(SideEntry::Answer(text)),
            },
            AgentEvent::ToolCall {
                tool_call_id,
                title,
                kind,
                ..
            } => {
                chat.tool_kinds.insert(tool_call_id, kind);
                if !title.trim().is_empty() {
                    chat.note(title);
                }
            }
            AgentEvent::PermissionRequest {
                request_id,
                tool_call_id,
                title,
                options,
                ..
            } => {
                let (decision, ruled) =
                    chat.decide(&self.settings.permission_rules, &tool_call_id, &options);
                let kind = chat.tool_kinds.get(&tool_call_id).copied();
                if let Some(said) = ruled {
                    chat.note(said);
                } else if !perihelion_engine::side_chat_allows(kind) {
                    chat.note(format!("Turned down (side chat is read-only): {title}"));
                }
                let _ = connection.respond_permission(&request_id, decision);
            }
            AgentEvent::PromptFinished { .. } => chat.busy = false,
            AgentEvent::Error { message } => {
                if chat.pending.take().is_some() || chat.busy {
                    chat.busy = false;
                }
                chat.note(message);
            }
            AgentEvent::AuthRequired { .. } => {
                let mut gone = Vec::new();
                if chat.supported.is_some() {
                    // Nothing can answer a card once the agent is gone.
                    gone = std::mem::take(&mut chat.cards);
                    chat.pending = None;
                    chat.connection = None;
                    chat.native = None;
                    chat.generation = chat.generation.wrapping_add(1);
                    connection.shutdown();
                }
                chat.busy = false;
                chat.note(format!(
                    "{} needs you to sign in. Send a message in the chat first.",
                    chat.agent_label
                ));
                chat.profile_use = None;
                chat.scroll.scroll_to_bottom();
                self.keep_drafts(thread_id, &gone, cx);
                return cx.notify();
            }
            AgentEvent::Exited { .. } => {
                chat.cards.clear();
                if chat.busy {
                    chat.note("The side agent stopped. Ask again to restart it.");
                }
                chat.busy = false;
                chat.connection = None;
                chat.native = None;
                chat.pending = None;
            }
            _ => return,
        }
        if !chat.busy {
            chat.profile_use = None;
        }
        chat.scroll.scroll_to_bottom();
        cx.notify();
    }

    pub(super) fn side_connection(&self, thread: &ThreadId) -> Option<AgentConnection> {
        self.side_chats.get(thread)?.connection.clone()
    }

    pub(super) fn side_cards(&self, thread: &ThreadId) -> &[asking::Card] {
        self.side_chats
            .get(thread)
            .map(|chat| chat.cards.as_slice())
            .unwrap_or_default()
    }

    /// The side agent's question has its answer; the panel says which way.
    pub(super) fn close_side_question(&mut self, thread: &ThreadId, request: &str, note: &str) {
        if let Some(chat) = self.side_chats.get_mut(thread) {
            chat.cards.retain(|card| card.request != request);
            chat.note(note);
        }
    }

    /// Ends the open thread's side chat and hides the panel.
    pub(super) fn close_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            self.side_quotes.remove(&open.thread.id);
            self.side_sources.remove(&open.thread.id);
            if let Some(connection) = self
                .side_chats
                .remove(&open.thread.id)
                .and_then(|chat| chat.connection)
            {
                connection.shutdown();
            }
        }
        self.close_surface(Surface::SideChat, window, cx);
        cx.notify();
    }

    /// Ends the side chats of threads that are gone.
    pub(super) fn drop_side_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.side_quotes.retain(|thread_id, _| !gone(thread_id));
        self.side_sources.retain(|thread_id, _| !gone(thread_id));
        self.side_chats.retain(|thread_id, chat| {
            let keep = !gone(thread_id);
            if !keep && let Some(connection) = &chat.connection {
                connection.shutdown();
            }
            keep
        });
    }

    /// T3 Code's "Context from": the way back to the message the side chat was opened from.
    fn side_source_link(&self, open: &OpenThread, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.side_chats.get(&open.thread.id)?;
        let source = self.side_sources.get(&open.thread.id)?.clone();
        Some(
            h_flex()
                .flex_none()
                .min_w_0()
                .px_3()
                .pt_2()
                .gap_1()
                .justify_center()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(IconName::MessagesSquare).xsmall())
                .child(div().flex_none().child("Context from"))
                .child(
                    Button::new("side-chat-source")
                        .link()
                        .xsmall()
                        .min_w_0()
                        .label(open.thread.title.clone())
                        .accessibility_label("Open parent thread")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_side_source(&source, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }

    fn jump_to_side_source(
        &mut self,
        source: &ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let found = open.items.iter().find(|item| item.id == *source);
        let Some(source) = found.and_then(ReplyContext::from_source) else {
            self.notice = Some("That message is no longer in the thread.".into());
            return cx.notify();
        };
        let thread = open.thread.id.clone();
        self.smooth_scroll_to(scroll::Destination::Message { thread, source }, window, cx);
    }

    /// The side chat panel for the open thread.
    pub(super) fn render_side_chat(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self
            .open
            .as_ref()
            .filter(|_| self.surface() == Some(Surface::SideChat))?;
        let palette = theme::palette(cx);
        let chat = self.side_chats.get(&open.thread.id);
        let busy = chat.is_some_and(|chat| chat.busy);
        let has_chat = chat.is_some();
        let label = chat
            .map(|chat| chat.agent_label.clone())
            .or_else(|| self.agents.get(self.agent_ix).map(|a| a.label.clone()))
            .unwrap_or_default();

        let header = h_flex()
            .flex_none()
            .min_w_0()
            .h(theme::layout::subbar_h())
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .when(has_chat, |this| {
                this.child(
                    Button::new("side-chat-close")
                        .ghost()
                        .xsmall()
                        .flex_none()
                        .icon(IconName::Trash)
                        .accessibility_label("End side chat")
                        .tooltip("End this side chat")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_side_chat(window, cx)),
                        ),
                )
            });

        let entries = chat.map(|chat| chat.entries.as_slice()).unwrap_or_default();
        let body: AnyElement = if entries.is_empty() {
            v_flex()
                .flex_1()
                .p_4()
                .gap_4()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Ask a quick question about this thread while the agent keeps working.")
                .child(div().text_xs().child(
                    "A separate, read-only agent answers from the thread so far. \
                         Nothing here is added to the thread.",
                ))
                .into_any_element()
        } else {
            let scroll = chat.map(|chat| chat.scroll.clone()).unwrap_or_default();
            div()
                .id("side-chat-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p_3()
                        .gap_3()
                        .children(entries.iter().enumerate().map(|(ix, entry)| {
                            match entry {
                                SideEntry::Question(text) => div()
                                    .self_end()
                                    .max_w(gpui_kit::relative(0.85))
                                    .min_w_0()
                                    .px_3()
                                    .py_2()
                                    .rounded(crate::theme::layout::radius_lg())
                                    .bg(palette.accent_surface)
                                    .border_1()
                                    .border_color(palette.accent.opacity(0.35))
                                    .text_sm()
                                    .child(text.clone())
                                    .into_any_element(),
                                SideEntry::Answer(text) => div()
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .gap_1()
                                    .w_full()
                                    .min_w_0()
                                    .text_sm()
                                    .child(
                                        inline_media::reply_style(
                                            TextView::markdown(
                                                SharedString::from(format!("side-answer-{ix}")),
                                                crate::math::shown(text, cx).into_owned(),
                                            ),
                                            cx,
                                        )
                                        .on_link_click(Workspace::link_click(cx)),
                                    )
                                    // The last answer may still be streaming.
                                    .when(!busy || ix + 1 < entries.len(), |this| {
                                        let answer = text.clone();
                                        this.child(
                                            Button::new(SharedString::from(format!(
                                                "side-answer-add-{ix}"
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .label("Add to chat")
                                            .accessibility_label("Add to chat")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.add_side_answer_to_chat(&answer, window, cx);
                                            })),
                                        )
                                    })
                                    .into_any_element(),
                                SideEntry::Note(text) => div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.clone())
                                    .into_any_element(),
                            }
                        }))
                        .when(busy, |this| {
                            this.child(
                                h_flex()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(Spinner::new().small())
                                    .child("Answering…"),
                            )
                        }),
                )
                .into_any_element()
        };

        let asks = chat.and_then(|chat| chat.cards.first());
        let composer = h_flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_3()
            .py_2p5()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.side_chat_input)
                        .px_3()
                        .h(theme::layout::input_h()),
                ),
            )
            .child(
                Button::new("side-chat-ask")
                    .primary()
                    .small()
                    .flex_none()
                    .label("Ask")
                    .disabled(busy)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.ask_from_side_input(window, cx)),
                    ),
            );

        Some(
            v_flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .bg(cx.theme().background)
                .child(header)
                .children(self.side_source_link(open, cx))
                .child(body)
                .children(self.render_side_quote(&open.thread.id, cx))
                .child(match asks {
                    Some(card) => div()
                        .flex_none()
                        .p_2()
                        .child(card.view.clone())
                        .into_any_element(),
                    None => composer.into_any_element(),
                })
                .into_any_element(),
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A side chat on a process that answers the handshake and then listens.
    fn listening(dir: &std::path::Path) -> SideChat {
        let script = "read -r init; echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}'; cat >/dev/null";
        let (connection, _events) = AgentConnection::spawn(
            perihelion_acp::AgentLaunch {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                ..Default::default()
            },
            dir.into(),
            Default::default(),
        )
        .unwrap();
        let mut chat = SideChat::new("Agent".into());
        chat.connection = Some(connection);
        chat.native = Some("s".into());
        chat
    }

    fn session(current: &str, modes: &[&str]) -> SessionConfig {
        SessionConfig {
            current_mode_id: Some(current.into()),
            available_modes: modes
                .iter()
                .map(|id| perihelion_acp::ModeOption {
                    id: (*id).into(),
                    name: (*id).into(),
                    description: None,
                })
                .collect(),
            ..SessionConfig::default()
        }
    }

    #[test]
    fn a_question_waits_for_the_read_only_mode_and_a_deny_rule_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = listening(dir.path());
        let ask = |chat: &mut SideChat, config| {
            chat.config = Some(config);
            chat.pending = Some("why?".into());
            chat.busy = true;
            chat.switching = false;
            chat.send_pending();
        };
        ask(&mut chat, session("default", &["default", "plan"]));
        assert!(chat.pending.is_some() && chat.switching && chat.busy);
        ask(&mut chat, session("yolo", &["yolo"]));
        assert!(chat.pending.is_none() && !chat.busy);
        assert!(
            matches!(chat.entries.last(), Some(SideEntry::Note(note)) if note.starts_with("Not sent:"))
        );
        ask(&mut chat, session("plan", &["default", "plan"]));
        assert!(chat.pending.is_none() && chat.busy);

        chat.tool_kinds.insert("call".into(), ToolKind::Read);
        chat.subjects.entry("call".into()).or_default().add(
            Some(ToolKind::Read),
            &[],
            &["secrets.env".into()],
            dir.path(),
        );
        let options = [
            ("yes", PermissionKind::AllowOnce),
            ("no", PermissionKind::RejectOnce),
        ]
        .map(|(id, kind)| PermissionOption {
            id: id.into(),
            label: id.into(),
            kind,
        });
        let answer = |rules: &str| chat.decide(rules, "call", &options).0;
        assert_eq!(answer(""), PermissionDecision::Selected("yes".into()));
        assert_eq!(
            answer("deny read *.env"),
            PermissionDecision::Selected("no".into())
        );
        chat.connection.take().unwrap().shutdown();
    }

    #[gpui_kit::test]
    fn a_running_side_agent_the_project_turned_off_gets_no_question(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (view, window, ids, dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        let ran = cx.update_window(window, |_, _, app| {
            view.update(app, |ws, cx| {
                ws.agents.truncate(2);
                ws.agent_ix = 1;
                ws.blocked_named_scope = None;
                let project = ws.open.as_ref().unwrap().thread.project_id.clone();
                let off = ws.agents[0].provider.clone();
                assert_ne!(off, ws.agents[1].provider);
                let defaults = perihelion_engine::ProjectDefaults {
                    disabled_providers: vec![off.clone()],
                    ..Default::default()
                };
                ws.engine
                    .save_project_defaults(&project, &defaults)
                    .unwrap();
                let mut chat = listening(dirs[1].path());
                chat.provider = off;
                ws.side_chats.insert(ids[0].clone(), chat);
                assert!(!ws.ask_side_question("why?".into(), cx));
                let notice = ws.notice.as_ref().unwrap().to_string();
                assert!(notice.contains("turned off for this project"), "{notice}");
            });
        });
        ran.unwrap();
    }

    #[gpui_kit::test]
    fn a_side_agent_that_asks_to_sign_in_takes_its_card_along(cx: &mut gpui_kit::TestAppContext) {
        let (view, window, ids, dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            view.update(app, |ws, cx| {
                let mut chat = listening(dirs[0].path());
                chat.supported = Some(ws.agents[0].clone());
                let generation = chat.generation;
                ws.side_chats.insert(ids[0].clone(), chat);
                let link = perihelion_acp::Elicitation::Link(perihelion_acp::Link {
                    id: "v1".into(),
                    url: "https://example.com/".into(),
                    host: "example.com".into(),
                });
                let question = AgentEvent::Question {
                    request_id: "ask-1".into(),
                    session_id: Some("s".into()),
                    message: "Sign in".into(),
                    elicitation: Box::new(link),
                };
                ws.on_side_event(&ids[0], generation, question, cx);
                assert_eq!(ws.side_cards(&ids[0]).len(), 1);
                let auth = AgentEvent::AuthRequired {
                    methods: Vec::new(),
                };
                ws.on_side_event(&ids[0], generation, auth, cx);
                assert!(ws.side_cards(&ids[0]).is_empty());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_side_agents_card_takes_the_focus_from_its_own_input_alone(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let (view, window, ids, dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        for in_side in [false, true] {
            cx.update_window(window, |_, w, app| {
                view.update(app, |ws, cx| {
                    let chat = listening(dirs[0].path());
                    let generation = chat.generation;
                    ws.open_thread(&ids[0], w, cx);
                    ws.side_chats.insert(ids[0].clone(), chat);
                    ws.open_surface(Surface::SideChat, w, cx);
                    if !in_side {
                        ws.composer.update(cx, |composer, cx| composer.focus(w, cx));
                    }
                    let question = AgentEvent::Question {
                        request_id: "ask-1".into(),
                        session_id: Some("s".into()),
                        message: "Sign in".into(),
                        elicitation: Box::new(perihelion_acp::Elicitation::Link(
                            perihelion_acp::Link {
                                id: "v1".into(),
                                url: "https://example.com/".into(),
                                host: "example.com".into(),
                            },
                        )),
                    };
                    ws.on_side_event(&ids[0], generation, question, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| {
                w.render_frame(app);
                assert!(w.find("question-done").visible());
                let ws = view.read(app);
                let composer = ws.composer.focus_handle(app).is_focused(w);
                let side = ws.side_chat_input.focus_handle(app).is_focused(w);
                assert_eq!((composer, side), (!in_side, false));
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn context_from_leads_back_to_the_message(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["Parent"]);
        let reply = Item {
            id: ItemId::generate(),
            thread_id: ids[0].clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "First answer".into(),
            detail: None,
            status: perihelion_core::ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        };
        let marker = Item {
            id: ItemId::generate(),
            kind: ItemKind::HandoffMarker,
            created_at: 2,
            ..reply.clone()
        };
        // A marker is not a message.
        assert_eq!(
            last_message(&[reply.clone(), marker]),
            Some(reply.id.clone())
        );
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.engine.store().insert_item(&reply).unwrap();
                view.open_thread(&ids[0], w, cx);
                view.side_chats
                    .insert(ids[0].clone(), SideChat::new("Agent".into()));
                view.side_sources.insert(ids[0].clone(), reply.id.clone());
                view.open_surface(Surface::SideChat, w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            w.click("side-chat-source", app);
            assert!(owner.read(app).notice.is_none());
        })
        .unwrap();
        cx.run_until_parked();
    }
}
