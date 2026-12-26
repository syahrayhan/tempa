//! Answers the tools an agent uses to start and steer work (see
//! [`perihelion_engine::Engine::agent_tool`]) with what only the app has: the
//! list of agents and the turns that run.

use perihelion_engine::{AgentAnswer, AgentCatalog, AgentEffect, AgentEntry, BridgeCall};

use super::turn::catalog_scope;
use super::*;

impl Workspace {
    pub(super) fn on_agent_tool(
        &mut self,
        call: BridgeCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let catalog = self.agent_catalog(&call.chat);
        let engine = self.engine.clone();
        let (chat, tool, args) = (call.chat.clone(), call.tool.clone(), call.args.clone());
        let work =
            cx.background_spawn(async move { engine.agent_tool(&chat, &tool, &args, &catalog) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = work.await;
            let reply = this.update_in(cx, |this, window, cx| {
                reply.map(|answer| this.apply_agent_answer(answer, window, cx))
            });
            call.answer(reply.unwrap_or_else(|_| Err("The window is gone.".into())));
        })
        .detach();
    }

    fn apply_agent_answer(
        &mut self,
        answer: AgentAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<serde_json::Value> {
        for effect in answer.effects {
            self.apply_agent_effect(effect, window, cx);
        }
        cx.notify();
        vec![serde_json::json!({"type": "text", "text": answer.reply.to_string()})]
    }

    fn apply_agent_effect(
        &mut self,
        effect: AgentEffect,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match effect {
            AgentEffect::Stop(chat) => self.stop_chat_turn(&chat, cx),
            AgentEffect::Reload => self.reload_projects(),
        }
    }

    /// What `orchestrator_capabilities` and `delegate_task` know of the agents.
    fn agent_catalog(&mut self, caller: &ThreadId) -> AgentCatalog {
        for index in 0..self.agents.len() {
            self.load_kept_models(index);
        }
        let agents = self
            .agents
            .iter()
            .map(|choice| AgentEntry {
                id: choice.provider_scope(),
                provider: choice.provider.clone(),
                label: choice.label.clone(),
                available: choice.enabled && choice.available && !choice.needs_account,
                models: self.known_models(choice),
                options: self
                    .kept_options(&catalog_scope(choice))
                    .unwrap_or_default(),
            })
            .collect();
        let caller_options = self
            .saved_chat_pick(caller)
            .map(|pick| pick.options.into_iter().collect())
            .unwrap_or_default();
        AgentCatalog {
            agents,
            caller_options,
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
        self.queue.pause(chat.clone());
        self.engine.unwatch_all(chat);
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

    /// Stop on a chat stops what it delegated.
    pub(super) fn stop_delegated(&mut self, parent: &ThreadId, cx: &mut Context<Self>) {
        match self.engine.stop_delegated_tasks(parent) {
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
                let catalog = this.agent_catalog(&ids[0]);
                assert_eq!(catalog.agents.len(), this.agents.len());
                assert!(catalog.agents.iter().all(|a| !a.id.is_empty()));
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
                assert!(this.engine.pending_agent_requests().unwrap().is_empty());
            });
        })
        .unwrap();
    }
}
