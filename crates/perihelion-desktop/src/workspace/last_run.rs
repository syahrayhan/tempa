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
        // During a hold the composer is the next draft's, not this chat's.
        if !self.holding_send() && self.open.as_ref().is_some_and(|open| open.thread.id == *id) {
            return self.interaction_mode;
        }
        self.last_runs
            .get(id)
            .map_or(self.settings.interaction_mode, |run| run.interaction)
    }

    /// Makes the composer show the open chat's permission mode, and the plan
    /// mode of a chat that is at work, waits to be resumed or has follow-ups.
    pub(super) fn show_chat_modes(&mut self) {
        // During a hold the composer is the next draft's, also for a sent chat
        // that is at work.
        let holding = self.holding_send();
        let own = self
            .open
            .as_ref()
            .filter(|open| {
                let id = &open.thread.id;
                !holding
                    && (open.running.is_some()
                        || self.preparing.contains(id)
                        || self.queue.has(id)
                        || self.resumes.get(id).is_some_and(|resume| !resume.fired))
            })
            .and_then(|open| self.last_runs.get(&open.thread.id))
            .map(|run| run.interaction);
        self.interaction_mode = own.unwrap_or(self.settings.interaction_mode);
        self.runtime_mode = match &self.open {
            Some(open) => self
                .carried_mode
                .filter(|_| holding)
                .unwrap_or_else(|| self.engine.chat_runtime_mode(&open.thread.id)),
            None => self.settings.runtime_mode,
        };
    }

    /// Whether the open chat's message was sent, or the chat was archived, and
    /// the next draft is still being made: what is typed now belongs to that
    /// draft.
    pub(super) fn holding_send(&self) -> bool {
        self.creating
            && self.open.as_ref().is_some_and(|open| {
                self.moving_draft.as_ref() == Some(&open.thread.id)
                    || self.stand_in.is_some() && self.listed(&open.thread.id).is_none()
            })
    }

    /// The agent, model and options the composer shows.
    pub(super) fn composer_pick(&self) -> ChatModelChoice {
        ChatModelChoice {
            agent_id: self
                .agents
                .get(self.agent_ix)
                .map(AgentChoice::provider_scope)
                .unwrap_or_default(),
            model: self.selected_model.clone(),
            options: self.selected_options.clone(),
        }
    }

    /// While the sent chat still shows, a pick is for the next draft alone.
    /// Says whether it was.
    pub(super) fn carry_pick(&mut self) -> bool {
        let holding = self.holding_send();
        if holding {
            self.carried_pick = Some(self.composer_pick());
        }
        holding
    }

    /// Drops everything waiting to happen in chats that are gone.
    pub(super) fn forget_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.resumes.retain(|id, _| !gone(id));
        self.last_runs.retain(|id, _| !gone(id));
        self.multi_models.retain(|id, _| !gone(id));
        self.queue.forget(gone);
    }
}
