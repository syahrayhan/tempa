//! The ways to sign in that Perihelion asks about before it starts one:
//! Claude's two accounts and Antigravity's four methods.

use gpui_kit::component::input::InputState;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::{App, Entity, IntoElement, Render, WeakEntity};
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
        crate::dialogs::form(window, cx, move |form, _, _| {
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
            form.title("Connect Claude Code").child(body).footer(
                Button::new("guided-claude-cancel")
                    .outline()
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
        let saved_key = self.engine.antigravity_saved_key(&account).ok().flatten();
        let owner = cx.entity().downgrade();
        let google_only = self
            .engine
            .provider_account_dir(&account)
            .is_ok_and(|dir| perihelion_acp::antigravity_enterprise_through_google(&dir));
        let (engine, asked) = (self.engine.clone(), account.clone());
        let form = cx.new(|cx| AntigravityForm::new(owner, account, saved, saved_key, window, cx));
        // Whether this `agy` has an Enterprise sign-in of its own.
        form.update(cx, |form, cx| {
            form.google_only = google_only;
            cx.spawn(async move |this, cx| {
                let google_only = cx
                    .background_spawn(
                        async move { engine.antigravity_enterprise_is_google(&asked) },
                    )
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.google_only |= google_only;
                    cx.notify();
                });
            })
            .detach();
        });
        crate::dialogs::form(window, cx, move |dialog, _, _| {
            dialog
                .title("Connect Antigravity")
                .child(form.clone())
                .footer(
                    Button::new("guided-antigravity-cancel")
                        .outline()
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
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (job, saved) = (account.clone(), sign_in.clone());
            let result = cx
                .background_spawn(async move {
                    engine.set_antigravity_sign_in(&job, saved, key.as_deref())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The rows the status and the sign-in run with, saved just now.
                this.adopt_saved_env(cx);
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
    /// The variable a key is saved in.
    saved_key: Option<String>,
    /// Gemini Enterprise is a Google sign-in here.
    google_only: bool,
    /// The saved key goes with the next save.
    remove_key: bool,
    /// What stopped the last save.
    problem: Option<SharedString>,
}

impl AntigravityForm {
    fn new(
        owner: WeakEntity<SettingsView>,
        account: ProviderAccount,
        saved: AntigravitySignIn,
        saved_key: Option<String>,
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
        let key = input("Paste the key", String::new());
        key.update(cx, |key, cx| key.set_masked(true, window, cx));
        Self {
            owner,
            account,
            method: saved.method,
            project,
            location,
            key,
            saved_key,
            google_only: false,
            remove_key: false,
            problem: None,
        }
    }
}

impl AntigravityForm {
    fn picked(&self, cx: &App) -> AntigravitySignIn {
        AntigravitySignIn {
            method: self.method.clone(),
            project: self.project.read(cx).value().to_string(),
            location: self.location.read(cx).value().to_string(),
        }
    }

    /// Whether the chosen method has a key saved already.
    fn has_saved_key(&self, sign_in: &AntigravitySignIn) -> bool {
        self.saved_key.is_some() && self.saved_key.as_deref() == sign_in.key_var()
    }

    /// Closes the dialog and saves, unless something is missing: then it says
    /// what, and keeps what was typed.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let sign_in = self.picked(cx);
        let typed = match sign_in.key_var() {
            Some(_) => self.key.read(cx).value().trim().to_string(),
            None => String::new(),
        };
        let key = (!(typed.is_empty() && self.remove_key)).then_some(typed);
        let problem = if owner.update(cx, |owner, cx| owner.auth_running(cx)) {
            Some("Finish or cancel the current sign-in first.".into())
        } else {
            let engine = &owner.read(cx).engine;
            engine
                .check_antigravity_sign_in(&self.account, &sign_in, key.as_deref())
                .err()
                .map(|error| error.to_string().into())
        };
        if problem.is_some() {
            self.problem = problem;
            cx.notify();
            return;
        }
        window.close_dialog(cx);
        let account = self.account.clone();
        owner.update(cx, |owner, cx| {
            owner.save_antigravity_sign_in(account, sign_in, key, window, cx)
        });
    }
}

impl Render for AntigravityForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(look) = self.owner.upgrade().map(|owner| owner.read(cx).look(cx)) else {
            return div();
        };
        let sign_in = self.picked(cx);
        let cloud = matches!(self.method.as_str(), "oauth-business" | "agent-platform");
        let saved = self.has_saved_key(&sign_in);
        let removing = self.remove_key;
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
                            .toggled(selected)
                            .when(selected, |button| button.primary())
                            .when(!selected, |button| button.outline())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.method = method.to_owned();
                                this.remove_key = false;
                                this.problem = None;
                                cx.notify();
                            }))
                    })),
            )
            .child(div().text_xs().text_color(look.muted).child(
                "Google account and Gemini Enterprise use your existing plan. Gemini API key \
                 and Agent Platform charge per use to your key or Google Cloud project.",
            ))
            .when(
                self.google_only && self.method == "oauth-business",
                |form| {
                    form.child(
                        div()
                            .id("antigravity-enterprise-note")
                            .test_support()
                            .text_sm()
                            .child(
                                "This agy has no Gemini Enterprise sign-in of its own. You sign \
                                 in with a Google account, and the account keeps this project \
                                 and location.",
                            ),
                    )
                },
            )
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
            .when(saved, |form| {
                form.child(div().text_xs().text_color(look.muted).child(if removing {
                    "The saved key is removed when you save."
                } else {
                    "A key is saved. Leave the field empty to keep it."
                }))
            })
            // Gemini API key can't do without one; choose another method there.
            .when(saved && self.method == "agent-platform", |form| {
                form.child(
                    Button::new("antigravity-remove-key")
                        .small()
                        .ghost()
                        .label("Remove saved key")
                        .toggled(removing)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.remove_key = !this.remove_key;
                            this.problem = None;
                            cx.notify();
                        })),
                )
            })
            .when_some(self.problem.clone(), |form, problem| {
                form.child(div().text_sm().text_color(cx.theme().danger).child(problem))
            })
            .child(
                Button::new("guided-antigravity-save")
                    .primary()
                    .label(if sign_in.uses_browser() {
                        "Save and sign in"
                    } else {
                        "Save"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};
    use perihelion_engine::{Engine, ProviderOverride};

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
            let chosen = |window: &Window, id| window.find(id).checked();
            assert_eq!(
                chosen(window, "antigravity-method-gemini-api-key"),
                Some(true)
            );
            assert_eq!(
                chosen(window, "antigravity-method-oauth-personal"),
                Some(false)
            );
            // Something missing is said in the dialog, which stays open.
            window.click("guided-antigravity-save", app);
            window.render_frame(app);
            assert!(window.find("guided-antigravity-save").visible());
            assert!(view.read(app).notice.is_none());
        })
        .unwrap();
        assert_eq!(
            engine.antigravity_sign_in(&agy).unwrap().method,
            "oauth-personal"
        );
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn enterprise_that_is_only_a_google_sign_in_says_so(cx: &mut gpui_kit::TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let agy = engine.add_provider_account("antigravity", "Work").unwrap();
        // An `agy` that offers no `oauth-business`.
        let cli = data.path().join("agy");
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=${line#*\"id\":}; id=${id%%[!0-9]*}
  printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"authMethods":[{"id":"oauth-personal","name":"Google"}]}}\n' "$id"
done
"#;
        std::fs::write(&cli, script).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        engine
            .update_settings(|settings| {
                settings.provider_overrides.push(ProviderOverride {
                    provider_id: perihelion_core::provider_scope("antigravity", Some(&agy.id)),
                    binary_path: Some(cli.display().to_string()),
                    extra_args: Vec::new(),
                });
            })
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(1180.), px(840.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            view.update(app, |this, cx| {
                this.choose_antigravity_method(agy.clone(), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("antigravity-enterprise-note").is_none());
            window.click("antigravity-method-oauth-business", app);
            window.render_frame(app);
            assert!(window.find("antigravity-enterprise-note").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn signing_out_works_straight_after_a_key_is_saved(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let agy = engine.add_provider_account("antigravity", "Work").unwrap();
        // Stands in for `agy`, which neither the status nor the sign-out runs.
        let cli = data.path().join("agy");
        std::fs::write(&cli, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let scope = perihelion_core::provider_scope("antigravity", Some(&agy.id));
        engine
            .update_settings(|settings| {
                settings.provider_overrides.push(ProviderOverride {
                    provider_id: scope.clone(),
                    binary_path: Some(cli.display().to_string()),
                    extra_args: Vec::new(),
                });
            })
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(1180.), px(840.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.auth.insert(
                    "antigravity".into(),
                    AuthProbe {
                        cli: Some(cli.clone()),
                        status: AuthStatus::SignedOut,
                    },
                );
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        for _ in 0..2 {
            cx.update_window(handle.into(), |_, window, app| {
                view.update(app, |this, cx| {
                    let sign_in = AntigravitySignIn {
                        method: "gemini-api-key".into(),
                        project: String::new(),
                        location: String::new(),
                    };
                    let key = Some("fake-key".to_owned());
                    this.save_antigravity_sign_in(agy.clone(), sign_in, key, window, cx)
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, window, app| {
                view.update(app, |this, cx| {
                    let target = this.account_target(&agy).unwrap();
                    this.sign_out(target, window, cx)
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|app| {
                let this = view.read(app);
                assert_eq!(this.notice, None);
                assert_eq!(this.status.as_deref(), Some("Signed out."));
            });
            assert!(engine.instance_env(&scope).unwrap().is_empty());
        }

        // Removing a key is offered only where one is saved.
        let platform = AntigravitySignIn {
            method: "agent-platform".into(),
            project: "proj".into(),
            location: "us-central1".into(),
        };
        for (key, offered) in [(None, false), (Some("fake-key"), true)] {
            engine
                .set_antigravity_sign_in(&agy, platform.clone(), key)
                .unwrap();
            cx.update_window(handle.into(), |_, window, app| {
                view.update(app, |this, cx| {
                    this.choose_antigravity_method(agy.clone(), window, cx)
                });
                window.render_frame(app);
                let button = window.try_find("antigravity-remove-key");
                assert_eq!(button.is_some(), offered);
                window.click("guided-antigravity-cancel", app);
            })
            .unwrap();
        }
    }
}
