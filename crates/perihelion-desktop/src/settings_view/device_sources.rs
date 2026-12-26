//! Devices → Device sources: this computer, and the machines the user added.
//! Follows T3 Code's `DeviceSourcesSettings` and `DeviceHostEditor`.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    WeakEntity, Window, div, px,
};
use perihelion_engine::{
    DeviceSource, DeviceSourceKind, DeviceSourceState, DeviceSourceStatus, Platform,
    PlatformAvailability,
};

use super::{Group, Look, SettingsView, card, read_text, section_with_action, setting_row};
use crate::motion::Button;

/// The sources whose connection is being tested.
#[derive(Default)]
pub(super) struct Testing(HashSet<String>);

fn platforms(platforms: &[PlatformAvailability]) -> Option<String> {
    let lines: Vec<String> = platforms
        .iter()
        .map(|entry| {
            let name = match entry.platform {
                Platform::Ios => "iOS",
                Platform::Android => "Android",
            };
            match &entry.reason {
                None => format!("{name} available"),
                Some(reason) => format!("{name} unavailable: {reason}"),
            }
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What a source's row says under its name.
fn about(source: &DeviceSource, state: Option<&DeviceSourceState>) -> Vec<String> {
    let DeviceSourceKind::Ssh { target, port, .. } = &source.kind;
    let mut lines = vec![match port {
        Some(port) => format!("{target} · port {port}"),
        None => target.clone(),
    }];
    let Some(state) = state else { return lines };
    lines.extend(state.status.as_ref().map(|status| match status {
        DeviceSourceStatus::Starting => "Starting".to_owned(),
        DeviceSourceStatus::Ready => "Connected".to_owned(),
        DeviceSourceStatus::Failed(why) => format!("Can't connect: {why}"),
    }));
    lines.extend(platforms(&state.platforms));
    lines.extend(state.versions.clone());
    lines
}

impl SettingsView {
    pub(super) fn render_device_sources(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> (Group, AnyElement) {
        let view = cx.weak_entity();
        let add = Button::new("device-source-add")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .label("Add source")
            .dropdown_menu(move |menu, _, _| {
                let view = view.clone();
                menu.item(
                    PopupMenuItem::new("Machine over SSH").on_click(move |_, window, cx| {
                        open_editor(view.clone(), None, window, cx);
                    }),
                )
            })
            .into_any_element();
        let mut rows = vec![setting_row(
            look,
            "Local simulators",
            Some("Simulators and emulators installed on this computer.".into()),
            div(),
        )];
        let sources = self.engine.device_sources().unwrap_or_default();
        let states = self.engine.devices().source_states();
        for source in sources {
            let state = states.iter().find(|(id, _)| *id == source.id);
            let lines = about(&source, state.map(|(_, state)| state));
            rows.push(self.device_source_row(look, source, lines, cx));
        }
        let title = Group::DeviceSources.title();
        let body = section_with_action(look, title, Some(add), card(look, rows));
        (Group::DeviceSources, body)
    }

    fn device_source_row(
        &self,
        look: &Look,
        source: DeviceSource,
        lines: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let testing = self.devices.testing.0.contains(&source.id);
        let view = cx.weak_entity();
        let edited = source.clone();
        let edit = Button::new(SharedString::from(format!(
            "device-source-edit-{}",
            source.id
        )))
        .outline()
        .small()
        .label("Edit")
        .accessibility_label(format!("Edit {}", source.label))
        .on_click({
            let view = view.clone();
            move |_, window, cx| open_editor(view.clone(), Some(edited.clone()), window, cx)
        });
        let menu_source = source.clone();
        let more = Button::new(SharedString::from(format!(
            "device-source-more-{}",
            source.id
        )))
        .ghost()
        .small()
        .icon(IconName::Ellipsis)
        .accessibility_label(format!("More for {}", source.label))
        .dropdown_menu(move |menu, _, _| {
            let (test, remove) = (menu_source.clone(), menu_source.id.clone());
            let (tester, remover) = (view.clone(), view.clone());
            menu.item(
                PopupMenuItem::new("Test connection")
                    .disabled(testing)
                    .on_click(move |_, _, cx| {
                        let source = test.clone();
                        let _ = tester.update(cx, |this, cx| this.test_source(source, cx));
                    }),
            )
            .item(PopupMenuItem::new("Remove").on_click(move |_, _, cx| {
                let _ = remover.update(cx, |this, cx| this.remove_source(&remove, cx));
            }))
        });
        h_flex()
            .px_4()
            .py_3()
            .flex_wrap()
            .gap_x_4()
            .gap_y_2()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(200.))
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(source.label.clone())
                            .child(div().text_xs().text_color(look.muted).child("SSH")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child(lines.join("\n")),
                    )
                    .children(testing.then(|| {
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child("Testing connection…")
                    })),
            )
            .child(h_flex().gap_1().child(edit).child(more))
            .into_any_element()
    }

    fn test_source(&mut self, source: DeviceSource, cx: &mut Context<Self>) {
        if !self.devices.testing.0.insert(source.id.clone()) {
            return;
        }
        let (engine, id, label) = (self.engine.clone(), source.id.clone(), source.label.clone());
        let work = cx.background_spawn(async move { engine.test_device_source(source) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.devices.testing.0.remove(&id);
                match result {
                    Ok(_) => {
                        this.status = Some(format!("{label}: connection checks passed").into());
                    }
                    Err(error) => this.notice = Some(format!("{label}: {error}").into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_source(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.engine.remove_device_source(id) {
            self.notice = Some(format!("Couldn't remove the source: {error}").into());
        }
        cx.notify();
    }
}

/// The add and edit form of a machine over SSH.
pub(super) struct SourceEditor {
    owner: WeakEntity<SettingsView>,
    /// The source being edited.
    id: Option<String>,
    name: Entity<InputState>,
    target: Entity<InputState>,
    identity: Entity<InputState>,
    port: Entity<InputState>,
    checking: bool,
    /// What "Test connection" found, for the values it tested.
    checked: Option<(DeviceSource, Result<DeviceSourceState, String>)>,
    check: Task<()>,
    error: Option<SharedString>,
}

impl SourceEditor {
    fn new(
        owner: WeakEntity<SettingsView>,
        source: Option<DeviceSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (label, target, port, identity) = match &source {
            Some(DeviceSource {
                label,
                kind:
                    DeviceSourceKind::Ssh {
                        target,
                        port,
                        identity_file,
                    },
                ..
            }) => (
                label.clone(),
                target.clone(),
                port.map(|port| port.to_string()).unwrap_or_default(),
                identity_file.clone().unwrap_or_default(),
            ),
            None => Default::default(),
        };
        let mut input = |placeholder: &'static str, value: String| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            });
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        Self {
            owner,
            id: source.map(|source| source.id),
            name: input("Mac mini", label),
            target: input("user@host or SSH alias", target),
            identity: input("SSH config default", identity),
            port: input("Default", port),
            checking: false,
            checked: None,
            check: Task::ready(()),
            error: None,
        }
    }

    /// The source as typed, `None` while it can't be used. `label` stands in
    /// where only the connection matters.
    fn draft(&self, label: Option<&str>, cx: &App) -> Option<DeviceSource> {
        let port = read_text(&self.port, cx);
        let port = match port.as_str() {
            "" => None,
            port => Some(port.parse().ok()?),
        };
        let kind = DeviceSourceKind::Ssh {
            target: read_text(&self.target, cx),
            port,
            identity_file: Some(read_text(&self.identity, cx)),
        };
        let name = read_text(&self.name, cx);
        let mut source = DeviceSource::new(label.unwrap_or(&name), kind);
        if let Some(id) = &self.id {
            source.id.clone_from(id);
        }
        source.validated().ok()
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let Some(mut source) = self.draft(Some("Test"), cx) else {
            return;
        };
        let Ok(engine) = self.owner.read_with(cx, |owner, _| owner.engine.clone()) else {
            return;
        };
        // The id is new on each read until it is saved: leave it out.
        source.id = "test".into();
        self.checking = true;
        self.checked = None;
        let tested = source.clone();
        let work = cx.background_spawn(async move { engine.test_device_source(source) });
        self.check = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.checking = false;
                this.checked = Some((tested, result));
                cx.notify();
            });
        });
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.draft(None, cx) else {
            return;
        };
        let saved = self.owner.update(cx, |owner, cx| {
            cx.notify();
            owner.engine.save_device_source(source)
        });
        match saved {
            Ok(Err(error)) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
            _ => window.close_dialog(cx),
        }
    }

    /// The result, unless a field moved on since.
    fn result(&self, cx: &App) -> Option<&Result<DeviceSourceState, String>> {
        let (tested, result) = self.checked.as_ref()?;
        let now = self.draft(Some("Test"), cx)?;
        (now.kind == tested.kind).then_some(result)
    }
}

impl Render for SourceEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_1p5()
                .child(div().text_sm().child(label))
                .child(Input::new(input).small().aria_label(label))
        };
        let testable = self.draft(Some("Test"), cx).is_some();
        let savable = self.draft(None, cx).is_some();
        let (summary, detail, failed) = match self.result(cx) {
            _ if self.checking => ("Checking…", None, false),
            Some(Ok(state)) => ("Connected", platforms(&state.platforms), false),
            Some(Err(error)) => ("Failed", Some(error.clone()), true),
            None => ("Check access before saving", None, false),
        };
        v_flex()
            .id("device-source-form")
            .gap_3()
            .child(field("Name", &self.name))
            .child(field("SSH target", &self.target))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child("SSH options"))
                    .child(field("Identity file", &self.identity))
                    .child(field("Port", &self.port))
                    .child(div().text_xs().text_color(muted).child("Optional.")),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if failed { danger } else { muted })
                                    .child(summary),
                            )
                            .child(
                                Button::new("device-source-test")
                                    .outline()
                                    .small()
                                    .label("Test connection")
                                    .disabled(self.checking || !testable)
                                    .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
                            ),
                    )
                    .children(detail.map(|detail| {
                        div()
                            .id("device-source-checked")
                            .max_h(px(96.))
                            .overflow_y_scroll()
                            .text_xs()
                            .text_color(muted)
                            .child(detail)
                    })),
            )
            .children(crate::dialogs::form_error(self.error.clone(), cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("device-source-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("device-source-save")
                            .primary()
                            .label("Save host")
                            .disabled(self.checking || !savable)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}

fn open_editor(
    owner: WeakEntity<SettingsView>,
    source: Option<DeviceSource>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = if source.is_some() {
        "Edit device host"
    } else {
        "Add device host"
    };
    let editor = cx.new(|cx| SourceEditor::new(owner, source, window, cx));
    crate::dialogs::form(window, cx, move |form, _, _| {
        form.title(title)
            .description("Connect from this computer.")
            .child(editor.clone())
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    use super::*;
    use crate::settings_view::SettingsTab;

    fn type_in(input: &Entity<InputState>, text: &str, window: &mut Window, cx: &mut App) {
        input.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
    }

    #[gpui_kit::test]
    fn a_machine_over_ssh_is_added_tested_and_removed(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        // "Use devices" stays off, so nothing is connected to.
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(900.), px(900.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        let editor = cx
            .update_window(handle.into(), |_, window, app| {
                view.update(app, |view, cx| {
                    view.select_tab(SettingsTab::Devices, window, cx)
                });
                window.render_frame(app);
                let owner = view.downgrade();
                app.new(|cx| SourceEditor::new(owner, None, window, cx))
            })
            .unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            let shown = editor.clone();
            crate::dialogs::form(window, app, move |form, _, _| form.child(shown.clone()));
            editor.update(app, |editor, cx| {
                type_in(&editor.name.clone(), "Mac mini", window, cx);
                type_in(&editor.target.clone(), "-oProxyCommand=x", window, cx);
                assert!(editor.draft(None, cx).is_none(), "an option is no host");
                type_in(&editor.target.clone(), "me@mini", window, cx);
                type_in(&editor.port.clone(), "70000", window, cx);
                assert!(editor.draft(None, cx).is_none(), "no such port");
                type_in(&editor.port.clone(), "2222", window, cx);
            });
            window.render_frame(app);
            window.click("device-source-test", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            let result = editor.read(app).result(app).cloned();
            assert_eq!(result, Some(Err("Turn on Use devices first.".into())));
            window.render_frame(app);
            window.click("device-source-save", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
            let saved = engine.device_sources().unwrap().remove(0);
            assert_eq!(saved.label, "Mac mini");
            assert_eq!(
                saved.kind,
                DeviceSourceKind::Ssh {
                    target: "me@mini".into(),
                    port: Some(2222),
                    identity_file: None,
                }
            );
            view.update(app, |view, cx| view.remove_source(&saved.id, cx));
            assert!(engine.device_sources().unwrap().is_empty());
        })
        .unwrap();
    }
}
