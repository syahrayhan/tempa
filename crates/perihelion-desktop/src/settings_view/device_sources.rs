//! Devices → Device sources: this computer, and the machines the user added.
//! Follows T3 Code's `DeviceSourcesSettings`, `DeviceHostEditor` and
//! `SimlockDeviceHostEditor`.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    let mut lines = vec![match &source.kind {
        DeviceSourceKind::Ssh { target, port, .. } => match port {
            Some(port) => format!("{target} · port {port}"),
            None => target.clone(),
        },
        DeviceSourceKind::Simlock {
            gateway_url,
            max_leases,
            max_lease_minutes,
        } => {
            let devices = if *max_leases == 1 {
                "device"
            } else {
                "devices"
            };
            format!(
                "{gateway_url}\nUp to {max_leases} {devices} at once, each released after \
                 {max_lease_minutes} min"
            )
        }
    }];
    let Some(state) = state else { return lines };
    lines.extend(state.status.as_ref().map(|status| match status {
        DeviceSourceStatus::Starting => "Starting".to_owned(),
        DeviceSourceStatus::Ready => "Connected".to_owned(),
        DeviceSourceStatus::Failed(why) => format!("Can't connect: {why}"),
    }));
    lines.extend(platforms(&state.platforms));
    lines.extend(state.note.clone());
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
                let item = |label: &'static str, pool: bool| {
                    let view = view.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        open_editor(view.clone(), pool, None, window, cx);
                    })
                };
                menu.item(item("Machine over SSH", false))
                    .item(item("Simlock pool", true))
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
        let pool = matches!(source.kind, DeviceSourceKind::Simlock { .. });
        let kind = if pool { "Simlock" } else { "SSH" };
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
            move |_, window, cx| open_editor(view.clone(), pool, Some(edited.clone()), window, cx)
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
                            .child(div().text_xs().text_color(look.muted).child(kind)),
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
        let work = cx.background_spawn(async move {
            engine.test_device_source(source, None, &AtomicBool::new(false))
        });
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

/// The add and edit form of a machine over SSH or a Simlock pool.
pub(super) struct SourceEditor {
    owner: WeakEntity<SettingsView>,
    pool: bool,
    /// The source being edited.
    id: Option<String>,
    name: Entity<InputState>,
    /// The SSH target, or the gateway URL.
    address: Entity<InputState>,
    identity: Entity<InputState>,
    port: Entity<InputState>,
    /// Never filled from what was saved.
    token: Entity<InputState>,
    max_leases: Entity<InputState>,
    max_minutes: Entity<InputState>,
    checking: bool,
    /// What "Test connection" found, for the values it tested.
    checked: Option<(Tested, Result<DeviceSourceState, String>)>,
    check: Task<()>,
    /// Ends the test under way, set when the dialog closes.
    cancel: Arc<AtomicBool>,
    error: Option<SharedString>,
}

/// The connection and token a test was for.
type Tested = (DeviceSourceKind, Option<String>);

impl SourceEditor {
    fn new(
        owner: WeakEntity<SettingsView>,
        pool: bool,
        source: Option<DeviceSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut values: [String; 6] = Default::default();
        let [label, address, identity, port, max_leases, max_minutes] = &mut values;
        (*max_leases, *max_minutes) = ("2".into(), "60".into());
        if pool {
            *label = "Simlock".into();
        }
        if let Some(source) = &source {
            label.clone_from(&source.label);
            match &source.kind {
                DeviceSourceKind::Ssh {
                    target,
                    port: saved,
                    identity_file,
                } => {
                    address.clone_from(target);
                    *port = saved.map(|port| port.to_string()).unwrap_or_default();
                    *identity = identity_file.clone().unwrap_or_default();
                }
                DeviceSourceKind::Simlock {
                    gateway_url,
                    max_leases: leases,
                    max_lease_minutes,
                } => {
                    address.clone_from(gateway_url);
                    *max_leases = leases.to_string();
                    *max_minutes = max_lease_minutes.to_string();
                }
            }
        }
        let [label, address, identity, port, max_leases, max_minutes] = values;
        cx.on_release(|this: &mut Self, _| this.cancel.store(true, Ordering::SeqCst))
            .detach();
        let mut input = |placeholder: &'static str, value: String, secret: bool| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
                    .masked(secret)
            });
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        let (name_hint, address_hint) = if pool {
            ("Simlock", "https://gateway.example.ts.net:4700")
        } else {
            ("Mac mini", "user@host or SSH alias")
        };
        let token_hint = if source.is_some() {
            "Leave blank to keep the saved token"
        } else {
            ""
        };
        Self {
            owner,
            pool,
            id: source.map(|source| source.id),
            name: input(name_hint, label, false),
            address: input(address_hint, address, false),
            identity: input("SSH config default", identity, false),
            port: input("Default", port, false),
            token: input(token_hint, String::new(), true),
            max_leases: input("", max_leases, false),
            max_minutes: input("", max_minutes, false),
            checking: false,
            checked: None,
            check: Task::ready(()),
            cancel: Arc::default(),
            error: None,
        }
    }

    /// The source as typed, or why it can't be used. `label` stands in where
    /// only the connection matters.
    fn draft(&self, label: Option<&str>, cx: &App) -> Result<DeviceSource, String> {
        let address = read_text(&self.address, cx);
        let kind = if self.pool {
            let limit = |input| {
                read_text(input, cx)
                    .parse()
                    .map_err(|_| "Keep the limits within the ranges shown.")
            };
            DeviceSourceKind::Simlock {
                gateway_url: address,
                max_leases: limit(&self.max_leases)?,
                max_lease_minutes: limit(&self.max_minutes)?,
            }
        } else {
            let port = read_text(&self.port, cx);
            let port = match port.as_str() {
                "" => None,
                port => Some(
                    port.parse()
                        .map_err(|_| "The port is between 1 and 65535.")?,
                ),
            };
            DeviceSourceKind::Ssh {
                target: address,
                port,
                identity_file: Some(read_text(&self.identity, cx)),
            }
        };
        let name = read_text(&self.name, cx);
        let mut source = DeviceSource::new(label.unwrap_or(&name), kind);
        if let Some(id) = &self.id {
            source.id.clone_from(id);
        }
        source.validated()
    }

    fn typed_token(&self, cx: &App) -> Option<String> {
        Some(read_text(&self.token, cx)).filter(|token| self.pool && !token.is_empty())
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let Ok(mut source) = self.draft(Some("Test"), cx) else {
            return;
        };
        let Ok(engine) = self.owner.read_with(cx, |owner, _| owner.engine.clone()) else {
            return;
        };
        // Messages name the host.
        let name = read_text(&self.name, cx);
        if !name.is_empty() {
            source.label = name;
        }
        let token = self.typed_token(cx);
        let tested = (source.kind.clone(), token.clone());
        self.checking = true;
        self.checked = None;
        self.cancel.store(true, Ordering::SeqCst);
        self.cancel = Arc::default();
        let cancel = self.cancel.clone();
        let work = cx.background_spawn(async move {
            engine.test_device_source(source, token.as_deref(), &cancel)
        });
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
        let Ok(source) = self.draft(None, cx) else {
            return;
        };
        let token = self.typed_token(cx);
        let saved = self.owner.update(cx, |owner, cx| {
            cx.notify();
            owner.engine.save_device_source(source, token.as_deref())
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
        let ((kind, token), result) = self.checked.as_ref()?;
        let now = self.draft(Some("Test"), cx).ok()?;
        (now.kind == *kind && self.typed_token(cx) == *token).then_some(result)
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
        let hint = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let draft = self.draft(Some("Test"), cx);
        let testable = draft.is_ok();
        let savable = self.draft(None, cx).is_ok();
        // Why an address that was typed can't be used.
        let problem = draft
            .err()
            .filter(|_| !read_text(&self.address, cx).is_empty());
        let (summary, detail, failed) = match self.result(cx) {
            _ if self.checking => ("Checking…", None, false),
            Some(Ok(state)) => {
                let found: Vec<String> = [state.note.clone(), platforms(&state.platforms)]
                    .into_iter()
                    .flatten()
                    .collect();
                ("Connected", Some(found.join("\n")), false)
            }
            Some(Err(error)) => ("Failed", Some(error.clone()), true),
            None => ("Check access before saving", None, false),
        };
        let form = v_flex()
            .id("device-source-form")
            .gap_3()
            .child(field("Name", &self.name));
        let form = if self.pool {
            let help = "Leases, drives, and streams devices. Create one with simlock --gateway \
                        token create --role agent, or leave it blank to add it later. A blank \
                        token uses this computer's AGENT_DEVICE_DAEMON_AUTH_TOKEN when its \
                        AGENT_DEVICE_DAEMON_BASE_URL is this gateway.";
            let ends = if self.id.is_some() {
                "A lease ends after the lease minutes even while in use. Saving restarts this \
                 host, which releases its devices."
            } else {
                "A lease ends after the lease minutes even while in use."
            };
            form.child(field("Gateway URL", &self.address))
                .child(field("Agent token", &self.token).child(hint(help)))
                .child(
                    h_flex()
                        .gap_3()
                        .child(field("Devices at once", &self.max_leases).flex_1())
                        .child(field("Lease minutes", &self.max_minutes).flex_1()),
                )
                .child(hint(ends))
        } else {
            form.child(field("SSH target", &self.address)).child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child("SSH options"))
                    .child(field("Identity file", &self.identity))
                    .child(field("Port", &self.port))
                    .child(hint("Optional.")),
            )
        };
        form.children(problem.map(|problem| div().text_xs().text_color(danger).child(problem)))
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
    pool: bool,
    source: Option<DeviceSource>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match (pool, source.is_some()) {
        (false, false) => "Add device host",
        (false, true) => "Edit device host",
        (true, false) => "Add Simlock host",
        (true, true) => "Edit Simlock host",
    };
    let description = if pool {
        "This computer leases devices from your Simlock gateway and releases them when they close."
    } else {
        "Connect from this computer."
    };
    let editor = cx.new(|cx| SourceEditor::new(owner, pool, source, window, cx));
    crate::dialogs::form(window, cx, move |form, _, _| {
        form.title(title)
            .description(description)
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
                app.new(|cx| SourceEditor::new(owner, false, None, window, cx))
            })
            .unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            let shown = editor.clone();
            crate::dialogs::form(window, app, move |form, _, _| form.child(shown.clone()));
            editor.update(app, |editor, cx| {
                type_in(&editor.name.clone(), "Mac mini", window, cx);
                type_in(&editor.address.clone(), "-oProxyCommand=x", window, cx);
                assert!(editor.draft(None, cx).is_err(), "an option is no host");
                type_in(&editor.address.clone(), "me@mini", window, cx);
                type_in(&editor.port.clone(), "70000", window, cx);
                assert!(editor.draft(None, cx).is_err(), "no such port");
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

    #[gpui_kit::test]
    fn a_pool_s_token_is_typed_hidden_and_kept_out_of_the_source(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(900.), px(900.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            let owner = view.downgrade();
            let editor = app.new(|cx| SourceEditor::new(owner, true, None, window, cx));
            let shown = editor.clone();
            crate::dialogs::form(window, app, move |form, _, _| form.child(shown.clone()));
            editor.update(app, |editor, cx| {
                let gateway = editor.address.clone();
                type_in(&gateway, "http://gateway.example.net", window, cx);
                assert!(
                    editor.draft(None, cx).is_err(),
                    "the token would go in the clear"
                );
                type_in(&gateway, "https://gateway.example.net:4700", window, cx);
                type_in(&editor.token.clone(), "agent-token", window, cx);
            });
            window.render_frame(app);
            window.click("device-source-save", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
            let saved = engine.device_sources().unwrap().remove(0);
            assert_eq!(saved.label, "Simlock");
            assert_eq!(
                saved.kind,
                DeviceSourceKind::Simlock {
                    gateway_url: "https://gateway.example.net:4700".into(),
                    max_leases: 2,
                    max_lease_minutes: 60,
                }
            );
            assert!(!format!("{saved:?}").contains("agent-token"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn closing_the_dialog_ends_the_connection_test(cx: &mut TestAppContext) {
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
        let cancel = cx
            .update_window(handle.into(), |_, window, app| {
                let owner = view.downgrade();
                let editor = app.new(|cx| SourceEditor::new(owner, false, None, window, cx));
                let shown = editor.clone();
                crate::dialogs::form(window, app, move |form, _, _| form.child(shown.clone()));
                editor.update(app, |editor, cx| {
                    type_in(&editor.address.clone(), "me@mini", window, cx);
                    type_in(&editor.name.clone(), "Mac mini", window, cx);
                    editor.test(cx);
                    // The test itself waits in the background, which never runs here.
                    editor.cancel.clone()
                })
            })
            .unwrap();
        assert!(!cancel.load(Ordering::SeqCst));
        cx.update_window(handle.into(), |_, window, app| window.close_dialog(app))
            .unwrap();
        cx.update_window(handle.into(), |_, window, app| window.render_frame(app))
            .unwrap();
        assert!(cancel.load(Ordering::SeqCst));
    }
}
