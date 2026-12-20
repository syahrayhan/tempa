//! Release checking is opt-in and independent of account/adapter discovery.
use super::{Look, SettingsTab, SettingsView};
use crate::motion::Button;
use gpui_kit::component::{
    Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Task, div, px,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tempa_acp::provider_release::{ReleaseCheck, Vendor};

const TTL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY: Duration = Duration::from_secs(5 * 60);
#[derive(Clone)]
struct Entry {
    path: PathBuf,
    at: Instant,
    result: ReleaseCheck,
}
fn reusable(e: &Entry, path: &Path, now: Instant) -> bool {
    e.path == path
        && now.saturating_duration_since(e.at)
            < if e.result.release.is_some() && e.result.installed.is_some() {
                TTL
            } else {
                RETRY
            }
}
// Only three entries per process. No provider accounts, credentials or projects
// enter this cache. A manual click bypasses it (including cached failures).
static CACHE: LazyLock<Mutex<HashMap<Vendor, Entry>>> = LazyLock::new(Default::default);
pub(super) struct ReleaseChecks {
    inspect: fn(Vendor, &Path) -> ReleaseCheck,
    rows: HashMap<Vendor, Entry>,
    tasks: HashMap<Vendor, Task<()>>,
}

impl Default for ReleaseChecks {
    fn default() -> Self {
        Self {
            inspect: tempa_acp::provider_release::check,
            rows: Default::default(),
            tasks: Default::default(),
        }
    }
}

impl SettingsView {
    fn release_path(&self, id: &str) -> Option<PathBuf> {
        if self.sign_in_only
            || self.binary_override(id).is_some()
            || self.custom_providers.iter().any(|p| p.id == id)
        {
            return None;
        }
        self.auth.get(id)?.cli.clone()
    }
    pub(super) fn maybe_check_release(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.tab == SettingsTab::Providers && self.settings.check_provider_releases {
            self.check_release(id, false, cx);
        }
    }
    fn check_release(&mut self, id: &str, manual: bool, cx: &mut Context<Self>) {
        let (Some(vendor), Some(path)) = (Vendor::from_id(id), self.release_path(id)) else {
            return;
        };
        if self.release_checks.tasks.contains_key(&vendor) {
            return;
        }
        if !manual
            && let Some(entry) = CACHE.lock().ok().and_then(|cache| {
                cache
                    .get(&vendor)
                    .filter(|e| reusable(e, &path, Instant::now()))
                    .cloned()
            })
        {
            self.release_checks.rows.insert(vendor, entry);
            cx.notify();
            return;
        }
        let id = id.to_owned();
        let checked_path = path.clone();
        let inspect = self.release_checks.inspect;
        self.release_checks.tasks.insert(
            vendor,
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { inspect(vendor, &checked_path) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.release_checks.tasks.remove(&vendor);
                    if this.release_path(&id).as_ref() == Some(&path) {
                        let entry = Entry {
                            path,
                            at: Instant::now(),
                            result,
                        };
                        if let Ok(mut cache) = CACHE.lock() {
                            cache.insert(vendor, entry.clone());
                        }
                        this.release_checks.rows.insert(vendor, entry);
                    }
                    cx.notify();
                });
            }),
        );
        cx.notify();
    }
    pub(super) fn auto_release_control(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let enabled = self.settings.check_provider_releases;
        h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(
                Button::new("provider-auto-release-check")
                    .small()
                    .outline()
                    .label(if enabled {
                        "Auto-check: on"
                    } else {
                        "Auto-check: off"
                    })
                    .accessibility_label("Check for provider updates when opening Providers")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set(cx, |s| s.check_provider_releases = !enabled);
                        if this.settings.check_provider_releases {
                            for id in ["codex", "claude-code", "antigravity"] {
                                this.check_release(id, false, cx);
                            }
                        }
                    })),
            )
            .child(
                div().text_xs().text_color(look.muted).child(
                    "Checks vendor releases when you open Providers. No updates are installed.",
                ),
            )
            .into_any_element()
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
        let path = self.release_path(id);
        if path.is_none() && !overridden {
            return None;
        }
        let entry = self
            .release_checks
            .rows
            .get(&vendor)
            .filter(|e| Some(&e.path) == path.as_ref());
        let busy = self.release_checks.tasks.contains_key(&vendor);
        let label = if overridden {
            "Custom executable: check its version with its distributor.".to_string()
        } else if busy {
            "Checking CLI version and vendor release…".to_string()
        } else if let Some(e) = entry {
            e.result.label(vendor)
        } else {
            "Vendor CLI update status not checked".to_string()
        };
        let id_owned = id.to_owned();
        let mut actions = h_flex().gap_2().items_center().flex_wrap();
        if !overridden {
            actions = actions.child(
                Button::new(SharedString::from(format!("check-release-{id}")))
                    .small()
                    .outline()
                    .label("Check for update")
                    .disabled(busy)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.check_release(&id_owned, true, cx)),
                    ),
            );
        }
        if let Some(command) = entry.and_then(|e| {
            e.result
                .is_newer()
                .then_some(e.result.manual_command)
                .flatten()
        }) {
            actions = actions.child(
                Button::new(SharedString::from(format!("copy-upgrade-{id}")))
                    .small()
                    .outline()
                    .label("Copy upgrade command")
                    .tooltip(format!("Run after closing provider sessions: {command}"))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(command.to_owned()))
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
        let newer = entry.is_some_and(|e| e.result.is_newer());
        Some(
            v_flex()
                .px_3p5()
                .pb_3()
                .gap_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_xs()
                        .text_color(if newer { look.accent } else { look.muted })
                        .child(label),
                )
                .child(actions)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[gpui_kit::test]
    fn provider_row_shows_checked_upgrade_and_never_executes_it(cx: &mut gpui_kit::TestAppContext) {
        use super::super::AuthProbe;
        use gpui_kit::{AppContext as _, base::Root, size, test::TestWindowExt as _};
        use tempa_engine::{Engine, ProviderOverride};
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
                        status: tempa_acp::AuthStatus::SignedOut,
                    },
                );
                assert!(!view.settings.check_provider_releases);
                view.release_checks.inspect = |vendor, path| {
                    assert_eq!(vendor, Vendor::Codex);
                    assert!(path.ends_with("does-not-exist"));
                    ReleaseCheck {
                        latest_channel: false,
                        installed: Some("0.9.0".parse().unwrap()),
                        release: Some("0.11.0".parse().unwrap()),
                        manual_command: Some("brew upgrade --cask codex"),
                    }
                };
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
        })
        .unwrap();
    }
    #[test]
    fn cache_scoped_to_cli_and_failed_checks_expire_early() {
        let now = Instant::now();
        let path = PathBuf::from("/opt/bin/codex");
        let e = Entry {
            path: path.clone(),
            at: now,
            result: ReleaseCheck::default(),
        };
        assert!(reusable(&e, &path, now));
        assert!(!reusable(&e, Path::new("/other/bin"), now));
        assert!(!reusable(&e, &path, now + RETRY));
        let ok = Entry {
            result: ReleaseCheck {
                latest_channel: false,
                installed: Some("1.0.0".parse().unwrap()),
                release: Some("1.1.0".parse().unwrap()),
                manual_command: None,
            },
            ..e
        };
        assert!(reusable(&ok, &path, now + RETRY));
        assert!(!reusable(&ok, &path, now + TTL));
    }
}
