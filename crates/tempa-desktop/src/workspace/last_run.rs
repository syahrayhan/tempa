//! What each chat last ran with, so that work for a chat off screen keeps that
//! chat's agent and modes, not the ones the composer shows for another chat.

use super::*;

/// The permission mode and the plan mode of a turn.
pub(super) type Modes = (RuntimeMode, InteractionMode);

/// How the latest turn of a chat was launched.
#[derive(Clone, Debug)]
pub(super) struct LastRun {
    /// The agent and account, as `AgentChoice::provider_scope`.
    pub(super) scope: String,
    pub(super) model: Option<String>,
    pub(super) options: Vec<(String, String)>,
    pub(super) modes: Modes,
}

impl Workspace {
    /// The modes a turn of `id` runs with: the composer's for the open chat,
    /// else what the chat last ran with, else the saved default.
    pub(super) fn modes_for(&self, id: &ThreadId) -> Modes {
        if self.open.as_ref().is_some_and(|open| open.thread.id == *id) {
            return (self.runtime_mode, self.interaction_mode);
        }
        self.last_runs.get(id).map_or(
            (self.settings.runtime_mode, self.settings.interaction_mode),
            |run| run.modes,
        )
    }

    /// Makes the composer show the modes of a chat that is at work or waits to
    /// be resumed, and the saved default for any other.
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
            .map(|run| run.modes);
        (self.runtime_mode, self.interaction_mode) =
            own.unwrap_or((self.settings.runtime_mode, self.settings.interaction_mode));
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
