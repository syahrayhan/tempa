//! Turns that agents ask for through Perihelion's MCP server: a chat they started
//! with a first message, or a message to a chat in their project. The server
//! queues them (see [`perihelion_engine::Engine::request_turn`]); this loop starts
//! each one once its chat is idle, with the agent the asking agent named, or
//! the one the chat used last, or the one picked in the composer.

use perihelion_engine::AgentRequest;

use super::ci::{SessionHint, session_hint};
use super::util::starts_like_command;
use super::*;

/// How often the queue is read.
const AGENT_REQUEST_SECS: u64 = 3;

impl Workspace {
    /// Starts the loop that runs the turns agents ask for. It runs while the
    /// window lives, and only does anything while the user lets agents
    /// manage chats. It also wakes chats whose delegated tasks finished.
    pub(super) fn start_agent_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let stale = engine.clone();
            cx.background_spawn(async move {
                if let Err(error) = stale.forget_stale_guide_runs() {
                    log::warn!("couldn't read the review guide runs: {error}");
                }
            })
            .await;
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(AGENT_REQUEST_SECS))
                    .await;
                // Guides have their own switch, not the one for managing chats.
                let guides = engine.clone();
                let closed = cx.background_spawn(async move {
                    if let Err(error) = guides.start_requested_guides() {
                        log::warn!("couldn't start a review guide: {error}");
                    }
                    if let Err(error) = guides.settle_delegated_tasks() {
                        log::warn!("couldn't wake a chat for its delegated tasks: {error}");
                    }
                    // Before a fork that was to close after its merge is archived.
                    let merged = guides.merge_finished_forks().unwrap_or_else(|error| {
                        log::warn!("couldn't merge a fork at its turn's end: {error}");
                        Vec::new()
                    });
                    let closed = guides.close_finished_chats().unwrap_or_else(|error| {
                        log::warn!("couldn't close a chat at its turn's end: {error}");
                        false
                    });
                    let moved = guides.apply_worktree_handoffs().unwrap_or_else(|error| {
                        log::warn!("couldn't move a chat to its worktree: {error}");
                        Vec::new()
                    });
                    // Read here: it looks at files of the project.
                    let moved: Vec<_> = moved
                        .into_iter()
                        .map(|chat| {
                            let scripts = chat
                                .run_setup
                                .then(|| guides.worktree_scripts(&chat.thread).ok())
                                .flatten();
                            (chat.thread, scripts)
                        })
                        .collect();
                    (merged, closed, moved)
                });
                let (merged, closed, moved) = closed.await;
                if (closed || !merged.is_empty() || !moved.is_empty())
                    && this
                        .update_in(cx, |this, window, cx| {
                            this.reload_after_agent();
                            this.after_merges(merged);
                            this.after_handoffs(moved, window, cx);
                        })
                        .is_err()
                {
                    break;
                }
                let Ok(enabled) = this.update(cx, |this, cx| {
                    this.show_mcp_notices(cx);
                    this.settings.agents_manage_chats
                }) else {
                    break;
                };
                let engine = engine.clone();
                let requests = cx
                    .background_spawn(async move {
                        let requests = engine.pending_agent_requests().unwrap_or_else(|error| {
                            log::warn!("couldn't read the agents' requests: {error}");
                            Vec::new()
                        });
                        requests
                            .into_iter()
                            // What the user sent needs no leave for agents.
                            .filter(|request| enabled || request.user)
                            .map(|request| {
                                let hint = session_hint(&engine, &request.thread_id);
                                (request, hint)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                if requests.is_empty() {
                    continue;
                }
                let ran = this.update_in(cx, |this, window, cx| {
                    this.run_agent_requests(requests, window, cx);
                    cx.notify();
                });
                if ran.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Starts the oldest request of each idle chat; the rest wait a round.
    fn run_agent_requests(
        &mut self,
        requests: Vec<(AgentRequest, SessionHint)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A chat an agent just started isn't in the sidebar yet.
        let known = |this: &Self, id: &ThreadId| {
            this.projects
                .iter()
                .flat_map(|entry| entry.threads.iter())
                .any(|thread| thread.id == *id)
        };
        if requests.iter().any(|(r, _)| !known(self, &r.thread_id)) {
            self.reload_projects();
        }
        let mut started: HashSet<ThreadId> = HashSet::new();
        for (request, hint) in requests {
            let id = request.thread_id.clone();
            // One turn per chat at a time, in the order they were asked.
            if started.contains(&id) || self.thread_busy(&id) {
                started.insert(id);
                continue;
            }
            started.insert(id.clone());
            self.run_agent_request(request, hint, window, cx);
        }
    }

    fn run_agent_request(
        &mut self,
        request: AgentRequest,
        hint: SessionHint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = request.thread_id.clone();
        let Some(thread) = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == id)
            .cloned()
        else {
            // Deleted or archived since: nothing to run it in.
            log::warn!("dropping an agent's message for the missing chat {id}");
            let _ = self.engine.claim_agent_request(&request);
            return;
        };
        if let Some(reason) = self.engine.agent_request_refusal(&request) {
            self.refuse_agent_request(&request, &thread, &reason, window, cx);
            return;
        }
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return;
        };
        let named = request
            .agent
            .as_deref()
            .and_then(|name| self.agent_named(&thread.project_id, name))
            .map(|agent| Some((agent.provider_scope(), String::new())));
        let Some((choice, model)) = self.agent_for(&thread.project_id, named.unwrap_or(hint))
        else {
            self.notice = Some(
                format!(
                    "An agent asked to message \u{201c}{}\u{201d}, but no agent is available. \
                     Pick one in the composer.",
                    thread.title
                )
                .into(),
            );
            return;
        };
        if let Some(reason) = self
            .engine
            .agent_request_refusal_on(&request, &choice.provider)
        {
            self.refuse_agent_request(&request, &thread, &reason, window, cx);
            return;
        }
        let model = request.model.clone().or(model);
        let mut text = request.text.clone();
        // A command is an ordinary message here, as in T3 Code.
        if request.user && starts_like_command(&text) {
            text = format!("Message from outside Perihelion:\n{text}");
        }
        match self.engine.claim_agent_request(&request) {
            Ok(true) => {}
            // Another window took it.
            Ok(false) => return,
            Err(error) => {
                log::warn!("couldn't take the agent's request for {id}: {error}");
                return;
            }
        }
        if request.plan {
            self.plan_next_turn(&id, &choice, cx);
        }
        let target = TurnTarget {
            thread_id: id.clone(),
            workdir,
            model,
            options: request.options.clone(),
        };
        let message = TurnMessage::Request {
            text,
            asked: request.text.clone(),
            fresh: request.fresh,
        };
        if !self.launch_turn(target, choice, message, Vec::new(), window, cx) {
            if let Err(error) = self.engine.requeue_agent_request(&request) {
                log::warn!("couldn't put back the agent's request for {id}: {error}");
            }
            return;
        }
        if request.user || request.wake {
            return;
        }
        self.notify_thread(
            &id,
            NoticeKind::Other,
            "got a message from another agent",
            cx,
        );
        self.notice = Some(
            format!(
                "An agent sent \u{201c}{}\u{201d} a message; it is working on it.",
                thread.title
            )
            .into(),
        );
    }

    /// Makes the next turn of `chat` a planning one.
    fn plan_next_turn(&mut self, chat: &ThreadId, choice: &AgentChoice, cx: &mut Context<Self>) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *chat)
        {
            self.set_interaction_mode(InteractionMode::Plan, cx);
            return;
        }
        self.last_runs.insert(
            chat.clone(),
            super::last_run::LastRun {
                scope: choice.provider_scope(),
                model: None,
                options: Vec::new(),
                interaction: InteractionMode::Plan,
            },
        );
    }

    /// Says in the chat why an agent's message was not run, and leaves it in
    /// the composer for the user to send or drop.
    fn refuse_agent_request(
        &mut self,
        request: &AgentRequest,
        thread: &Thread,
        reason: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = &request.thread_id;
        match self.engine.refuse_agent_request(request, reason) {
            // The chat now holds the reason, so it is listed.
            Ok(true) => self.reload_projects(),
            Ok(false) => return,
            Err(error) => {
                log::warn!("couldn't refuse the agent's request for {id}: {error}");
                return;
            }
        }
        let draft = ComposerDraft {
            // Typed by an agent: it must not read as a command.
            text: as_plain_message(false, request.text.clone()),
            ..ComposerDraft::default()
        };
        self.recover_draft(id, draft, window, cx);
        if self.open.as_ref().is_some_and(|open| &open.thread.id == id) {
            self.reload_open_thread();
        }
        self.notify_thread(id, NoticeKind::Other, "got a message that was not sent", cx);
        // Without draft recovery the message in the composer is only in memory.
        let kept = if self.settings.recover_composer_drafts {
            ""
        } else {
            " Turn on Recover unsent drafts in Settings to keep the message after Perihelion closes."
        };
        self.keep_line(
            super::toasts::Kind::Warning,
            format!("\u{201c}{}\u{201d}: {reason}{kept}", thread.title),
        );
    }

    /// The usable agent an asking agent named, by provider or label: "claude"
    /// finds Claude Code.
    pub(super) fn agent_named(&self, project: &ProjectId, name: &str) -> Option<AgentChoice> {
        let name = name.trim().to_lowercase();
        let usable = |agent: &&AgentChoice| agent.available && !agent.needs_account;
        let agents = self.agents_for(project);
        let mut own = agents.iter().filter(usable);
        if let Some(agent) = own.find(|agent| agent.provider_scope().to_lowercase() == name) {
            return Some(agent.clone());
        }
        let mut agents = agents.iter().filter(usable);
        agents
            .clone()
            .find(|agent| agent.provider.eq_ignore_ascii_case(&name))
            .or_else(|| {
                agents.find(|agent| {
                    agent.provider.to_lowercase().starts_with(&name)
                        || agent.label.to_lowercase().contains(&name)
                })
            })
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use perihelion_engine::RuntimeMode;

    #[gpui_kit::test]
    fn a_message_refused_at_start_is_left_for_the_user(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "Target", Isolation::ProjectRoot)
            .unwrap()
            .id;
        engine
            .set_chat_runtime_mode(&chat, RuntimeMode::FullAccess)
            .unwrap();
        // Queued before the check existed, so with no caller.
        let request = engine
            .request_turn(&chat, "/deploy now", None, None)
            .unwrap();
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
            let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            owner = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let owner = owner.unwrap();
        cx.update_window(frame.into(), |_, w, app| {
            owner.update(app, |ws, cx| {
                ws.open_thread(&chat, w, cx);
                ws.run_agent_request(request, None, w, cx);
                assert!(ws.preparing.is_empty(), "no turn");
                assert_eq!(
                    ws.composer.read(cx).value().as_ref(),
                    "Message from another agent:\n/deploy now"
                );
                let notice = ws.notice.clone().unwrap();
                assert!(notice.contains("above the Supervised limit"), "{notice}");
                assert!(notice.contains("Turn on Recover unsent drafts"), "{notice}");
                let items = &ws.open.as_ref().unwrap().items;
                assert!(items.iter().any(|item| item.text.contains("did not send")));
            });
        })
        .unwrap();
        assert!(engine.pending_agent_requests().unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn a_refused_message_is_still_there_after_a_restart(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine
            .update_settings(|s| s.recover_composer_drafts = true)
            .unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = || {
            let thread = engine
                .create_thread(&project.id, "t", Isolation::ProjectRoot)
                .unwrap()
                .id;
            engine
                .set_chat_runtime_mode(&thread, RuntimeMode::FullAccess)
                .unwrap();
            let unsent = perihelion_engine::SavedComposerDraft {
                text: "mine".into(),
                ..Default::default()
            };
            engine
                .store()
                .save_composer_draft(&thread, &unsent)
                .unwrap();
            thread
        };
        // One on screen when the message is refused, one never opened.
        let (shown, closed) = (chat(), chat());
        let requests =
            [&shown, &closed].map(|id| engine.request_turn(id, "go on", None, None).unwrap());
        cx.update(gpui_kit::init);
        let open = |cx: &mut gpui_kit::TestAppContext| {
            let mut owner = None;
            let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
                let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
                owner = Some(ws.clone());
                Root::new(ws, w, app)
            });
            (frame, owner.unwrap())
        };
        let (frame, first) = open(cx);
        cx.update_window(frame.into(), |_, w, app| {
            first.update(app, |ws, cx| {
                ws.open_thread(&shown, w, cx);
                for request in requests {
                    ws.run_agent_request(request, None, w, cx);
                }
                let notice = ws.notice.clone().unwrap();
                assert!(!notice.contains("Recover unsent drafts"), "{notice}");
            });
        })
        .unwrap();
        let (frame, second) = open(cx);
        cx.update_window(frame.into(), |_, w, app| {
            second.update(app, |ws, cx| {
                for id in [&shown, &closed] {
                    ws.open_thread(id, w, cx);
                    assert_eq!(ws.composer.read(cx).value().as_ref(), "mine");
                    let spare = &ws.spare_drafts[id][0];
                    assert_eq!(spare.text, "go on");
                }
            });
        })
        .unwrap();
    }
}
