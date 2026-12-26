//! "Health check interval" on the Providers page: the seconds between
//! background checks, the same value Maintenance shows under "Advanced".

use gpui_kit::component::input::{InputEvent, InputState, NumberInput};
use perihelion_engine::Background;

use super::*;

/// T3 Code's step.
const STEP_SECS: f64 = 30.;

pub(super) struct HealthInterval {
    input: Entity<InputState>,
    _changed: Subscription,
}

impl HealthInterval {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<SettingsView>,
        settings: &AppSettings,
    ) -> Self {
        let secs = Background::of(settings).provider_health_secs;
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .min(0.)
                .max(f64::from(u32::MAX))
                .step(STEP_SECS)
                .default_value(secs.to_string())
        });
        let changed = cx.subscribe_in(
            &input,
            window,
            |this: &mut SettingsView, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && let Ok(secs) = read_text(input, cx).trim().parse::<u32>()
                    && secs != Background::of(&this.settings).provider_health_secs
                {
                    this.set(cx, |s| s.provider_health_secs = Some(secs));
                }
            },
        );
        Self {
            input,
            _changed: changed,
        }
    }

    /// Shows the value in effect, which Maintenance can change too.
    pub(super) fn show(
        &self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        let secs = Background::of(settings).provider_health_secs;
        self.input.update(cx, |input, cx| {
            input.set_value(secs.to_string(), window, cx);
        });
    }
}

impl SettingsView {
    pub(super) fn health_interval_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let preset = Background::preset(self.settings.power_profile).provider_health_secs;
        let changed = Background::of(&self.settings).provider_health_secs != preset;
        let locked = self.locked_by(&["provider_health_secs"]);
        let control = h_flex()
            .gap_2()
            .when(changed, |row| {
                row.child(
                    Button::new("health-interval-reset")
                        .ghost()
                        .xsmall()
                        .label("Reset")
                        .disabled(locked.is_some())
                        .accessibility_label("Reset provider health check interval to default")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set(cx, |s| s.provider_health_secs = None);
                            this.health_interval.show(&this.settings, window, cx);
                        })),
                )
            })
            .child(
                div().w(px(128.)).child(
                    NumberInput::new(&self.health_interval.input)
                        .disabled(locked.is_some())
                        .accessibility_label("Provider health check interval in seconds"),
                ),
            );
        setting_row(
            look,
            "Health check interval",
            Some(
                "Seconds between background checks for installed agent CLIs. Set to 0 to disable."
                    .into(),
            ),
            managed_note(locked, control),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn the_interval_is_the_one_maintenance_shows(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            let settings =
                cx.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, cx)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |this, cx| {
                this.health_interval.input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.set_value("", window, cx);
                    input.replace("0", window, cx);
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        let saved = engine.settings().unwrap();
        assert_eq!(Background::of(&saved).provider_health_secs, 0);
        assert!(saved.has_custom_background());
    }
}
