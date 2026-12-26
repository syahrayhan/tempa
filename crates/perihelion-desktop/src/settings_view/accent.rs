//! The accent colour of each account, shown as a dot on its provider's mark.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::Colorize as _;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::{Entity, Subscription, Task};
use perihelion_engine::ProviderAccount;

use super::*;
use crate::workspace::account_accent;

/// How long a colour stays put before it is saved.
const SETTLE: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct AccentPickers {
    /// One picker for each account, by its `provider@account`.
    pickers: HashMap<String, (Entity<ColorPickerState>, Subscription)>,
    /// A drag picks a colour at every step: only where it stops is saved.
    save: Option<Task<()>>,
}

fn scope(account: &ProviderAccount) -> String {
    perihelion_core::provider_scope(&account.provider_id, Some(&account.id))
}

impl SettingsView {
    /// Makes the pickers of accounts that have none yet.
    pub(super) fn sync_accent_pickers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = self
            .agents
            .iter()
            .filter_map(|agent| self.engine.provider_accounts(&agent.id).ok())
            .flatten()
            .map(|account| scope(&account))
            .collect::<Vec<_>>();
        for scope in accounts {
            if self.accents.pickers.contains_key(&scope) {
                continue;
            }
            let saved = account_accent(&self.settings, &scope);
            let picker = cx.new(|cx| {
                let state = ColorPickerState::new(window, cx);
                match saved {
                    Some(color) => state.default_value(color),
                    None => state,
                }
            });
            let key = scope.clone();
            let picked = cx.subscribe(&picker, move |this, _, event: &ColorPickerEvent, cx| {
                let ColorPickerEvent::Change(color) = event;
                let hex = color.map(|color| color.to_hex());
                this.set_account_color(&key, hex, cx);
            });
            self.accents.pickers.insert(scope, (picker, picked));
        }
    }

    fn set_account_color(&mut self, scope: &str, hex: Option<String>, cx: &mut Context<Self>) {
        match hex {
            Some(hex) => {
                self.settings.account_colors.insert(scope.to_owned(), hex);
            }
            None => {
                self.settings.account_colors.remove(scope);
            }
        }
        cx.notify();
        // Holds the view, so closing Settings at once loses nothing.
        let view = cx.entity();
        self.accents.save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(SETTLE).await;
            view.update(cx, |this, cx| this.save_settings(cx));
        }));
    }

    pub(super) fn accent_row(
        &self,
        account: &ProviderAccount,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scope = scope(account);
        let (picker, _) = self.accents.pickers.get(&scope)?;
        // The picker can't be disabled, so a fixed colour gets none.
        if let Some(by) = self.locked_by(&["account_colors"]) {
            let note = div().text_xs().child(format!("Managed by {by}"));
            return Some(setting_row(look, "Accent color", None, note));
        }
        let name = format!("Accent color for {}", account.label);
        let chosen = self.settings.account_colors.contains_key(&scope);
        let row = h_flex().gap_2().items_center();
        let control = row
            .when(chosen, |row| {
                let picker = picker.clone();
                row.child(
                    Button::new(SharedString::from(format!("clear-accent-{scope}")))
                        .ghost()
                        .xsmall()
                        .label("Clear color")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            // The picker would go on showing the old colour.
                            picker.update(cx, |state, cx| {
                                state.set_value(gpui_kit::transparent_black(), window, cx)
                            });
                            this.set_account_color(&scope, None, cx);
                        })),
                )
            })
            .child(ColorPicker::new(picker).accessibility_label(name).small());
        Some(setting_row(look, "Accent color", None, control))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn a_colour_is_saved_once_it_settles(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let saved = engine.clone();
        let window =
            cx.add_window(|window, cx| SettingsView::new_unprobed(engine, None, window, cx));
        let stored = || {
            saved
                .settings()
                .unwrap()
                .account_colors
                .get("codex@a")
                .cloned()
        };
        for hex in ["#111111", "#222222"] {
            window
                .update(cx, |this, _, cx| {
                    this.set_account_color("codex@a", Some(hex.into()), cx)
                })
                .unwrap();
            cx.run_until_parked();
            assert_eq!(stored(), None);
        }
        cx.executor().advance_clock(SETTLE);
        cx.run_until_parked();
        assert_eq!(stored().as_deref(), Some("#222222"));
    }

    #[test]
    fn only_a_readable_colour_of_that_account_is_drawn() {
        let mut settings = AppSettings::default();
        settings
            .account_colors
            .insert("codex@a".into(), "#2563eb".into());
        settings
            .account_colors
            .insert("codex@b".into(), "blue-ish".into());
        assert!(account_accent(&settings, "codex@a").is_some());
        assert!(account_accent(&settings, "codex@b").is_none());
        assert!(account_accent(&settings, "codex").is_none());
    }
}
