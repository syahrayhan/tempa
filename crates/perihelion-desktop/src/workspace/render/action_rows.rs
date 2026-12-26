//! The details card's rows for the project's actions.

use super::details_card::row;
use super::*;
use crate::script_keys;

impl Workspace {
    pub(super) fn action_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        (self.actions.list.iter())
            .map(|action| {
                let id = action.id.clone();
                row(
                    SharedString::from(format!("run-action-{id}")),
                    script_keys::icon(action.icon),
                    &action.name,
                    cx,
                )
                .w_full()
                .tooltip(action.command.clone())
                .on_click(cx.listener(move |this, _, window, cx| this.run_action(&id, window, cx)))
                .into_any_element()
            })
            .collect()
    }
}
