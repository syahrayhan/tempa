//! The tools that read and steer other chats, after T3 Code's thread tools.
//! A write stays in the caller's project and never reaches a chat that is
//! allowed more than the caller.

use std::path::{Path, PathBuf};

use perihelion_core::{ThreadId, ThreadStatus, mention_ref};
use serde_json::{Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::delegation::{AgentCatalog, ENDED, options_of};
use crate::engine::Engine;
use crate::mcp_server::check_queue;
use crate::settings::RuntimeMode;

/// Store key of a fork to merge back once the chat it came from is idle.
const MERGE_PREFIX: &str = "merge_at_turn_end:";
/// Characters of the message that goes with files, as the tool says.
const MAX_MESSAGE: usize = 120_000;
/// Files one `chat_send_attachments` may name.
const MAX_ATTACHMENTS: usize = 8;

/// Store key for a chat that settles or archives when its turn ends.
const CLOSE_PREFIX: &str = "close_at_turn_end:";

/// A fork that waited, now merged into the chat it came from.
pub struct MergedFork {
    pub into: ThreadId,
    /// Why it could not be merged, for the user.
    pub failure: Option<String>,
}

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
            "chat_transfer" => self.transfer_chat(caller, &chat, action, args),
            "chat_send_attachments" => self.send_attachments(caller, &chat, args),
            "configure_chat" => self.configure_chat(Some(caller), &chat, args, catalog),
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

    fn transfer_chat(
        &self,
        caller: &ThreadId,
        chat: &ThreadId,
        action: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        let failed = |e: crate::Error| e.to_string();
        let thread = self.thread_view(chat).map_err(failed)?.thread;
        match action {
            "fork" => {
                // The latest finished turn: not the one still being written.
                let running = self
                    .store()
                    .latest_run(chat)
                    .map_err(|e| e.to_string())?
                    .filter(|run| run.finished_at.is_none())
                    .map(|run| run.id);
                let items = self.store().list_items(chat).map_err(|e| e.to_string())?;
                let from = items
                    .into_iter()
                    .rfind(|item| running.is_none() || item.run_id != running)
                    .ok_or("There is no finished turn to fork from yet.")?;
                let title = args["title"].as_str().map(str::trim).unwrap_or("");
                let title = match title.is_empty() {
                    true => format!("{} (fork)", thread.title),
                    false => title.to_owned(),
                };
                let fork = self
                    .fork_thread(chat, Some(&from.id), &title)
                    .map_err(failed)?;
                // Never allowed more than the chat that asked for it.
                let mode = self.chat_runtime_mode(&fork.id);
                self.set_chat_runtime_mode(&fork.id, mode.min(self.chat_runtime_mode(caller)))
                    .map_err(failed)?;
                Ok(AgentAnswer::with(
                    json!({"targetChatId": fork.id.to_string()}),
                    vec![AgentEffect::Reload],
                ))
            }
            "merge_back" => {
                let parent = thread
                    .parent_thread_id
                    .ok_or("That chat is not a fork of another chat.")?;
                self.refuse_subagent(chat).map_err(failed)?;
                if args["target_chat_id"]
                    .as_str()
                    .is_some_and(|target| target != parent.as_str())
                {
                    return Err("A fork merges back into the chat it was forked from.".into());
                }
                if parent != *caller
                    && let Some(refusal) = self.caller_refusal(Some(caller), &parent)
                {
                    return Err(refusal.replace("send the message", "merge into it"));
                }
                let mut reply = json!({"targetChatId": parent.to_string()});
                // Merging takes everything the fork wrote, so once, at its end.
                if self.has_turn_running(chat)? || self.has_turn_running(&parent)? {
                    self.store()
                        .set_setting(&format!("{MERGE_PREFIX}{chat}"), parent.as_str())
                        .map_err(|e| e.to_string())?;
                    reply["mergesWhenTurnEnds"] = json!(true);
                    return Ok(AgentAnswer::said(reply));
                }
                reply["itemsAdded"] = json!(self.merge_back(chat).map_err(failed)?.items_added);
                Ok(AgentAnswer::with(reply, vec![AgentEffect::Reload]))
            }
            _ => Err("action is fork or merge_back.".into()),
        }
    }

    /// Sends files to another chat as references in a message: they are on
    /// this machine, so nothing is uploaded or copied.
    fn send_attachments(
        &self,
        caller: &ThreadId,
        chat: &ThreadId,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        if chat == caller {
            return Err("That is this chat; it can't send itself a message.".into());
        }
        let retry = args["clientRequestId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| format!("agent_call:{caller}:chat_send_attachments:{id}"));
        let said = json!({"chatId": chat.to_string(), "status": "queued"});
        if let Some(key) = &retry
            && self
                .store()
                .get_setting(key)
                .map_err(|e| e.to_string())?
                .is_some()
        {
            return Ok(AgentAnswer::said(said));
        }
        let paths = args["attachments"]
            .as_array()
            .filter(|paths| (1..=MAX_ATTACHMENTS).contains(&paths.len()))
            .ok_or(format!("attachments is 1 to {MAX_ATTACHMENTS} file paths."))?;
        // A chat that asks before it reads names only files of its own folders.
        let mut folders = Vec::new();
        if self.chat_runtime_mode(caller) != RuntimeMode::FullAccess {
            let view = self.thread_view(caller).map_err(|e| e.to_string())?;
            folders.push(PathBuf::from(&view.project.root_path));
            folders.extend(self.workdir(&view.thread).ok());
            folders = folders
                .iter()
                .filter_map(|f| f.canonicalize().ok())
                .collect();
        }
        let mut references = Vec::new();
        for path in paths {
            let path = path.as_str().unwrap_or("");
            let file = Path::new(path)
                .canonicalize()
                .ok()
                .filter(|file| Path::new(path).is_absolute() && file.is_file())
                .ok_or_else(|| format!("{path} is not an absolute path to a file."))?;
            if self.chat_runtime_mode(caller) != RuntimeMode::FullAccess
                && !folders.iter().any(|folder| file.starts_with(folder))
            {
                return Err(format!(
                    "{path} is outside this chat's folders, which only a full-access chat may send."
                ));
            }
            let file = file.to_string_lossy();
            if file.contains('"') || file.chars().any(char::is_control) {
                return Err(format!("{path} has characters a message can't carry."));
            }
            references.push(mention_ref(&file));
        }
        let mut message = references.join(" ");
        let words = args["message"].as_str().map(str::trim).unwrap_or("");
        if words.chars().count() > MAX_MESSAGE {
            return Err(format!("message is at most {MAX_MESSAGE} characters."));
        }
        if !words.is_empty() {
            message.push_str("\n\n");
            message.push_str(words);
        }
        check_queue(self)?;
        if self.turn_stopped(caller) {
            return Err(ENDED.into());
        }
        self.request_turn(chat, &message, None, Some(caller))
            .map_err(|e| e.to_string())?;
        self.follow_up_task(caller, chat)?;
        if let Some(key) = retry {
            self.store()
                .set_setting(&key, "1")
                .map_err(|e| e.to_string())?;
        }
        Ok(AgentAnswer::said(said))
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

    /// `perihelion thread configure`: the agents' `configure_chat`, with no
    /// calling chat whose mode limits it.
    ///
    /// # Errors
    /// Why the chat can't be changed so.
    pub fn configure_named_chat(
        &self,
        chat: &ThreadId,
        selection: Value,
        catalog: &AgentCatalog,
    ) -> Result<AgentAnswer, String> {
        if !selection.is_null() {
            self.refuse_subagent(chat).map_err(|e| e.to_string())?;
        }
        let args = json!({"modelSelection": selection});
        self.configure_chat(None, chat, &args, catalog)
    }

    fn configure_chat(
        &self,
        caller: Option<&ThreadId>,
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
        // A chat never set runs what its last turn used.
        let current = match pick {
            Some(pick) => Some(pick.agent.clone()),
            None => {
                let failed = |e: perihelion_store::StoreError| e.to_string();
                let store = self.store();
                match store.latest_run(chat).map_err(failed)? {
                    Some(run) => store.get_session(&run.session_id).map_err(failed)?,
                    None => None,
                }
                .map(|session| session.provider_scope())
            }
        };
        if current.is_some_and(|current| current != agent.id) && self.has_turn_running(chat)? {
            return Err("A turn is running. Change the provider when it ends.".into());
        }
        let held = pick
            .filter(|pick| pick.agent == agent.id)
            .map(|pick| pick.options.clone())
            .unwrap_or_default();
        let options = options_of(&selection["options"])?.unwrap_or_else(|| held.clone());
        self.check_options(caller, agent, &options, &held)?;
        if let Some(caller) = caller
            && let Some(refusal) = self.agent_turn_refusal(Some(caller), chat, &agent.provider)
        {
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

    /// Whether a turn runs in `chat`. Its run ends a little before the chat is
    /// idle, and until both are, nothing can be merged there.
    fn has_turn_running(&self, chat: &ThreadId) -> Result<bool, String> {
        let failed = |e: perihelion_store::StoreError| e.to_string();
        let run = self.store().latest_run(chat).map_err(failed)?;
        let thread = self.store().get_thread(chat).map_err(failed)?;
        Ok(run.is_some_and(|run| run.finished_at.is_none())
            || thread.is_some_and(|thread| {
                matches!(
                    thread.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                )
            }))
    }

    /// Merges the forks that waited for a turn to end, theirs or that of the
    /// chat they go into.
    pub fn merge_finished_forks(&self) -> Result<Vec<MergedFork>, String> {
        let waiting = self
            .store()
            .settings_with_prefix(MERGE_PREFIX)
            .map_err(|e| e.to_string())?;
        let mut merged = Vec::new();
        for (key, parent) in waiting {
            let parent = ThreadId::from(parent);
            let fork = ThreadId::from(key[MERGE_PREFIX.len()..].to_owned());
            if self.has_turn_running(&parent)? || self.has_turn_running(&fork)? {
                continue;
            }
            if !self
                .store()
                .delete_setting(&key)
                .map_err(|e| e.to_string())?
            {
                continue;
            }
            let there = self.store().get_thread(&fork);
            let Some(thread) = there.map_err(|e| e.to_string())? else {
                // Deleted since.
                continue;
            };
            let failure = self.merge_back(&fork).err().map(|error| {
                let title = crate::untrusted::label(&thread.title, 80);
                format!("Couldn't merge {title} back into the chat it came from: {error}")
            });
            merged.push(MergedFork {
                into: parent,
                failure,
            });
        }
        Ok(merged)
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
