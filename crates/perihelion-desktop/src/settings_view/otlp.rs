//! Settings, Maintenance, Diagnostics: sending what the local diagnostics
//! record to the user's own OpenTelemetry receiver, as T3 Code does there. See
//! `engine/src/diagnostics/export.rs`.

use gpui_kit::base::Disableable as _;
use gpui_kit::component::input::Input;

use super::*;

/// What the rows hold between two draws.
pub(super) struct OtlpRows {
    endpoint: Entity<InputState>,
    name: Entity<InputState>,
    value: Entity<InputState>,
    /// What the last Test or save said.
    said: Option<SharedString>,
    busy: bool,
    _task: Task<()>,
}

impl OtlpRows {
    pub(super) fn new(endpoint: &str, window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let value = new_input(window, cx, "Value", "");
        value.update(cx, |state, cx| state.set_masked(true, window, cx));
        Self {
            endpoint: new_input(window, cx, "http://localhost:4318/v1/metrics", endpoint),
            name: new_input(window, cx, "Header, such as Authorization", ""),
            value,
            said: None,
            busy: false,
            _task: Task::ready(()),
        }
    }
}

fn field(input: &Entity<InputState>, label: &'static str, width: f32) -> gpui_kit::Div {
    div()
        .w(px(width))
        .child(Input::new(input).small().aria_label(label))
}

impl SettingsView {
    pub(super) fn otlp_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let export = &self.settings.otlp;
        let switch = Switch::new("otlp-enabled")
            .accessibility_label("Export to an OpenTelemetry receiver")
            .checked(export.enabled)
            .on_click(cx.listener(|this, on: &bool, _, cx| this.save_otlp(*on, cx)));
        let endpoint =
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(field(&self.otlp.endpoint, "Receiver endpoint", 280.))
                .child(
                    Button::new("save-otlp")
                        .outline()
                        .small()
                        .label("Save")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.save_otlp(this.settings.otlp.enabled, cx)
                        })),
                )
                .child(
                    Button::new("test-otlp")
                        .outline()
                        .small()
                        .label("Test")
                        .disabled(self.otlp.busy || export.endpoint.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.test_otlp(cx))),
                );
        let add = h_flex()
            .gap_2()
            .flex_wrap()
            .child(field(&self.otlp.name, "Header name", 200.))
            .child(field(&self.otlp.value, "Header value", 200.))
            .child(
                Button::new("add-otlp-header")
                    .outline()
                    .small()
                    .label("Add")
                    .disabled(self.otlp.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let name = read_text(&this.otlp.name, cx);
                        let value = read_text(&this.otlp.value, cx);
                        if name.is_empty() || value.is_empty() {
                            this.otlp.said = Some("Enter a header name and its value.".into());
                            return cx.notify();
                        }
                        clear_input(&this.otlp.name, window, cx);
                        clear_input(&this.otlp.value, window, cx);
                        this.set_otlp_header(name, value, cx);
                    })),
            );
        let mut rows =
            vec![
            setting_row(
                look,
                "Export to an OpenTelemetry receiver",
                Some(
                    "Off by default. While on, the counts collected above are also sent once a \
                     minute to a receiver you run. No message text, path or name is in them."
                        .into(),
                ),
                switch,
            ),
            setting_row(
                look,
                "Receiver endpoint",
                Some(self.otlp.said.clone().unwrap_or_else(|| {
                    "Where OTLP metrics are posted, as JSON over HTTP.".into()
                })),
                endpoint,
            ),
            setting_row(
                look,
                "Receiver headers",
                Some("Values are kept in the macOS Keychain.".into()),
                add,
            ),
        ];
        rows.extend(export.headers.iter().enumerate().map(|(ix, header)| {
            let name = header.name.clone();
            h_flex()
                .px_4()
                .py_2()
                .justify_between()
                .items_center()
                .child(div().text_sm().child(header.name.clone()))
                .child(
                    Button::new(("remove-otlp-header", ix))
                        .ghost()
                        .small()
                        .label("Remove")
                        .accessibility_label(format!("Remove {}", header.name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_otlp_header(name.clone(), String::new(), cx);
                        })),
                )
                .into_any_element()
        }));
        rows
    }

    fn save_otlp(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let endpoint = read_text(&self.otlp.endpoint, cx);
        match self.engine.set_otlp_export(enabled, &endpoint) {
            Ok(saved) => {
                let export = saved.otlp;
                self.adopt_saved(|s| s.otlp.clone_from(&export), cx);
                self.otlp.said = Some("Saved.".into());
            }
            Err(error) => self.otlp.said = Some(error.to_string().into()),
        }
        cx.notify();
    }

    /// Off the UI thread: the Keychain may ask first.
    fn set_otlp_header(&mut self, name: String, value: String, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self.otlp.busy = true;
        self.otlp._task = cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move { engine.set_otlp_header(&name, &value) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.otlp.busy = false;
                match saved {
                    Ok(saved) => {
                        let export = saved.otlp;
                        this.adopt_saved(|s| s.otlp.clone_from(&export), cx);
                        this.otlp.said = None;
                    }
                    Err(error) => this.otlp.said = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn test_otlp(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self.otlp.busy = true;
        self.otlp.said = Some("Testing…".into());
        self.otlp._task = cx.spawn(async move |this, cx| {
            let tested = cx
                .background_spawn(async move { engine.test_otlp_export() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.otlp.busy = false;
                this.otlp.said = Some(match tested {
                    Ok(()) => "The receiver accepted a test export.".into(),
                    Err(error) => error.to_string().into(),
                });
                cx.notify();
            });
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::Root;
    use gpui_kit::test::TestWindowExt as _;

    use super::*;

    #[gpui_kit::test]
    fn the_export_is_switched_on_from_diagnostics(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(gpui_kit::size(px(1200.), px(2400.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Maintenance, window, cx);
                view.otlp.endpoint.update(cx, |input, cx| {
                    input.set_value("https://collector.example.com/v1/metrics", window, cx)
                });
                view.save_otlp(true, cx);
            });
            window.render_frame(app);
            assert!(window.try_find("otlp-enabled").is_some());
        })
        .unwrap();
        cx.run_until_parked();
        let saved = engine.settings().unwrap().otlp;
        assert!(saved.enabled);
        assert_eq!(saved.endpoint, "https://collector.example.com/v1/metrics");
    }
}
