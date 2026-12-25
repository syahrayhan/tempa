//! Turns cut off because Perihelion closed mid-run. [`Engine::recover_interrupted_runs`]
//! marks such runs interrupted at startup and remembers the latest one of
//! each chat here, with the request it was working on and the agent that
//! ran it, so the app can offer to continue it (or continue it by itself)
//! instead of the user typing the request again. Starting any new turn in
//! the chat forgets it.

use perihelion_core::{RunId, ThreadId, TimestampMs};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

const PREFIX: &str = "interrupted_turn:";
/// Kept apart from the turn: continuing forgets the turn but not the count.
const RECOVERIES: &str = "turn_recoveries:";
/// Restarts in a row that may find a chat's turn unfinished before it waits
/// for the user instead of continuing by itself.
const AUTO_RESUME_LIMIT: u32 = 3;
/// Characters of the original request quoted in the continue message.
const REQUEST_CHARS: usize = 4_000;

fn key(thread_id: &ThreadId) -> String {
    format!("{PREFIX}{thread_id}")
}

/// A chat's latest turn that Perihelion's closing cut off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterruptedTurn {
    pub thread_id: ThreadId,
    pub run_id: RunId,
    /// What the user asked in that turn (empty when it can't be found).
    pub request: String,
    /// The provider and model that ran it, to continue with the same agent.
    pub provider: String,
    pub model: String,
    pub interrupted_at: TimestampMs,
    /// Restarts in a row, this one included, that found the chat unfinished.
    #[serde(default)]
    pub recoveries: u32,
    /// The agent was waiting on a permission decision when Perihelion closed.
    #[serde(default)]
    pub awaiting_approval: bool,
}

/// The message that continues `turn`: the agent may have done part of the
/// work, so it checks before it carries on.
pub fn continue_prompt(turn: &InterruptedTurn) -> String {
    let mut prompt = String::from(
        "Perihelion closed while you were working on my last request, so your turn stopped \
         partway. Continue where you left off: first check what is already done (the files, \
         any commands you ran), then finish the task.",
    );
    let request = turn.request.trim();
    if !request.is_empty() {
        let chars: Vec<char> = request.chars().collect();
        let shown: String = chars.iter().take(REQUEST_CHARS).collect();
        prompt.push_str("\n\nMy request was:\n\n");
        for line in shown.lines() {
            prompt.push_str("> ");
            prompt.push_str(line);
            prompt.push('\n');
        }
        if chars.len() > REQUEST_CHARS {
            prompt.push_str("> (cut; the full request is earlier in this chat)\n");
        }
    }
    prompt
}

impl Engine {
    /// Remembers `turn` as its chat's interrupted turn.
    pub(crate) fn remember_interrupted_turn(&self, turn: &InterruptedTurn) -> Result<()> {
        let value = serde_json::to_string(turn)
            .map_err(|error| Error::Invalid(format!("couldn't store the turn: {error}")))?;
        self.inner
            .store
            .set_setting(&key(&turn.thread_id), &value)?;
        Ok(())
    }

    /// The chat's turn that Perihelion's closing cut off, if it hasn't been
    /// continued or dismissed.
    pub fn interrupted_turn(&self, thread_id: &ThreadId) -> Result<Option<InterruptedTurn>> {
        Ok(self
            .inner
            .store
            .get_setting(&key(thread_id))?
            .and_then(|value| serde_json::from_str(&value).ok()))
    }

    /// Every chat's interrupted turn, oldest first. Turns of chats that are
    /// gone or archived are dropped.
    pub fn interrupted_turns(&self) -> Result<Vec<InterruptedTurn>> {
        let mut turns = Vec::new();
        for (key, value) in self.inner.store.settings_with_prefix(PREFIX)? {
            let turn = serde_json::from_str::<InterruptedTurn>(&value).ok();
            let live = turn.as_ref().is_some_and(|turn| {
                self.inner
                    .store
                    .get_thread(&turn.thread_id)
                    .ok()
                    .flatten()
                    .is_some_and(|thread| thread.status != perihelion_core::ThreadStatus::Archived)
            });
            match turn {
                Some(turn) if live => turns.push(turn),
                _ => {
                    self.inner.store.delete_setting(&key)?;
                }
            }
        }
        turns.sort_by_key(|turn| turn.interrupted_at);
        Ok(turns)
    }

    /// Whether `turn` may be continued at launch without the user: not after
    /// repeated crashes, not while it held an unanswered permission question,
    /// and not in a snoozed chat.
    pub fn resumes_by_itself(&self, turn: &InterruptedTurn) -> bool {
        !turn.awaiting_approval
            && turn.recoveries <= AUTO_RESUME_LIMIT
            && !self.settings().is_ok_and(|settings| {
                settings
                    .snoozed_threads
                    .iter()
                    .any(|id| id == turn.thread_id.as_str())
            })
    }

    /// Adds a restart that found this chat unfinished and returns the count.
    pub(crate) fn count_recovery(&self, thread_id: &ThreadId) -> Result<u32> {
        let key = format!("{RECOVERIES}{thread_id}");
        let count = self
            .inner
            .store
            .get_setting(&key)?
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0)
            .saturating_add(1);
        self.inner.store.set_setting(&key, &count.to_string())?;
        Ok(count)
    }

    /// A turn ended, or the user asked for something else.
    pub(crate) fn forget_recoveries(&self, thread_id: &ThreadId) {
        let key = format!("{RECOVERIES}{thread_id}");
        if let Err(error) = self.inner.store.delete_setting(&key) {
            log::warn!("couldn't reset the recovery count of {thread_id}: {error}");
        }
    }

    /// Forgets the chat's interrupted turn: the user dismissed it, or a new
    /// turn started there.
    pub fn forget_interrupted_turn(&self, thread_id: &ThreadId) -> Result<()> {
        self.inner.store.delete_setting(&key(thread_id))?;
        Ok(())
    }
}
