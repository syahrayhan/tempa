//! The ways to sign in that Perihelion asks about before it starts one:
//! Claude's two accounts and Antigravity's four methods.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::{Entity, IntoElement, Render, WeakEntity};
use perihelion_acp::{ANTIGRAVITY_METHODS, AntigravitySignIn};

use super::*;
use crate::settings_view::labeled_field;

impl SettingsView {
    /// Asks whether Claude Code signs in with a subscription or the Console.
    pub(super) fn choose_claude_method(
        &self,
        account: Option<ProviderAccount>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let body = v_flex()
                .gap_2()
                .child(div().text_sm().child(
                    "Perihelion will start the official Claude Code sign-in for this account.",
                ))
                .children(
                    [
                        (
                            "--claudeai",
                            "guided-claude-subscription",
                            "Claude subscription",
                        ),
                        ("--console", "guided-claude-console", "Anthropic Console"),
                    ]
                    .into_iter()
                    .map(|(flag, id, label)| {
                        let selected = owner.clone();
                        let account = account.clone();
                        Button::new(id)
                            .label(label)
                            .when(flag == "--claudeai", |button| button.primary())
                            .when(flag != "--claudeai", |button| button.ghost())
                            .on_click(move |_, window, app| {
                                window.close_dialog(app);
                                let _ = selected.update(app, |this, cx| {
                                    this.start_supported_login(
                                        "claude-code",
                                        account.clone(),
                                        Some(flag),
                                        window,
                                        cx,
                                    )
                                });
                            })
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .child("The Anthropic Console bills for API use."),
                );
            dialog.title("Connect Claude Code").child(body).footer(
                Button::new("guided-claude-cancel")
                    .ghost()
                    .label("Cancel")
                    .on_click(|_, window, app| window.close_dialog(app)),
            )
        });
    }

    /// Asks how an Antigravity account signs in, starting from what it has.
    pub(super) fn choose_antigravity_method(
        &mut self,
        account: ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = match self.engine.antigravity_sign_in(&account) {
            Ok(saved) => saved,
            Err(error) => {
                self.notice = Some(format!("Couldn't read the sign-in method: {error}").into());
                cx.notify();
                return;
            }
        };
        let owner = cx.entity().downgrade();
        let form = cx.new(|cx| AntigravityForm::new(owner, account, saved, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Connect Antigravity")
                .child(form.clone())
                .footer(
                    Button::new("guided-antigravity-cancel")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, app| window.close_dialog(app)),
                )
        });
    }

    /// Keeps the method and its key off the UI thread, then signs in on the
    /// browser page or reads the status again.
    fn save_antigravity_sign_in(
        &mut self,
        account: ProviderAccount,
        sign_in: AntigravitySignIn,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.auth_running(cx) {
            self.notice = Some("Finish or cancel the current sign-in first.".into());
            cx.notify();
            return;
        }
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (job, saved) = (account.clone(), sign_in.clone());
            let result = cx
                .background_spawn(async move { engine.set_antigravity_sign_in(&job, saved, &key) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(error) = result {
                    this.notice = Some(format!("Couldn't save the sign-in method: {error}").into());
                    cx.notify();
                    return;
                }
                this.notice = None;
                let Some(target) = this.account_target(&account) else {
                    return;
                };
                let command = this
                    .known_cli("antigravity")
                    .filter(|_| sign_in.uses_browser())
                    .and_then(|cli| login_command("antigravity", &cli, &target.profile()));
                match command {
                    Some(command) => this.open_cli_terminal(target, command, window, cx),
                    None => this.probe_target(target, cx),
                }
                cx.emit(SettingsEvent::ProvidersChanged);
                cx.notify();
            });
        })
        .detach();
    }
}

struct AntigravityForm {
    owner: WeakEntity<SettingsView>,
    account: ProviderAccount,
    method: String,
    project: Entity<InputState>,
    location: Entity<InputState>,
    key: Entity<InputState>,
}

impl AntigravityForm {
    fn new(
        owner: WeakEntity<SettingsView>,
        account: ProviderAccount,
        saved: AntigravitySignIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |placeholder: &'static str, value: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let project = input("my-project-id", saved.project);
        let location = input("us-central1", saved.location);
        let kept = if saved.method == "gemini-api-key" || saved.method == "agent-platform" {
            "Empty keeps the saved key"
        } else {
            "Paste the key"
        };
        let key = input(kept, String::new());
        key.update(cx, |key, cx| key.set_masked(true, window, cx));
        Self {
            owner,
            account,
            method: saved.method,
            project,
            location,
            key,
        }
    }
}

impl Render for AntigravityForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(look) = self.owner.upgrade().map(|owner| owner.read(cx).look(cx)) else {
            return div();
        };
        let sign_in = AntigravitySignIn {
            method: self.method.clone(),
            project: self.project.read(cx).value().to_string(),
            location: self.location.read(cx).value().to_string(),
        };
        let cloud = matches!(self.method.as_str(), "oauth-business" | "agent-platform");
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(ANTIGRAVITY_METHODS.into_iter().map(|(method, label)| {
                        let selected = self.method == method;
                        Button::new(SharedString::from(format!("antigravity-method-{method}")))
                            .small()
                            .label(label)
                            .when(selected, |button| button.primary())
                            .when(!selected, |button| button.outline())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.method = method.to_owned();
                                cx.notify();
                            }))
                    })),
            )
            .child(div().text_xs().text_color(look.muted).child(
                "Google account and Gemini Enterprise use your existing plan. Gemini API key \
                 and Agent Platform charge per use to your key or Google Cloud project.",
            ))
            .when(cloud, |form| {
                form.child(
                    h_flex()
                        .gap_2()
                        .child(labeled_field(&look, "GCP project", &self.project))
                        .child(labeled_field(&look, "GCP location", &self.location)),
                )
            })
            .when(sign_in.key_var().is_some(), |form| {
                form.child(h_flex().child(labeled_field(&look, "API key", &self.key)))
            })
            .child(
                Button::new("guided-antigravity-save")
                    .primary()
                    .label(if sign_in.uses_browser() {
                        "Save and sign in"
                    } else {
                        "Save"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let sign_in = AntigravitySignIn {
                            method: this.method.clone(),
                            project: this.project.read(cx).value().to_string(),
                            location: this.location.read(cx).value().to_string(),
                        };
                        let key = if sign_in.key_var().is_some() {
                            this.key.read(cx).value().to_string()
                        } else {
                            String::new()
                        };
                        window.close_dialog(cx);
                        let account = this.account.clone();
                        let _ = this.owner.update(cx, |owner, cx| {
                            owner.save_antigravity_sign_in(account, sign_in, key, window, cx)
                        });
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    use super::*;

    #[gpui_kit::test]
    fn signing_in_asks_how_before_it_starts_anything(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let claude = engine
            .add_provider_account("claude-code", "Claude")
            .unwrap();
        let agy = engine.add_provider_account("antigravity", "Work").unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(1180.), px(840.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.auth.insert(
                    "claude-code".into(),
                    AuthProbe {
                        cli: Some("/mock/claude".into()),
                        status: AuthStatus::SignedOut,
                    },
                );
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            view.update(app, |this, cx| {
                let account = Some(claude.clone());
                this.start_supported_login("claude-code", account, None, window, cx)
            });
            window.render_frame(app);
            assert!(window.find("guided-claude-subscription").visible());
            assert!(window.find("guided-claude-console").visible());
            window.click("guided-claude-cancel", app);
            assert!(view.read(app).auth_terminal.is_none());

            view.update(app, |this, cx| {
                let target = this.account_target(&agy).unwrap();
                this.sign_in(target, Path::new("/mock/agy"), window, cx)
            });
            window.render_frame(app);
            window.click("antigravity-method-gemini-api-key", app);
            window.render_frame(app);
            window.click("guided-antigravity-save", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let notice = view.read(app).notice.clone().unwrap();
            assert!(notice.ends_with("Enter a Gemini API key."), "{notice}");
            assert!(view.read(app).auth_terminal.is_none());
        });
        assert_eq!(
            engine.antigravity_sign_in(&agy).unwrap().method,
            "oauth-personal"
        );
    }
}
