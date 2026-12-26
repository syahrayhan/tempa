//! What the running app does for an agent's tool call: the calling chat comes
//! from the session's token (see [`crate::bridge`]), and a call of a run that
//! has ended does nothing.

use perihelion_core::{ProjectId, ThreadId};
use serde_json::{Value, json};

use crate::delegation::{AgentCatalog, AgentEntry, ENDED, MAX_ACTIVE_TASKS, MAX_TASK_DEPTH};
use crate::engine::Engine;
use crate::settings::RuntimeMode;
use crate::task_clock::TaskDispatch;

/// Who a tool is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKind {
    /// Starts or steers other work: behind "Agents can manage chats".
    Manage,
    /// Touches only the calling chat.
    Own,
}

/// The tools the app answers, and who each is for.
pub(crate) fn tool_kind(name: &str) -> Option<ToolKind> {
    match name {
        "delegate_task" | "task_status" | "task_cancel" | "orchestrator_capabilities" => {
            Some(ToolKind::Manage)
        }
        "interrupt_chat"
        | "configure_chat"
        | "organize_chat"
        | "rename_chat"
        | "chat_queue"
        | "pending_request"
        | "chat_transfer"
        | "chat_send_attachments" => Some(ToolKind::Manage),
        "schedule_task"
        | "list_scheduled_tasks"
        | "run_scheduled_task_now"
        | "delete_scheduled_task" => Some(ToolKind::Manage),
        "project_list" | "project_read" | "project_create" | "project_clone" | "project_update"
        | "project_delete" => Some(ToolKind::Manage),
        "theme_read" | "theme_set" => Some(ToolKind::Manage),
        "environment_read" | "mcp_servers_read" | "mcp_server_update" => Some(ToolKind::Manage),
        // These touch only the calling chat, so no switch, as in T3 Code.
        "worktree_status" | "worktree_list" | "worktree_handoff" | "send_to_user"
        | "submit_output" | "html_preview" => Some(ToolKind::Own),
        _ => None,
    }
}

/// Whether the app answers the tool `name` over the bridge.
pub fn is_agent_tool(name: &str) -> bool {
    tool_kind(name).is_some()
}

/// What the app has to do besides answering.
#[derive(Debug)]
pub enum AgentEffect {
    /// Send this claimed run of a scheduled task.
    RunTask(Box<TaskDispatch>),
    /// Stop the turn of this chat and hold its queue.
    Stop(ThreadId),
    /// Stop the turn of this chat; what waits still follows.
    Interrupt(ThreadId),
    /// Mark this chat unread.
    Unread(ThreadId),
    /// Write this chat a new title.
    Regenerate(ThreadId),
    /// Keep this agent, model and options for the chat.
    Configure {
        chat: ThreadId,
        agent: String,
        model: Option<String>,
        options: Vec<(String, String)>,
    },
    /// Do a `chat_queue` action on this chat's queue and answer with it.
    Queue { chat: ThreadId, args: Value },
    /// Do a `pending_request` action on this chat's questions and answer with it.
    Question { chat: ThreadId, args: Value },
    /// Tell the user what an agent changed.
    Notice(String),
    /// Answer `theme_read` or `theme_set` with the themes the app holds.
    Theme { tool: String, args: Value },
    /// Take this project out of Perihelion; its folder stays.
    RemoveProject(ProjectId),
    /// Chats changed: read them again.
    Reload,
}

/// The answer to one call.
#[derive(Debug)]
pub struct AgentAnswer {
    pub reply: Value,
    pub effects: Vec<AgentEffect>,
}

impl AgentAnswer {
    pub(crate) fn said(reply: Value) -> Self {
        Self {
            reply,
            effects: Vec::new(),
        }
    }

    pub(crate) fn with(reply: Value, effects: Vec<AgentEffect>) -> Self {
        Self { reply, effects }
    }
}

impl Engine {
    /// Why `caller` may not call `tool` now.
    pub fn check_agent_call(&self, caller: &ThreadId, tool: &str) -> Result<(), String> {
        let kind = tool_kind(tool).ok_or_else(|| format!("unknown tool: {tool}"))?;
        let manages = self
            .settings()
            .is_ok_and(|settings| settings.agents_manage_chats);
        if kind == ToolKind::Manage && !manages {
            return Err(format!(
                "{tool} is turned off in Perihelion's settings. Ask the user to turn it on."
            ));
        }
        if self.live_run(caller)?.is_none() {
            return Err(ENDED.into());
        }
        Ok(())
    }

    /// Answers one call of the agent of `caller`.
    pub fn agent_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
        catalog: &AgentCatalog,
    ) -> Result<AgentAnswer, String> {
        self.check_agent_call(caller, tool)?;
        let text = |key: &str| args[key].as_str().map(str::trim).unwrap_or("");
        match tool {
            "delegate_task" => {
                let task = self.delegate_task(caller, args, catalog)?;
                let state = self.task_state(&task)?;
                let reply = self.task_reply(&task, &state)?;
                Ok(AgentAnswer::with(reply, vec![AgentEffect::Reload]))
            }
            "task_status" => self
                .task_status(caller, text("taskId"))
                .map(AgentAnswer::said),
            "task_cancel" => {
                let (reply, stop) = self.task_cancel(caller, text("taskId"))?;
                let effects = stop.into_iter().map(AgentEffect::Stop).collect();
                Ok(AgentAnswer::with(reply, effects))
            }
            "orchestrator_capabilities" => self
                .capabilities(caller, text("search"), catalog)
                .map(AgentAnswer::said),
            "schedule_task"
            | "list_scheduled_tasks"
            | "run_scheduled_task_now"
            | "delete_scheduled_task" => self.schedule_tool(caller, tool, args),
            "send_to_user" | "submit_output" => self.output_tool(caller, tool, args),
            "project_list" | "project_read" | "project_create" | "project_update"
            | "project_delete" => self.project_tool(caller, tool, args),
            "environment_read" | "mcp_servers_read" | "mcp_server_update" => {
                self.environment_tool(caller, tool, args)
            }
            "theme_read" | "theme_set" => {
                if tool == "theme_set" {
                    self.require_full_access(caller)?;
                }
                let (tool, args) = (tool.to_owned(), args.clone());
                Ok(AgentAnswer::with(
                    Value::Null,
                    vec![AgentEffect::Theme { tool, args }],
                ))
            }
            "worktree_status" | "worktree_list" | "worktree_handoff" => {
                self.worktree_tool(caller, tool, args)
            }
            "interrupt_chat"
            | "configure_chat"
            | "organize_chat"
            | "rename_chat"
            | "chat_queue"
            | "pending_request"
            | "chat_transfer"
            | "chat_send_attachments" => self.chat_tool(caller, tool, args, catalog),
            other => Err(format!("unknown tool: {other}")),
        }
    }

    fn capabilities(
        &self,
        caller: &ThreadId,
        search: &str,
        catalog: &AgentCatalog,
    ) -> Result<Value, String> {
        /// Models listed for one provider, as T3 Code's.
        const LISTED_MODELS: usize = 8;
        let view = self.thread_view(caller).map_err(|e| e.to_string())?;
        let session = view.active_session;
        let search = search.to_lowercase();
        let provider = |agent: &AgentEntry| {
            let models: Vec<Value> = agent
                .models
                .iter()
                .filter(|(id, label)| {
                    search.is_empty()
                        || id.to_lowercase().contains(&search)
                        || label.to_lowercase().contains(&search)
                })
                .take(LISTED_MODELS)
                .map(|(id, label)| json!({"id": id, "label": label}))
                .collect();
            let options: Vec<Value> = agent
                .options
                .iter()
                .filter(|option| option.category.as_deref() != Some("model"))
                .map(|option| {
                    let values: Vec<&str> =
                        option.options.iter().map(|o| o.value.as_str()).collect();
                    json!({"id": option.id, "label": option.name, "values": values})
                })
                .collect();
            json!({
                "providerInstanceId": agent.id,
                "driverKind": agent.provider,
                "displayName": agent.label,
                "available": agent.available,
                "models": models,
                "options": options,
                "supportedRuntimeModes": RuntimeMode::ALL
                    .iter()
                    .filter(|mode| {
                        **mode != RuntimeMode::Auto
                            || self.reviews_own_permissions(&agent.provider)
                    })
                    .map(|mode| mode.id())
                    .collect::<Vec<_>>(),
            })
        };
        Ok(json!({
            "parentThreadId": caller.to_string(),
            "inheritedProviderInstanceId": session.as_ref().map(|s| s.provider_scope()),
            "inheritedModel": session.as_ref().map(|s| s.model.clone()),
            "runtimeMode": self.chat_runtime_mode(caller).id(),
            "interactionMode": if self.chat_planning(caller)? { "plan" } else { "default" },
            "providers": catalog.agents.iter().map(provider).collect::<Vec<_>>(),
            "features": {
                "appOwnedSubagents": true,
                "cancellation": true,
                "scheduledTasks": true,
                "maxActiveTasks": MAX_ACTIVE_TASKS,
                "maxTaskDepth": MAX_TASK_DEPTH,
            },
        }))
    }
}
