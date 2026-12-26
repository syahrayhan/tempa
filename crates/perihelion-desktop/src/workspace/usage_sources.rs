//! What the usage providers report, under Usage → Limits, in `/usage-limits`
//! and on the details card.

use perihelion_engine::{LimitSourceKind, ResetTarget, SourceAccount, SourceReading};

use super::*;

/// How old a reading may grow before showing it asks again, as T3 reads a hub.
const READ_EVERY: i64 = 300;

/// Whether `account` is one of the picked agent's, `scope` being its login.
fn of_agent(account: &SourceAccount, provider: &str, scope: &str) -> bool {
    match &account.scope {
        Some(tied) => tied == scope,
        None => account.provider.as_deref() == Some(provider),
    }
}

/// How many kinds of unreadable accounts are named.
const NAMED_UNREAD: usize = 8;

/// A source's lines for its own troubles, if it has any.
fn notices(reading: &SourceReading) -> Vec<String> {
    if let Some(error) = &reading.error {
        return vec![error.clone()];
    }
    let mut lines = Vec::new();
    if !reading.unread.is_empty() {
        let names = reading.unread.iter().take(NAMED_UNREAD);
        let mut names = names
            .map(|name| public_label(name, "another kind"))
            .collect::<Vec<_>>()
            .join(", ");
        let more = reading.unread.len().saturating_sub(NAMED_UNREAD);
        if more > 0 {
            names = format!("{names} and {more} more");
        }
        lines.push(format!("Accounts of {names} can't be read here."));
    }
    match reading.not_shown {
        0 => {}
        1 => lines.push("1 more account is not shown.".into()),
        more => lines.push(format!("{more} more accounts are not shown.")),
    }
    if lines.is_empty() && reading.accounts.is_empty() {
        lines.push("No accounts reported.".into());
    }
    lines
}

impl Workspace {
    pub(super) fn read_limit_sources(&mut self, cx: &mut Context<Self>) {
        if self.settings.usage.limit_sources.is_empty() || self.usage_overview.sources_reading {
            return;
        }
        self.usage_overview.sources_reading = true;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let readings = cx
                .background_spawn(async move { engine.read_limit_sources() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.usage_overview.sources_reading = false;
                this.usage_overview.sources = Some((OffsetDateTime::now_utc(), readings));
                if std::mem::take(&mut this.usage_overview.sources_again) {
                    this.read_limit_sources(cx);
                }
                cx.notify();
                // A dialog over the page does not observe the workspace.
                cx.refresh_windows();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reads the sources for what has just changed: a read under way began
    /// before it, so another follows.
    pub(super) fn reread_limit_sources(&mut self, cx: &mut Context<Self>) {
        self.usage_overview.sources_again = self.usage_overview.sources_reading;
        self.read_limit_sources(cx);
    }

    /// Reads the sources when one was never read, or all too long ago. Safe to
    /// call while drawing: it waits for the frame to end.
    pub(super) fn read_stale_limit_sources(&self, cx: &mut Context<Self>) {
        let sources = &self.settings.usage.limit_sources;
        if sources.is_empty() || self.usage_overview.sources_reading {
            return;
        }
        let fresh = self.usage_overview.sources.as_ref().is_some_and(|read| {
            (OffsetDateTime::now_utc() - read.0).whole_seconds() < READ_EVERY
                && sources
                    .iter()
                    .all(|s| read.1.iter().any(|r| r.source == s.id))
        });
        if !fresh {
            let owner = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |this, cx| this.read_limit_sources(cx));
            });
        }
    }

    /// The readings of the sources still configured.
    fn configured_readings(&self) -> impl Iterator<Item = (OffsetDateTime, &SourceReading)> {
        let sources = &self.settings.usage.limit_sources;
        self.usage_overview.sources.iter().flat_map(move |read| {
            read.1
                .iter()
                .filter(move |r| sources.iter().any(|s| s.id == r.source))
                .map(|r| (read.0, r))
        })
    }

    /// One row per account, or only those of `agent` (provider and scope).
    pub(super) fn source_rows(
        &self,
        agent: Option<(&str, &str)>,
        now: OffsetDateTime,
    ) -> Vec<UsageRow> {
        let mut rows = Vec::new();
        for (at, reading) in self.configured_readings() {
            let name = public_label(&reading.name, "Usage source");
            let lines = notices(reading);
            if !lines.is_empty() {
                rows.push(UsageRow {
                    scope: format!("source:{}", reading.source),
                    title: name.clone(),
                    status: "Usage provider",
                    blocks: vec![UsageBlock {
                        provenance: freshness(Some(at), now, false),
                        lines,
                        used: Vec::new(),
                    }],
                    reset: None,
                });
            }
            let accounts = reading
                .accounts
                .iter()
                .filter(|a| agent.is_none_or(|(p, scope)| of_agent(a, p, scope)));
            for account in accounts {
                let label = public_label(&account.label, "Account");
                // Only a hub can spend a credit, and only a named one.
                let target = |credit: Option<String>| {
                    (reading.kind == LimitSourceKind::Hub).then_some(())?;
                    Some(ResetTarget::Hub {
                        source: reading.source.clone(),
                        account: account.id.clone(),
                        credit: credit?,
                    })
                };
                let key = format!("hub:{}:{}", reading.source, account.id);
                rows.push(UsageRow {
                    scope: format!("source:{}:{}", reading.source, account.id),
                    title: format!("{label} · {name}"),
                    status: "Reported by a usage provider",
                    blocks: vec![block(
                        &name,
                        &account.usage,
                        at,
                        now,
                        self.settings.show_usage_consumed,
                    )],
                    reset: self.reset_section(&key, account.credits.as_ref(), target, now),
                });
            }
        }
        rows
    }

    /// The details card's line per account a source reports for the picked agent.
    pub(in crate::workspace) fn render_source_limits(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.read_stale_limit_sources(cx);
        let Some(choice) = self.agents.get(self.agent_ix) else {
            return Vec::new();
        };
        let scope = choice.provider_scope();
        let now = OffsetDateTime::now_utc();
        let muted = cx.theme().muted_foreground;
        let accounts = self.configured_readings().flat_map(|(at, reading)| {
            reading
                .accounts
                .iter()
                .filter(|a| of_agent(a, &choice.provider, &scope))
                .map(move |account| (at, reading, account))
        });
        accounts
            .enumerate()
            .map(|(ix, (at, reading, account))| {
                let consumed = self.settings.show_usage_consumed;
                let block = block(&reading.name, &account.usage, at, now, consumed);
                v_flex()
                    .id(SharedString::from(format!("source-limits-{ix}")))
                    .test_support()
                    .px_2p5()
                    .py_1()
                    .gap_0p5()
                    .text_xs()
                    .child(
                        div()
                            .font_medium()
                            .truncate()
                            .child(public_label(&account.label, "Account")),
                    )
                    .children(
                        block
                            .lines
                            .into_iter()
                            .map(|line| div().text_color(muted).child(line)),
                    )
                    .into_any_element()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    use super::*;

    #[test]
    fn a_hub_cannot_fill_a_row_with_the_kinds_it_names() {
        let reading = SourceReading {
            source: "hub".into(),
            name: "Hub".into(),
            kind: LimitSourceKind::Hub,
            accounts: Vec::new(),
            error: None,
            unread: (0..5_000)
                .map(|n| format!("{n}{}", "x".repeat(120)))
                .collect(),
            not_shown: 2,
        };
        let lines = notices(&reading);
        assert!(lines[0].chars().count() < 800, "{}", lines[0].len());
        assert!(lines[0].ends_with("and 4992 more can't be read here."));
        assert_eq!(lines[1], "2 more accounts are not shown.");
        assert_eq!(
            public_label("gem\u{202e}ini", "another kind"),
            "another kind"
        );
    }

    #[gpui_kit::test]
    fn an_added_source_shows_under_limits_and_for_its_agent(cx: &mut TestAppContext) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let body = r#"{"version":1,"accounts":[{"id":"a","label":"Team","providerInstanceId":"codex","windows":[{"id":"s","kind":"session","label":"Session","usedPercent":40}]}]}"#;
            for mut stream in listener.incoming().flatten() {
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .add_limit_source(LimitSourceKind::Http, "Proxy", &url, "")
            .unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(900.), px(700.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| this.read_limit_sources(cx));
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        let now = OffsetDateTime::now_utc();
        cx.update(|app| {
            let ws = workspace.read(app);
            let rows = ws.source_rows(None, now);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].title, "Team · Proxy");
            assert!(rows[0].blocks[0].lines[0].contains("60% left"));
            // The answer ties it to the Codex terminal login, and to no other.
            assert_eq!(ws.source_rows(Some(("codex", "codex")), now).len(), 1);
            assert!(
                ws.source_rows(Some(("codex", "codex@other")), now)
                    .is_empty()
            );
        });
        // A removed source leaves with its reading.
        let id = engine.settings().unwrap().usage.limit_sources[0].id.clone();
        engine.remove_limit_source(&id).unwrap();
        cx.update(|app| {
            workspace.update(app, |ws, cx| {
                ws.sync_usage_access(cx).unwrap();
                assert!(ws.source_rows(None, now).is_empty());
            });
        });
    }
}
