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
    /// `value` was sent for the option `config_id` while `backend` and `model`
    /// were the ones picked; `ask` tells one wait from another.
    Waiting {
        config_id: String,
        value: String,
        backend: Option<String>,
        model: Option<String>,
        ask: u64,
    },
    /// The backend can't be had, so nothing is sent: why.
    Refused(String),
}

/// The pick of each option the agent offers now. A preset id it doesn't know
/// (OpenCode has no `agent` or `variant`) is refused, and so is a saved mode.
fn offered(live: &Live) -> impl Iterator<Item = &(String, String)> {
    let config = live.session_config.as_ref();
    live.options.iter().filter(move |(id, value)| {
        config.is_some_and(|config| {
            config.config_options.iter().any(|o| {
                o.id == *id && offers(o, value) && is_tuning_option(&o.id, o.category.as_deref())
            })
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
            model: live.model.clone(),
            ask: ASKS.fetch_add(1, Ordering::Relaxed),
        });
    }
    sent.is_ok()
}

/// Starts on the picks of `live`. Those in `unconfirmed` are waited for, and
/// the message is withheld when the agent refuses one.
pub(super) fn start(live: &mut Live, unconfirmed: &[(String, String)]) {
    live.picking = None;
    let Some(backend) = backend_pick(live) else {
        return model(live, unconfirmed);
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
        model(live, unconfirmed);
    }
}

fn lists_backends(live: &Live) -> bool {
    let config = live.session_config.as_ref();
    config.is_some_and(|config| config.config_options.iter().any(|o| o.id == "provider"))
}

/// Whether the answer to `pick` is the one waited for, not to an earlier
/// request for the same option.
fn waits_for(live: &Live, pick: &(String, String)) -> bool {
    matches!(
        &live.picking,
        Some(Picking::Waiting { config_id, value, .. }) if *config_id == pick.0 && *value == pick.1
    )
}

fn answered(live: &mut Live, pick: (String, String), ok: bool, unconfirmed: &[(String, String)]) {
    let Some(Picking::Waiting { backend, model, .. }) = &live.picking else {
        return;
    };
    let (backend, model) = (backend.clone(), model.clone());
    live.picking = None;
    // What was picked while the answer was out goes as well.
    if backend_pick(live) != backend {
        start(live, unconfirmed);
    } else if !ok && pick.0 == "provider" {
        live.picking = Some(Picking::Refused(format!(
            "The agent did not switch to the backend \u{201c}{}\u{201d}, so the message was \
             not sent. Pick another in the model picker.",
            pick.1
        )));
    } else if !ok && unconfirmed.contains(&pick) && is_picked(live, &pick) {
        live.picking = Some(Picking::Refused(format!(
            "The agent did not switch to \u{201c}{}\u{201d}, so the message was not sent. Pick \
             another, then send it again.",
            pick.1
        )));
    } else if pick.0 == "provider" || live.model != model {
        self::model(live, unconfirmed);
    } else {
        rest(live, unconfirmed);
    }
}

fn model_option(live: &Live) -> Option<&perihelion_acp::ConfigOption> {
    let config = live.session_config.as_ref()?;
    config.config_options.iter().find(|o| is_model_option(o))
}

/// Best effort: an agent that can't switch model just says so.
fn model(live: &mut Live, unconfirmed: &[(String, String)]) {
    let Some(model) = live.model.clone().filter(|model| model != "default") else {
        return rest(live, unconfirmed);
    };
    let option = model_option(live).map(|o| (o.id.clone(), o.current_value == model));
    let waits = match option {
        Some((_, true)) => false,
        Some((id, false)) => send(live, &id, &model, false),
        // The answer to this one can carry the options the model has.
        None => send(live, "model", &model, true),
    };
    if !waits {
        rest(live, unconfirmed);
    }
}

fn rest(live: &mut Live, unconfirmed: &[(String, String)]) {
    let picks: Vec<_> = offered(live)
        .filter(|(id, _)| id != "provider")
        .cloned()
        .collect();
    if let Some((id, value)) = picks.iter().find(|pick| unconfirmed.contains(pick))
        && send(live, id, value, false)
    {
        return;
    }
    let Some(session) = live.native.as_ref() else {
        return;
    };
    for (id, value) in picks {
        let _ = live.connection.set_config_option(session, &id, &value);
    }
}

/// Whether the session says it has `value`: nothing is left to ask for then.
fn reports(live: &Live, (id, value): &(String, String)) -> bool {
    live.session_config.as_ref().is_some_and(|config| {
        let mut options = config.config_options.iter();
        options.any(|o| o.id == *id && o.current_value == *value)
    })
}

/// The picks of `live` that its session does not report having.
fn unreported(live: &Live) -> Vec<(String, String)> {
    let Some(config) = &live.session_config else {
        return Vec::new();
    };
    let differs = |id: &str, value: &str| {
        config
            .config_options
            .iter()
            .any(|o| o.id == id && !o.current_value.is_empty() && o.current_value.as_str() != value)
    };
    let mut out: Vec<_> = offered(live)
        .filter(|(id, value)| id != "provider" && differs(id, value))
        .cloned()
        .collect();
    // Offered or not: one that is gone is said, not replaced.
    if let Some(backend) = backend_pick(live).filter(|backend| differs("provider", backend)) {
        out.push(("provider".to_owned(), backend));
    }
    if let (Some(model), Some(option)) = (&live.model, model_option(live))
        && model != "default"
        && differs(&option.id, model)
    {
        out.push((option.id.clone(), model.clone()));
    }
    out
}

fn is_picked(live: &Live, (id, value): &(String, String)) -> bool {
    if id == model_option(live).map_or("model", |o| o.id.as_str()) {
        live.model.as_ref() == Some(value)
    } else {
        live.options.iter().any(|(k, v)| k == id && v == value)
    }
}

fn ask_of(live: &Live) -> Option<u64> {
    match live.picking {
        Some(Picking::Waiting { ask, .. }) => Some(ask),
        _ => None,
    }
}

impl Workspace {
    /// Sends what the session under `key` is due after `event`, and keeps what
    /// it refused.
    pub(super) fn step_picks(&mut self, key: &str, event: &AgentEvent, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        let before = ask_of(live);
        match event {
            AgentEvent::SessionStarted { .. } => {
                let unconfirmed = self.unconfirmed.entry(key.to_owned()).or_default();
                unconfirmed.retain(|pick| !reports(live, pick));
                start(live, unconfirmed);
            }
            AgentEvent::ConfigOptionAnswered {
                session_id,
                config_id,
                value,
                ok,
            } if live.native.as_ref() == Some(session_id) => {
                let pick = (config_id.clone(), value.clone());
                let waited = waits_for(live, &pick);
                let unconfirmed = self.unconfirmed.entry(key.to_owned()).or_default();
                if *ok {
                    unconfirmed.retain(|known| *known != pick);
                } else if !waited && !unconfirmed.contains(&pick) {
                    unconfirmed.push(pick.clone());
                }
                if waited {
                    answered(live, pick, *ok, unconfirmed);
                }
            }
            _ => return,
        }
        // With no backend left to pick, the old pick goes once it was reported.
        let gone = matches!(live.picking, Some(Picking::Refused(_))) && !lists_backends(live);
        let open = self.open.as_ref().zip(self.agents.get(self.agent_ix));
        if gone && open.is_some_and(|(open, choice)| live_key(&open.thread.id, choice) == key) {
            self.selected_options.remove("provider");
            self.save_chat_pick();
        }
        self.watch_pick(key, before, cx);
    }

    /// Before a prompt goes to a session that already runs: a pick it does not
    /// report, or said no to, is asked for again and waited for, so that what
    /// the composer shows is what runs.
    pub(super) fn confirm_picks(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        let unconfirmed = self.unconfirmed.entry(key.to_owned()).or_default();
        unconfirmed.retain(|pick| !reports(live, pick));
        for pick in unreported(live) {
            if !unconfirmed.contains(&pick) {
                unconfirmed.push(pick);
            }
        }
        if live.picking.is_none() && unconfirmed.iter().any(|pick| is_picked(live, pick)) {
            start(live, unconfirmed);
            self.watch_pick(key, None, cx);
        }
    }

    /// Starts the clock on an answer newly waited for.
    fn watch_pick(&mut self, key: &str, before: Option<u64>, cx: &mut Context<Self>) {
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

    /// Gives `target` what was picked while it waited to be launched.
    pub(in crate::workspace) fn take_late_picks(
        &mut self,
        target: &mut TurnTarget,
        choice: &AgentChoice,
    ) {
        if let Some(late) = self.late_picks.remove(&live_key(&target.thread_id, choice)) {
            late.apply(&mut target.model, &mut target.options);
        }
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
