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

use crate::delegation::stop_lock;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::settings::RuntimeMode;

const REQUEST_PREFIX: &str = "agent_request:";
/// Set while the app itself will carry a chat on.
const CONTINUES_PREFIX: &str = "continues:";

/// The message of a request the app took and has not begun.
fn claimed_key(thread_id: &ThreadId) -> String {
    format!("agent_claimed:{thread_id}")
}

/// A message whose turn was cancelled while it was being prepared.
fn cancelled_key(thread_id: &ThreadId) -> String {
    format!("cancelled_turn:{thread_id}")
}

/// When the latest request for a chat was queued, so a wait can tell a turn
/// that answered it from an older one.
fn last_request_key(thread_id: &ThreadId) -> String {
    format!("agent_request_last:{thread_id}")
}

/// Why the latest request for a chat was not run.
fn refused_key(thread_id: &ThreadId) -> String {
    format!("agent_request_refused:{thread_id}")
}

/// Set while what the chat had planned stands ended; a later plan clears it.
fn ended_key(thread_id: &ThreadId) -> String {
    format!("plans_ended:{thread_id}")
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
    /// Perihelion's own note that delegated tasks finished: no chat asked.
    #[serde(default)]
    pub wake: bool,
    /// Run it in plan mode.
    #[serde(default)]
    pub plan: bool,
    /// The agent's options to run it with.
    #[serde(default)]
    pub options: Vec<(String, String)>,
    /// Start a new agent session for it, as `/clear` does.
    #[serde(default)]
    pub fresh: bool,
    pub created_at: TimestampMs,
}

/// What a request carries besides its message.
#[derive(Default)]
pub(crate) struct RequestExtras {
    pub model: Option<String>,
    pub options: Vec<(String, String)>,
    pub plan: bool,
    pub user: bool,
    pub wake: bool,
    pub fresh: bool,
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
        self.queue_request(thread_id, text, agent, caller, RequestExtras::default())
    }

    /// [`Engine::request_turn`] for a message the user sent from a terminal.
    pub fn request_user_turn(
        &self,
        thread_id: &ThreadId,
        text: &str,
        agent: Option<&str>,
        model: Option<&str>,
    ) -> Result<AgentRequest> {
        let extras = RequestExtras {
            model: model.map(str::to_owned),
            user: true,
            ..RequestExtras::default()
        };
        self.queue_request(thread_id, text, agent, None, extras)
    }

    pub(crate) fn queue_request(
        &self,
        thread_id: &ThreadId,
        text: &str,
        agent: Option<&str>,
        caller: Option<&ThreadId>,
        extras: RequestExtras,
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
            model: extras.model,
            user: extras.user,
            wake: extras.wake,
            plan: extras.plan,
            options: extras.options,
            fresh: extras.fresh,
            created_at,
        };
        self.save_agent_request(&request)?;
        self.inner.store.delete_setting(&refused_key(thread_id))?;
        self.inner
            .store
            .set_setting(&last_request_key(thread_id), &created_at.to_string())?;
        Ok(request)
    }

    pub(crate) fn save_agent_request(&self, request: &AgentRequest) -> Result<()> {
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
        // One step: a stop finds the request queued or claimed, never neither.
        let _stops = stop_lock();
        let taken = self.inner.store.delete_setting(&request.key)?;
        if taken {
            self.inner
                .store
                .set_setting(&claimed_key(&request.thread_id), &request.text)?;
        }
        Ok(taken)
    }

    /// Puts back a request whose turn couldn't start.
    pub fn requeue_agent_request(&self, request: &AgentRequest) -> Result<()> {
        let _stops = stop_lock();
        let cancelled = self
            .inner
            .store
            .get_setting(&cancelled_key(&request.thread_id))?;
        if cancelled.as_ref() == Some(&request.text) {
            self.agent_turn_failed(&request.thread_id, "Stopped before this message started.");
            return Ok(());
        }
        // Queued again, so no longer in the app's hands.
        self.inner
            .store
            .delete_setting(&claimed_key(&request.thread_id))?;
        self.save_agent_request(request)
    }

    /// Takes `request` off the queue for good, so nobody waits for its answer.
    pub fn cancel_agent_request(&self, request: &AgentRequest) -> Result<()> {
        let _stops = stop_lock();
        let store = &self.inner.store;
        let chat = &request.thread_id;
        if !store.delete_setting(&request.key)? {
            return Ok(());
        }
        // One that still waits, or that the app is about to begin, answers later;
        // one before it that could not start has said so.
        let another = self
            .pending_agent_requests()?
            .iter()
            .any(|other| other.thread_id == *chat);
        if another
            || store.get_setting(&claimed_key(chat))?.is_some()
            || store.get_setting(&refused_key(chat))?.is_some()
        {
            return Ok(());
        }
        match self.latest_asked_run(chat)? {
            // The chat stands where it stood without the message.
            Some(run) => {
                store.set_setting(&last_request_key(chat), &run.started_at.to_string())?;
            }
            None => {
                self.agent_turn_failed(chat, "This message was cancelled before it started.");
            }
        }
        Ok(())
    }

    /// Ends everything `chat` has planned: its queued messages, the one the app
    /// took and has not begun, a move's continuation, and what the app would
    /// carry on with by itself. A message of the user's own later runs as ever.
    /// Under the stop lock.
    pub(crate) fn end_plans(&self, chat: &ThreadId) -> Result<()> {
        self.block_claimed_turn(chat)?;
        let mut unrun = false;
        for request in self.pending_agent_requests()? {
            if request.thread_id == *chat {
                unrun |= self.inner.store.delete_setting(&request.key)? && !request.wake;
            }
        }
        if unrun {
            // Whoever waits for a reply must not read it as queued for ever.
            self.agent_turn_failed(chat, "Stopped before this message started.");
        }
        self.stop_handoff_continuation(chat)?;
        self.set_continuing(chat, false);
        self.forget_interrupted_turn(chat)?;
        self.inner.store.set_setting(&ended_key(chat), "1")?;
        Ok(())
    }

    /// Keeps the turn the app is preparing for `chat` from beginning.
    pub(crate) fn block_claimed_turn(&self, chat: &ThreadId) -> Result<()> {
        let store = &self.inner.store;
        if let Some(text) = store.get_setting(&claimed_key(chat))? {
            store.set_setting(&cancelled_key(chat), &text)?;
        }
        Ok(())
    }

    /// Called as a turn of `chat` begins, under the stop lock: it fails when
    /// its message was cancelled meanwhile, or when the app carries on with what
    /// was stopped.
    pub(crate) fn admit_turn(&self, chat: &ThreadId, text: &str, carries_on: bool) -> Result<()> {
        let store = &self.inner.store;
        if carries_on && store.get_setting(&ended_key(chat))?.is_some() {
            return Err(Error::Invalid(
                "This chat was stopped, so Perihelion did not carry it on.".to_owned(),
            ));
        }
        store.delete_setting(&format!("{CONTINUES_PREFIX}{chat}"))?;
        let Some(cancelled) = store.get_setting(&cancelled_key(chat))? else {
            return Ok(());
        };
        store.delete_setting(&cancelled_key(chat))?;
        if text == cancelled {
            store.delete_setting(&claimed_key(chat))?;
            return Err(Error::Invalid(
                "That task was cancelled, so Perihelion did not start it.".to_owned(),
            ));
        }
        Ok(())
    }

    /// The message the app took for `chat` has its turn. Called once that turn is
    /// written, so `chat_progress` finds the one or the other.
    pub(crate) fn claim_begun(&self, chat: &ThreadId) -> perihelion_store::Result<()> {
        self.inner
            .store
            .delete_setting(&claimed_key(chat))
            .map(drop)
    }

    /// Notes whether the app itself will send `chat` a message that carries
    /// its work on, such as after a usage limit: until then it is still at work.
    pub fn set_continuing(&self, chat: &ThreadId, continuing: bool) {
        // A stopped turn is not carried on.
        if continuing && self.turn_stopped(chat) {
            return;
        }
        let key = format!("{CONTINUES_PREFIX}{chat}");
        let written = if continuing {
            self.inner
                .store
                .delete_setting(&ended_key(chat))
                .and_then(|_| self.inner.store.set_setting(&key, "1"))
        } else {
            self.inner.store.delete_setting(&key).map(drop)
        };
        if let Err(error) = written {
            log::warn!("couldn't note that {chat} carries on: {error}");
        }
    }

    /// Once, as the app starts: what it had planned is gone, and a message it
    /// took and never began will not run.
    pub(crate) fn settle_lost_turns(&self) -> Result<()> {
        let store = &self.inner.store;
        for (key, _) in store.settings_with_prefix(CONTINUES_PREFIX)? {
            store.delete_setting(&key)?;
        }
        for (key, _) in store.settings_with_prefix("agent_claimed:")? {
            let chat = ThreadId::from(key["agent_claimed:".len()..].to_owned());
            store.delete_setting(&key)?;
            if store.get_thread(&chat)?.is_some()
                && self.chat_progress(&chat)? == ChatProgress::Queued
                && !self
                    .pending_agent_requests()?
                    .iter()
                    .any(|request| request.thread_id == chat)
            {
                self.agent_turn_failed(&chat, "Perihelion closed before this message started.");
            }
        }
        Ok(())
    }

    /// Why `request` may not run now: either chat's mode can have changed
    /// while it waited.
    pub fn agent_request_refusal(&self, request: &AgentRequest) -> Option<String> {
        if request.user || request.wake {
            return None;
        }
        let caller = request.caller.as_ref();
        if request.plan {
            // It runs planning, so only the caller and the modes matter.
            return self
                .gone_caller_refusal(caller)
                .or_else(|| self.mode_refusal(caller, &request.thread_id));
        }
        self.caller_refusal(caller, &request.thread_id)
    }

    /// [`Engine::agent_request_refusal`], and why `provider` may not run it:
    /// Auto approves everything for an agent that reviews nothing itself.
    pub fn agent_request_refusal_on(
        &self,
        request: &AgentRequest,
        provider: &str,
    ) -> Option<String> {
        self.agent_request_refusal(request).or_else(|| {
            // What the user sent from a terminal is theirs. A wake or a
            // handoff is the chat carrying itself on.
            let author = match (request.wake, request.user) {
                (true, _) => Some(&request.thread_id),
                (false, true) => return None,
                (false, false) => request.caller.as_ref(),
            };
            self.agent_turn_refusal(author, &request.thread_id, provider)
        })
    }

    /// Why a turn an agent causes in `chat` may not run on `provider`: Auto
    /// approves everything for an agent that reviews nothing itself. Only a
    /// full-access `author` may start that, or the chat itself carrying on with
    /// the agent it already runs. Every path by which an agent causes a turn
    /// asks here.
    pub fn agent_turn_refusal(
        &self,
        author: Option<&ThreadId>,
        chat: &ThreadId,
        provider: &str,
    ) -> Option<String> {
        if self.caller_runtime_mode(author) == RuntimeMode::FullAccess
            || self.chat_runtime_mode(chat) != RuntimeMode::Auto
            || self.reviews_own_permissions(provider)
        {
            return None;
        }
        let runs_it = || {
            let run = self.inner.store.latest_run(chat).ok()??;
            let session = self.inner.store.get_session(&run.session_id).ok()??;
            Some(session.provider == provider)
        };
        if author == Some(chat) && runs_it() == Some(true) {
            return None;
        }
        Some(
            "That agent does not review its own actions, so Auto would allow everything. \
             Perihelion did not run it."
                .to_owned(),
        )
    }

    /// Why words `caller` wrote may not go to `chat` now.
    pub fn agent_write_refusal(&self, caller: &ThreadId, chat: &ThreadId) -> Option<String> {
        self.caller_refusal(Some(caller), chat)
    }

    /// Puts the words of `caller` in a message that still waits. It is then
    /// held to that chat's permissions.
    pub fn edit_agent_request(
        &self,
        mut request: AgentRequest,
        text: &str,
        caller: &ThreadId,
    ) -> Result<()> {
        let _stops = stop_lock();
        if !self.inner.store.delete_setting(&request.key)? {
            return Err(Error::Invalid(
                "The queued message was not found.".to_owned(),
            ));
        }
        request.text = text.to_owned();
        request.caller = Some(caller.clone());
        request.user = false;
        request.wake = false;
        self.save_agent_request(&request)
    }

    /// Notes that the turn an agent asked for could not start, so whoever
    /// waits for it stops waiting.
    pub fn agent_turn_failed(&self, thread_id: &ThreadId, reason: &str) {
        let asked = self
            .inner
            .store
            .get_setting(&last_request_key(thread_id))
            .is_ok_and(|value| value.is_some());
        if asked
            && let Err(error) = self
                .inner
                .store
                .set_setting(&refused_key(thread_id), reason)
        {
            log::warn!("couldn't note that the turn of {thread_id} failed: {error}");
        }
        // Nothing is about to begin any more.
        if let Err(error) = self.inner.store.delete_setting(&claimed_key(thread_id)) {
            log::warn!("couldn't note that the turn of {thread_id} failed: {error}");
        }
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
        self.agent_turn_failed(thread_id, reason);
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
        // Its turn ended, but it carries on by itself.
        let continues = format!("{CONTINUES_PREFIX}{thread_id}");
        if self.worktree_handoff_pending(thread_id)
            || self.inner.store.get_setting(&continues)?.is_some()
        {
            return Ok(ChatProgress::Working);
        }
        if self
            .pending_agent_requests()?
            .iter()
            .any(|request| request.thread_id == *thread_id)
            // Taken by the app, turn not begun yet.
            || self
                .inner
                .store
                .get_setting(&claimed_key(thread_id))?
                .is_some()
        {
            return Ok(ChatProgress::Queued);
        }
        let asked_at: TimestampMs = self
            .inner
            .store
            .get_setting(&last_request_key(thread_id))?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let run = self.latest_asked_run(thread_id)?;
        let Some(run) = run.filter(|run| run.started_at >= asked_at) else {
            if let Some(reason) = self.inner.store.get_setting(&refused_key(thread_id))? {
                return Ok(ChatProgress::Refused(reason));
            }
            // Between two windows' hands; or nothing ever ran.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_request_does_not_change_hands_while_a_stop_runs() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let mut request: AgentRequest =
            serde_json::from_str(r#"{"thread_id":"c","text":"go","created_at":1}"#).unwrap();
        request.key = format!("{REQUEST_PREFIX}1");
        engine.save_agent_request(&request).unwrap();
        let caller = ThreadId::from("p".to_owned());

        let stop = stop_lock();
        std::thread::scope(|scope| {
            let claimed = scope.spawn(|| engine.claim_agent_request(&request));
            let edited = scope.spawn(|| {
                engine
                    .edit_agent_request(request.clone(), "other", &caller)
                    .is_ok()
            });
            let back = scope.spawn(|| engine.requeue_agent_request(&request));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert_eq!(engine.pending_agent_requests().unwrap(), [request.clone()]);
            assert!(!claimed.is_finished() && !edited.is_finished() && !back.is_finished());
            drop(stop);
        });
    }
}
