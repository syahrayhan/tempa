//! Settings → Providers → Add provider: T3 Code's steps. An agent that keeps
//! accounts gets a named one, which ends in its sign-in; a local command is
//! added as typed.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{Entity, Subscription};
use perihelion_engine::supported_named_provider;

use super::supported_accounts::{CLAUDE_SETUP_URL, DEVICE_AUTH};
use super::*;
use crate::settings_view::labeled_field;

/// The agents offered, T3 Code's featured ones first.
const CARDS: [&str; 8] = [
    "codex",
    "claude-code",
    "cursor",
    "opencode",
    "antigravity",
    "pi",
    "gemini",
    "kiro",
];
/// How many show before "Show more".
const FEATURED: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Provider,
    Identity,
    SignIn,
}

/// What the open dialog holds.
pub(in crate::settings_view) struct Wizard {
    step: Step,
    picked: Option<&'static str>,
    /// A local command instead of a listed agent.
    manual: bool,
    more: bool,
    /// The account made for this run.
    account: Option<ProviderAccount>,
    problem: Option<SharedString>,
    name: Entity<InputState>,
    key: Entity<InputState>,
    /// Set once the dialog closes, for what it started and does not await.
    pub(super) cancelled: Rc<Cell<bool>>,
    _enter: [Subscription; 3],
}

impl SettingsView {
    /// Opens the dialog on its first step. `more` shows the registry and
    /// `manual` the local command.
    pub(in crate::settings_view) fn open_wizard(
        &mut self,
        more: bool,
        manual: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. Work"));
        let key = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("sk-…");
            state.set_masked(true, window, cx);
            state
        });
        let _enter = [&name, &self.new_program, &self.new_label].map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.wizard_next(window, cx);
                }
            })
        });
        self.wizard = Some(Wizard {
            step: Step::Provider,
            picked: None,
            manual,
            more,
            account: None,
            problem: None,
            name,
            key,
            cancelled: Default::default(),
            _enter,
        });
        // The dialog shows the page's notice; an older one is not about this.
        self.notice = None;
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let content = owner
                .update(cx, |this, cx| this.render_wizard(window, cx))
                .ok()
                .flatten();
            let closing = owner.clone();
            let dialog = dialog
                .title("Add provider")
                .w(px(560.))
                .on_close(move |_, _, cx| {
                    let _ = closing.update(cx, |this, cx| this.close_wizard(cx));
                });
            match content {
                Some((body, footer)) => dialog.child(body).footer(footer),
                None => dialog,
            }
        });
        cx.notify();
    }

    /// Forgets the dialog. A sign-in it started stops with it; the account
    /// stays, signed out.
    pub(in crate::settings_view) fn close_wizard(&mut self, cx: &mut Context<Self>) {
        let Some(wizard) = self.wizard.take() else {
            return;
        };
        wizard.cancelled.set(true);
        if let Some(account) = &wizard.account {
            let key = auth_key(&account.provider_id, Some(&account.id));
            if self
                .auth_terminal_target
                .as_ref()
                .is_some_and(|t| t.key() == key)
            {
                self.cancel_auth_terminal(cx);
            }
            self.auth_starting.take_if(|(starting, _)| *starting == key);
            self.cancel_key_sign_in(&account.id);
        }
        cx.notify();
    }

    /// Whether the dialog shows the sign-in terminal, so the page must not.
    pub(super) fn wizard_signs_in(&self) -> bool {
        self.wizard.as_ref().is_some_and(|w| w.step == Step::SignIn)
    }

    pub(super) fn finish_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_wizard(cx);
        window.close_dialog(cx);
    }

    fn wizard_go(&mut self, step: Step, cx: &mut Context<Self>) {
        if let Some(wizard) = &mut self.wizard {
            wizard.step = step;
            wizard.problem = None;
            cx.notify();
        }
    }

    fn wizard_problem(&mut self, problem: impl Into<SharedString>, cx: &mut Context<Self>) {
        if let Some(wizard) = &mut self.wizard {
            wizard.problem = Some(problem.into());
            cx.notify();
        }
    }

    /// Why the picked agent can't be added now.
    fn blocked(&self, provider: &str) -> Option<&'static str> {
        if self.known_cli(provider).is_none() {
            Some("CLI not detected on PATH.")
        } else if self.named_override(provider) {
            Some("Reset the provider’s executable and argument overrides first.")
        } else {
            None
        }
    }

    fn wizard_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wizard) = &self.wizard else {
            return;
        };
        let (step, manual, picked) = (wizard.step, wizard.manual, wizard.picked);
        match (step, manual, picked) {
            (Step::Provider, true, _) => {
                if read_text(&self.new_program, cx).is_empty() {
                    self.wizard_problem("Executable is required.", cx);
                } else {
                    self.wizard_go(Step::Identity, cx);
                }
            }
            (Step::Provider, false, Some(provider)) => match self.blocked(provider) {
                Some(why) => self.wizard_problem(why, cx),
                None => self.wizard_go(Step::Identity, cx),
            },
            (Step::Provider, false, None) => self.wizard_problem("Select a provider.", cx),
            (Step::Identity, true, _) => {
                if read_text(&self.new_label, cx).is_empty() {
                    self.wizard_problem("Enter a name.", cx);
                } else {
                    self.add_custom_provider(window, cx);
                }
            }
            (Step::Identity, false, Some("codex")) => self.wizard_go(Step::SignIn, cx),
            (Step::Identity, false, Some(provider)) => {
                self.create_and_sign_in(provider, window, cx)
            }
            _ => {}
        }
    }

    /// The account the dialog signs in to, under the typed name.
    fn wizard_account(
        &mut self,
        provider: &str,
        cx: &mut Context<Self>,
    ) -> Option<ProviderAccount> {
        if self.auth_running(cx) {
            self.wizard_problem("Finish or cancel the current sign-in first.", cx);
            return None;
        }
        if let Some(why) = self.blocked(provider) {
            self.wizard_problem(why, cx);
            return None;
        }
        let name = read_text(&self.wizard.as_ref()?.name, cx);
        let made = if supported_named_provider(provider) {
            self.engine
                .add_pending_supported_profile(provider)
                .and_then(|account| {
                    if !name.is_empty() {
                        self.engine
                            .rename_provider_account(provider, &account.id, &name)?;
                    }
                    Ok(ProviderAccount {
                        label: if name.is_empty() {
                            account.label.clone()
                        } else {
                            name.clone()
                        },
                        ..account
                    })
                })
        } else {
            self.engine.add_provider_account(provider, &name)
        };
        match made {
            Ok(account) => {
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
                if let Some(wizard) = &mut self.wizard {
                    wizard.account = Some(account.clone());
                    wizard.step = Step::SignIn;
                    wizard.problem = None;
                }
                Some(account)
            }
            Err(error) => {
                self.wizard_problem(format!("Could not add provider instance: {error}"), cx);
                None
            }
        }
    }

    fn create_and_sign_in(
        &mut self,
        provider: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.wizard_account(provider, cx) else {
            return;
        };
        if supported_named_provider(provider) {
            self.start_supported_login(provider, Some(account), None, window, cx);
        } else {
            self.wizard_sign_in(&account, window, cx);
        }
        cx.notify();
    }

    /// Opens the CLI's sign-in, when it has one.
    fn wizard_sign_in(
        &mut self,
        account: &ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if supported_named_provider(&account.provider_id) {
            let account = account.clone();
            let provider = account.provider_id.clone();
            return self.start_supported_login(&provider, Some(account), None, window, cx);
        }
        let (Some(target), Some(cli)) = (
            self.account_target(account),
            self.known_cli(&account.provider_id),
        ) else {
            return;
        };
        if login_command(&target.provider, &cli, &target.profile()).is_none() {
            return;
        }
        self.auth.insert(
            target.key(),
            AuthProbe {
                cli: Some(cli.clone()),
                status: AuthStatus::SignedOut,
            },
        );
        self.sign_in(target, &cli, window, cx);
    }

    /// Codex asks how to sign in before its account is made.
    fn wizard_codex(
        &mut self,
        device: bool,
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.wizard_account("codex", cx) else {
            return;
        };
        match key {
            Some(key) => self.sign_in_codex_with_key(Some(account), key, cx),
            None => {
                let method = device.then_some(DEVICE_AUTH);
                self.start_supported_login("codex", Some(account), method, window, cx)
            }
        }
    }

    fn render_wizard(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, AnyElement)> {
        let wizard = self.wizard.as_ref()?;
        let look = self.look(cx);
        let (step, manual, picked) = (wizard.step, wizard.manual, wizard.picked);
        let account = wizard.account.clone();
        let problem = wizard.problem.clone();
        let body = match step {
            Step::Provider => self.wizard_providers(&look, cx),
            Step::Identity => self.wizard_identity(&look, cx),
            Step::SignIn => self.wizard_sign_in_step(&look, cx),
        };

        let steps: &[(Step, &str)] = if manual {
            &[(Step::Provider, "Provider"), (Step::Identity, "Identity")]
        } else {
            &[
                (Step::Provider, "Provider"),
                (Step::Identity, "Identity"),
                (Step::SignIn, "Sign in"),
            ]
        };
        let at = steps.iter().position(|(s, _)| *s == step).unwrap_or(0);
        let progress =
            h_flex()
                .gap_2()
                .children(steps.iter().enumerate().map(|(ix, &(to, title))| {
                    // A made account is not undone by going back.
                    let open = ix < at && account.is_none();
                    Button::new(SharedString::from(format!("wizard-step-{ix}")))
                        .ghost()
                        .small()
                        .accessibility_label(format!("{title}, step {}", ix + 1))
                        .when(ix < at, |b| b.icon(IconName::Check))
                        .label(title)
                        .toggled(ix == at)
                        .disabled(ix != at && !open)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if open {
                                this.wizard_go(to, cx);
                            }
                        }))
                }));

        let body = v_flex()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Add an account or configure a provider on this device."),
            )
            .child(progress)
            .child(body)
            .when_some(problem.or_else(|| self.notice.clone()), |body, problem| {
                body.child(
                    div()
                        .text_xs()
                        .text_color(theme::palette(cx).warning)
                        .child(problem),
                )
            })
            .into_any_element();

        let cancel = |id: &'static str, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .label("Cancel")
                .on_click(cx.listener(|this, _, window, cx| this.finish_wizard(window, cx)))
        };
        let back = |id: &'static str, to: Step, cx: &mut Context<Self>| {
            Button::new(id)
                .outline()
                .label("Back")
                .on_click(cx.listener(move |this, _, _, cx| this.wizard_go(to, cx)))
        };
        let next = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            Button::new(id)
                .primary()
                .label(label)
                .on_click(cx.listener(|this, _, window, cx| this.wizard_next(window, cx)))
        };
        let footer = h_flex().gap_2().justify_end().py_3();
        let footer = match step {
            Step::Provider => footer
                .child(cancel("guided-provider-cancel", cx))
                .when(!manual && picked == Some("codex"), |footer| {
                    footer.child(
                        Button::new("wizard-sign-in-codex")
                            .outline()
                            .label("Sign in to Codex")
                            .disabled(self.blocked("codex").is_some())
                            .on_click(
                                cx.listener(|this, _, _, cx| this.wizard_go(Step::SignIn, cx)),
                            ),
                    )
                })
                .child(next("wizard-next", "Next", cx)),
            Step::Identity => {
                footer
                    .child(back("wizard-back", Step::Provider, cx))
                    .child(if manual {
                        next("add-custom-provider", "Add instance", cx)
                            .disabled(self.adding_provider.is_some())
                    } else {
                        next("wizard-next", "Continue to sign-in", cx)
                    })
            }
            Step::SignIn => match account {
                None => footer
                    .child(back("guided-codex-back", Step::Provider, cx))
                    .child(cancel("guided-codex-cancel", cx)),
                Some(account) => {
                    let key = auth_key(&account.provider_id, Some(&account.id));
                    let done = is_signed_in(self.auth.get(&key).map(|p| &p.status));
                    footer.child(
                        Button::new("wizard-done")
                            .primary()
                            .label(if done { "Done" } else { "Skip for now" })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.finish_wizard(window, cx)),
                            ),
                    )
                }
            },
        };
        Some((body, footer.into_any_element()))
    }

    fn wizard_providers(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(wizard) = self.wizard.as_ref() else {
            return div().into_any_element();
        };
        let (picked, manual, more) = (wizard.picked, wizard.manual, wizard.more);
        let presets = perihelion_acp::presets();
        let shown = if more { CARDS.len() } else { FEATURED };
        let cards = h_flex()
            .flex_wrap()
            .gap_2()
            .children(CARDS[..shown].iter().filter_map(|&id| {
                let preset = presets.iter().find(|p| p.id == id)?;
                let mut label = preset.label.clone();
                if id == "kiro" {
                    label.push_str(" · Early Access");
                }
                let missing = self.known_cli(id).is_none();
                let spoken = if missing {
                    format!("{label} · CLI not found")
                } else {
                    label.clone()
                };
                let selected = !manual && picked == Some(id);
                Some(
                    Button::new(SharedString::from(format!("guided-provider-{id}")))
                        .outline()
                        .w(px(250.))
                        .justify_start()
                        .accessibility_label(spoken)
                        .toggled(selected)
                        .when(selected, |b| b.bg(look.active))
                        .child(crate::workspace::provider_mark(id, 16., look.muted))
                        .child(div().text_sm().truncate().child(label))
                        .when(missing, |card| {
                            card.child(div().text_xs().text_color(look.muted).child("Not found"))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(wizard) = &mut this.wizard {
                                wizard.picked = Some(id);
                                wizard.manual = false;
                                wizard.problem = None;
                                cx.notify();
                            }
                        })),
                )
            }));
        let setup = picked
            .filter(|id| !manual && self.known_cli(id).is_none())
            .and_then(|id| match id {
                "codex" => Some(CODEX_SETUP_URL),
                "claude-code" => Some(CLAUDE_SETUP_URL),
                _ => None,
            });
        let toggle =
            |id: &'static str, label: &'static str| Button::new(id).ghost().small().label(label);
        v_flex()
            .gap_3()
            .child(cards)
            .when_some(setup, |body, url| {
                body.child(
                    h_flex().child(
                        toggle("guided-setup", "Setup guide")
                            .on_click(move |_, _, app| app.open_url(url)),
                    ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        toggle("wizard-more", if more { "Show less" } else { "Show more" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(wizard) = &mut this.wizard {
                                    wizard.more = !wizard.more;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        toggle("wizard-manual", "Configure manually").on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(wizard) = &mut this.wizard {
                                    wizard.manual = !wizard.manual;
                                    wizard.problem = None;
                                    cx.notify();
                                }
                            },
                        )),
                    ),
            )
            .when(manual, |body| body.child(self.wizard_command(look)))
            .when(more, |body| {
                body.child(
                    div()
                        .pt_2()
                        .border_t_1()
                        .border_color(look.border)
                        .text_xs()
                        .text_color(look.muted)
                        .child("Or choose from ACP Registry"),
                )
                .child(self.render_registry_section(look, cx))
            })
            .into_any_element()
    }

    /// The fields of a local command.
    fn wizard_command(&self, look: &Look) -> AnyElement {
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Run an installed ACP executable on this device."),
            )
            .child(labeled_field(look, "Executable", &self.new_program))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child("Arguments, one per line (optional)"),
                    )
                    .child(Textarea::new(&self.new_args).aria_label("Arguments, one per line")),
            )
            .child(labeled_field(
                look,
                "Default model (optional)",
                &self.new_model,
            ))
            .into_any_element()
    }

    fn wizard_identity(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(wizard) = self.wizard.as_ref() else {
            return div().into_any_element();
        };
        let field = if wizard.manual {
            &self.new_label
        } else {
            &wizard.name
        };
        let _ = cx;
        v_flex()
            .gap_1()
            .child(labeled_field(look, "Label", field))
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Shown in the provider list."),
            )
            .into_any_element()
    }

    fn wizard_sign_in_step(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(wizard) = self.wizard.as_ref() else {
            return div().into_any_element();
        };
        let Some(account) = wizard.account.clone() else {
            return self.wizard_codex_methods(wizard.key.clone(), look, cx);
        };
        let key = auth_key(&account.provider_id, Some(&account.id));
        let status = self.auth.get(&key).map(|p| &p.status);
        let signed_in = is_signed_in(status);
        let state = match status.and_then(extract_email) {
            _ if self.probing.contains(&key) => "Checking provider status".to_owned(),
            Some(email) if signed_in => format!("Authenticated as {email}"),
            _ if signed_in => "Authenticated".to_owned(),
            _ => "Not authenticated".to_owned(),
        };
        let shown = self
            .auth_terminal_target
            .as_ref()
            .is_some_and(|t| t.key() == key);
        let terminal = shown
            .then(|| self.render_active_auth_terminal(look, cx))
            .flatten();
        let can_sign_in = self.account_target(&account).is_some_and(|target| {
            self.known_cli(&account.provider_id).is_some_and(|cli| {
                login_command(&target.provider, &cli, &target.profile()).is_some()
            })
        });
        let idle = terminal.is_none() && !signed_in && !self.probing.contains(&key);
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(div().text_sm().font_medium().child("Account"))
                    .child(div().text_xs().text_color(look.muted).child(state)),
            )
            .children(terminal)
            .when(idle && can_sign_in, |body| {
                body.child(
                    h_flex().child(
                        Button::new("wizard-sign-in")
                            .outline()
                            .small()
                            .label("Sign in")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.wizard_sign_in(&account, window, cx)
                            })),
                    ),
                )
            })
            .when(!can_sign_in && !signed_in, |body| {
                body.child(div().text_xs().text_color(look.muted).child(
                    "No in-app sign-in advertised. Follow the provider's docs to finish setup.",
                ))
            })
            .into_any_element()
    }

    fn wizard_codex_methods(
        &self,
        key: Entity<InputState>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let method = |id: &'static str, device: bool, label: &'static str| {
            Button::new(id)
                .label(label)
                .when(!device, |button| button.primary())
                .when(device, |button| button.ghost())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.wizard_codex(device, None, window, cx)
                }))
        };
        let typed = key.clone();
        let muted = look.muted;
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .child("Perihelion will start the official Codex sign-in for this account."),
            )
            .child(method(
                "guided-codex-browser",
                false,
                "Sign in with ChatGPT",
            ))
            .child(method("guided-codex-device", true, "Use a device code"))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Device codes must be enabled in your ChatGPT account or workspace."),
            )
            .child(div().text_sm().child("Or use an API key"))
            .child(Input::new(&key).aria_label("OpenAI API key"))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Codex keeps the key in this account's own folder."),
            )
            .child(
                Button::new("guided-codex-key")
                    .outline()
                    .label("Sign in with API key")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let value = typed.read(cx).value().trim().to_string();
                        if !value.is_empty() {
                            this.wizard_codex(false, Some(value), window, cx);
                        }
                    })),
            )
            .into_any_element()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    use super::*;

    #[gpui_kit::test]
    fn closing_in_the_sign_in_step_leaves_a_named_account_signed_out(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let cli = data.path().join("cli");
        std::fs::write(&cli, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
        engine
            .set_provider_override("opencode", Some(cli.display().to_string()), Vec::new())
            .unwrap();
        // Its terminal row is off; an account can still be added to it.
        engine.set_instance_enabled("opencode", false).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1280.), px(800.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = crate::settings_view::SettingsTab::Providers;
                this.agents = this.engine.agents();
                this.agents.retain(|agent| agent.id == "opencode");
                this.probe_provider("opencode", cx);
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let step = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(frame.into(), |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(cx, "add-provider-header");
        step(cx, "guided-provider-opencode");
        step(cx, "wizard-next");
        cx.update_window(frame.into(), |_, window, app| {
            let name = view.read(app).wizard.as_ref().unwrap().name.clone();
            name.update(app, |input, cx| input.set_value("Work", window, cx));
        })
        .unwrap();
        step(cx, "wizard-next");
        let account = engine.provider_accounts("opencode").unwrap().remove(0);
        assert_eq!(account.label, "Work");
        cx.update(|app| {
            let this = view.read(app);
            let target = this.auth_terminal_target.as_ref().unwrap();
            assert_eq!(target.key(), auth_key("opencode", Some(&account.id)));
        });

        step(cx, "close");
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.update(|app| view.read(app).auth_terminal.is_none()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        cx.update(|app| {
            let this = view.read(app);
            assert!(this.wizard.is_none());
            assert!(this.auth_terminal.is_none(), "no process is left");
        });
        assert_eq!(engine.provider_accounts("opencode").unwrap().len(), 1);
    }

    fn opened(
        engine: &perihelion_engine::Engine,
        cx: &mut TestAppContext,
    ) -> (gpui_kit::Entity<SettingsView>, gpui_kit::AnyWindowHandle) {
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1280.), px(800.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = crate::settings_view::SettingsTab::Providers;
                this.refresh_agents();
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        (view.unwrap(), frame.into())
    }

    fn until(cx: &mut TestAppContext, what: &str, done: impl Fn(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{what}");
    }

    #[test]
    fn a_sign_in_for_an_account_has_its_own_variables_but_no_other_login() {
        let data = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
        let account = engine.add_provider_account("claude-code", "Work").unwrap();
        let scope = perihelion_core::provider_scope("claude-code", Some(&account.id));
        let var = |name: &str| perihelion_engine::EnvVar {
            name: name.into(),
            value: "set".into(),
            ..Default::default()
        };
        let rows = [
            "HTTPS_PROXY",
            "CLAUDE_CONFIG_DIR",
            "ANTHROPIC_API_KEY",
            "HOME",
        ];
        engine
            .set_provider_env(&scope, rows.map(var).to_vec())
            .unwrap();
        let target = super::super::AuthTarget {
            provider: "claude-code".into(),
            dir: engine.provider_account_dir(&account).ok(),
            account: Some(account),
        };
        assert_eq!(
            super::super::login_vars(&engine, &target).unwrap(),
            [("HTTPS_PROXY".to_owned(), "set".to_owned())]
        );
    }

    /// An engine with a Codex account, its page, and a `codex` that leaves a
    /// mark when a key sign-in starts it.
    #[cfg(unix)]
    fn key_sign_in(
        data: &std::path::Path,
        cx: &mut TestAppContext,
    ) -> (
        perihelion_engine::Engine,
        perihelion_engine::ProviderAccount,
        gpui_kit::Entity<SettingsView>,
        gpui_kit::AnyWindowHandle,
    ) {
        let cli = data.join("cli");
        std::fs::write(
            &cli,
            format!(
                "#!/bin/sh\ncase \"$*\" in *with-api-key*) : > '{}';; esac\n",
                data.join("ran").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let engine = perihelion_engine::Engine::in_memory(data).unwrap();
        let account = engine.add_provider_account("codex", "Work").unwrap();
        let (view, frame) = opened(&engine, cx);
        cx.update(|app| {
            view.update(app, |this, _| {
                this.auth.insert(
                    "codex".into(),
                    super::super::AuthProbe {
                        cli: Some(cli),
                        status: super::super::AuthStatus::SignedOut,
                    },
                );
            });
        });
        (engine, account, view, frame)
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn removing_an_account_ends_its_api_key_sign_in(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let (engine, account, view, frame) = key_sign_in(data.path(), cx);
        cx.update_window(frame, |_, window, app| {
            view.update(app, |this, cx| {
                this.sign_in_codex_with_key(Some(account.clone()), "sk-test".into(), cx);
                assert!(this.auth_running(cx), "the sign-in counts as running");
                this.remove_account(account.clone(), window, cx);
            });
        })
        .unwrap();
        until(cx, "the account was not removed", |_| {
            engine.provider_accounts("codex").unwrap().is_empty()
        });
        cx.update(|app| {
            let this = view.read(app);
            assert!(this.key_sign_ins.is_empty());
            assert_eq!(this.notice, None);
        });
        assert!(!data.path().join("ran").exists(), "the CLI was started");
    }

    #[gpui_kit::test]
    fn closing_the_dialog_while_a_manual_provider_is_added_adds_nothing(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
        let (view, frame) = opened(&engine, cx);
        cx.update_window(frame, |_, window, app| {
            view.update(app, |this, cx| {
                this.open_wizard(true, true, window, cx);
                for (input, text) in [(&this.new_label, "Mine"), (&this.new_program, "mock-acp")] {
                    input.update(cx, |state, cx| state.set_value(text, window, cx));
                }
                this.add_custom_provider(window, cx);
                this.close_wizard(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(engine.custom_providers().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn closing_the_dialog_cancels_an_api_key_sign_in(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let (engine, account, view, frame) = key_sign_in(data.path(), cx);
        cx.update_window(frame, |_, window, app| {
            view.update(app, |this, cx| {
                this.open_wizard(false, false, window, cx);
                this.wizard.as_mut().unwrap().account = Some(account.clone());
                this.sign_in_codex_with_key(Some(account.clone()), "sk-test".into(), cx);
                this.close_wizard(cx);
            });
        })
        .unwrap();
        until(cx, "the sign-in is still counted", |cx| {
            cx.update(|app| view.read(app).key_sign_ins.is_empty())
        });
        cx.update(|app| {
            let this = view.read(app);
            assert_eq!(this.notice, None);
            assert_eq!(this.status, None);
        });
        assert!(!data.path().join("ran").exists(), "the CLI was started");
        assert_eq!(engine.provider_accounts("codex").unwrap().len(), 1);
    }
}
