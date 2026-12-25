//! The chat's picks for a session that just started. The backend (Fx's
//! `provider`) goes first, then the model, then the rest: each decides what the
//! agent offers next, so it is waited for. The prompt waits too, and a session
//! that never got its picks is ended, so that the next one is sent them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;

/// How long an answer to the backend or the model is waited for.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);
const NO_ANSWER: &str = "The agent did not answer when its model was set, so the message was not \
                         sent. Send it again.";

/// A model or an option chosen in the composer.
#[derive(Clone)]
pub(super) enum Pick {
    Model(String),
    Option(String, String),
}

/// The picks made while a turn was being planned.
#[derive(Default)]
pub(in crate::workspace) struct LatePicks {
    model: Option<String>,
    options: Vec<(String, String)>,
}

impl Pick {
    fn into_picks(self, model: &mut Option<String>, options: &mut Vec<(String, String)>) {
        match self {
            Self::Model(id) => *model = Some(id),
            Self::Option(id, value) => {
                options.retain(|(known, _)| *known != id);
                options.push((id, value));
            }
        }
    }
}

impl LatePicks {
    pub(super) fn apply(self, model: &mut Option<String>, options: &mut Vec<(String, String)>) {
        if let Some(late) = self.model {
            *model = Some(late);
        }
        for (id, value) in self.options {
            Pick::Option(id, value).into_picks(model, options);
        }
    }
}

/// What the prompt of a new session waits for.
pub(in crate::workspace) enum Picking {
    /// `value` was sent for the option `config_id` while `backend` was the one
    /// picked; `ask` tells one wait from another.
    Waiting {
        config_id: String,
        value: String,
        backend: Option<String>,
        ask: u64,
    },
    /// The backend can't be had, so nothing is sent: why.
    Refused(String),
}

/// The pick of each option the agent offers now. A preset id it doesn't know
/// (OpenCode has no `agent` or `variant`) is refused.
fn offered(live: &Live) -> impl Iterator<Item = &(String, String)> {
    let config = live.session_config.as_ref();
    live.options.iter().filter(move |(id, value)| {
        config.is_some_and(|config| {
            config
                .config_options
                .iter()
                .any(|o| o.id == *id && offers(o, value))
        })
    })
}

fn backend_pick(live: &Live) -> Option<String> {
    let pick = live.options.iter().find(|(id, _)| id == "provider");
    pick.map(|(_, value)| value.clone())
}

/// Sends `value` and waits for the answer. False when it could not be sent.
fn send(live: &mut Live, config_id: &str, value: &str, model_method: bool) -> bool {
    static ASKS: AtomicU64 = AtomicU64::new(0);
    let Some(session) = live.native.as_ref() else {
        return false;
    };
    let sent = if model_method {
        live.connection.set_model(session, value)
    } else {
        live.connection.set_config_option(session, config_id, value)
    };
    if sent.is_ok() {
        live.picking = Some(Picking::Waiting {
            config_id: config_id.to_owned(),
            value: value.to_owned(),
            backend: backend_pick(live),
            ask: ASKS.fetch_add(1, Ordering::Relaxed),
        });
    }
    sent.is_ok()
}

pub(super) fn start(live: &mut Live) {
    live.picking = None;
    let Some(backend) = backend_pick(live) else {
        return model(live);
    };
    // The backend decides who gets the code and who bills: never another one.
    if !offered(live).any(|(id, _)| id == "provider") {
        let next = if lists_backends(live) {
            "Pick another in the model picker."
        } else {
            "This agent lists no backends now: send it again to use its own."
        };
        live.picking = Some(Picking::Refused(format!(
            "The backend \u{201c}{backend}\u{201d} is no longer offered, so the message was not \
             sent. {next}"
        )));
    } else if !send(live, "provider", &backend, false) {
        model(live);
    }
}

fn lists_backends(live: &Live) -> bool {
    let config = live.session_config.as_ref();
    config.is_some_and(|config| config.config_options.iter().any(|o| o.id == "provider"))
}

fn answered(live: &mut Live, session: &str, answered_id: &str, ok: bool) {
    let Some(Picking::Waiting {
        config_id,
        value,
        backend,
        ..
    }) = &live.picking
    else {
        return;
    };
    if config_id != answered_id || live.native.as_deref() != Some(session) {
        return;
    }
    let (value, backend) = (value.clone(), backend.clone());
    live.picking = None;
    // What was picked while the answer was out goes as well.
    if backend_pick(live) != backend {
        start(live);
    } else if answered_id != "provider" {
        match live.model.as_deref() {
            Some(model) if model != value && model != "default" => self::model(live),
            _ => rest(live),
        }
    } else if ok {
        model(live);
    } else {
        live.picking = Some(Picking::Refused(format!(
            "The agent did not switch to the backend \u{201c}{value}\u{201d}, so the message was \
             not sent. Pick another in the model picker."
        )));
    }
}

/// Best effort: an agent that can't switch model just says so.
fn model(live: &mut Live) {
    let Some(model) = live.model.clone().filter(|model| model != "default") else {
        return rest(live);
    };
    let option = live
        .session_config
        .as_ref()
        .and_then(|config| config.config_options.iter().find(|o| is_model_option(o)))
        .map(|option| (option.id.clone(), option.current_value == model));
    let waits = match option {
        Some((_, true)) => false,
        Some((id, false)) => send(live, &id, &model, false),
        // The answer to this one can carry the options the model has.
        None => send(live, "model", &model, true),
    };
    if !waits {
        rest(live);
    }
}

fn rest(live: &mut Live) {
    let Some(session) = live.native.as_ref() else {
        return;
    };
    for (id, value) in offered(live).filter(|(id, _)| id != "provider") {
        let _ = live.connection.set_config_option(session, id, value);
    }
}

fn ask_of(live: &Live) -> Option<u64> {
    match live.picking {
        Some(Picking::Waiting { ask, .. }) => Some(ask),
        _ => None,
    }
}

impl Workspace {
    /// Sends what the session under `key` is due after `event`, and starts the
    /// clock on an answer newly waited for.
    pub(super) fn step_picks(&mut self, key: &str, event: &AgentEvent, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        let before = ask_of(live);
        match event {
            AgentEvent::SessionStarted { .. } => start(live),
            AgentEvent::ConfigOptionAnswered {
                session_id,
                config_id,
                ok,
            } => answered(live, session_id, config_id, *ok),
            _ => return,
        }
        // With no backend left to pick, the old pick goes once it was reported.
        let gone = matches!(live.picking, Some(Picking::Refused(_))) && !lists_backends(live);
        let open = self.open.as_ref().zip(self.agents.get(self.agent_ix));
        if gone && open.is_some_and(|(open, choice)| live_key(&open.thread.id, choice) == key) {
            self.selected_options.remove("provider");
            self.save_chat_pick();
        }
        let Some(live) = self.live.get(key) else {
            return;
        };
        let (generation, Some(ask)) = (live.generation, ask_of(live)) else {
            return;
        };
        if before == Some(ask) {
            return;
        }
        let key = key.to_owned();
        let limit = cx.background_executor().timer(ANSWER_LIMIT);
        cx.spawn(async move |this, cx| {
            limit.await;
            let _ = this.update(cx, |this, cx| {
                let still = this
                    .live
                    .get(&key)
                    .is_some_and(|l| l.generation == generation && ask_of(l) == Some(ask));
                if still {
                    this.abandon_unpicked(&key, Some(NO_ANSWER.into()), cx);
                }
            });
        })
        .detach();
    }

    /// Keeps a pick made before the open chat's session has said what it
    /// offers. True when nothing else is to be done with it: it is sent in its
    /// turn.
    pub(super) fn record_pick(&mut self, pick: Pick) -> bool {
        let Some((open, choice)) = self.open.as_ref().zip(self.agents.get(self.agent_ix)) else {
            return false;
        };
        let key = live_key(&open.thread.id, choice);
        // The turn is still being planned: a new session takes this then.
        if self.preparing.contains(&open.thread.id) {
            let late = self.late_picks.entry(key.clone()).or_default();
            pick.clone().into_picks(&mut late.model, &mut late.options);
        }
        let Some(live) = self.live.get_mut(&key) else {
            return false;
        };
        let opening = live.native.is_none() && live.pending_prompt.is_some();
        let setting_up = live.picking.is_some() || opening;
        if setting_up {
            pick.into_picks(&mut live.model, &mut live.options);
        }
        setting_up
    }

    /// Takes back the message that waits for the picks of the session under
    /// `key`, saying `why`, and ends the session.
    pub(super) fn abandon_unpicked(
        &mut self,
        key: &str,
        why: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.withdraw_prompt(key, why, cx);
        if let Some(live) = self.live.remove(key) {
            live.connection.shutdown();
        }
        cx.notify();
    }
}
