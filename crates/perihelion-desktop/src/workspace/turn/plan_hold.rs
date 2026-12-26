//! A command sent in plan mode waits until the live session says it is planning.

use super::*;
use perihelion_engine::{ModeStanding, mode_standing};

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

/// Said as an OpenCode that asks starts: what its rules refuse, and why.
pub(super) const SUBAGENTS_REFUSED: &str = "Below Full access, Perihelion can't show questions from \
    OpenCode's subagents, so what they would ask about is refused, and agents of mode `all` can't \
    be started as subagents. If a command such as /review waits without an end, press Stop.";

/// How the reason starts when a prompt is kept from an agent's looser mode.
pub(super) const NOT_SENT: &str = "Not sent:";

/// Whether the agent's error says a mode switch failed.
pub(in crate::workspace) fn is_mode_failure(message: &str) -> bool {
    message.starts_with("session/set_mode failed")
}

/// Whether a held command may go: `None` keeps waiting, an error says why it
/// must not be sent. `refused` is whether the agent turned the switch down,
/// whenever that was.
pub(super) fn plan_gate(
    planning: bool,
    config: Option<&SessionConfig>,
    refused: bool,
) -> Option<Result<(), &'static str>> {
    if !planning {
        return Some(Err(TURNED_OFF));
    }
    if refused {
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

/// The mode switch a session has not answered yet.
#[derive(Default)]
pub(in crate::workspace) struct ModeState {
    /// The mode asked for, and the one before it when that was known.
    switching: Option<(String, Option<String>)>,
    /// The agent turned down the latest switch.
    pub(super) refused: bool,
    /// The user was told that this agent's own mode decides.
    told: bool,
    /// Whether the chat of this session builds or plans.
    pub(in crate::workspace) interaction: InteractionMode,
}

/// Asks for `mode`. Until the answer, the session's mode is not known.
pub(super) fn request_mode(
    live: &mut Live,
    session: &str,
    mode: String,
) -> perihelion_acp::Result<()> {
    live.connection.set_mode(session, mode.clone())?;
    let now = live
        .session_config
        .as_mut()
        .and_then(|config| config.current_mode_id.take());
    let before = match live.mode.switching.take() {
        None => now,
        // Asked twice, as at a session's start: the mode before stands.
        Some((to, before)) if to == mode => now.or(before),
        // With another switch in flight the agent may be in either mode.
        Some(_) => None,
    };
    live.mode.switching = Some((mode, before));
    live.mode.refused = false;
    Ok(())
}

impl ModeState {
    /// Keeps track of the switch in flight as the agent answers.
    pub(super) fn on_event(&mut self, event: &AgentEvent, config: Option<&mut SessionConfig>) {
        match event {
            AgentEvent::ModeUpdated { mode_id, .. } => {
                self.refused = false;
                if self.switching.as_ref().is_some_and(|(to, _)| to == mode_id) {
                    self.switching = None;
                }
            }
            // A refused switch leaves the agent in the mode it was in.
            AgentEvent::Error { message } if is_mode_failure(message) => {
                if let Some((_, before)) = self.switching.take() {
                    self.refused = true;
                    if let Some(config) = config {
                        config.current_mode_id = config.current_mode_id.take().or(before);
                    }
                }
            }
            _ => {}
        }
    }
}

/// OpenCode reads its rules only as it starts: a process started for Full
/// access cannot be made to ask afterwards.
pub(super) fn acts_unasked(live: &Live, runtime: RuntimeMode) -> bool {
    live.provider == "opencode"
        && runtime != RuntimeMode::FullAccess
        && !live.connection.asks_first()
}

/// Whether a prompt may go to the agent in the mode its session is in.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::workspace) enum PromptGate {
    Send,
    /// Sent, with this said once: the agent's own mode decides.
    Tell(String),
    /// The switch to a mode that fits has not been answered.
    Wait,
    /// Not sent, for this reason.
    Refuse(String),
}

pub(super) fn prompt_gate(
    live: &mut Live,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    agent: &str,
) -> PromptGate {
    if acts_unasked(live, runtime) {
        return PromptGate::Refuse(format!(
            "{NOT_SENT} {agent} was started with Full access and takes {} only when it starts \
             again. Stop this reply, then send the message again.",
            runtime.label()
        ));
    }
    let Some(config) = &live.session_config else {
        return PromptGate::Send;
    };
    let before = live.mode.switching.as_ref().and_then(|(_, m)| m.as_deref());
    let current = config.current_mode_id.as_deref().or(before);
    let standing = mode_standing(&live.provider, runtime, interaction, config, current);
    if standing == ModeStanding::Within {
        return PromptGate::Send;
    }
    if live.mode.switching.is_some() {
        return PromptGate::Wait;
    }
    let name = current
        .map(|id| {
            let mode = config.available_modes.iter().find(|m| m.id == id);
            mode.map_or(id, |m| m.name.as_str())
        })
        .map_or_else(
            || "an unknown mode".into(),
            |name| format!("\u{201c}{name}\u{201d}"),
        );
    let chat = runtime.label();
    if standing == ModeStanding::Looser || live.mode.refused {
        return PromptGate::Refuse(format!(
            "{NOT_SENT} {agent} is in {name} and has no mode to switch to that fits {chat}. Pick a looser \
             permission mode for this chat, or another agent."
        ));
    }
    if std::mem::replace(&mut live.mode.told, true) {
        return PromptGate::Send;
    }
    PromptGate::Tell(format!(
        "{agent} is in {name}, which Perihelion can't compare with {chat}: the agent's own mode \
         decides what it asks about."
    ))
}

impl Workspace {
    /// Asks a running session to plan for the command it holds. A new session
    /// is asked when it starts.
    pub(super) fn ask_for_plan(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key).filter(|live| live.held_for_plan) else {
            return;
        };
        let planning = live.mode.interaction == InteractionMode::Plan;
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

    /// The gate for the prompt of the session under `key`.
    pub(in crate::workspace) fn gate_of(&mut self, key: &str) -> PromptGate {
        let agents = &self.agents;
        let Some(live) = self.live.get_mut(key) else {
            return PromptGate::Send;
        };
        let agent = agents
            .iter()
            .find(|choice| live_key(&live.thread_id, choice) == key)
            .map_or("the agent", |choice| choice.label.as_str());
        let runtime = self.engine.chat_runtime_mode(&live.thread_id);
        prompt_gate(live, runtime, live.mode.interaction, agent)
    }

    /// Takes back the prompt that still waits for the session of `key` and
    /// ends its turn: nothing was sent, so no result will follow. False when
    /// none waits.
    pub(super) fn withdraw_prompt(
        &mut self,
        key: &str,
        refused: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self.live.get_mut(key) else {
            return false;
        };
        let Some(session_id) = live.native.clone() else {
            return false;
        };
        if live.pending_prompt.take().is_none() {
            return false;
        }
        live.pending_images.clear();
        live.held_for_plan = false;
        let (generation, thread_id) = (live.generation, live.thread_id.clone());
        // A stopped message comes back to the composer.
        let draft = refused
            .is_none()
            .then(|| live.submitted_draft.take())
            .flatten();
        let stop_reason = if let Some(reason) = &refused {
            // What waits behind it was written for after it.
            self.queue.pause(thread_id.clone());
            let error = AgentEvent::Error {
                message: reason.clone(),
            };
            self.on_agent_event(key, generation, error, cx);
            "error"
        } else {
            live.stop_requested = true;
            "cancelled"
        };
        let ended = AgentEvent::PromptFinished {
            session_id,
            stop_reason: stop_reason.into(),
        };
        self.on_agent_event(key, generation, ended, cx);
        if let Some(draft) = draft {
            self.recover_draft_later(thread_id, draft, cx);
        }
        if let Some(reason) = refused {
            self.notice = Some(reason.into());
        }
        cx.notify();
        true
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
    pub(in crate::workspace) fn recover_draft_later(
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
