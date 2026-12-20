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
    scope: String,
    scoped_origin: Option<ScopedProcessOrigin>,
    /// Holds the exact named account through preflight and the active prompt.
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

    fn retire_connection(&mut self) {
        self.pending = None;
        self.native = None;
        self.busy = false;
        self.generation = self.generation.wrapping_add(1);
        if let Some(connection) = self.connection.take() {
            connection.shutdown();
        }
        self.profile_use = None;
    }
}

type SideStart = (
    String,
    AgentConnection,
    async_channel::Receiver<AgentEvent>,
    Option<tempa_engine::ProviderProfileUse>,
);

fn side_account_preflight(
    engine: &Engine,
    choice: &AgentChoice,
) -> tempa_engine::Result<Option<tempa_engine::ProviderProfileUse>> {
    engine.validated_account_launch(choice)?;
    let lease = choice
        .account_id()
        .map(|id| engine.use_provider_profile(&choice.provider, id))
        .transpose()?;
    if !provider_picker::Probe::ready_for_send(engine, choice) {
        return Err(tempa_engine::Error::Invalid(
            "The side chat account is unavailable.".into(),
        ));
    }
    Ok(lease)
}

impl Workspace {
    /// Shows or hides the side chat of the open thread. Hiding keeps the
    /// conversation; the panel's close button ends it.
    pub(super) fn toggle_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_dock_tab(RightDockTab::SideChat, window, cx);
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
        self.open_dock_tab(RightDockTab::SideChat, window, cx);
        if !question.trim().is_empty() {
            self.ask_side_question(question.trim().to_string(), cx);
        }
    }

    /// Enter or the Ask button in the side chat's input.
    pub(super) fn ask_from_side_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let question = self.side_chat_input.read(cx).value().trim().to_string();
        if question.is_empty() {
            return;
        }
        if self.ask_side_question(question, cx) {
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

    pub(super) fn retire_idle_scoped_side_chats(&mut self) {
        for chat in self
            .side_chats
            .values_mut()
            .filter(|c| c.scoped_origin.is_some() && !c.busy)
        {
            if let Some(connection) = chat.connection.take() {
                connection.shutdown();
            }
            chat.native = None;
        }
    }

    pub(super) fn retire_disconnected_side_scope(&mut self, scope: &str) {
        for chat in self
            .side_chats
            .values_mut()
            .filter(|c| c.scope == scope && !c.busy)
        {
            if let Some(connection) = chat.connection.take() {
                connection.shutdown();
            }
            chat.native = None;
            chat.pending = None;
        }
    }

    /// Asks `question` in the open thread's side chat, starting the side agent
    /// with the thread's context when it isn't running. Returns whether the
    /// question went out.
    pub(super) fn ask_side_question(&mut self, question: String, cx: &mut Context<Self>) -> bool {
        let Some(open) = &self.open else { return false };
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        if self.side_chat_busy() {
            return false;
        }

        if self.side_chats.get(&thread_id).is_some_and(|chat| {
            !self
                .agents
                .iter()
                .any(|candidate| candidate.provider_scope() == chat.scope)
        }) {
            self.notice = Some("This side chat’s provider is disconnected. End the side chat or reconnect that account.".into());
            cx.notify();
            return false;
        }
        // If this side chat already has an account, never adopt the
        // currently selected main-chat account under the same panel.
        let choice = self
            .side_chats
            .get(&thread_id)
            .and_then(|chat| {
                self.agents
                    .iter()
                    .find(|a| a.provider_scope() == chat.scope)
            })
            .or_else(|| self.agents.get(self.agent_ix))
            .cloned();
        let Some(choice) = choice else { return false };
        let scoped_origin = ScopedProcessOrigin::of(&choice, self.quota_profile_revision);
        if let Some(chat) = self.side_chats.get_mut(&thread_id)
            && let (Some(connection), Some(native)) = (&chat.connection, &chat.native)
        {
            if chat.scoped_origin != scoped_origin || choice.provider == "antigravity" {
                connection.shutdown();
                chat.connection = None;
                chat.native = None;
                chat.note("The account configuration changed. Starting a fresh connection.");
            } else {
                // Re-check the exact account off-thread before reusing it.
                let connection = connection.clone();
                let native = native.clone();
                let generation = chat.generation;
                chat.busy = true;
                let engine = self.engine.clone();
                cx.spawn(async move |this, cx| {
                    let checked = choice.clone();
                    let ready = cx
                        .background_spawn(async move { side_account_preflight(&engine, &checked) })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        let still_ready = ready.is_ok()
                            && this.providers.permits(&choice)
                            && scoped_origin
                                .as_ref()
                                .is_none_or(|o| o.revision == this.quota_profile_revision);
                        let Some(chat) = this
                            .side_chats
                            .get_mut(&thread_id)
                            .filter(|c| c.generation == generation && c.connection.is_some())
                        else {
                            return;
                        };
                        if still_ready {
                            chat.profile_use = ready.ok().flatten();
                            chat.entries.push(SideEntry::Question(question.clone()));
                            if let Err(error) = connection.prompt(&native, &question) {
                                chat.busy = false;
                                chat.note(format!("Couldn't reach the side agent: {error}"));
                            }
                        } else {
                            connection.shutdown();
                            chat.connection = None;
                            chat.native = None;
                            chat.busy = false;
                            chat.note(
                                "The side chat account was unavailable. No question was sent.",
                            );
                        }
                        if !chat.busy {
                            chat.profile_use = None;
                        }
                        chat.scroll.scroll_to_bottom();
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
                return true;
            }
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
        self.generation += 1;
        let start_generation = self.generation;
        let chat = self
            .side_chats
            .entry(thread_id.clone())
            .or_insert_with(|| SideChat {
                agent_label: choice.label.clone(),
                scope: choice.provider_scope(),
                scoped_origin: None,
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
        chat.scope = choice.provider_scope();
        chat.generation = start_generation;
        chat.scoped_origin = scoped_origin;
        chat.agent_label = choice.label.clone();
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
                    let profile_use = side_account_preflight(&engine, &choice)?;
                    // The thread as it is now, the running turn included.
                    let prompt = engine.side_chat_prompt(&planned, &question)?;
                    let (connection, events) =
                        engine.connect_side_chat(&planned, &choice, &workdir)?;
                    connection.new_session(workdir)?;
                    Ok::<_, tempa_engine::Error>((prompt, connection, events, profile_use))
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
        generation: u64,
        outcome: tempa_engine::Result<SideStart>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self
            .side_chats
            .get_mut(&thread_id)
            .filter(|chat| chat.generation == generation)
        else {
            // Closed while the agent was starting.
            if let Ok((_, connection, _, _)) = outcome {
                connection.shutdown();
            }
            return;
        };
        match outcome {
            Ok((prompt, connection, events, profile_use)) => {
                chat.profile_use = profile_use;
                chat.connection = Some(connection);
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
                if !self.providers.all.iter().any(|choice| {
                    choice.provider_scope() == chat.scope
                        && self.providers.permits(choice)
                        && chat.scoped_origin
                            == ScopedProcessOrigin::of(choice, self.quota_profile_revision)
                        && (choice.account_id().is_none() || chat.profile_use.is_some())
                }) =>
            {
                chat.retire_connection();
                chat.note("Provider disconnected before the question was sent.");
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
                // Never keep a question from a rejected session for a later
                // event: this also invalidates that connection's event generation.
                chat.retire_connection();
                chat.note(format!(
                    "{} needs you to sign in again in Settings → Providers. No question was sent.",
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
    pub(super) fn close_side_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.open
            && let Some(chat) = self.side_chats.remove(&open.thread.id)
            && let Some(connection) = chat.connection
        {
            connection.shutdown();
        }
        if self.right_dock == Some(RightDockTab::SideChat) {
            self.right_dock = None;
        }
        self.sync_browser_visibility(cx);
        cx.notify();
    }

    /// Ends the side chats of threads that are gone.
    pub(super) fn drop_side_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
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
            .filter(|_| self.right_dock == Some(RightDockTab::SideChat))?;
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
                        .on_click(cx.listener(|this, _, _, cx| this.close_side_chat(cx))),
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
                                    .w_full()
                                    .min_w_0()
                                    .text_sm()
                                    .child(
                                        TextView::markdown(
                                            SharedString::from(format!("side-answer-{ix}")),
                                            text.clone(),
                                        )
                                        .selectable(true),
                                    )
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size};

    #[gpui_kit::test]
    fn auth_required_retires_side_connection_and_late_session_started_cannot_send(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let project_root = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_root.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Side fixture", Isolation::ProjectRoot)
            .unwrap();
        let account = engine.add_provider_account("codex", "Fixture").unwrap();
        let choice = engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.provider == "codex" && c.account_id() == Some(&account.id))
            .unwrap();
        let sent = data.path().join("side-prompt-must-not-be-sent");
        let spawn = || {
            let script = r#"IFS= read -r init || exit 1
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
while IFS= read -r req; do
  case "$req" in *'"method":"session/prompt"'*) printf '%s\n' 'unexpected' > "$1";; esac
done"#;
            AgentConnection::spawn(
                tempa_acp::AgentLaunch {
                    name: "offline side fixture".into(),
                    program: "/bin/sh".into(),
                    args: vec![
                        "-c".into(),
                        script.into(),
                        "fixture".into(),
                        sent.to_string_lossy().into_owned(),
                    ],
                    ..Default::default()
                },
                project_root.path().into(),
                Default::default(),
            )
            .unwrap()
        };
        let (old_conn, _old_events) = spawn();
        let (other_conn, _other_events) = spawn();
        cx.update(gpui_kit::init);
        let for_ws = engine.clone();
        let mut workspace = None;
        let frame = cx.open_window(size(px(1080.), px(720.)), |window, app| {
            let view = app.new(|cx| Workspace::new(for_ws, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, app)
        });
        cx.update_window(frame.into(), |_, _, app| {
            workspace.unwrap().update(app, |ws, cx| {
                ws.providers
                    .all
                    .iter_mut()
                    .filter(|c| c.provider_scope() == choice.provider_scope())
                    .for_each(|c| c.available = true);
                ws.provider_auth_changed(
                    "codex",
                    Some(&account.id),
                    Some(&tempa_acp::AuthStatus::SignedIn { detail: None }),
                    cx,
                );
                assert!(
                    ws.agents
                        .iter()
                        .any(|c| c.provider_scope() == choice.provider_scope())
                );
                let mut origin = choice.clone();
                origin.available = true;
                let old = 17;
                let chat = |connection, generation, profile_use| SideChat {
                    agent_label: "Fixture".into(),
                    scope: choice.provider_scope(),
                    scoped_origin: ScopedProcessOrigin::of(&origin, ws.quota_profile_revision),
                    profile_use,
                    connection: Some(connection),
                    generation,
                    native: None,
                    pending: Some("old pending synthetic question".into()),
                    busy: true,
                    entries: Vec::new(),
                    tool_kinds: HashMap::new(),
                    model: None,
                    scroll: ScrollHandle::new(),
                };
                let lease = engine.use_provider_profile("codex", &account.id).unwrap();
                let first = chat(old_conn, old, Some(lease));
                let no_lease = chat(other_conn, old + 10, None);
                ws.side_chats.insert(thread.id.clone(), first);
                assert!(engine.provider_profile_busy("codex", &account.id).unwrap());
                ws.on_side_event(
                    &thread.id,
                    old,
                    AgentEvent::AuthRequired {
                        methods: Vec::new(),
                    },
                    cx,
                );
                assert!(!engine.provider_profile_busy("codex", &account.id).unwrap());
                ws.on_side_event(
                    &thread.id,
                    old,
                    AgentEvent::SessionStarted {
                        session_id: "late native".into(),
                    },
                    cx,
                );
                let retired = ws.side_chats.get(&thread.id).unwrap();
                assert!(
                    retired.connection.is_none()
                        && retired.pending.is_none()
                        && retired.native.is_none()
                );
                assert_ne!(retired.generation, old);

                ws.side_chats.insert(thread.id.clone(), no_lease);
                ws.on_side_event(
                    &thread.id,
                    old + 10,
                    AgentEvent::SessionStarted {
                        session_id: "current but unleased".into(),
                    },
                    cx,
                );
                let retired = ws.side_chats.get(&thread.id).unwrap();
                assert!(
                    retired.connection.is_none()
                        && retired.pending.is_none()
                        && retired.native.is_none()
                );
            });
        })
        .unwrap();
        assert!(!sent.exists());
    }
}
