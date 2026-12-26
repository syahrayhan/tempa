//! Answers the tools an agent uses to start and steer work (see
//! [`perihelion_engine::Engine::agent_tool`]) with what only the app has: the
//! list of agents and the turns that run.

use perihelion_engine::{AgentAnswer, AgentCatalog, AgentEffect, AgentEntry, BridgeCall, ChatPick};
use serde_json::{Value, json};

use super::turn::catalog_scope;
use super::*;
use perihelion_core::Thread;
use perihelion_engine::WorktreeScripts;

impl Workspace {
    pub(super) fn on_agent_tool(
        &mut self,
        call: BridgeCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if call.tool == perihelion_engine::HTML_PREVIEW_TOOL {
            return self.on_html_preview(call, window, cx);
        }
        // git runs until it ends or the turn is stopped.
        if call.tool == "project_clone" {
            let engine = self.engine.clone();
            cx.background_spawn(async move {
                let stop = call.stop_flag();
                let reply = engine.clone_for_agent(&call.chat, &call.args, &stop);
                call.answer(
                    reply.map(|reply| vec![json!({"type": "text", "text": reply.to_string()})]),
                );
            })
            .detach();
            return;
        }
        let target = (call.args["chat_id"].as_str())
            .map(|id| ThreadId::from(id.to_owned()))
            .unwrap_or_else(|| call.chat.clone());
        let catalog = self.agent_catalog(&call.chat, &target);
        let engine = self.engine.clone();
        let (chat, tool, args) = (call.chat.clone(), call.tool.clone(), call.args.clone());
        let work =
            cx.background_spawn(async move { engine.agent_tool(&chat, &tool, &args, &catalog) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = work.await;
            let reply = this.update_in(cx, |this, window, cx| {
                reply.and_then(|answer| this.apply_agent_answer(&call.chat, answer, window, cx))
            });
            call.answer(reply.unwrap_or_else(|_| Err("The window is gone.".into())));
        })
        .detach();
    }

    /// Does what the answer asks for. A queue or question action is answered
    /// here, with what only the app holds.
    fn apply_agent_answer(
        &mut self,
        caller: &ThreadId,
        answer: AgentAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Vec<Value>, String> {
        let mut reply = answer.reply;
        for effect in answer.effects {
            match effect {
                AgentEffect::Notice(said) => {
                    self.keep_line(super::toasts::Kind::Warning, said);
                }
                AgentEffect::Theme { tool, args } => {
                    reply = self.agent_theme(&tool, &args, window, cx)?;
                }
                AgentEffect::RemoveProject(project) => {
                    self.remove_project(project.clone(), window, cx);
                    if self
                        .projects
                        .iter()
                        .any(|entry| entry.project.id == project)
                    {
                        return Err("Stop the agents before removing this project.".into());
                    }
                }
                AgentEffect::Queue { chat, args } => {
                    reply = self.agent_queue(caller, &chat, &args, window, cx)?;
                }
                AgentEffect::Question { chat, args } => {
                    reply = self.agent_questions(&chat, &args, cx)?;
                }
                AgentEffect::Stop(chat) => self.stop_chat_turn(&chat, cx),
                AgentEffect::Interrupt(chat) => self.cancel_chat_turn(&chat, cx),
                AgentEffect::Reload => self.reload_after_agent(),
                AgentEffect::RunTask(dispatch) => self.send_task_run(*dispatch, window, cx),
                AgentEffect::Unread(chat) => {
                    self.unseen.insert(chat);
                }
                AgentEffect::Regenerate(chat) => self.regenerate_title(chat, cx),
                AgentEffect::Configure {
                    chat,
                    agent,
                    model,
                    options,
                } => self.configure_chat_pick(chat, agent, model, options, cx),
            }
        }
        cx.notify();
        Ok(vec![json!({"type": "text", "text": reply.to_string()})])
    }

    /// Shows what forks brought into the open chat, and which could not.
    pub(super) fn after_merges(&mut self, merged: Vec<perihelion_engine::MergedFork>) {
        for fork in merged {
            if self
                .open
                .as_ref()
                .is_some_and(|open| open.thread.id == fork.into)
            {
                self.reload_open_thread();
            }
            if let Some(failure) = fork.failure {
                self.keep_line(super::toasts::Kind::Warning, failure);
            }
        }
    }

    /// Shows the chats that moved to a worktree where they now are, runs
    /// their setup scripts and lets their queues go.
    pub(super) fn after_handoffs(
        &mut self,
        moved: Vec<(Thread, Option<WorktreeScripts>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (thread, scripts) in moved {
            let open = (self.open.as_ref()).is_some_and(|open| open.thread.id == thread.id);
            if open {
                self.open_thread(&thread.id, window, cx);
            }
            if let Some((scripts, path)) = scripts.zip(thread.worktree_path.as_ref()) {
                if open {
                    self.start_setup(&scripts, window, cx);
                } else {
                    self.start_setup_in(&thread.id, path.into(), &scripts, window, cx);
                }
            }
            if open {
                self.dispatch_queued(window, cx);
            }
        }
    }

    /// Settings and chats as the engine now has them.
    pub(super) fn reload_after_agent(&mut self) {
        if let Ok(settings) = self.engine.settings() {
            self.settings = settings;
        }
        self.reload_projects();
    }

    /// Keeps the agent, model and options an agent set for `chat`.
    pub(super) fn configure_chat_pick(
        &mut self,
        chat: ThreadId,
        agent: String,
        model: Option<String>,
        options: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let choice = ChatModelChoice {
            agent_id: agent,
            model,
            options: options.into_iter().collect(),
        };
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == chat)
            && let Some(ix) = self
                .agents
                .iter()
                .position(|a| a.provider_scope() == choice.agent_id)
        {
            self.select_agent(ix, cx);
            self.selected_model = choice.model.clone();
            self.selected_options = choice.options.clone();
        }
        self.keep_chat_pick(chat, choice);
    }

    /// What `orchestrator_capabilities` and `delegate_task` know of the agents.
    fn agent_entry(&self, choice: &AgentChoice, off: &[String]) -> AgentEntry {
        AgentEntry {
            id: choice.provider_scope(),
            provider: choice.provider.clone(),
            label: choice.label.clone(),
            available: choice.enabled
                && choice.available
                && !choice.needs_account
                && !off.contains(&choice.provider),
            models: self.known_models(choice),
            options: self
                .kept_options(&catalog_scope(choice))
                .unwrap_or_default(),
        }
    }

    /// Every agent with the options it was last seen to have, for a chat not made yet.
    pub(super) fn every_agent(&mut self) -> AgentCatalog {
        for index in 0..self.agents.len() {
            self.load_kept_models(index);
        }
        AgentCatalog {
            agents: self
                .agents
                .iter()
                .map(|choice| self.agent_entry(choice, &[]))
                .collect(),
            ..AgentCatalog::default()
        }
    }

    pub(super) fn agent_catalog(&mut self, caller: &ThreadId, target: &ThreadId) -> AgentCatalog {
        for index in 0..self.agents.len() {
            self.load_kept_models(index);
        }
        // As the target's project may use them, which need not be the open one.
        let project = self.engine.store().get_thread(target).ok().flatten();
        let (agents, off) = match project.map(|thread| thread.project_id) {
            Some(project) => (
                self.agents_for(&project),
                self.engine.providers_off(&project).unwrap_or_default(),
            ),
            None => Default::default(),
        };
        let agents = agents
            .iter()
            .map(|choice| self.agent_entry(choice, &off))
            .collect();
        let caller_options = self
            .saved_chat_pick(caller)
            .map(|pick| pick.options.into_iter().collect())
            .unwrap_or_default();
        let target_pick = self.saved_chat_pick(target).map(|pick| ChatPick {
            agent: pick.agent_id,
            model: pick.model,
            options: pick.options.into_iter().collect(),
        });
        AgentCatalog {
            agents,
            caller_options,
            target_pick,
        }
    }

    /// Stops the turn of `chat`, on screen or not, and holds its queue.
    pub(super) fn stop_chat_turn(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *chat)
        {
            return self.stop(cx);
        }
        self.end_app_plans(chat, cx);
        self.queue.pause(chat.clone());
        self.engine.unwatch_all(chat);
        self.cancel_chat_turn(chat, cx);
    }

    /// Cancels the turn of `chat` alone: what waits in its queue still follows.
    fn cancel_chat_turn(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *chat)
        {
            return self.stop_turn(cx);
        }
        self.engine.stop_browser_requests(chat);
        for live in self.live.values_mut() {
            if live.thread_id != *chat || live.recorder.is_none() {
                continue;
            }
            match &live.native {
                Some(native) => {
                    if live.connection.cancel(native).is_ok() {
                        live.stop_requested = true;
                    }
                }
                None => {
                    live.connection.shutdown();
                    live.stop_requested = true;
                }
            }
        }
        cx.notify();
    }

    /// What the app itself would send `chat` next is off; "Resume now" stays.
    pub(super) fn end_app_plans(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        self.cancel_resume(chat, cx);
        self.interrupted.remove(chat);
    }

    /// Stop on a chat stops what it delegated.
    pub(super) fn stop_delegated(&mut self, parent: &ThreadId, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let chat = parent.clone();
        let stopping = cx.background_spawn(async move { engine.stop_delegated_tasks(&chat) });
        let parent = parent.clone();
        cx.spawn(async move |this, cx| {
            let stopped = stopping.await;
            let _ = this.update(cx, |this, cx| this.stop_children(&parent, stopped, cx));
        })
        .detach();
    }

    /// Stops the turns of the children [`Engine::stop_delegated_tasks`] named.
    pub(super) fn stop_children(
        &mut self,
        parent: &ThreadId,
        stopped: Result<Vec<ThreadId>, String>,
        cx: &mut Context<Self>,
    ) {
        match stopped {
            Ok(children) => {
                for child in children {
                    self.stop_chat_turn(&child, cx);
                }
            }
            Err(error) => log::warn!("couldn't stop the delegated tasks of {parent}: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::{AgentCatalog, AgentEntry};
    use gpui_kit::{AppContext, TestAppContext};

    #[gpui_kit::test]
    fn the_catalog_lists_every_agent_the_composer_has(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, _| {
                let catalog = this.agent_catalog(&ids[0], &ids[0]);
                assert_eq!(catalog.agents.len(), this.agents.len());
                assert!(catalog.agents.iter().all(|a| !a.id.is_empty()));
                // One that the chat's project turns off is not offered there.
                let project = this.open.as_ref().unwrap().project.id.clone();
                this.agents[0].available = true;
                let first = this.agents[0].clone();
                let offered = |this: &mut super::Workspace| {
                    this.agent_catalog(&ids[0], &ids[0]).agents[0].available
                };
                assert!(offered(this));
                this.engine
                    .set_project_agent(&project, &first.provider, false)
                    .unwrap();
                assert!(!offered(this));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn stop_on_a_chat_drops_what_it_delegated(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["Parent"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let mut settings = this.engine.settings().unwrap();
                settings.agents_manage_chats = true;
                this.engine.save_settings(&settings).unwrap();
                let choice = this.agents[0].clone();
                this.engine
                    .begin_turn(&ids[0], &choice, "go", false)
                    .unwrap();
                let catalog = AgentCatalog {
                    agents: vec![AgentEntry {
                        id: choice.provider_scope(),
                        provider: choice.provider.clone(),
                        label: choice.label.clone(),
                        available: true,
                        models: Vec::new(),
                        options: Vec::new(),
                    }],
                    caller_options: Vec::new(),
                    target_pick: None,
                };
                this.engine
                    .agent_tool(
                        &ids[0],
                        "delegate_task",
                        &serde_json::json!({"task": "t"}),
                        &catalog,
                    )
                    .unwrap();
                assert_eq!(this.engine.pending_agent_requests().unwrap().len(), 1);
                this.stop_delegated(&ids[0], cx);
                // The store is not read on the UI thread.
                assert_eq!(this.engine.pending_agent_requests().unwrap().len(), 1);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            owner.update(app, |this, _| {
                assert!(this.engine.pending_agent_requests().unwrap().is_empty());
            });
        });
    }
}
