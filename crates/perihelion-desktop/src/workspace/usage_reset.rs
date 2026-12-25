//! "Use reset" under a login's limits, as T3 Code's `ResetCredits`: a credit is
//! spent only after the press and the yes.

use std::path::PathBuf;

use gpui_kit::{component::button::ButtonVariant, component::dialog::DialogButtonProps};
use perihelion_engine::{ResetCredits, ResetTarget};

use super::*;

/// The credits of one login, as its row draws them.
pub(super) struct ResetSection {
    choices: Vec<ResetChoice>,
    status: Option<String>,
    busy: bool,
}

#[derive(Clone)]
struct ResetChoice {
    summary: String,
    action: &'static str,
    confirm: String,
    target: ResetTarget,
}

fn expires_in(at: Option<i64>, now: OffsetDateTime) -> Option<String> {
    let minutes = (at? - now.unix_timestamp()).max(0) / 60;
    Some(match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        (0, 0, minutes) => format!("{}m", minutes.max(1)),
        (0, hours, minutes) => format!("{hours}h {minutes}m"),
        (days, hours, _) => format!("{days}d {hours}h"),
    })
}

/// What can be spent. `target` names the login and takes the credit's id.
fn choices(
    credits: &ResetCredits,
    target: &impl Fn(Option<String>) -> Option<ResetTarget>,
    now: OffsetDateTime,
) -> Vec<ResetChoice> {
    let expiry = |at, words: &str| {
        expires_in(at, now).map_or_else(String::new, |left| format!(" · {words} {left}"))
    };
    if !credits.options.is_empty() {
        return credits
            .options
            .iter()
            .filter(|option| option.available > 0)
            .filter_map(|option| {
                Some(ResetChoice {
                    summary: format!(
                        "{} · {} left{}",
                        option.label,
                        option.available,
                        expiry(option.expires_at, "expires in")
                    ),
                    action: "Use",
                    confirm: format!(
                        "{}: {} This cannot be undone.",
                        option.label, option.description
                    ),
                    target: target(Some(option.id.clone()))?,
                })
            })
            .collect();
    }
    let count = credits.available;
    if count == 0 {
        return Vec::new();
    }
    let Some(target) = target(credits.next.clone()) else {
        return Vec::new();
    };
    vec![ResetChoice {
        summary: format!(
            "{count} reset credit{} banked{}",
            if count == 1 { "" } else { "s" },
            expiry(credits.expires_at, "next expires in")
        ),
        action: "Use reset",
        confirm: "This redeems one credit on your account and clears the current rate-limit \
                  windows. It cannot be undone."
            .into(),
        target,
    }]
}

impl Workspace {
    /// The section of the login `key`, when it has a credit or news of one.
    pub(super) fn reset_section(
        &self,
        key: &str,
        credits: Option<&ResetCredits>,
        target: impl Fn(Option<String>) -> Option<ResetTarget>,
        now: OffsetDateTime,
    ) -> Option<ResetSection> {
        let choices = credits.map_or_else(Vec::new, |credits| choices(credits, &target, now));
        let status = self.usage_overview.reset_status.get(key).cloned();
        if choices.is_empty() && status.is_none() {
            return None;
        }
        let busy = self.usage_overview.resetting.contains(key);
        Some(ResetSection {
            choices,
            status,
            busy,
        })
    }

    /// Asks before anything is spent, naming the login the credit is of.
    fn confirm_reset(
        &mut self,
        login: SharedString,
        choice: ResetChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let (owner, target) = (owner.clone(), choice.target.clone());
            alert
                .title(format!("Use a reset credit for {login}?"))
                .description(choice.confirm.clone())
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text("Cancel")
                        .ok_text("Use credit")
                        .ok_variant(ButtonVariant::Primary),
                )
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.spend_reset(target.clone(), cx));
                    true
                })
        });
    }

    /// The user said yes.
    pub(super) fn spend_reset(&mut self, target: ResetTarget, cx: &mut Context<Self>) {
        let key = target.account_key();
        // Codex is reached only through a login Settings has verified.
        let cli = match &target {
            ResetTarget::Agent {
                provider, account, ..
            } if provider == "codex" => self
                .verified_codex(cx)
                .into_iter()
                .find(|source| source.account_id == *account)
                .map(|source| source.cli),
            _ => Some(PathBuf::new()),
        };
        let Some(cli) = cli else {
            self.usage_overview
                .reset_status
                .insert(key, "No verified Codex login in this window.".into());
            cx.notify();
            cx.refresh_windows();
            return;
        };
        if !self.usage_overview.resetting.insert(key.clone()) {
            return;
        }
        self.usage_overview.reset_status.remove(&key);
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let spend = (engine.clone(), target.clone());
            let result = cx
                .background_spawn(async move { spend.0.use_reset(&spend.1, &cli) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.usage_overview.resetting.remove(&key);
                let status = match result {
                    Ok(done) => match done.warning {
                        Some(warning) => format!("{} {warning}", done.outcome.text()),
                        None => done.outcome.text().to_owned(),
                    },
                    Err(error) => error,
                };
                this.usage_overview.reset_status.insert(key, status);
                // Without an answer, reading again is the user's to ask: it
                // opens the button again.
                if !engine.reset_held(&target) {
                    this.read_after_reset(&target, cx);
                }
                cx.notify();
                cx.refresh_windows();
            });
        })
        .detach();
        cx.notify();
        cx.refresh_windows();
    }

    /// What a read under way brings is older than the reset: it is dropped,
    /// and the read starts again.
    fn drop_read_under_way(&mut self, provider: &str) {
        let epochs = &mut self.usage_overview.epochs;
        *epochs.entry(Some(provider.to_owned())).or_default() += 1;
    }

    fn read_after_reset(&mut self, target: &ResetTarget, cx: &mut Context<Self>) {
        match target {
            ResetTarget::Agent {
                provider, account, ..
            } if provider == "codex" => {
                let mut verified = self.verified_codex(cx);
                verified.retain(|source| source.account_id == *account);
                if self.usage_overview.checking.contains(account) {
                    self.drop_read_under_way(provider);
                }
                self.refresh_codex(verified, cx);
            }
            ResetTarget::Agent {
                provider, account, ..
            } => {
                let key = (provider.clone(), account.clone());
                if self.usage_overview.reading.contains(&key) {
                    self.drop_read_under_way(provider);
                }
                self.read_again(key, cx);
            }
            ResetTarget::Hub { .. } => self.reread_limit_sources(cx),
        }
    }
}

pub(super) fn reset_lines(
    row: usize,
    login: &str,
    section: ResetSection,
    engine_held: impl Fn(&ResetTarget) -> bool,
    owner: &WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let busy = section.busy;
    let login = SharedString::from(login.to_owned());
    v_flex()
        .gap_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .children(section.choices.into_iter().enumerate().map(|(ix, choice)| {
            let (owner, login) = (owner.clone(), login.clone());
            let held = engine_held(&choice.target);
            h_flex()
                .gap_3()
                .flex_wrap()
                .child(choice.summary.clone())
                .child(
                    Button::new(SharedString::from(format!("use-reset-{row}-{ix}")))
                        .outline()
                        .xsmall()
                        .label(if busy { "Using…" } else { choice.action })
                        .disabled(busy || held)
                        .when(held && !busy, |button| {
                            button.tooltip("Refresh usage to check the last reset first.")
                        })
                        .on_click(move |_, window, cx| {
                            let (login, choice) = (login.clone(), choice.clone());
                            let _ = owner.update(cx, |this, cx| {
                                this.confirm_reset(login, choice, window, cx)
                            });
                        }),
                )
        }))
        .children(
            section
                .status
                .map(|status| div().text_color(cx.theme().foreground).child(status)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};
    use perihelion_engine::{LimitSourceKind, ResetOption};

    use super::*;

    /// A hub with one Codex account and one credit, on this computer. Keeps the
    /// consume requests, and counts the reads of its accounts.
    fn hub() -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
        let listed: Arc<AtomicUsize> = Arc::default();
        let listings = listed.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let spent: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = spent.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let (mut head, mut length, mut line) = (String::new(), 0, String::new());
                while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                    line.clear();
                }
                let mut sent = vec![0; length];
                let _ = reader.read_exact(&mut sent);
                let sent = String::from_utf8_lossy(&sent).into_owned();
                let api = |body: &str| {
                    let body = body.replace('"', "\\\"");
                    format!(r#"{{"status_code":200,"body":"{body}"}}"#)
                };
                let body = if head.contains("/auth-files ") {
                    listings.fetch_add(1, Ordering::SeqCst);
                    r#"{"files":[{"id":"c.json","auth_index":"1","provider":"codex"}]}"#.into()
                } else if sent.contains("reset-credits/consume") {
                    seen.lock().unwrap().push(sent);
                    api(r#"{"code":"reset"}"#)
                } else if sent.contains("reset-credits") {
                    api(
                        r#"{"credits":[{"id":"one","status":"available","reset_type":"codex_rate_limits","expires_at":"2099-01-01T00:00:00Z"}]}"#,
                    )
                } else {
                    api(
                        r#"{"rate_limit":{"primary_window":{"used_percent":25,"limit_window_seconds":18000}}}"#,
                    )
                };
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, spent, listed)
    }

    #[gpui_kit::test]
    fn a_read_under_way_at_a_reset_is_followed_by_another(cx: &mut TestAppContext) {
        let (url, _, listed) = hub();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .add_limit_source(LimitSourceKind::Hub, "Hub", &url, "key")
            .unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        cx.open_window(size(px(900.), px(800.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let before = listed.load(Ordering::SeqCst);
        let key = ("claude-code".to_owned(), None);
        cx.update(|app| {
            workspace.update(app, |this, cx| {
                this.read_limit_sources(cx);
                let source = this.settings.usage.limit_sources[0].id.clone();
                this.read_after_reset(
                    &ResetTarget::Hub {
                        source,
                        account: "c.json".into(),
                        credit: "one".into(),
                    },
                    cx,
                );
                // A login's own read under way is dropped and done again.
                this.usage_overview.reading.insert(key.clone());
                let epoch = this.usage_overview.epoch("claude-code");
                this.read_after_reset(
                    &ResetTarget::Agent {
                        provider: key.0.clone(),
                        account: None,
                        credit: None,
                    },
                    cx,
                );
                assert_ne!(this.usage_overview.epoch("claude-code"), epoch);
            });
        });
        cx.run_until_parked();
        assert_eq!(listed.load(Ordering::SeqCst), before + 2);
    }

    #[gpui_kit::test]
    fn a_credit_is_spent_only_after_the_press_and_the_yes(cx: &mut TestAppContext) {
        let (url, spent, _) = hub();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .add_limit_source(LimitSourceKind::Hub, "Hub", &url, "key")
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::motion::init(cx);
        });
        let mut workspace = None;
        let window = cx.open_window(size(px(900.), px(800.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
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
        frame!(|w, app| workspace.update(app, |this, cx| {
            this.agent_ix = this
                .agents
                .iter()
                .position(|a| a.provider == "codex")
                .unwrap();
            this.show_usage_limits(w, cx);
        }));
        frame!(|w, app| w.click("use-reset-1-0", app));
        assert!(spent.lock().unwrap().is_empty(), "nothing before the yes");
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let asked = w
                .find_all("dialog")
                .into_iter()
                .chain(w.find_all("surface"));
            let asked: Vec<_> = asked.chain(w.find_all("dialog-1")).collect();
            assert!(
                asked
                    .iter()
                    .filter_map(|element| element.label())
                    .any(|label| label == "Use a reset credit for Codex · Hub?"),
                "{asked:?}"
            );
        })
        .unwrap();
        // The question opens on Cancel: Enter spends nothing.
        frame!(|w, app| w.press("enter", app));
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("ok").is_none(), "the question is gone");
        })
        .unwrap();
        assert!(spent.lock().unwrap().is_empty(), "Cancel had the focus");
        frame!(|w, app| w.click("use-reset-1-0", app));
        frame!(|w, app| w.click("ok", app));
        assert_eq!(spent.lock().unwrap().len(), 1);
        cx.update(|app| {
            let ws = workspace.read(app);
            let status: Vec<_> = ws.usage_overview.reset_status.values().collect();
            assert_eq!(status, ["Reset applied. Your windows have cleared."]);
            assert!(ws.usage_overview.resetting.is_empty());
        });
    }

    #[test]
    fn a_credit_is_offered_with_its_count_and_expiry() {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let target = |credit: Option<String>| {
            Some(ResetTarget::Agent {
                provider: "claude-code".into(),
                account: None,
                credit,
            })
        };
        let mut credits = ResetCredits {
            available: 2,
            expires_at: Some(now.unix_timestamp() + 90_000),
            ..ResetCredits::default()
        };
        let codex = choices(&credits, &target, now);
        assert_eq!(
            codex[0].summary,
            "2 reset credits banked · next expires in 1d 1h"
        );
        assert_eq!(codex[0].action, "Use reset");
        credits.options = vec![ResetOption {
            id: "week".into(),
            label: "Weekly reset",
            description: "Refills your weekly limit.",
            available: 1,
            expires_at: None,
        }];
        let claude = choices(&credits, &target, now);
        assert_eq!(claude[0].summary, "Weekly reset · 1 left");
        assert_eq!(
            claude[0].confirm,
            "Weekly reset: Refills your weekly limit. This cannot be undone."
        );
        assert_eq!(claude[0].target, target(Some("week".into())).unwrap());
        credits = ResetCredits::default();
        assert!(choices(&credits, &target, now).is_empty());
    }
}
