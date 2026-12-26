//! Guided account entry points for Codex and Claude Code only. Existing
//! provider cards, including the Antigravity account flow, are kept separate.

use std::sync::Arc;

use super::*;
use crate::settings_view::KeySignIn;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::InputState;
use perihelion_engine::supported_named_provider;

/// The flag that makes `codex login` show a code instead of opening a browser.
pub(super) const DEVICE_AUTH: &str = "--device-auth";
pub(super) const CLAUDE_SETUP_URL: &str = "https://code.claude.com/docs/en/setup";

const SIGNING_IN: &str = "Signing in to Codex…";

impl SettingsView {
    pub(in crate::settings_view) fn auth_running(&self, cx: &Context<Self>) -> bool {
        self.auth_starting.is_some()
            || !self.key_sign_ins.is_empty()
            || self
                .auth_terminal
                .as_ref()
                .is_some_and(|active| active.cancelling || active.view.read(cx).is_alive())
    }

    /// Ends the API-key sign-in of the account `id`, if one runs. The result
    /// closes once its CLI has ended.
    pub(super) fn cancel_key_sign_in(&mut self, id: &str) -> Option<async_channel::Receiver<()>> {
        let sign_in = self.key_sign_ins.get(id)?;
        sign_in.cancel.cancel();
        self.status = None;
        Some(sign_in.ended.clone())
    }

    /// Whether the named accounts of `scope` are blocked by a binary path or
    /// arguments of their own.
    pub(super) fn named_override(&self, scope: &str) -> bool {
        supported_named_provider(perihelion_engine::scope_provider(scope))
            && self.settings.override_of(scope).is_some_and(|o| {
                !o.extra_args.is_empty()
                    || o.binary_path
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty())
            })
    }

    pub(super) fn choose_codex_method(
        &self,
        account: Option<ProviderAccount>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let key = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("sk-…");
            state.set_masked(true, window, cx);
            state
        });
        crate::dialogs::form(window, cx, move |form, _, _| {
            let with_key = owner.clone();
            let key_account = account.clone();
            let typed = key.clone();
            let body =
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child(
                        "Perihelion will start the official Codex sign-in for this account.",
                    ))
                    .children(
                        [
                            (false, "guided-codex-browser", "Sign in with ChatGPT"),
                            (true, "guided-codex-device", "Use a device code"),
                        ]
                        .into_iter()
                        .map(|(device, id, label)| {
                            let selected = owner.clone();
                            let account = account.clone();
                            Button::new(id)
                                .label(label)
                                .when(!device, |button| button.primary())
                                .when(device, |button| button.ghost())
                                .on_click(move |_, window, app| {
                                    window.close_dialog(app);
                                    let _ = selected.update(app, |this, cx| {
                                        this.start_supported_login(
                                            "codex",
                                            account.clone(),
                                            device.then_some(DEVICE_AUTH),
                                            window,
                                            cx,
                                        )
                                    });
                                })
                        }),
                    )
                    .child(div().text_xs().child(
                        "Device codes must be enabled in your ChatGPT account or workspace.",
                    ))
                    .child(div().text_sm().child("Or use an API key"))
                    .child(Input::new(&key).aria_label("OpenAI API key"))
                    .child(
                        div()
                            .text_xs()
                            .child("Codex keeps the key in this account's own folder."),
                    )
                    .child(
                        Button::new("guided-codex-key")
                            .outline()
                            .label("Sign in with API key")
                            .on_click(move |_, window, app| {
                                let value = typed.read(app).value().trim().to_string();
                                if value.is_empty() {
                                    return;
                                }
                                window.close_dialog(app);
                                let _ = with_key.update(app, |this, cx| {
                                    this.sign_in_codex_with_key(key_account.clone(), value, cx)
                                });
                            }),
                    );
            form.title("Connect Codex").child(body).footer(
                Button::new("guided-codex-cancel")
                    .outline()
                    .label("Cancel")
                    .on_click(|_, window, app| window.close_dialog(app)),
            )
        });
    }

    /// Hands the key to `codex login` on its standard input, in the
    /// account's own folder, off the UI thread.
    pub(super) fn sign_in_codex_with_key(
        &mut self,
        account: Option<ProviderAccount>,
        key: String,
        cx: &mut Context<Self>,
    ) {
        if self.auth_running(cx) || self.named_override("codex") {
            self.notice = Some(
                "Finish the current sign-in and reset Codex's overrides before signing in.".into(),
            );
            cx.notify();
            return;
        }
        let Some(cli) = self.known_cli("codex") else {
            self.notice =
                Some("The provider CLI isn’t available. Install it and refresh Settings.".into());
            cx.notify();
            return;
        };
        let account =
            match account.map_or_else(|| self.engine.add_pending_supported_profile("codex"), Ok) {
                Ok(account) => account,
                Err(error) => {
                    self.notice = Some(format!("Couldn't add the account: {error}").into());
                    cx.notify();
                    return;
                }
            };
        self.refresh_agents();
        cx.emit(SettingsEvent::ProvidersChanged);
        let Some(target) = self.account_target(&account) else {
            return;
        };
        let lease = match self.engine.use_provider_profile("codex", &account.id) {
            Ok(lease) => lease,
            Err(error) => {
                self.notice = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };
        self.start_status(SIGNING_IN);
        let cancel = Arc::new(perihelion_acp::Cancel::default());
        let (running, ended) = async_channel::bounded::<()>(1);
        self.key_sign_ins.insert(
            account.id.clone(),
            KeySignIn {
                cancel: cancel.clone(),
                ended,
            },
        );
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let probe = target.clone();
            let cancelled = cancel.clone();
            let result = cx
                .background_spawn(async move {
                    // Dropped last: whoever waits for the end finds the
                    // account free.
                    let _running = running;
                    let _lease = lease;
                    let vars = login_vars(&engine, &target)
                        .map_err(|reason| format!("Couldn't sign in: {reason}."))?;
                    perihelion_acp::codex_api_key_login(
                        &cli,
                        &target.profile(),
                        &vars,
                        &key,
                        &cancel,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.key_sign_ins.remove(&account.id);
                // Cancelled: what it ended with is nobody's answer. It may have
                // signed in just before.
                if cancelled.cancelled() {
                    this.end_status(SIGNING_IN);
                    this.probe_provider(&account.provider_id, cx);
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        this.notice = None;
                        this.status = Some("Sign-in finished.".into());
                        this.probe_target(probe, cx);
                    }
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(error.into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_supported_login(
        &mut self,
        provider: &str,
        account: Option<ProviderAccount>,
        method: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !supported_named_provider(provider) || self.auth_running(cx) {
            self.notice = Some("Finish or cancel the current sign-in first.".into());
            cx.notify();
            return;
        }
        if self.named_override(provider) {
            self.notice = Some(
                "Reset this provider’s executable and argument overrides before signing in.".into(),
            );
            cx.notify();
            return;
        }
        let Some(cli) = self.known_cli(provider) else {
            self.notice =
                Some("The provider CLI isn’t available. Install it and refresh Settings.".into());
            cx.notify();
            return;
        };
        // Claude is asked which account it is before anything is made.
        if provider == "claude-code" && method.is_none() {
            return self.choose_claude_method(account, window, cx);
        }
        let account =
            match account.map_or_else(|| self.engine.add_pending_supported_profile(provider), Ok) {
                Ok(account) => account,
                Err(error) => {
                    self.notice = Some(format!("Couldn't add the account: {error}").into());
                    cx.notify();
                    return;
                }
            };
        self.refresh_agents();
        cx.emit(SettingsEvent::ProvidersChanged);
        let Some(target) = self.account_target(&account) else {
            return;
        };
        let Some(mut command) = login_command(provider, &cli, &target.profile()) else {
            self.notice = Some("No scoped sign-in command is available.".into());
            cx.notify();
            return;
        };
        command.args.extend(method.map(str::to_owned));
        self.open_cli_terminal(target, command, window, cx);
        if method == Some(DEVICE_AUTH) {
            self.show_auth_terminal = true;
        }
        cx.notify();
    }

    fn disconnect_supported_account(
        &mut self,
        account: ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = auth_key(&account.provider_id, Some(&account.id));
        if self.signing_out.contains(&key)
            || self.probing.contains(&key)
            || self.named_override(&perihelion_core::provider_scope(
                &account.provider_id,
                Some(&account.id),
            ))
        {
            return;
        }
        self.confirm_signout = None;
        self.usage.close_if(&key);
        cx.emit(SettingsEvent::AccountStatusChanged(
            super::AccountStatus::Acted(Some(account.provider_id.clone())),
        ));
        let key_sign_in = self.cancel_key_sign_in(&account.id);
        self.auth_starting.take_if(|(starting, _)| *starting == key);
        let engine = self.engine.clone();
        let cli = self.known_cli(&account.provider_id);
        let preferred: Vec<_> = self
            .accounts
            .get(&account.provider_id)
            .into_iter()
            .flatten()
            .filter(|p| {
                p.id != account.id
                    && is_signed_in(
                        self.auth
                            .get(&auth_key(&p.provider_id, Some(&p.id)))
                            .map(|p| &p.status),
                    )
            })
            .map(|p| p.id.clone())
            .collect();
        let finish_key = key.clone();
        self.signing_out.insert(key.clone());
        let task = cx.spawn_in(window, async move |this, cx| {
            // It holds the account until its CLI has ended.
            if let Some(ended) = key_sign_in {
                let _ = ended.recv().await;
            }
            let provider = account.provider_id.clone();
            let id = account.id.clone();
            let dir = engine.provider_account_dir(&account);
            let (result, folder_gone) = cx
                .background_spawn(async move {
                    let result = engine.disconnect_supported_profile(
                        &provider,
                        &id,
                        cli.as_deref(),
                        &preferred,
                    );
                    (result, dir.is_ok_and(|dir| !dir.exists()))
                })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.signout_tasks.remove(&finish_key);
                this.signing_out.remove(&finish_key);
                match result {
                    Ok(signed_out) => {
                        this.auth.remove(&finish_key);
                        this.adopt_instances(cx);
                        this.status = Some(removed_text(&account.label, signed_out).into());
                        this.refresh_agents();
                        cx.emit(SettingsEvent::ProvidersChanged);
                    }
                    Err(error) => {
                        this.notice =
                            Some(removal_failed_text(&account.label, &error, folder_gone).into())
                    }
                }
                cx.notify();
            });
        });
        self.signout_tasks.insert(key, task);
        cx.notify();
    }

    pub(super) fn render_supported_account_row(
        &self,
        account: &ProviderAccount,
        cli: Option<&Path>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = auth_key(&account.provider_id, Some(&account.id));
        let status = self.auth.get(&key).map(|p| &p.status);
        let signed_in = is_signed_in(status);
        let probing = self.probing.contains(&key);
        let signing_out = self.signing_out.contains(&key);
        let overrides = self.named_override(&perihelion_core::provider_scope(
            &account.provider_id,
            Some(&account.id),
        ));
        let using_profile = self
            .engine
            .provider_profile_busy(&account.provider_id, &account.id)
            .unwrap_or(true);
        let confirming = self.confirm_signout.as_deref() == Some(key.as_str());
        let can_sign_out =
            cli.is_some() && !using_profile && !overrides && !probing && !signing_out;
        let badge = if signing_out {
            "Signing out…"
        } else if overrides {
            "Reset the provider overrides to use this account"
        } else if probing {
            "Checking…"
        } else if using_profile {
            "Account in use"
        } else if signed_in {
            "Signed in"
        } else {
            "Sign-in incomplete"
        };
        let mut row = h_flex()
            .pl_7()
            .pr_3p5()
            .py_2()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(Icon::new(IconName::User).xsmall().text_color(look.muted))
            .child(
                div().min_w(px(100.)).flex_1().text_sm().truncate().child(
                    self.settings
                        .name_of(&perihelion_core::provider_scope(
                            &account.provider_id,
                            Some(&account.id),
                        ))
                        .unwrap_or(&account.label)
                        .to_owned(),
                ),
            );
        if confirming {
            let account = account.clone();
            return row
                .child(
                    div()
                        .text_xs()
                        .child("Remove this named profile? Existing chats stay."),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "supported-confirm-signout-{key}"
                    )))
                    .danger()
                    .small()
                    .label("Sign out")
                    .disabled(!can_sign_out)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.disconnect_supported_account(account.clone(), window, cx)
                    })),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "supported-cancel-signout-{key}"
                    )))
                    .ghost()
                    .small()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_signout = None;
                        cx.notify();
                    })),
                )
                .into_any_element();
        }
        row = row.child(div().text_xs().text_color(look.muted).child(badge));
        if !signed_in && cli.is_some() && !probing && !signing_out {
            let do_sign_in = account.clone();
            row = row.child(
                Button::new(SharedString::from(format!("supported-finish-{key}")))
                    .primary()
                    .small()
                    .label("Finish sign-in")
                    .disabled(overrides || self.auth_running(cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if do_sign_in.provider_id == "codex" {
                            this.choose_codex_method(Some(do_sign_in.clone()), window, cx);
                        } else {
                            this.start_supported_login(
                                &do_sign_in.provider_id,
                                Some(do_sign_in.clone()),
                                None,
                                window,
                                cx,
                            );
                        }
                    })),
            );
        }
        let live_key = key.clone();
        row.child(
            Button::new(SharedString::from(format!("supported-signout-{key}")))
                .outline()
                .small()
                .label(if signed_in { "Sign out" } else { "Discard" })
                .disabled(!can_sign_out)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_signout = Some(live_key.clone());
                    cx.notify();
                })),
        )
        .into_any_element()
    }
}

/// What is said once an account is removed.
fn removed_text(label: &str, signed_out: bool) -> String {
    if signed_out {
        format!("Signed out of {label}. Existing chats are unchanged.")
    } else {
        format!(
            "Removed {label}. Its folder was already gone, so sign-out was skipped: its login \
             may still be in the Keychain."
        )
    }
}

/// What is said when the removal failed, before or after the folder went.
fn removal_failed_text(label: &str, error: &dyn std::fmt::Display, folder_gone: bool) -> String {
    if folder_gone {
        format!(
            "Couldn't finish removing {label}: {error}. Its folder is deleted already, so remove \
             it again to finish."
        )
    } else {
        format!("Couldn't sign out of {label}: {error}. The profile was kept.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_says_only_what_happened() {
        assert!(removed_text("Work", true).starts_with("Signed out of Work."));
        assert!(!removed_text("Work", false).contains("Signed out"));
        assert!(removal_failed_text("Work", &"no", false).ends_with("The profile was kept."));
        assert!(!removal_failed_text("Work", &"no", true).contains("kept"));
    }
}
