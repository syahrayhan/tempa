//! The side chat (`/btw`, Cmd+;): a quick question about the open thread,
//! answered in a panel beside the chat by a separate, read-only agent process
//! while the thread's own agent keeps working. Nothing said there is stored
//! or added to the thread; closing the panel's chat ends that process.

use super::*;

/// One line of the side chat.
pub(super) enum SideEntry {
    /// What the user asked.
    Question(String),
    /// The side agent's answer, streamed.
    Answer(String),
    /// A tool call, a turned-down request or an error, shown small.
    Note(String),
}

/// The side chat about one thread.
pub(super) struct SideChat {
    /// The agent answering, as the panel names it.
    agent_label: String,
    // Only the new named Codex/Claude workflow carries this binding.
    supported: Option<AgentChoice>,
    profile_use: Option<tempa_engine::ProviderProfileUse>,
    /// The side agent; `None` until it starts and after it exits.
    connection: Option<AgentConnection>,
    /// Tells this process's events from an earlier one's.
    generation: u64,
    /// The side agent's session, once started.
    native: Option<String>,
    /// The prompt to send as soon as the session exists.
    pending: Option<String>,
    /// A question is being answered.
    busy: bool,
    entries: Vec<SideEntry>,
    tool_kinds: HashMap<String, ToolKind>,
    /// Model the side chat was started with (`None`: the agent's own).
    model: Option<String>,
    scroll: ScrollHandle,
}

impl SideChat {
    fn note(&mut self, text: impl Into<String>) {
        self.entries.push(SideEntry::Note(text.into()));
    }
}

type SideStart = (
    String,
    AgentConnection,
    async_channel::Receiver<AgentEvent>,
    Option<tempa_engine::ProviderProfileUse>,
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
        if !question.trim().is_empty() {
            self.ask_side_question(question.trim().to_string(), cx);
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
        let Some(open) = &self.open else { return false };
        if self.blocked_named_scope.is_some() || !self.active_project_default_is_available() {
            self.notice = Some("This chat’s named account is disconnected. Choose an account before asking a side question.".into());
            cx.notify();
            return false;
        }
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        if self.side_chat_busy() {
            return false;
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

        // A running side agent answers follow-ups in the same session.
        if let Some(chat) = self.side_chats.get_mut(&thread_id)
            && let (Some(connection), Some(native)) = (&chat.connection, &chat.native)
        {
            if let Some(bound) = supported.clone() {
                let engine = self.engine.clone();
                let connection = connection.clone();
                let native = native.clone();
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
                            if let Err(error) = connection.prompt(&native, &question) {
                                chat.profile_use = None;
                                chat.busy = false;
                                chat.note(format!("Couldn't reach the side agent: {error}"));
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
            if let Err(error) = connection.prompt(native, &question) {
                chat.busy = false;
                chat.note(format!("Couldn't reach the side agent: {error}"));
            }
            chat.scroll.scroll_to_bottom();
            cx.notify();
            return true;
        }

        let Some(choice) = supported.or_else(|| self.agents.get(self.agent_ix).cloned()) else {
            return false;
        };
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
            && tempa_engine::supported_named_provider(&choice.provider))
        .then(|| choice.clone());
        let start_generation = supported.as_ref().map(|_| {
            self.generation += 1;
            self.generation
        });
        let chat = self
            .side_chats
            .entry(thread_id.clone())
            .or_insert_with(|| SideChat {
                agent_label: choice.label.clone(),
                supported: None,
                profile_use: None,
                connection: None,
                generation: 0,
                native: None,
                pending: None,
                busy: false,
                entries: Vec::new(),
                tool_kinds: HashMap::new(),
                model: None,
                scroll: ScrollHandle::new(),
            });
        chat.agent_label = choice.label.clone();
        chat.supported = supported;
        if let Some(generation) = start_generation {
            chat.generation = generation;
        }
        chat.model = model;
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
                    Ok::<_, tempa_engine::Error>((prompt, connection, events, lease))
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
        outcome: tempa_engine::Result<SideStart>,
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
            AgentEvent::SessionConfig { session_id, config } => {
                set_side_mode(&connection, &session_id, &config);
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
                chat.native = Some(session_id.clone());
                if let Some(prompt) = chat.pending.take()
                    && let Err(error) = connection.prompt(&session_id, &prompt)
                {
                    chat.busy = false;
                    chat.note(format!("Couldn't reach the side agent: {error}"));
                }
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
                let kind = chat.tool_kinds.get(&tool_call_id).copied();
                let decision = tempa_engine::side_chat_permission(kind, &options);
                if !tempa_engine::side_chat_allows(kind) {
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
                if chat.supported.is_some() {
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
            }
            AgentEvent::Exited { .. } => {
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

    /// Ends the open thread's side chat and hides the panel.
    pub(super) fn close_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            self.side_quotes.remove(&open.thread.id);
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
        self.side_chats.retain(|thread_id, chat| {
            let keep = !gone(thread_id);
            if !keep && let Some(connection) = &chat.connection {
                connection.shutdown();
            }
            keep
        });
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
                                    .rounded(cx.theme().radius_lg)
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
                                        TextView::markdown(
                                            SharedString::from(format!("side-answer-{ix}")),
                                            text.clone(),
                                        )
                                        .selectable(true)
                                        .on_link_click(
                                            crate::links::on_click(Workspace::link_opener(cx)),
                                        ),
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
                .child(body)
                .children(self.render_side_quote(&open.thread.id, cx))
                .child(composer)
                .into_any_element(),
        )
    }
}

/// Puts the side agent's session in a planning or read-only mode when it
/// offers one.
fn set_side_mode(connection: &AgentConnection, session_id: &str, config: &SessionConfig) {
    if let Some(mode) = tempa_engine::side_chat_mode(config)
        && config.current_mode_id.as_deref() != Some(mode.as_str())
    {
        let _ = connection.set_mode(session_id, mode);
    }
}
