//! Settings → Providers → Usage providers: T3 Code's `UsageProviderSettings`
//! and `AddUsageLimitSourceDialog`.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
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
        window.open_dialog(cx, move |dialog, _, cx| {
            let field = |title: &'static str, state: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(div().font_medium().child(title))
                    .child(Input::new(state).small())
            };
            let save = {
                let (owner, url, label) = (owner.clone(), url.clone(), label.clone());
                let (token, error) = (token.clone(), error.clone());
                move |_: &_, window: &mut Window, cx: &mut App| {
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
                    match saved {
                        Ok(None) => window.close_dialog(cx),
                        Ok(Some(failed)) => {
                            error.update(cx, |error, _| *error = Some(failed));
                            window.refresh();
                        }
                        Err(_) => {}
                    }
                }
            };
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
                                .on_click(save),
                        ),
                )
        });
    }
}
