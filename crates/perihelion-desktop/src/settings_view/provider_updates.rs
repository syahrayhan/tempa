//! An agent row's CLI version, and the buttons that update it. Independent of
//! account and adapter discovery.
use super::managed_note;
use super::{Look, SettingsTab, SettingsView, setting_row};
use crate::motion::Button;
use crate::updates::{Run, VENDORS, provider_id, unused};
use gpui_kit::component::{
    Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, div, px,
};
use perihelion_acp::provider_release::{ReleaseCheck, Vendor};

impl SettingsView {
    /// Whether this row is a vendor CLI Perihelion found itself: a custom agent or
    /// an overridden program is never checked or updated.
    fn release_shown(&self, id: &str) -> bool {
        !self.sign_in_only
            && self.binary_override(id).is_none()
            && !self.custom_providers.iter().any(|p| p.id == id)
            && !Vendor::from_id(id).is_some_and(|v| {
                let accounts = self.accounts.get(id).map_or(&[][..], Vec::as_slice);
                unused(&self.settings, v, accounts)
            })
            && self.auth.get(id).is_some_and(|probe| probe.cli.is_some())
    }
    /// What the last release check found for the CLI in use now.
    pub(super) fn release(&self, id: &str) -> Option<&ReleaseCheck> {
        self.releases
            .get(&Vendor::from_id(id)?)
            .filter(|_| self.release_shown(id))
    }
    pub(super) fn maybe_check_release(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.tab == SettingsTab::Providers && self.settings.check_provider_releases {
            self.check_release(id, false, cx);
        }
    }
    fn check_release(&mut self, id: &str, manual: bool, cx: &mut Context<Self>) {
        if let Some(vendor) = Vendor::from_id(id).filter(|_| self.release_shown(id)) {
            self.updates
                .update(cx, |updates, cx| updates.check(vendor, manual, cx));
        }
    }
    pub(super) fn auto_release_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let enabled = self.settings.check_provider_releases;
        let locked = self.locked_by(&["check_provider_releases"]);
        let button = Button::new("provider-auto-release-check")
            .small()
            .ghost()
            .label(if enabled {
                "Auto-check: on"
            } else {
                "Auto-check: off"
            })
            .accessibility_label("Check for provider updates")
            .tooltip("Checks the newest releases of the installed agent CLIs.")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set(cx, |s| s.check_provider_releases = !enabled);
                if this.settings.check_provider_releases {
                    for vendor in VENDORS {
                        this.check_release(provider_id(vendor), false, cx);
                    }
                }
            }))
            .disabled(locked.is_some());
        managed_note(locked, button)
    }
    pub(super) fn release_controls(
        &self,
        id: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let vendor = Vendor::from_id(id)?;
        if self.sign_in_only || self.custom_providers.iter().any(|p| p.id == id) {
            return None;
        }
        let overridden = self.binary_override(id).is_some();
        if !overridden && !self.release_shown(id) {
            return None;
        }
        let agent = self.updates.read(cx).agent(vendor).filter(|_| !overridden);
        let check = agent.and_then(|a| a.check.as_ref()).map(|(_, c)| c.clone());
        let run = agent.map(|a| a.run.clone()).unwrap_or_default();
        let checking = agent.is_some_and(|a| a.checking());
        let updatable = agent.is_some_and(|a| a.updatable());
        let behind = agent.is_some_and(|a| a.behind());
        let busy = matches!(run, Run::Queued | Run::Running(_));
        let label = if overridden {
            "Custom executable: check its version with its distributor.".to_string()
        } else if checking {
            "Checking CLI version and vendor release…".to_string()
        } else if let Some(check) = &check {
            check.label(vendor)
        } else {
            "Vendor CLI update status not checked".to_string()
        };
        let progress = match &run {
            Run::Queued => Some("Waiting for another update to finish…".to_string()),
            Run::Running(line) if line.is_empty() => Some("Updating…".to_string()),
            Run::Running(line) => Some(format!("Updating… {line}")),
            Run::Updated => Some("Updated. New chats use the new version.".to_string()),
            _ => None,
        };
        let button = |action: &str, text: &'static str| {
            Button::new(SharedString::from(format!("{action}-{id}")))
                .small()
                .outline()
                .label(text)
        };
        let mut actions = h_flex().gap_2().items_center().flex_wrap();
        if !overridden && !busy {
            actions = actions.child(
                button("check-release", "Check for update")
                    .disabled(checking)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.check_release(provider_id(vendor), true, cx)
                    })),
            );
        }
        if updatable {
            let text = if matches!(run, Run::Failed(_)) {
                "Retry"
            } else {
                "Update now"
            };
            let command = check.as_ref().and_then(|c| c.command.clone());
            actions = actions.child(
                button("update-agent", text)
                    .tooltip(format!("Runs: {}", command.unwrap_or_default()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.updates
                            .update(cx, |updates, cx| updates.update(vendor, false, cx))
                    })),
            );
        }
        if busy {
            actions = actions.child(button("cancel-update", "Cancel").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.updates
                        .update(cx, |updates, cx| updates.cancel(vendor, cx))
                },
            )));
        }
        if let Some(command) = check.filter(|_| behind).and_then(|c| c.command) {
            actions = actions.child(
                button("copy-upgrade", "Copy command")
                    .tooltip(command.clone())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(command.clone()))
                    }),
            );
        }
        actions = actions.child(
            Button::new(SharedString::from(format!("release-guide-{id}")))
                .small()
                .ghost()
                .label("Upgrade guide")
                .on_click(move |_, _, cx| cx.open_url(vendor.guide())),
        );
        let failure = match run {
            Run::Failed(failure) => Some(failure),
            _ => None,
        };
        Some(
            v_flex()
                .px_4()
                .pb_3()
                .gap_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_xs()
                        .text_color(if behind { look.accent } else { look.muted })
                        .child(label),
                )
                .children(progress.map(|p| div().text_xs().text_color(look.muted).child(p)))
                .children(failure.map(|failure| {
                    // The end of the output names the cause.
                    let tail: Vec<&str> = failure.output.lines().rev().take(8).collect();
                    let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
                    v_flex()
                        .gap_1()
                        .text_xs()
                        .child(div().text_color(look.accent).child(failure.message))
                        .children(
                            (!tail.is_empty()).then(|| div().text_color(look.muted).child(tail)),
                        )
                }))
                .child(actions)
                .into_any_element(),
        )
    }
    pub(super) fn agent_update_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let automatic = self.toggle(
            "auto-update-providers",
            "Automatically update provider CLIs",
            self.settings.auto_update_providers,
            |s, on| s.auto_update_providers = on,
            cx,
        );
        vec![
            setting_row(
                look,
                "Update all providers",
                Some("Running chats keep the version they started with.".into()),
                self.update_all_button(cx),
            ),
            setting_row(
                look,
                "Automatically update provider CLIs",
                Some(
                    "Install newer provider CLIs a day after their release, when no agent is \
                     working or waiting for you. Needs provider update checks; pinned or manually installed CLIs \
                     are left alone."
                        .into(),
                ),
                automatic,
            ),
            self.health_interval_row(look, cx),
        ]
    }
    /// "Update all", ready while some agent can be updated.
    fn update_all_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let accounts: Vec<_> = self.accounts.values().flatten().cloned().collect();
        let any = self
            .updates
            .read(cx)
            .pending(&self.settings, &accounts)
            .iter()
            .any(|(_, agent)| agent.updatable());
        Button::new("update-all-agents")
            .small()
            .outline()
            .label("Update all")
            .disabled(!any)
            .on_click(cx.listener(|this, _, _, cx| {
                this.updates
                    .update(cx, |updates, cx| updates.update_all(cx))
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::tests::release;
    use std::sync::Arc;
    #[gpui_kit::test]
    fn provider_row_shows_checked_upgrade_and_never_executes_it(cx: &mut gpui_kit::TestAppContext) {
        use super::super::AuthProbe;
        use gpui_kit::{AppContext as _, base::Root, size, test::TestWindowExt as _};
        use perihelion_engine::{Engine, ProviderOverride};
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let cli = data.path().join("does-not-exist");
        let mut entity = None;
        cx.update(gpui_kit::init);
        let handle = cx.open_window(size(px(1100.), px(850.)), |window, app| {
            let view = app.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine, None, window, cx);
                view.tab = SettingsTab::Providers;
                view.agents = view
                    .engine
                    .agents()
                    .into_iter()
                    .filter(|a| a.id == "codex")
                    .collect();
                view.agents[0].available = true;
                view.auth.insert(
                    "codex".into(),
                    AuthProbe {
                        cli: Some(cli.clone()),
                        status: perihelion_acp::AuthStatus::SignedOut,
                    },
                );
                view.settings.check_provider_releases = false;
                view.updates.update(cx, |updates, _| {
                    updates.tools.inspect = Arc::new(|vendor| {
                        assert_eq!(vendor, Vendor::Codex);
                        release("0.9.0", "0.11.0")
                    });
                    updates.tools.install =
                        Arc::new(|_, _, _, _| panic!("no update without a click"));
                });
                view
            });
            entity = Some(view.clone());
            Root::new(view, window, app)
        });
        let entity = entity.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("provider-auto-release-check").is_some());
            assert!(window.try_find("check-release-codex").is_some());
            assert!(window.try_find("release-guide-codex").is_some());
            assert!(window.try_find("copy-upgrade-codex").is_none());
            window.click("check-release-codex", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("update-agent-codex").is_some());
            window.click("copy-upgrade-codex", app);
            assert_eq!(
                app.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                Some("brew upgrade --cask codex")
            );
            entity.update(app, |view, cx| {
                view.settings.provider_overrides.push(ProviderOverride {
                    provider_id: "codex".into(),
                    binary_path: Some("custom".into()),
                    extra_args: vec![],
                });
                cx.notify();
            });
            window.render_frame(app);
            assert!(window.try_find("release-guide-codex").is_some());
            assert!(window.try_find("copy-upgrade-codex").is_none());
            assert!(window.try_find("check-release-codex").is_none());
            assert!(window.try_find("update-agent-codex").is_none());
        })
        .unwrap();
    }

    // Asked for every row and frame, so the database is not read for it.
    #[gpui_kit::test]
    fn a_rows_release_is_answered_from_the_accounts_in_memory(cx: &mut gpui_kit::TestAppContext) {
        use super::super::AuthProbe;
        use gpui_kit::{AppContext as _, base::Root, size};
        use perihelion_engine::Engine;
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.set_instance_enabled("claude-code", false).unwrap();
        let mut entity = None;
        cx.update(gpui_kit::init);
        cx.open_window(size(px(1100.), px(850.)), |window, app| {
            let view = app.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                view.refresh_agents();
                view.auth.insert(
                    "claude-code".into(),
                    AuthProbe {
                        cli: Some(data.path().join("cli")),
                        status: perihelion_acp::AuthStatus::SignedOut,
                    },
                );
                view
            });
            entity = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = entity.unwrap();
        cx.update(|app| assert!(!view.read(app).release_shown("claude-code")));
        engine.add_provider_account("claude-code", "Work").unwrap();
        cx.update(|app| assert!(!view.read(app).release_shown("claude-code")));
        cx.update(|app| {
            view.update(app, |this, _| {
                this.refresh_agents();
                assert!(this.release_shown("claude-code"));
            })
        });
    }
}
