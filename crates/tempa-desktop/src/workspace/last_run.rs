//! What each chat last ran with, so that work for a chat off screen keeps that
//! chat's agent and modes, not the ones the composer shows for another chat.

use super::*;

/// How the latest turn of a chat was launched. Its permission mode is not
/// here: the engine keeps that for each chat.
#[derive(Clone, Debug)]
pub(super) struct LastRun {
    /// The agent and account, as `AgentChoice::provider_scope`.
    pub(super) scope: String,
    pub(super) model: Option<String>,
    pub(super) options: Vec<(String, String)>,
    pub(super) interaction: InteractionMode,
}

impl Workspace {
    /// The plan mode a turn of `id` runs in: the composer's for the open chat,
    /// else what the chat last ran with, else the saved default.
    pub(super) fn interaction_for(&self, id: &ThreadId) -> InteractionMode {
        if self.open.as_ref().is_some_and(|open| open.thread.id == *id) {
            return self.interaction_mode;
        }
        self.last_runs
            .get(id)
            .map_or(self.settings.interaction_mode, |run| run.interaction)
    }

    /// Makes the composer show the open chat's permission mode, and the plan
    /// mode of a chat that is at work or waits to be resumed.
    pub(super) fn show_chat_modes(&mut self) {
        let own = self
            .open
            .as_ref()
            .filter(|open| {
                let id = &open.thread.id;
                open.running.is_some()
                    || self.preparing.contains(id)
                    || self.resumes.get(id).is_some_and(|resume| !resume.fired)
            })
            .and_then(|open| self.last_runs.get(&open.thread.id))
            .map(|run| run.interaction);
        self.interaction_mode = own.unwrap_or(self.settings.interaction_mode);
        self.runtime_mode = match &self.open {
            Some(open) => self.engine.chat_runtime_mode(&open.thread.id),
            None => self.settings.runtime_mode,
        };
    }

    /// Whether the open chat's message was sent and the next draft is still
    /// being made: what is typed now belongs to that draft.
    pub(super) fn holding_send(&self) -> bool {
        self.creating
            && self
                .open
                .as_ref()
                .is_some_and(|open| self.moving_draft.as_ref() == Some(&open.thread.id))
    }

    /// Drops everything waiting to happen in chats that are gone.
    pub(super) fn forget_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.resumes.retain(|id, _| !gone(id));
        self.last_runs.retain(|id, _| !gone(id));
        self.multi_models.retain(|id, _| !gone(id));
        self.queue.forget(gone);
    }
}
