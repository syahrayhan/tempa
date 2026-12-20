//! One read-only current-account overview. A separate explicit Refresh
//! reuses only verified Codex logins and profile-bound live ACP connections.
use super::*;
use crate::settings_view::VerifiedCodex;
use gpui_kit::{base::TestSupportExt as _, component::WindowExt as _};
use tempa_acp::AccountQuotaSnapshot;
use tempa_engine::{ProviderUsage, UsageAmount};
use time::OffsetDateTime;

const STALE_AFTER: i64 = 300;
const MAX_METERS: usize = 16;
const WORKERS: usize = 3;

#[derive(Default)]
pub(super) struct UsageOverview {
    codex: HashMap<Option<String>, CodexReading>,
    checking: HashSet<Option<String>>,
}

struct CodexReading {
    origin: VerifiedCodex,
    at: OffsetDateTime,
    reading: ProviderUsage,
}

/// This presentation never carries a CLI path, profile id or account details.
struct UsageRow {
    title: String,
    status: &'static str,
    blocks: Vec<UsageBlock>,
}

struct UsageBlock {
    provenance: String,
    lines: Vec<String>,
}

fn stamp(at: OffsetDateTime) -> String {
    format!("{} {:02}:{:02} UTC", at.date(), at.hour(), at.minute())
}

fn freshness(at: Option<OffsetDateTime>, now: OffsetDateTime, expired: bool) -> String {
    match at {
        Some(at) => format!(
            "{} · {}",
            if expired || (now - at).whole_seconds() >= STALE_AFTER {
                "Stale"
            } else {
                "Checked"
            },
            stamp(at)
        ),
        None => "Last checked time unavailable".into(),
    }
}

fn public_label(label: &str, fallback: &str) -> String {
    let label = label.trim();
    if label.is_empty()
        || label.starts_with(['/', '\\', '~'])
        || label.contains("://")
        || label.chars().any(char::is_control)
    {
        fallback.to_owned()
    } else {
        label.chars().take(80).collect()
    }
}

fn percent(value: f64) -> Option<String> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(if value > 0.0 && value < 0.1 {
        "<0.1%".into()
    } else if value > 99.9 && value < 100.0 {
        ">99.9%".into()
    } else {
        format!("{}%", (value * 10.0).round() / 10.0)
    })
}

fn codex_block(reading: &ProviderUsage, at: OffsetDateTime, now: OffsetDateTime) -> UsageBlock {
    let mut expired = false;
    let (source, lines) = match reading {
        ProviderUsage::Reported { windows, .. } if !windows.is_empty() => {
            let mut lines = Vec::new();
            for window in windows.iter().take(MAX_METERS) {
                let mut segments = vec![
                    match window.amount {
                        UsageAmount::UsedPercent(value) => {
                            percent(value).map(|p| format!("{p} used"))
                        }
                        UsageAmount::RemainingPercent(value) => {
                            percent(value).map(|p| format!("{p} remaining"))
                        }
                        UsageAmount::RemainingCount(count) => Some(format!("{count} remaining")),
                    }
                    .unwrap_or_else(|| "Value not reported".into()),
                ];
                if let Some(minutes) = window.window_minutes.filter(|m| *m > 0) {
                    segments.push(format!("{minutes} min window"));
                }
                if let Some(reset) = window
                    .resets_at
                    .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
                {
                    expired |= reset <= now;
                    segments.push(format!("resets {}", stamp(reset)));
                }
                lines.push(format!(
                    "{}: {}",
                    public_label(&window.label, "Account window"),
                    segments.join(" · ")
                ));
            }
            if windows.len() > MAX_METERS {
                lines.push("Additional windows were reported.".into());
            }
            ("Codex official account rate limits", lines)
        }
        ProviderUsage::Unsupported => (
            "Codex official account rate limits",
            vec!["This version does not report account quota.".into()],
        ),
        ProviderUsage::Unavailable { reason } => (
            "Codex official account rate limits",
            vec![format!("Usage unavailable: {reason}")],
        ),
        _ => (
            "Codex official account rate limits",
            vec!["No usage window reported.".into()],
        ),
    };
    UsageBlock {
        provenance: format!("{source} · {}", freshness(Some(at), now, expired)),
        lines,
    }
}

fn acp_lines(snapshot: &AccountQuotaSnapshot) -> (Vec<String>, Vec<OffsetDateTime>) {
    let mut lines = Vec::new();
    let mut resets = Vec::new();
    for (pool_index, pool) in snapshot.pools.iter().enumerate() {
        let label = pool
            .label
            .as_deref()
            .map(|label| public_label(label, "Account allowance"))
            .unwrap_or_else(|| format!("Allowance {}", pool_index + 1));
        if pool.meters.is_empty() {
            lines.push(format!("{label}: no reading reported"));
        }
        for (index, meter) in pool.meters.iter().enumerate() {
            if lines.len() >= MAX_METERS {
                break;
            }
            let window = meter
                .label
                .as_deref()
                .map(|label| public_label(label, "Usage window"))
                .unwrap_or_else(|| format!("Window {}", index + 1));
            let unit = meter
                .unit
                .as_deref()
                .filter(|s| {
                    s.len() <= 24
                        && s.chars()
                            .all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '%')
                })
                .map_or(String::new(), |unit| format!(" {unit}"));
            let mut values = Vec::new();
            if let Some(p) = meter.used_percent.and_then(percent) {
                values.push(format!("{p} used"));
            }
            if let Some(used) = meter.used.filter(|v| v.is_finite()) {
                values.push(format!("{used}{unit} used"));
            }
            if let Some(left) = meter.remaining.filter(|v| v.is_finite()) {
                values.push(format!("{left}{unit} remaining"));
            }
            if let Some(limit) = meter.limit.filter(|v| v.is_finite()) {
                values.push(format!("limit {limit}{unit}"));
            }
            if let Some(period) = meter.window.as_deref().filter(|value| {
                value.len() <= 24
                    && value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-'))
            }) {
                values.push(period.to_owned());
            }
            if let Some(reset) = meter.resets_at.as_deref().and_then(|value| {
                OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
            }) {
                let reset = reset.to_offset(time::UtcOffset::UTC);
                values.push(format!("resets {}", stamp(reset)));
                resets.push(reset);
            }
            if values.is_empty() {
                values.push("No reading reported".into());
            }
            lines.push(format!("{label} · {window}: {}", values.join(" · ")));
        }
        if lines.len() >= MAX_METERS {
            break;
        }
    }
    if lines.is_empty() {
        lines.push("No account quota reported.".into());
    }
    (lines, resets)
}

impl Workspace {
    fn verified_codex(&self, cx: &App) -> Vec<VerifiedCodex> {
        self.settings_view
            .as_ref()
            .map_or_else(Vec::new, |(view, _)| {
                view.read(cx)
                    .overview_codex()
                    .into_iter()
                    .filter(|source| {
                        self.providers.all.iter().any(|choice| {
                            choice.provider == "codex"
                                && choice.account_id() == source.account_id.as_deref()
                                && !choice.offline
                        })
                    })
                    .collect()
            })
    }

    fn bound_quota<'a>(&'a self, choice: &AgentChoice) -> Option<(&'a str, &'a Live)> {
        self.live
            .iter()
            .filter(|(_, live)| {
                live.native.is_some()
                    && live
                        .quota
                        .as_ref()
                        .is_some_and(|binding| binding.current(choice))
            })
            .max_by_key(|(_, live)| (live.connection.can_read_account_quota(), live.generation))
            .map(|(key, live)| (key.as_str(), live))
    }

    fn usage_rows(&self, codex: &[VerifiedCodex], now: OffsetDateTime) -> Vec<UsageRow> {
        self.providers
            .all
            .iter()
            .filter(|choice| {
                !choice.offline
                    && !choice.needs_account
                    && (choice.available || choice.account.is_some())
            })
            .map(|choice| {
                let verified = codex.iter().find(|source| {
                    choice.provider == "codex"
                        && source.account_id.as_deref() == choice.account_id()
                });
                let live = self.bound_quota(choice).map(|(_, live)| live);
                let mut blocks = Vec::new();
                if let Some(origin) = verified {
                    if let Some(snapshot) = self
                        .usage_overview
                        .codex
                        .get(&origin.account_id)
                        .filter(|reading| &reading.origin == origin)
                    {
                        blocks.push(codex_block(&snapshot.reading, snapshot.at, now));
                    }
                    if self.usage_overview.checking.contains(&origin.account_id) {
                        blocks.push(UsageBlock {
                            provenance: "Codex official account rate limits".into(),
                            lines: vec!["Refreshing verified login…".into()],
                        });
                    }
                }
                if let Some(live) = live
                    && let Some(binding) = live.quota.as_ref()
                    && live.connection.can_read_account_quota()
                {
                    let (lines, resets) = if binding.loading {
                        (vec!["Refreshing connected account…".into()], Vec::new())
                    } else if let Some(error) = binding.error {
                        (vec![format!("Usage unavailable: {error}")], Vec::new())
                    } else if let Some(snapshot) = live.connection.cached_account_quota() {
                        acp_lines(&snapshot)
                    } else {
                        (
                            vec!["Not checked yet. Use Refresh usage.".into()],
                            Vec::new(),
                        )
                    };
                    blocks.push(UsageBlock {
                        provenance: format!(
                            "Connected ACP agent · {}",
                            freshness(
                                binding.checked_at,
                                now,
                                resets.iter().any(|reset| *reset <= now)
                            )
                        ),
                        lines,
                    });
                }
                let status = if !blocks.is_empty() {
                    "Provider-reported data"
                } else if !choice.available && live.is_none() {
                    "Provider CLI unavailable"
                } else if verified.is_some() {
                    "Verified login · Not checked yet"
                } else if live.is_some() {
                    "Connected · Account quota not supported by this agent"
                } else if choice.provider == "codex" {
                    "Usage unavailable · No verified login in this window"
                } else {
                    "Usage unavailable · No eligible account-quota connection"
                };
                let title = if let Some(account) = &choice.account {
                    let provider = choice
                        .label
                        .strip_suffix(&format!(" ({})", account.label))
                        .unwrap_or(choice.label.as_str());
                    format!("{provider} · {}", account.label)
                } else if tempa_engine::supports_accounts(&choice.provider) {
                    format!("{} · Terminal login", choice.label)
                } else {
                    choice.label.clone()
                };
                UsageRow {
                    title,
                    status,
                    blocks,
                }
            })
            .collect()
    }

    fn refresh_usage_overview(&mut self, cx: &mut Context<Self>) {
        let mut seen = HashSet::new();
        let live_keys: Vec<_> = self
            .agents
            .iter()
            .filter_map(|choice| {
                let (key, live) = self.bound_quota(choice)?;
                (live.connection.can_read_account_quota() && seen.insert(choice.provider_scope()))
                    .then(|| key.to_owned())
            })
            .collect();
        for key in live_keys {
            self.refresh_bound_quota(key, false, cx);
        }
        let mut queues: [Vec<VerifiedCodex>; WORKERS] = std::array::from_fn(|_| Vec::new());
        for (index, verified) in self.verified_codex(cx).into_iter().enumerate() {
            if self
                .usage_overview
                .checking
                .insert(verified.account_id.clone())
            {
                queues[index % WORKERS].push(verified);
            }
        }
        for queue in queues.into_iter().filter(|queue| !queue.is_empty()) {
            let engine = self.engine.clone();
            cx.spawn(async move |this, cx| {
                for origin in queue {
                    if !this
                        .update(cx, |this, cx| this.verified_codex(cx).contains(&origin))
                        .unwrap_or(false)
                    {
                        let _ = this.update(cx, |this, cx| {
                            this.usage_overview.checking.remove(&origin.account_id);
                            cx.notify();
                        });
                        continue;
                    }
                    let lookup = origin.clone();
                    let engine = engine.clone();
                    let reading = cx
                        .background_spawn(async move {
                            engine.provider_usage(
                                "codex",
                                lookup.account_id.as_deref(),
                                &lookup.cli,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.usage_overview.checking.remove(&origin.account_id);
                        if this.verified_codex(cx).contains(&origin) {
                            this.usage_overview.codex.insert(
                                origin.account_id.clone(),
                                CodexReading {
                                    origin,
                                    at: OffsetDateTime::now_utc(),
                                    reading,
                                },
                            );
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn open_usage_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(workspace) = owner.upgrade() else { return dialog.title("Usage overview") };
            let workspace = workspace.read(cx);
            let verified = workspace.verified_codex(cx);
            let rows = workspace.usage_rows(&verified, OffsetDateTime::now_utc());
            let can_refresh = !verified.is_empty() || workspace.agents.iter().any(|choice| {
                workspace.bound_quota(choice).is_some_and(|(_, live)| live.connection.can_read_account_quota())
            });
            let busy = !workspace.usage_overview.checking.is_empty()
                || workspace.live.values().any(|live| live.quota.as_ref().is_some_and(|binding| binding.loading));
            let max = window.viewport_size();
            let foreground = cx.theme().foreground;
            let muted = cx.theme().muted_foreground;
            let refresh = owner.clone();
            let body = v_flex().gap_2().text_sm()
                .child(div().text_color(muted).child("Provider-reported usage by login. Windows and units are never combined."))
                .when(rows.is_empty(), |view| view.child(div().id("usage-overview-empty").test_support().child("No providers or accounts are available yet. Manage sign-ins in Settings → Providers.")))
                .child(v_flex().id("usage-overview-rows").max_h((max.height - px(188.)).clamp(px(96.), px(460.))).overflow_y_scroll().gap_2()
                    .children(rows.into_iter().enumerate().map(|(index, row)| {
                        v_flex().id(SharedString::from(format!("usage-overview-row-{index}"))).test_support()
                            .p_2().gap_1().border_1().rounded_md().border_color(cx.theme().border)
                            .child(div().font_semibold().text_color(foreground).child(row.title))
                            .child(div().text_xs().text_color(muted).child(row.status))
                            .children(row.blocks.into_iter().map(|block| v_flex().text_xs().gap_1().py_1()
                                .child(div().text_color(muted).child(block.provenance))
                                .children(block.lines.into_iter().map(|line| div().child(line)))))
                    })));
            dialog.title("Usage overview")
                .w((max.width - px(40.)).clamp(px(260.), px(670.)))
                .child(body)
                .footer(h_flex().gap_2().justify_end()
                    .child(Button::new("refresh-usage-overview").outline().small().icon(IconName::RefreshCw)
                        .label(if busy { "Refreshing…" } else { "Refresh usage" })
                        .disabled(!can_refresh || busy)
                        .tooltip("Read verified logins and connected agents only; no sign-in or model requests")
                        .on_click(move |_, _, cx| {
                            let _ = refresh.update(cx, |this, cx| this.refresh_usage_overview(cx));
                        }))
                    .child(Button::new("close-usage-overview").ghost().small().label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempa_engine::UsageWindow;

    #[test]
    fn separate_units_sources_missing_and_stale_never_become_totals() {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let old = now - time::Duration::minutes(6);
        let reported = ProviderUsage::Reported {
            source: "Codex",
            windows: vec![
                UsageWindow {
                    label: "Primary".into(),
                    amount: UsageAmount::UsedPercent(5.),
                    window_minutes: Some(300),
                    resets_at: Some(now.unix_timestamp() - 1),
                },
                UsageWindow {
                    label: "/private/identifier".into(),
                    amount: UsageAmount::RemainingCount(2),
                    window_minutes: None,
                    resets_at: None,
                },
            ],
        };
        let block = codex_block(&reported, old, now);
        assert!(
            block
                .provenance
                .contains("Codex official account rate limits · Stale")
        );
        assert!(block.lines[0].contains("Primary: 5% used · 300 min window"));
        assert_eq!(block.lines[1], "Account window: 2 remaining");
        assert!(
            codex_block(&ProviderUsage::Unsupported, now, now).lines[0].contains("does not report")
        );
        assert!(
            codex_block(
                &ProviderUsage::Unavailable {
                    reason: "Fixture timeout."
                },
                now,
                now
            )
            .lines[0]
                .contains("unavailable")
        );
        let acp: AccountQuotaSnapshot = serde_json::from_value(serde_json::json!({
            "pools":[{"poolId":"hidden-pool-id","label":"Daily","meters":[
                {"meterId":"hidden-id","label":"Daily credits","remaining":12.5,"unit":"credits","window":"24h"},
                {"meterId":"another-hidden-id","label":"Burst","usedPercent":0.0},
                {"meterId":"private id"}
            ]}]
        })).unwrap();
        let (lines, _) = acp_lines(&acp);
        assert_eq!(
            lines,
            [
                "Daily · Daily credits: 12.5 credits remaining · 24h",
                "Daily · Burst: 0% used",
                "Daily · Window 3: No reading reported",
            ]
        );
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn one_sidebar_refresh_reads_verified_profiles_with_no_setup_or_model_turn(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            base::Root,
            size,
            test::{TestQueryExt as _, TestWindowExt as _},
        };
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Offline fixture", Isolation::ProjectRoot)
            .unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        let personal = engine.add_provider_account("codex", "Personal").unwrap();
        let claude = engine
            .add_provider_account("claude-code", "Second provider")
            .unwrap();
        let accounts = vec![work.clone(), personal.clone()];
        for (profile, amount) in [(&work, 11), (&personal, 77)] {
            let home = engine.provider_account_dir(profile).unwrap();
            std::fs::write(home.join("fixture-percent"), format!("{amount}\n")).unwrap();
        }
        let cli = data.path().join("offline-codex");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
set -eu
test "$1" = app-server
IFS= read -r pct < "$CODEX_HOME/fixture-percent"
IFS= read -r initialize
printf '{"id":1,"result":{}}\n'
IFS= read -r initialized
IFS= read -r quota
printf '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":%s}}}}\n' "$pct"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let choices = engine.workspace_agents();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for choice in &choices {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", choice.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(720.), px(580.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                this.agents.clear();
                this.providers.all.clear();
                cx.notify();
            });
            assert!(w.find_by_label("Usage").visible());
            w.click("open-usage-overview", app);
            w.render_frame(app);
            assert!(w.find("usage-overview-empty").visible());
            assert!(workspace.read(app).settings_view.is_none());
            assert!(workspace.read(app).live.is_empty());
            w.press("escape", app);
            assert!(!w.has_active_dialog(app));
            workspace.update(app, |this, cx| {
                this.agents = choices
                    .into_iter()
                    .filter(|choice| choice.account.is_some())
                    .collect();
                for choice in &mut this.agents {
                    choice.available = choice.account_id() != Some(claude.id.as_str());
                }
                this.providers.all = this.agents.clone();
                let view =
                    cx.new(|cx| SettingsView::usage_fixture(engine.clone(), cli, &accounts, w, cx));
                let sub = cx.subscribe(&view, |_, _, _: &SettingsEvent, _| {});
                this.settings_view = Some((view, sub));
                cx.notify();
            });
            w.click("open-usage-overview", app);
            w.render_frame(app);
            assert!(w.find("usage-overview-row-0").visible());
            assert!(
                workspace.read(app).usage_overview.codex.is_empty(),
                "opening is cached/read only"
            );
            w.click("refresh-usage-overview", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let ws = workspace.read(app);
            let rows = ws.usage_rows(&ws.verified_codex(app), OffsetDateTime::now_utc());
            let row = |label: &str| rows.iter().find(|row| row.title.contains(label)).unwrap();
            assert!(
                row("Work").blocks[0]
                    .lines
                    .iter()
                    .any(|line| line.contains("11% used"))
            );
            assert!(
                row("Personal").blocks[0]
                    .lines
                    .iter()
                    .any(|line| line.contains("77% used"))
            );
            assert_eq!(row("Second provider").status, "Provider CLI unavailable");
            let rendered = rows
                .iter()
                .flat_map(|row| row.blocks.iter())
                .flat_map(|block| &block.lines)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(!rendered.contains(work.id.as_str()));
            assert!(!rendered.contains("do not relay this identity"));
            assert!(ws.live.is_empty());
            assert!(engine.store().list_runs(&thread.id).unwrap().is_empty());
            w.press("escape", app);
            assert!(!w.has_active_dialog(app));
        })
        .unwrap();
    }
}
