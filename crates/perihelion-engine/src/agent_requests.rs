//! Turns that agents ask for through Perihelion's MCP server: a new chat with a
//! first message, or a message to a chat that already exists. The MCP server
//! runs in the agent's own process, so it only queues the request here; the
//! app picks it up, starts the turn with the right agent and records it like
//! any other turn.
//!
//! Each request is its own `kv` row, and the app takes one by deleting its
//! row, so two processes never start the same turn.

use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, ThreadId, ThreadStatus, TimestampMs, now_ms,
};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

const REQUEST_PREFIX: &str = "agent_request:";

/// When the latest request for a chat was queued, so a wait can tell a turn
/// that answered it from an older one.
fn last_request_key(thread_id: &ThreadId) -> String {
    format!("agent_request_last:{thread_id}")
}

/// Why the latest request for a chat was not run.
fn refused_key(thread_id: &ThreadId) -> String {
    format!("agent_request_refused:{thread_id}")
}

/// A turn an agent asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRequest {
    /// The `kv` key; [`Engine::claim_agent_request`] takes it.
    #[serde(skip)]
    pub key: String,
    /// The chat the message goes to.
    pub thread_id: ThreadId,
    /// The message.
    pub text: String,
    /// The agent to run it with (a provider key such as `claude`), when the
    /// asking agent named one.
    #[serde(default)]
    pub agent: Option<String>,
    /// The chat whose agent asked; its mode limits what this turn may run in.
    #[serde(default)]
    pub caller: Option<ThreadId>,
    /// The model to run it on, when one was named.
    #[serde(default)]
    pub model: Option<String>,
    /// The user sent it from the `perihelion` command, not an agent: it needs
    /// no leave to manage chats, and no chat's mode limits it.
    #[serde(default)]
    pub user: bool,
    pub created_at: TimestampMs,
}

/// Where a chat stands for an agent that started or messaged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatProgress {
    /// The message waits for the app to start the turn (the app may be closed).
    Queued,
    /// The agent is working.
    Working,
    /// The agent waits for the user to allow something.
    NeedsApproval,
    /// The latest turn ended; its final reply, if it wrote one.
    Done { reply: Option<String>, failed: bool },
    /// The app did not run the message, for this reason.
    Refused(String),
}

impl Engine {
    /// Queues `text` for `thread_id`, for the app to send with `agent` (or the
    /// agent the chat used last).
    pub fn request_turn(
        &self,
        thread_id: &ThreadId,
        text: &str,
        agent: Option<&str>,
        caller: Option<&ThreadId>,
    ) -> Result<AgentRequest> {
        self.queue_turn(thread_id, text, agent, None, caller, false)
    }

    /// [`Engine::request_turn`] for a message the user sent from a terminal.
    pub fn request_user_turn(
        &self,
        thread_id: &ThreadId,
        text: &str,
        agent: Option<&str>,
        model: Option<&str>,
    ) -> Result<AgentRequest> {
        self.queue_turn(thread_id, text, agent, model, None, true)
    }

    fn queue_turn(
        &self,
        thread_id: &ThreadId,
        text: &str,
        agent: Option<&str>,
        model: Option<&str>,
        caller: Option<&ThreadId>,
        user: bool,
    ) -> Result<AgentRequest> {
        self.refuse_subagent(thread_id)?;
        let thread = self.thread_of(thread_id)?;
        if thread.status == ThreadStatus::Archived {
            return Err(Error::Invalid(format!("chat {thread_id} is archived")));
        }
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("the message is empty".to_owned()));
        }
        let created_at = now_ms();
        let request = AgentRequest {
            key: format!("{REQUEST_PREFIX}{created_at:016}:{}", ItemId::generate()),
            thread_id: thread_id.clone(),
            text: text.to_owned(),
            agent: agent
                .map(str::trim)
                .filter(|agent| !agent.is_empty())
                .map(str::to_owned),
            caller: caller.cloned(),
            model: model.map(str::to_owned),
            user,
            created_at,
        };
        self.save_agent_request(&request)?;
        self.inner.store.delete_setting(&refused_key(thread_id))?;
        self.inner
            .store
            .set_setting(&last_request_key(thread_id), &created_at.to_string())?;
        Ok(request)
    }

    fn save_agent_request(&self, request: &AgentRequest) -> Result<()> {
        let value = serde_json::to_string(request)
            .map_err(|error| Error::Invalid(format!("couldn't store the request: {error}")))?;
        self.inner.store.set_setting(&request.key, &value)?;
        Ok(())
    }

    /// Every queued request, oldest first. Rows that don't parse are dropped.
    pub fn pending_agent_requests(&self) -> Result<Vec<AgentRequest>> {
        let mut requests = Vec::new();
        for (key, value) in self.inner.store.settings_with_prefix(REQUEST_PREFIX)? {
            match serde_json::from_str::<AgentRequest>(&value) {
                Ok(mut request) => {
                    request.key = key;
                    requests.push(request);
                }
                Err(error) => {
                    log::warn!("dropping the unreadable agent request {key}: {error}");
                    self.inner.store.delete_setting(&key)?;
                }
            }
        }
        Ok(requests)
    }

    /// Takes `request` off the queue; false when another process took it.
    pub fn claim_agent_request(&self, request: &AgentRequest) -> Result<bool> {
        Ok(self.inner.store.delete_setting(&request.key)?)
    }

    /// Puts back a request whose turn couldn't start.
    pub fn requeue_agent_request(&self, request: &AgentRequest) -> Result<()> {
        self.save_agent_request(request)
    }

    /// Why `request` may not run now: either chat's mode can have changed
    /// while it waited.
    pub fn agent_request_refusal(&self, request: &AgentRequest) -> Option<String> {
        if request.user {
            return None;
        }
        self.caller_refusal(request.caller.as_ref(), &request.thread_id)
    }

    /// Takes `request` off the queue without running it and says `reason` in
    /// its chat; false when another process took it.
    pub fn refuse_agent_request(&self, request: &AgentRequest, reason: &str) -> Result<bool> {
        if !self.claim_agent_request(request)? {
            return Ok(false);
        }
        let thread_id = &request.thread_id;
        let ordinal = self
            .inner
            .store
            .list_items(thread_id)?
            .iter()
            .map(|item| item.run_ordinal)
            .max()
            .unwrap_or(0);
        self.inner.store.insert_item(&Item {
            id: ItemId::generate(),
            thread_id: thread_id.clone(),
            run_id: None,
            run_ordinal: ordinal,
            session_id: None,
            kind: ItemKind::Error,
            text: reason.to_owned(),
            detail: None,
            status: ItemStatus::Failed,
            run_status: None,
            created_at: now_ms(),
        })?;
        self.inner
            .store
            .set_setting(&refused_key(thread_id), reason)?;
        Ok(true)
    }

    /// Where `thread_id` stands since the latest message an agent queued for
    /// it (or since its latest turn when none was queued).
    pub fn chat_progress(&self, thread_id: &ThreadId) -> Result<ChatProgress> {
        let thread = self.thread_of(thread_id)?;
        match thread.status {
            ThreadStatus::Running => return Ok(ChatProgress::Working),
            ThreadStatus::NeedsApproval => return Ok(ChatProgress::NeedsApproval),
            _ => {}
        }
        if self
            .pending_agent_requests()?
            .iter()
            .any(|request| request.thread_id == *thread_id)
        {
            return Ok(ChatProgress::Queued);
        }
        let asked_at: TimestampMs = self
            .inner
            .store
            .get_setting(&last_request_key(thread_id))?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let run = self.inner.store.latest_run(thread_id)?;
        let Some(run) = run.filter(|run| run.started_at >= asked_at) else {
            if let Some(reason) = self.inner.store.get_setting(&refused_key(thread_id))? {
                return Ok(ChatProgress::Refused(reason));
            }
            // Taken by the app, turn not begun yet; or nothing ever ran.
            return Ok(if asked_at > 0 {
                ChatProgress::Queued
            } else {
                ChatProgress::Done {
                    reply: None,
                    failed: false,
                }
            });
        };
        if run.finished_at.is_none() {
            return Ok(ChatProgress::Working);
        }
        let reply = self
            .inner
            .store
            .list_items(thread_id)?
            .into_iter()
            .rev()
            .find(|item| {
                item.run_id.as_ref() == Some(&run.id)
                    && item.kind == ItemKind::AssistantMessage
                    && crate::html_render::html_render_of(item).is_none()
                    && !item.text.trim().is_empty()
            })
            .map(|item| item.text);
        Ok(ChatProgress::Done {
            reply,
            failed: run.status != perihelion_core::RunStatus::Completed,
        })
    }
}
