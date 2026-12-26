//! Shortcuts of project actions: `script.<id>.run`, as T3 Code has them. They
//! have no key by default, and one serves every project that has an action
//! with that id.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui_kit::Action;
use gpui_kit::assets::IconName;
use perihelion_engine::{ActionIcon, Engine, action_of_command};

use crate::keybindings::{Place, Shortcut};

/// Runs the action `id` of the shown chat's project.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = perihelion, no_json)]
pub(crate) struct RunAction {
    pub(crate) id: String,
}

thread_local! {
    /// The shortcut table wants `'static`, so each id named is kept once.
    static ITEMS: RefCell<HashMap<String, Shortcut>> = RefCell::default();
}

/// The shortcut of `command`; `None` when it does not name an action.
pub(crate) fn item(command: &str) -> Option<Shortcut> {
    let id = action_of_command(command)?;
    Some(ITEMS.with_borrow_mut(|items| {
        *items.entry(id.to_owned()).or_insert_with(|| Shortcut {
            id: command.to_owned().leak(),
            label: format!("Script: Run {id}").leak(),
            default: "",
            also: &[],
            place: Place::Anywhere,
            action: Box::leak(Box::new(RunAction { id: id.to_owned() })),
        })
    }))
}

/// Those of every action there is, for the Keybindings page.
pub(crate) fn listed(engine: &Engine) -> Vec<Shortcut> {
    let mut ids = engine.action_ids().unwrap_or_default();
    ids.sort();
    ids.dedup();
    ids.iter()
        .filter_map(|id| item(&format!("script.{id}.run")))
        .collect()
}

pub(crate) fn icon(icon: ActionIcon) -> IconName {
    match icon {
        ActionIcon::Play => IconName::Play,
        ActionIcon::Test => IconName::FlaskConical,
        ActionIcon::Lint => IconName::ListChecks,
        ActionIcon::Configure => IconName::Wrench,
        ActionIcon::Build => IconName::Hammer,
        ActionIcon::Debug => IconName::Bug,
    }
}
