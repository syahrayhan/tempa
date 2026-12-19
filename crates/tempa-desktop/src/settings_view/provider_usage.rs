//! An on-demand subscription limit inspector. Opening it never selects a chat
//! model, changes the default login or probes a different account.
use super::{Look, SettingsView, providers::AuthTarget};
use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, Task, div, prelude::FluentBuilder as _, px,
    relative,
};
use tempa_acp::AuthStatus;
use tempa_engine::{ProviderUsage, UsageAmount};
use time::OffsetDateTime;

#[derive(Default)]
pub(super) struct UsageInspector {
    // At most one snapshot. Only the exact scope that requested it can render it.
    selected: Option<String>,
    generation: u64,
    response: Option<(ProviderUsage, OffsetDateTime)>,
    task: Option<Task<()>>,
}

impl UsageInspector {
    pub(super) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.selected = None;
        self.response = None;
        self.task = None;
    }

    pub(super) fn close_if(&mut self, key: &str) {
        if self.selected.as_deref() == Some(key) {
            self.close();
        }
    }

    fn begin(&mut self, key: String) -> u64 {
        self.close();
        self.selected = Some(key);
        self.generation
    }

    fn finish(&mut self, key: &str, generation: u64, response: ProviderUsage, now: OffsetDateTime) {
        if self.generation == generation && self.selected.as_deref() == Some(key) {
            self.response = Some((response, now));
            self.task = None;
        }
    }
}

/// Whole values don't need decimals, but never turn a small non-zero limit
/// into a reported zero (or report 100% for a value just below it).
fn percentage(value: f64) -> Option<String> {
    if !value.is_finite() || !(0.0..=100.0).contains(&value) {
        return None;
    }
    Some(if value > 0.0 && value < 0.1 {
        "<0.1%".to_owned()
    } else if value > 99.9 && value < 100.0 {
        ">99.9%".to_owned()
    } else {
        format!("{}%", (value * 10.0).round() / 10.0)
    })
}

fn usage_value(amount: &UsageAmount) -> (String, Option<f32>) {
    let (value, polarity) = match amount {
        UsageAmount::UsedPercent(p) => (*p, "used"),
        UsageAmount::RemainingPercent(p) => (*p, "remaining"),
        UsageAmount::RemainingCount(count) => return (format!("{count} remaining"), None),
    };
    match percentage(value) {
        Some(label) => (format!("{label} {polarity}"), Some(value as f32 / 100.0)),
        None => ("Value not reported".to_owned(), None),
    }
}

fn period(minutes: u64) -> String {
    if minutes > 0 && minutes.is_multiple_of(1440) {
        format!("{}d window", minutes / 1440)
    } else if minutes > 0 && minutes.is_multiple_of(60) {
        format!("{}h window", minutes / 60)
    } else {
        format!("{minutes}m window")
    }
}

fn utc(time: OffsetDateTime) -> String {
    format!(
        "{} {:02}:{:02} UTC",
        time.date(),
        time.hour(),
        time.minute()
    )
}

impl SettingsView {
    fn usage_cli(&self, target: &AuthTarget) -> Option<std::path::PathBuf> {
        let key = target.key();
        if self.sign_in_only
            || self.probing.contains(&key)
            || self.signing_out.contains(&key)
            || (target.account.is_none() && tempa_engine::is_managed_provider(&target.provider))
        {
            return None;
        }
        if let Some(account) = &target.account
            && !self
                .accounts
                .get(&target.provider)
                .is_some_and(|list| list.contains(account))
        {
            return None;
        }
        let probe = self.auth.get(&key)?;
        if !matches!(probe.status, AuthStatus::SignedIn { .. }) {
            return None;
        }
        probe.cli.clone()
    }

    fn check_usage(&mut self, target: &AuthTarget, cx: &mut Context<Self>) {
        let Some(cli) = self.usage_cli(target) else {
            self.usage.close();
            cx.notify();
            return;
        };
        let key = target.key();
        let generation = self.usage.begin(key.clone());
        let engine = self.engine.clone();
        let provider = target.provider.clone();
        let account = target.account.as_ref().map(|a| a.id.clone());
        self.usage.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.provider_usage(&provider, account.as_deref(), &cli)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.usage
                    .finish(&key, generation, result, OffsetDateTime::now_utc());
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn usage_button(
        &self,
        target: &AuthTarget,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.usage_cli(target)?;
        let key = target.key();
        let selected = self.usage.selected.as_deref() == Some(&key);
        let target = target.clone();
        Some(
            Button::new(SharedString::from(format!("usage-open-{key}")))
                .small()
                .outline()
                .icon(IconName::Gauge)
                .label(if selected { "Hide usage" } else { "Usage" })
                .aria_expanded(selected)
                .accessibility_label(format!(
                    "Usage for {} · {}",
                    target.provider,
                    target
                        .account
                        .as_ref()
                        .map_or("terminal account", |a| a.label.as_str())
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.usage.selected.as_deref() == Some(&key) {
                        this.usage.close();
                        cx.notify();
                    } else {
                        this.check_usage(&target, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    pub(super) fn usage_details(
        &self,
        target: &AuthTarget,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = target.key();
        if self.usage.selected.as_deref() != Some(&key) || self.usage_cli(target).is_none() {
            return None;
        }
        let target = target.clone();
        let account = target
            .account
            .as_ref()
            .map_or("Terminal account", |a| a.label.as_str());
        let snapshot = self.usage.response.as_ref();
        let can_refresh = snapshot.is_some_and(|(s, _)| !matches!(s, ProviderUsage::Unsupported));
        let header = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(div().font_medium().text_sm().child("Account usage"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .truncate()
                            .child(account.to_owned()),
                    ),
            )
            .when(can_refresh, |row| {
                row.child(
                    Button::new(SharedString::from(format!("usage-refresh-{key}")))
                        .ghost()
                        .small()
                        .icon(IconName::RefreshCw)
                        .label("Refresh usage")
                        .on_click(cx.listener(move |this, _, _, cx| this.check_usage(&target, cx))),
                )
            });
        let text = |line: String| {
            div()
                .text_xs()
                .text_color(look.muted)
                .child(line)
                .into_any_element()
        };
        let mut body = v_flex()
            .id(SharedString::from(format!("usage-details-{key}")))
            .test_support()
            .mx_3()
            .mb_3()
            .p_3()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(look.border)
            .bg(look.bg)
            .child(header);
        body = match snapshot {
            None => body.child(text("Checking this account’s provider limits…".into())),
            Some((ProviderUsage::Unsupported, _)) => body.child(text(
                "This provider or CLI version doesn’t report account limits here.".into(),
            )),
            Some((ProviderUsage::Unavailable { reason }, _)) => {
                body.child(text(format!("Usage unavailable: {reason}")))
            }
            Some((ProviderUsage::Reported { source, windows }, checked)) => {
                if windows.is_empty() {
                    body = body.child(text("The provider did not report a usage window.".into()));
                }
                body.children(windows.iter().map(|window| {
                    let (value, bar) = usage_value(&window.amount);
                    let mut context = Vec::new();
                    if let Some(minutes) = window.window_minutes.filter(|v| *v > 0) {
                        context.push(period(minutes));
                    }
                    if let Some(reset) = window
                        .resets_at
                        .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
                    {
                        context.push(format!("Resets {}", utc(reset)));
                    }
                    v_flex()
                        .gap_1p5()
                        .py_1()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .child(window.label.clone()),
                                )
                                .child(div().font_medium().text_sm().child(value)),
                        )
                        .when_some(bar, |row, fraction| {
                            row.child(
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(look.border)
                                    .child(
                                        div()
                                            .w(relative(fraction))
                                            .h_full()
                                            .rounded_full()
                                            .bg(look.accent),
                                    ),
                            )
                        })
                        .when(!context.is_empty(), |row| {
                            row.child(text(context.join(" · ")))
                        })
                }))
                .child(text(format!(
                    "Source: {source} · Checked {}",
                    utc(*checked)
                )))
            }
        };
        Some(body.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn settings_click_inspects_only_the_selected_login(cx: &mut gpui_kit::TestAppContext) {
        use super::super::{AuthProbe, SettingsTab};
        use gpui_kit::{AppContext as _, base::Root, size, test::TestWindowExt as _};
        use tempa_engine::Engine;

        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let a = engine.add_provider_account("codex", "Work").unwrap();
        let b = engine.add_provider_account("codex", "Personal").unwrap();
        let before = engine.active_provider_account("codex").unwrap();
        let a_key = format!("codex/{}", a.id);
        let b_key = format!("codex/{}", b.id);
        let a_open = gpui_kit::SharedString::from(format!("usage-open-{a_key}"));
        let b_open = gpui_kit::SharedString::from(format!("usage-open-{b_key}"));
        let a_details = gpui_kit::SharedString::from(format!("usage-details-{a_key}"));
        let b_details = gpui_kit::SharedString::from(format!("usage-details-{b_key}"));
        // Intentionally nonexistent: a click can never start an installed vendor CLI.
        let fixture_cli = data.path().join("synthetic-no-cli");
        let mut view = None;
        cx.update(gpui_kit::init);
        let handle = cx.open_window(size(px(1040.), px(860.)), |window, app| {
            let entity = app.new(|cx| {
                let mut settings = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                settings.tab = SettingsTab::Providers;
                settings.agents = engine
                    .agents()
                    .into_iter()
                    .filter(|agent| agent.id == "codex")
                    .collect();
                settings.agents[0].available = true;
                settings
                    .accounts
                    .insert("codex".into(), vec![a.clone(), b.clone()]);
                settings.auth.insert(
                    "codex".into(),
                    AuthProbe {
                        cli: Some(fixture_cli.clone()),
                        status: AuthStatus::SignedOut,
                    },
                );
                for account in [&a, &b] {
                    settings.auth.insert(
                        format!("codex/{}", account.id),
                        AuthProbe {
                            cli: Some(fixture_cli.clone()),
                            status: AuthStatus::SignedIn { detail: None },
                        },
                    );
                }
                settings
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("usage-open-codex").is_none());
            window.click(a_open.clone(), app);
            window.render_frame(app);
            assert!(window.try_find(a_details.clone()).is_some());
            assert!(window.try_find(b_details.clone()).is_none());
            window.click(b_open.clone(), app);
            window.render_frame(app);
            assert!(window.try_find(a_details.clone()).is_none());
            assert!(window.try_find(b_details.clone()).is_some());
            view.update(app, |settings, cx| {
                settings.auth.get_mut(&b_key).unwrap().status = AuthStatus::SignedOut;
                cx.notify();
            });
            window.render_frame(app);
            assert!(window.try_find(b_details.clone()).is_none());
            assert!(window.try_find(b_open.clone()).is_none());
            assert_eq!(engine.active_provider_account("codex").unwrap(), before);
        })
        .unwrap();
    }

    #[test]
    fn stale_requests_cannot_publish_after_switch_refresh_or_removal() {
        let mut state = UsageInspector::default();
        let a = state.begin("codex/a".into());
        let b = state.begin("codex/b".into());
        state.finish(
            "codex/a",
            a,
            ProviderUsage::Unsupported,
            OffsetDateTime::UNIX_EPOCH,
        );
        assert!(state.response.is_none());
        let refresh = state.begin("codex/b".into());
        state.finish(
            "codex/b",
            b,
            ProviderUsage::Unsupported,
            OffsetDateTime::UNIX_EPOCH,
        );
        assert!(state.response.is_none());
        state.close_if("codex/b");
        state.begin("codex/b".into()); // An ID may have been reused for a new account.
        state.finish(
            "codex/b",
            refresh,
            ProviderUsage::Unsupported,
            OffsetDateTime::UNIX_EPOCH,
        );
        assert!(state.response.is_none());
    }

    #[test]
    fn values_preserve_units_polarity_and_unknowns() {
        assert_eq!(
            usage_value(&UsageAmount::RemainingCount(0)),
            ("0 remaining".into(), None)
        );
        assert_eq!(usage_value(&UsageAmount::UsedPercent(0.01)).0, "<0.1% used");
        assert_eq!(
            usage_value(&UsageAmount::RemainingPercent(99.99)).0,
            ">99.9% remaining"
        );
        assert_eq!(usage_value(&UsageAmount::UsedPercent(f64::NAN)).1, None);
        assert_eq!(period(10080), "7d window");
        assert_eq!(utc(OffsetDateTime::UNIX_EPOCH), "1970-01-01 00:00 UTC");
    }
}
