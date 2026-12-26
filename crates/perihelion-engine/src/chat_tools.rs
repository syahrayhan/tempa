//! The tools that read and steer other chats, after T3 Code's thread tools.
//! A write stays in the caller's project and never reaches a chat that is
//! allowed more than the caller.

use perihelion_core::{ThreadId, ThreadStatus};
use serde_json::{Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::delegation::{AgentCatalog, options_of};
use crate::engine::Engine;

/// Store key for a chat that settles or archives when its turn ends.
const CLOSE_PREFIX: &str = "close_at_turn_end:";

impl Engine {
    pub(crate) fn chat_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
        catalog: &AgentCatalog,
    ) -> Result<AgentAnswer, String> {
        let action = args["action"].as_str().unwrap_or("");
        let chat = self.named_chat(caller, args)?;
        let writes = match tool {
            "configure_chat" => !args["modelSelection"].is_null(),
            "chat_queue" => !matches!(action, "list" | "read"),
            "pending_request" => action == "respond",
            _ => true,
        };
        if writes
            && chat != *caller
            && let Some(refusal) = self.caller_refusal(Some(caller), &chat)
        {
            return Err(refusal.replace("send the message", "change it"));
        }
        match tool {
            "interrupt_chat" => self.interrupt_chat(caller, &chat, args),
            "configure_chat" => self.configure_chat(caller, &chat, args, catalog),
            "organize_chat" => self.organize_chat(caller, &chat, action, args),
            "rename_chat" => self.rename_chat(&chat, action, args),
            "chat_queue" => {
                if !matches!(
                    action,
                    "list" | "read" | "edit" | "cancel" | "reorder" | "promote_to_steer"
                ) {
                    return Err(
                        "action is list, read, edit, cancel, reorder or promote_to_steer.".into(),
                    );
                }
                let args = args.clone();
                Ok(AgentAnswer::with(
                    Value::Null,
                    vec![AgentEffect::Queue { chat, args }],
                ))
            }
            "pending_request" => {
                if !matches!(action, "list" | "read" | "respond") {
                    return Err("action is list, read or respond.".into());
                }
                let args = args.clone();
                Ok(AgentAnswer::with(
                    Value::Null,
                    vec![AgentEffect::Question { chat, args }],
                ))
            }
            other => Err(format!("unknown tool: {other}")),
        }
    }

    /// `chat_id`, or the caller, as a chat of the caller's project.
    fn named_chat(&self, caller: &ThreadId, args: &Value) -> Result<ThreadId, String> {
        let Some(id) = args["chat_id"].as_str().filter(|id| !id.is_empty()) else {
            return Ok(caller.clone());
        };
        let own = self.thread_view(caller).map_err(|e| e.to_string())?.project;
        let id = ThreadId::from(id.to_owned());
        match self.thread_view(&id) {
            Ok(view) if view.project.id == own.id => Ok(id),
            _ => Err(format!(
                "No Perihelion chat in {} has the id {id}.",
                own.name
            )),
        }
    }

    fn interrupt_chat(
        &self,
        caller: &ThreadId,
        chat: &ThreadId,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        if chat == caller {
            return Err("That is this chat; end your turn instead.".into());
        }
        let running = self
            .store()
            .latest_run(chat)
            .map_err(|e| e.to_string())?
            .is_some_and(|run| run.finished_at.is_none());
        let mut effects = Vec::new();
        if args["stop"] == true {
            let children = self.stop_delegated_tasks(chat)?;
            effects.extend(children.into_iter().map(AgentEffect::Stop));
            effects.push(AgentEffect::Stop(chat.clone()));
        } else if running {
            effects.push(AgentEffect::Interrupt(chat.clone()));
        }
        let status = if running {
            "interrupt_requested"
        } else {
            "no_active_run"
        };
        Ok(AgentAnswer::with(
            json!({"chatId": chat.to_string(), "status": status}),
            effects,
        ))
    }

    fn configure_chat(
        &self,
        caller: &ThreadId,
        chat: &ThreadId,
        args: &Value,
        catalog: &AgentCatalog,
    ) -> Result<AgentAnswer, String> {
        let pick = catalog.target_pick.as_ref();
        let selection = &args["modelSelection"];
        if selection.is_null() {
            let options: Vec<Value> = pick
                .map(|pick| &pick.options[..])
                .unwrap_or_default()
                .iter()
                .map(|(id, value)| json!({"id": id, "value": value}))
                .collect();
            return Ok(AgentAnswer::said(json!({
                "chatId": chat.to_string(),
                "modelSelection": {
                    "instanceId": pick.map(|pick| &pick.agent),
                    "model": pick.and_then(|pick| pick.model.as_ref()),
                    "options": options,
                },
                "runtimeMode": self.chat_runtime_mode(chat).id(),
                "interactionMode": if self.chat_planning(chat)? { "plan" } else { "default" },
            })));
        }
        let name = selection["instanceId"]
            .as_str()
            .or_else(|| pick.map(|pick| pick.agent.as_str()))
            .unwrap_or("");
        let agent = catalog
            .find(name)
            .filter(|agent| agent.available)
            .ok_or_else(|| format!("Provider instance {name} is not available."))?;
        let model = selection["model"].as_str().map(str::to_owned);
        if let Some(model) = &model {
            let listed = agent.models.iter().any(|(id, _)| id == model);
            if !listed && !agent.models.is_empty() {
                return Err(format!(
                    "Model {model} is not listed for {}. Ask orchestrator_capabilities.",
                    agent.id
                ));
            }
        }
        let held = pick
            .filter(|pick| pick.agent == agent.id)
            .map(|pick| pick.options.clone())
            .unwrap_or_default();
        let options = options_of(&selection["options"])?.unwrap_or_else(|| held.clone());
        self.check_options(caller, agent, &options, &held)?;
        if let Some(refusal) = self.agent_turn_refusal(Some(caller), chat, &agent.provider) {
            return Err(refusal.replace("run it", "change it"));
        }
        let effect = AgentEffect::Configure {
            chat: chat.clone(),
            agent: agent.id.clone(),
            model,
            options,
        };
        Ok(AgentAnswer::with(
            json!({"chatId": chat.to_string(), "configured": true}),
            vec![effect],
        ))
    }

    fn organize_chat(
        &self,
        caller: &ThreadId,
        chat: &ThreadId,
        action: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        let id = chat.as_str();
        let error = |e: crate::Error| e.to_string();
        let done = |effects| {
            let reply = json!({"chatId": chat.to_string(), "action": action});
            Ok(AgentAnswer::with(reply, effects))
        };
        // Its own turn still runs, so it closes when that one ends.
        if chat == caller && matches!(action, "settle" | "archive") {
            let run = self
                .store()
                .latest_run(chat)
                .map_err(|e| e.to_string())?
                .ok_or("This chat has no turn.")?;
            self.store()
                .set_setting(
                    &format!("{CLOSE_PREFIX}{chat}"),
                    &format!("{action} {}", run.id),
                )
                .map_err(|e| e.to_string())?;
            let key = format!("{action}sWhenTurnEnds");
            return Ok(AgentAnswer::said(json!({ (key): true })));
        }
        match action {
            "pin" => self.update_settings(|s| {
                if !s.pinned_threads.iter().any(|pinned| pinned == id) {
                    s.pinned_threads.push(id.to_owned());
                }
            }),
            "unpin" => self.update_settings(|s| s.pinned_threads.retain(|pinned| pinned != id)),
            "snooze" => {
                let until = match args["snoozedUntil"].as_str() {
                    Some(text) => Some(
                        text.parse::<jiff::Timestamp>()
                            .map_err(|_| "snoozedUntil is an ISO date and time.")?
                            .as_millisecond(),
                    ),
                    None => None,
                };
                self.snooze_thread(id, until)
            }
            "unsnooze" => self.wake_thread(id),
            "settle" => self.settle_threads(&[id], true),
            "unsettle" => self.settle_threads(&[id], false),
            "archive" => {
                // As the sidebar, which does not archive a chat at work.
                let run = self.store().latest_run(chat).map_err(|e| e.to_string())?;
                if run.is_some_and(|run| run.finished_at.is_none()) {
                    return Err("Stop the agent before removing this thread.".into());
                }
                self.archive_thread(chat, false).map_err(error)?;
                return done(vec![AgentEffect::Reload]);
            }
            "unarchive" => {
                self.unarchive_thread(chat).map_err(error)?;
                return done(vec![AgentEffect::Reload]);
            }
            "mark_unread" => return done(vec![AgentEffect::Unread(chat.clone())]),
            _ => {
                return Err("action is pin, unpin, snooze, unsnooze, settle, unsettle, \
                            archive, unarchive or mark_unread."
                    .into());
            }
        }
        .map_err(error)?;
        done(vec![AgentEffect::Reload])
    }

    fn rename_chat(
        &self,
        chat: &ThreadId,
        action: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        let title = args["title"].as_str().map(str::trim).unwrap_or("");
        match action {
            "rename" if !title.is_empty() => {
                let title = crate::compare::short_title(title);
                self.rename_thread(chat, &title)
                    .map_err(|e| e.to_string())?;
                Ok(AgentAnswer::with(
                    json!({"chatId": chat.to_string(), "title": title}),
                    vec![AgentEffect::Reload],
                ))
            }
            "regenerate_title" if title.is_empty() => Ok(AgentAnswer::with(
                json!({"chatId": chat.to_string(), "regenerating": true}),
                vec![AgentEffect::Regenerate(chat.clone())],
            )),
            _ => Err("rename requires title; regenerate_title does not accept one.".into()),
        }
    }

    /// Settles and archives the chats that asked for it at their turn's end.
    /// A failed turn, or a later one for a queued message, cancels it. Says
    /// whether any chat changed.
    pub fn close_finished_chats(&self) -> Result<bool, String> {
        let waiting = self
            .store()
            .settings_with_prefix(CLOSE_PREFIX)
            .map_err(|e| e.to_string())?;
        let mut changed = false;
        for (key, value) in waiting {
            let chat = ThreadId::from(key[CLOSE_PREFIX.len()..].to_owned());
            let Some((action, run)) = value.split_once(' ') else {
                continue;
            };
            let latest = self.store().latest_run(&chat).map_err(|e| e.to_string())?;
            if latest.is_some_and(|run| run.finished_at.is_none()) {
                continue;
            }
            let ours = self.latest_asked_run(&chat).map_err(|e| e.to_string())?;
            let ours = ours.filter(|latest| latest.id.to_string() == run);
            let queued = self
                .pending_agent_requests()
                .map_err(|e| e.to_string())?
                .iter()
                .any(|request| request.thread_id == chat);
            if !self
                .store()
                .delete_setting(&key)
                .map_err(|e| e.to_string())?
            {
                continue;
            }
            let completed =
                ours.is_some_and(|run| run.status == perihelion_core::RunStatus::Completed);
            let there = self
                .store()
                .get_thread(&chat)
                .map_err(|e| e.to_string())?
                .is_some_and(|thread| thread.status != ThreadStatus::Archived);
            if !completed || queued || !there {
                continue;
            }
            let closed = match action {
                "archive" => self.archive_thread(&chat, false).map_err(|e| e.to_string()),
                _ => self
                    .settle_threads(&[chat.as_str()], true)
                    .map(drop)
                    .map_err(|e| e.to_string()),
            };
            match closed {
                Ok(()) => changed = true,
                Err(error) => log::warn!("couldn't {action} {chat}: {error}"),
            }
        }
        Ok(changed)
    }
}
