//! A command sent in plan mode waits until the live session says it is planning.

use super::*;

const NOT_OFFERED: &str =
    "This session offers no plan mode, so the command was not sent. Turn plan mode off to run it.";
pub(super) const NOT_SWITCHED: &str =
    "The agent did not switch to plan mode, so the command was not sent.";
pub(super) const TURNED_OFF: &str =
    "Plan mode was turned off before the agent confirmed it, so the command was not sent.";
pub(super) const STOPPED: &str =
    "Stopped before the agent confirmed plan mode, so the command was not sent.";
pub(super) const ENDED: &str =
    "The agent ended before it confirmed plan mode, so the command was not sent.";

/// Whether the agent's error says a mode switch failed.
pub(super) fn is_mode_failure(message: &str) -> bool {
    message.starts_with("session/set_mode failed")
}

/// Whether a held command may go after `event`: `None` keeps waiting, an error
/// says why it must not be sent.
pub(super) fn plan_gate(
    planning: bool,
    config: Option<&SessionConfig>,
    event: &AgentEvent,
) -> Option<Result<(), &'static str>> {
    if !planning {
        return Some(Err(TURNED_OFF));
    }
    if matches!(event, AgentEvent::Error { message } if is_mode_failure(message)) {
        return Some(Err(NOT_SWITCHED));
    }
    match config {
        Some(config) if in_plan_mode(config) => Some(Ok(())),
        Some(config) if has_plan_mode(config) => None,
        _ => Some(Err(NOT_OFFERED)),
    }
}

/// The mode to ask for so that the session matches the two selectors.
pub(super) fn mode_switch(
    provider: &str,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    config: &SessionConfig,
) -> Option<String> {
    acp_mode_for(provider, runtime, interaction, config)
        .filter(|mode| config.current_mode_id.as_deref() != Some(mode.as_str()))
}

/// Asks for `mode`. Until the answer, the session's mode is not known.
pub(super) fn request_mode(live: &mut Live, session: &str, mode: String) -> tempa_acp::Result<()> {
    live.connection.set_mode(session, mode)?;
    if let Some(config) = &mut live.session_config {
        config.current_mode_id = None;
    }
    Ok(())
}

impl Workspace {
    /// Asks a running session to plan for the command it holds. A new session
    /// is asked when it starts.
    pub(super) fn ask_for_plan(&mut self, key: &str, cx: &mut Context<Self>) {
        let planning = self.interaction_mode == InteractionMode::Plan;
        let Some(live) = self.live.get_mut(key).filter(|live| live.held_for_plan) else {
            return;
        };
        let runtime = self.engine.chat_runtime_mode(&live.thread_id);
        let Some(session) = live.native.clone() else {
            return;
        };
        let mode = live
            .session_config
            .as_ref()
            .filter(|config| has_plan_mode(config))
            .and_then(|config| {
                acp_mode_for(&live.provider, runtime, InteractionMode::Plan, config)
            });
        let refused = match mode {
            _ if !planning => Some(TURNED_OFF),
            None => Some(NOT_OFFERED),
            Some(mode) => request_mode(live, &session, mode)
                .err()
                .map(|_| NOT_SWITCHED),
        };
        if let Some(reason) = refused {
            self.drop_held_command(key, reason, cx);
        }
    }

    /// Ends the turn of a held command without sending it, and puts its text
    /// back. Does nothing when the session of `key` holds none.
    pub(super) fn drop_held_command(
        &mut self,
        key: &str,
        reason: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        let Some(session_id) = live.native.clone() else {
            return;
        };
        if !std::mem::take(&mut live.held_for_plan) {
            return;
        }
        live.pending_prompt = None;
        live.pending_images.clear();
        let draft = live.submitted_draft.take();
        // Not a failure to alert about.
        let stopped = std::mem::replace(&mut live.stop_requested, true);
        let (generation, thread_id) = (live.generation, live.thread_id.clone());
        // What waits behind it was written for after it. Stop and Steer have their own say.
        if reason != STOPPED && !stopped {
            self.queue.pause(thread_id.clone());
        }
        // Nothing was sent, so no result will follow: end the turn here.
        let ended = AgentEvent::PromptFinished {
            session_id,
            stop_reason: "cancelled".into(),
        };
        self.on_agent_event(key, generation, ended, cx);
        if let Some(draft) = draft {
            self.recover_draft_later(thread_id, draft, cx);
        }
        self.notice = Some(reason.into());
        cx.notify();
    }

    /// [`Workspace::recover_draft`] from where no window is at hand.
    pub(super) fn recover_draft_later(
        &self,
        id: ThreadId,
        draft: ComposerDraft,
        cx: &mut Context<Self>,
    ) {
        let handle = self.window_handle;
        let entity = cx.entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                entity.update(cx, |this, cx| this.recover_draft(&id, draft, window, cx))
            });
        });
    }
}
