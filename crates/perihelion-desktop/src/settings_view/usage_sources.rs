//! Settings → Providers → Usage providers: T3 Code's `UsageProviderSettings`
//! and `AddUsageLimitSourceDialog`.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use perihelion_engine::{LimitSource, LimitSourceKind};

use super::*;

impl SettingsView {
    pub(super) fn render_usage_providers(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look(cx);
        let add = |id: &'static str, kind, label: &'static str| {
            Button::new(id)
                .small()
                .ghost()
                .icon(IconName::Plus)
                .label(label)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.add_usage_source(kind, window, cx)),
                )
        };
        let actions = h_flex()
            .gap_1()
            .child(add("add-usage-hub", LimitSourceKind::Hub, "Add hub"))
            .child(add(
                "add-usage-http",
                LimitSourceKind::Http,
                "Add HTTP source",
            ));
        let mut rows: Vec<AnyElement> = self
            .settings
            .usage
            .limit_sources
            .iter()
            .map(|source| self.usage_source_row(source, &look, cx))
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .child("No usage sources configured.")
                    .into_any_element(),
            );
        }
        section_with_action(
            &look,
            Group::UsageProviders.title(),
            Some(actions.into_any_element()),
            card(&look, rows),
        )
    }

    fn usage_source_row(
        &self,
        source: &LimitSource,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = source.name();
        let kind = match source.kind {
            LimitSourceKind::Hub => "CLIProxyAPI hub",
            LimitSourceKind::Http => "HTTP source",
        };
        let id = source.id.clone();
        h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().font_medium().child(name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .truncate()
                            .child(format!("{kind} · {}", source.url)),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "remove-usage-source-{}",
                    source.id
                )))
                .small()
                .ghost()
                .label("Remove")
                .accessibility_label(format!("Remove {name}"))
                .on_click(cx.listener(move |_, _, window, cx| {
                    let (view, id, name) = (cx.weak_entity(), id.clone(), name.clone());
                    crate::motion::alert(window, cx, move |alert, _, _| {
                        let (view, id) = (view.clone(), id.clone());
                        alert
                            .title(format!("Remove {name}?"))
                            .description("The saved connection and its credentials are removed.")
                            .button_props(
                                DialogButtonProps::default()
                                    .ok_text("Remove")
                                    .ok_variant(ButtonVariant::Danger)
                                    .show_cancel(true),
                            )
                            .on_ok(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    let removed = this.engine.remove_limit_source(&id);
                                    this.sources_changed(removed, cx);
                                });
                                true
                            })
                    });
                })),
            )
            .into_any_element()
    }

    /// Takes what an added or removed source stored.
    fn sources_changed(&mut self, changed: perihelion_engine::Result<()>, cx: &mut Context<Self>) {
        let saved = changed.and_then(|()| self.engine.settings());
        self.adopt_usage(saved, true, cx);
    }

    fn add_usage_source(
        &mut self,
        kind: LimitSourceKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let http = kind == LimitSourceKind::Http;
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let url = input("https://hub.example.ts.net:8318");
        let label = input("Defaults to the server's host name");
        let token = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_masked(true, window, cx);
            state
        });
        let error = cx.new(|_| None::<String>);
        let owner = cx.entity().downgrade();
        let address = url.clone();
        let save = {
            let (owner, url, label) = (owner.clone(), url.clone(), label.clone());
            let (token, error) = (token.clone(), error.clone());
            let done = std::rc::Rc::new(std::cell::Cell::new(false));
            // Whether the dialog may close. A second press as it closes adds nothing.
            move |window: &mut Window, cx: &mut App| {
                if done.get() {
                    return false;
                }
                let text = |state: &Entity<InputState>| state.read(cx).value().to_string();
                let (url, label, token) = (text(&url), text(&label), text(&token));
                let saved = owner.update(cx, |this, cx| {
                    let added = this.engine.add_limit_source(kind, &label, &url, &token);
                    let failed = added.as_ref().err().map(ToString::to_string);
                    if failed.is_none() {
                        this.sources_changed(added, cx);
                    }
                    failed
                });
                let Ok(Some(failed)) = saved else {
                    done.set(true);
                    return true;
                };
                error.update(cx, |error, _| *error = Some(failed));
                window.refresh();
                false
            }
        };
        // Enter in a field saves.
        let entering = [&url, &label, &token].map(|input| {
            let entered = save.clone();
            window.subscribe(input, cx, move |_, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && entered(window, cx) {
                    window.close_dialog(cx);
                }
            })
        });
        window.open_dialog(cx, move |dialog, _, cx| {
            // They hold the key: gone with the dialog.
            let _ = &entering;
            let field = |title: &'static str, state: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(div().font_medium().child(title))
                    .child(Input::new(state).small())
            };
            let save = save.clone();
            dialog
                .title(if http {
                    "Add an HTTP quota source"
                } else {
                    "Add a CLIProxyAPI hub"
                })
                .w(px(460.))
                .child(
                    v_flex()
                        .gap_3()
                        .text_sm()
                        .child(div().text_color(cx.theme().muted_foreground).child(if http {
                            "Read quotas from an endpoint. A row's providerInstanceId ties it to \
                             an agent, such as codex, or codex@ and an account's name."
                        } else {
                            "Show the quota of every Codex and Claude account the hub pools, next \
                             to your providers. The key stays in your Keychain."
                        }))
                        .child(field(if http { "Endpoint URL" } else { "Hub URL" }, &url))
                        .child(field(
                            if http {
                                "Bearer token (optional)"
                            } else {
                                "Management key"
                            },
                            &token,
                        ))
                        .child(field("Label (optional)", &label))
                        .children(
                            error
                                .read(cx)
                                .clone()
                                .map(|error| div().text_color(cx.theme().danger).child(error)),
                        ),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("usage-source-cancel")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("usage-source-save")
                                .primary()
                                .small()
                                .label(if http { "Add source" } else { "Add hub" })
                                .on_click(move |_, window, cx| {
                                    if save(window, cx) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
        address.update(cx, |address, cx| address.focus(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn enter_saves_a_source_and_a_refused_one_stays_open(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::motion::init(cx);
        });
        let mut view = None;
        let window = cx.open_window(gpui_kit::size(px(800.), px(700.)), |window, cx| {
            let settings = cx.new(|cx| SettingsView::new(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, cx)
        });
        let view = view.unwrap();
        macro_rules! frame {
            (|$w:ident, $app:ident| $body:expr) => {{
                cx.update_window(window.into(), |_, $w, $app| {
                    $body;
                    $w.render_frame($app);
                })
                .unwrap();
                cx.run_until_parked();
                cx.update_window(window.into(), |_, w, app| w.render_frame(app))
                    .unwrap();
            }};
        }
        frame!(|w, app| view.update(app, |view, cx| {
            view.add_usage_source(LimitSourceKind::Http, w, cx)
        }));
        // The address has the focus, so it can be typed at once.
        frame!(|w, app| w.input("http://example.com", app));
        frame!(|w, app| w.press("enter", app));
        cx.update_window(window.into(), |_, w, app| {
            assert!(w.has_active_dialog(app), "a refused address keeps the form");
        })
        .unwrap();
        assert!(engine.settings().unwrap().usage.limit_sources.is_empty());
        frame!(|w, app| w.press("cmd-a", app));
        frame!(|w, app| w.input("https://quota.example.com", app));
        frame!(|w, app| w.press("enter", app));
        let sources = engine.settings().unwrap().usage.limit_sources;
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].url, "https://quota.example.com/");

        // With the focus on Cancel, Enter leaves the form and saves nothing.
        frame!(|w, app| view.update(app, |view, cx| {
            view.add_usage_source(LimitSourceKind::Http, w, cx)
        }));
        frame!(|w, app| w.input("https://other.example.com", app));
        for _ in 0..3 {
            frame!(|w, app| w.press("tab", app));
        }
        frame!(|w, app| w.press("enter", app));
        cx.update_window(window.into(), |_, w, app| {
            assert!(!w.has_active_dialog(app));
        })
        .unwrap();
        assert_eq!(engine.settings().unwrap().usage.limit_sources.len(), 1);
    }
}
