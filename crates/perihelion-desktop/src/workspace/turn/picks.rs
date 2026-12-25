//! The chat's picks for a session that just started. The backend (Fx's
//! `provider`) goes first, then the model, then the rest: each decides what the
//! agent offers next, so it is waited for. The prompt waits too.

use super::*;

/// The pick of option `id` to send, if the agent offers it now. A preset id it
/// doesn't know (OpenCode has no `agent` or `variant`) is refused.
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

pub(super) fn start(live: &mut Live) {
    let backend = offered(live).find(|(id, _)| id == "provider").cloned();
    match (backend, live.native.as_ref()) {
        (Some((id, value)), Some(session)) => {
            let sent = live.connection.set_config_option(session, &id, value);
            live.picking = sent.is_ok().then_some(id);
        }
        _ => model(live),
    }
}

pub(super) fn answered(live: &mut Live, config_id: &str) {
    if live.picking.as_deref() != Some(config_id) {
        return;
    }
    live.picking = None;
    if config_id == "provider" {
        model(live);
    } else {
        rest(live);
    }
}

/// Best effort: an agent that can't switch model just says so.
fn model(live: &mut Live) {
    let (Some(session), Some(model)) = (
        live.native.as_ref(),
        live.model.as_deref().filter(|model| *model != "default"),
    ) else {
        return rest(live);
    };
    let option = live
        .session_config
        .as_ref()
        .and_then(|config| config.config_options.iter().find(|o| is_model_option(o)));
    match option {
        Some(option) if option.current_value != model => {
            let sent = live
                .connection
                .set_config_option(session, &option.id, model);
            if sent.is_ok() {
                live.picking = Some(option.id.clone());
                return;
            }
        }
        Some(_) => {}
        None => {
            let _ = live.connection.set_model(session, model);
        }
    }
    rest(live);
}

fn rest(live: &mut Live) {
    let Some(session) = live.native.as_ref() else {
        return;
    };
    for (id, value) in offered(live).filter(|(id, _)| id != "provider") {
        let _ = live.connection.set_config_option(session, id, value);
    }
}
