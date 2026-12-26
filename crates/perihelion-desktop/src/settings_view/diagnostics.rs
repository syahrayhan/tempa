//! Trusted, aggregate preview and explicit local export. The preview and its
//! export never hold app logs, panic reports, settings labels, paths, or provider
//! data. The app's own log is shown apart, below.
use super::*;
use gpui_kit::{ClipboardItem, base::Disableable as _};
use perihelion_engine::diagnostics::{
    DiagnosticControl, DiagnosticSummary, MAX_LOCAL_KIB, RETENTION_DAYS,
};
use perihelion_engine::{LogTail, log_tail};
use std::{cell::Cell, io::Write as _, path::Path, time::Duration};

pub(super) struct DiagnosticsPanel {
    preview: Option<DiagnosticSummary>,
    busy: bool,
    confirm_clear: bool,
    error: Option<SharedString>,
    _task: Task<()>,
    log: LogTail,
    /// Whether the log is being read again every [`LOG_EVERY`].
    watching: Cell<bool>,
    /// Whether the page was drawn since the last read.
    seen: Cell<bool>,
}
const LOG_EVERY: Duration = Duration::from_secs(2);
impl Default for DiagnosticsPanel {
    fn default() -> Self {
        Self {
            preview: None,
            busy: false,
            confirm_clear: false,
            error: None,
            _task: Task::ready(()),
            log: LogTail::default(),
            watching: Cell::new(false),
            seen: Cell::new(false),
        }
    }
}

impl SettingsView {
    pub(super) fn diagnostic_request(
        &mut self,
        control: DiagnosticControl,
        cx: &mut Context<Self>,
    ) {
        if self.diagnostics.busy {
            return;
        }
        let response = self.engine.diagnostic_control(control);
        self.diagnostics.busy = true;
        self.diagnostics.confirm_clear = false;
        self.diagnostics.error = None;
        self.status = None;
        // A previous snapshot should not remain copyable after requesting Clear.
        if control == DiagnosticControl::Clear {
            self.diagnostics.preview = None;
        }
        self.diagnostics._task = cx.spawn(async move |this, cx| {
            // Keep disk-worker wakeups off the foreground scheduler. The caller
            // and its event handler never wait, even when storage is slow.
            let reply = cx
                .background_spawn(async move { response.recv_blocking() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics.busy = false;
                match reply {
                    Ok(Ok(summary)) => {
                        this.diagnostics.preview = Some(summary);
                        if control == DiagnosticControl::Clear {
                            this.status = Some("Local operation diagnostics cleared.".into());
                        }
                    }
                    Ok(Err(error)) => this.diagnostics.error = Some(error.to_string().into()),
                    Err(_) => {
                        this.diagnostics.error = Some("Local diagnostics are unavailable.".into())
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn export_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(summary) = self
            .diagnostics
            .preview
            .as_ref()
            .filter(|_| !self.diagnostics.busy)
        else {
            return;
        };
        let redacted = summary.redacted_text();
        let directory = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let request = cx.prompt_for_new_path(&directory, Some("perihelion-diagnostics.txt"));
        self.diagnostics.busy = true;
        self.diagnostics.error = None;
        self.diagnostics._task = cx.spawn(async move |this, cx| {
            let result = match request.await {
                Ok(Ok(Some(path))) => {
                    cx.background_spawn(async move { save_report(&path, &redacted).map(|()| true) })
                        .await
                }
                Ok(Ok(None)) => Ok(false),
                _ => Err("Could not open the save dialog."),
            };
            let _ = this.update(cx, |this, cx| {
                this.diagnostics.busy = false;
                match result {
                    Ok(true) => this.status = Some("Redacted diagnostic summary saved.".into()),
                    Ok(false) => {}
                    Err(error) => this.diagnostics.error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Reads the log while the page is on screen: each read asks for a redraw,
    /// and reading stops when none followed.
    fn watch_log(&self, cx: &mut Context<Self>) {
        self.diagnostics.seen.set(true);
        if self.diagnostics.watching.replace(true) {
            return;
        }
        let data = self.engine.data_dir().to_owned();
        cx.spawn(async move |this, cx| {
            loop {
                let data = data.clone();
                let tail = cx
                    .background_spawn(async move {
                        let mut tail = log_tail(&data);
                        for entry in tail.lines.iter_mut().chain(&mut tail.failures) {
                            *entry = crate::broadcast::mask_tokens(entry);
                        }
                        tail
                    })
                    .await;
                let drawn = this.update(cx, |this, cx| {
                    this.diagnostics.seen.set(false);
                    this.diagnostics.log = tail;
                    cx.notify();
                });
                if drawn.is_err() {
                    return;
                }
                cx.background_executor().timer(LOG_EVERY).await;
                let on_screen = this.update(cx, |this, _| {
                    let seen = this.diagnostics.seen.get();
                    this.diagnostics.watching.set(seen);
                    seen
                });
                if !on_screen.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// A titled box of log entries with a button that copies them.
    fn log_box(
        look: &Look,
        ids: [&'static str; 2],
        title: &'static str,
        note: &'static str,
        empty: &'static str,
        entries: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = entries.join("\n");
        let copied = text.clone();
        let copy = Button::new(ids[0])
            .small()
            .outline()
            .label("Copy")
            .accessibility_label(SharedString::from(format!("Copy {}", title.to_lowercase())))
            .disabled(text.is_empty())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                this.status = Some(format!("{title} copied.").into());
                cx.notify();
            }));
        let shown = if text.is_empty() {
            empty.to_owned()
        } else {
            text
        };
        v_flex()
            .child(setting_row(look, title, Some(note.into()), copy))
            .child(
                div()
                    .id(ids[1])
                    .mx_4()
                    .mb_3()
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .font_family(look.mono.clone())
                    .text_xs()
                    .text_color(look.muted)
                    .child(shown),
            )
            .into_any_element()
    }

    pub(super) fn render_diagnostics(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        self.watch_log(cx);
        let log = &self.diagnostics.log;
        let logs = card(
            look,
            vec![
                Self::log_box(
                    look,
                    ["diagnostics-copy-failures", "diagnostics-failures"],
                    "Recent failures",
                    "Warnings and errors from the app's log, newest first. May contain file paths and command output.",
                    "No warnings or errors found.",
                    &log.failures,
                    cx,
                ),
                Self::log_box(
                    look,
                    ["diagnostics-copy-log", "diagnostics-log"],
                    "Live logs",
                    "The newest lines of the app's log on this Mac. May contain file paths and command output.",
                    "The log is empty.",
                    &log.lines,
                    cx,
                ),
            ],
        );
        let busy = self.diagnostics.busy;
        let summary = self.diagnostics.preview.as_ref();
        let can_export = !busy && summary.is_some();
        let checked = summary.is_some_and(DiagnosticSummary::enabled);
        let switch = Switch::new("local-diagnostics-enabled")
            .checked(checked)
            .disabled(busy || summary.is_none())
            .on_click(cx.listener(|this, on: &bool, _, cx| {
                this.diagnostic_request(DiagnosticControl::SetEnabled(*on), cx);
            }));
        let controls = h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                Button::new("diagnostics-refresh")
                    .small()
                    .outline()
                    .label("Refresh preview")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.diagnostic_request(DiagnosticControl::Preview, cx)
                    })),
            )
            .child(
                Button::new("copy-diagnostics")
                    .small()
                    .outline()
                    .label("Copy summary")
                    .disabled(!can_export)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.diagnostics.busy
                            && let Some(summary) = this.diagnostics.preview.as_ref()
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                summary.redacted_text(),
                            ));
                            this.status = Some("Redacted diagnostic summary copied.".into());
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("diagnostics-save")
                    .small()
                    .outline()
                    .label("Save summary…")
                    .disabled(!can_export)
                    .on_click(cx.listener(|this, _, _, cx| this.export_diagnostics(cx))),
            )
            .child(
                Button::new("diagnostics-request-clear")
                    .small()
                    .ghost()
                    .label("Clear local diagnostics…")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.diagnostics.confirm_clear = true;
                        cx.notify();
                    })),
            );
        let body = v_flex().gap_3()
            .child(card(look, vec![setting_row(look, "Collect local operation diagnostics", Some("Off by default. This data stays on this Mac unless you set a receiver below.".into()), switch)]))
            .child(div().text_sm().text_color(look.muted).child(format!(
                "Keeps up to {RETENTION_DAYS} days of coarse timings and outcomes, each with the minute it ended, on this computer ({MAX_LOCAL_KIB} KiB total). Older files are removed while Perihelion runs. Turning collection off keeps existing samples until expiry or Clear."
            )))
            .child(div().text_xs().text_color(look.muted).child("This report never includes chat content, credentials, account names, paths, tool output, or legacy crash logs. It does not change local chat history or other logs."))
            .child(controls)
            .when(self.diagnostics.confirm_clear, |body| body.child(
                v_flex().gap_2().child(div().text_sm().child("Clear the collected operation diagnostics? This does not delete your chats or other logs."))
                    .child(h_flex().gap_2()
                        .child(Button::new("diagnostics-confirm-clear").small().outline().label("Clear diagnostics")
                            .on_click(cx.listener(|this, _, _, cx| this.diagnostic_request(DiagnosticControl::Clear, cx))))
                        .child(Button::new("diagnostics-cancel-clear").small().ghost().label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.diagnostics.confirm_clear = false;
                                cx.notify();
                            }))))))
            .when_some(self.diagnostics.error.clone(), |body, error| body.child(div().text_sm().text_color(cx.theme().danger).child(error)))
            .child(div().id("diagnostics-redacted-preview").border_1().border_color(look.border)
                .rounded(look.radius).bg(look.surface).p_3().font_family(look.mono.clone())
                .text_xs().text_color(look.muted)
                .child(summary.map(DiagnosticSummary::redacted_text).unwrap_or_else(|| if busy { "Loading local diagnostic summary…".into() } else { "Refresh to view the redacted summary.".into() })))
            .child(card(look, self.otlp_rows(look, cx)))
            .child(logs)
            .into_any_element();
        section_with_action(look, Group::Diagnostics.title(), None, body)
    }
}

fn save_report(path: &Path, report: &str) -> Result<(), &'static str> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => {
            "A file already exists there. Choose a new name to avoid overwriting it."
        }
        _ => "Could not create the diagnostic summary file.",
    })?;
    file.write_all(report.as_bytes())
        .map_err(|_| "Could not write the diagnostic summary.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, WindowHandle, base::Root, size, test::TestWindowExt as _};
    use std::time::{Duration, Instant};

    fn frame(
        cx: &mut TestAppContext,
        handle: WindowHandle<Root>,
        check: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            check(window, app);
        })
        .unwrap();
    }
    fn wait_for_preview(cx: &mut TestAppContext, view: &Entity<SettingsView>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if cx.update(|app| !view.read(app).diagnostics.busy) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "operation report did not resolve"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[gpui_kit::test]
    fn about_diagnostics_opt_in_preview_explicit_copy_and_confirmed_clear(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("DATA_PATH_CANARY");
        let engine = Engine::open(&data).unwrap();
        let crash_path = data.join("crash.log");
        std::fs::write(&crash_path, "CRASH_LOG_CANARY").unwrap();
        let mut view = None;
        cx.update(|app| {
            gpui_kit::init(app);
            app.write_to_clipboard(ClipboardItem::new_string("existing clipboard".into()));
        });
        let handle = cx.open_window(size(px(1200.), px(1800.)), |w, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, w, cx));
            view = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let view = view.unwrap();
        frame(cx, handle, |w, app| {
            // Build information is independent of diagnostics, opt-in, paths or profiles.
            w.click("tab-About", app);
            w.render_frame(app);
            w.click("copy-build-info", app);
            let info = app.read_from_clipboard().unwrap().text().unwrap();
            assert_eq!(info, super::super::tabs::build_summary());
            assert!(!info.contains("CANARY"));
            app.write_to_clipboard(ClipboardItem::new_string("existing clipboard".into()));
            w.click("tab-Maintenance", app);
        });
        wait_for_preview(cx, &view);
        frame(cx, handle, |w, app| {
            assert!(w.try_find("copy-diagnostics").is_some());
            assert!(
                !view
                    .read(app)
                    .diagnostics
                    .preview
                    .as_ref()
                    .unwrap()
                    .enabled()
            );
            assert_eq!(
                app.read_from_clipboard().unwrap().text().as_deref(),
                Some("existing clipboard")
            );
            w.click("local-diagnostics-enabled", app);
        });
        wait_for_preview(cx, &view);
        frame(cx, handle, |w, app| {
            let summary = view.read(app).diagnostics.preview.as_ref().unwrap();
            assert!(summary.enabled());
            let expected = summary.redacted_text();
            w.click("copy-diagnostics", app);
            let copied = app.read_from_clipboard().unwrap().text().unwrap();
            assert_eq!(copied, expected);
            assert!(!copied.contains("CANARY"));
            w.click("diagnostics-request-clear", app);
            w.render_frame(app);
            assert!(w.try_find("diagnostics-confirm-clear").is_some());
            w.click("diagnostics-confirm-clear", app);
        });
        wait_for_preview(cx, &view);
        frame(cx, handle, |_, app| {
            assert!(
                view.read(app)
                    .diagnostics
                    .preview
                    .as_ref()
                    .unwrap()
                    .enabled()
            );
            assert_eq!(
                view.read(app).status.as_deref(),
                Some("Local operation diagnostics cleared.")
            );
        });
        assert_eq!(
            std::fs::read_to_string(crash_path).unwrap(),
            "CRASH_LOG_CANARY"
        );
    }

    #[gpui_kit::test]
    fn the_log_is_shown_followed_and_copied_while_the_page_is_open(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let engine = Engine::open(&data).unwrap();
        let log = data.join("perihelion.log");
        std::fs::write(
            &log,
            "1700000000 WARN  perihelion: first trouble ghp_abcdefgh12345678\n",
        )
        .unwrap();
        let mut view = None;
        cx.update(gpui_kit::init);
        let handle = cx.open_window(size(px(1200.), px(2600.)), |w, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, w, cx));
            view = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let view = view.unwrap();
        frame(cx, handle, |w, app| w.click("tab-Maintenance", app));
        wait_for_preview(cx, &view);
        frame(cx, handle, |_, _| {});
        cx.run_until_parked();
        frame(cx, handle, |w, app| {
            w.click("diagnostics-copy-failures", app);
            let copied = app.read_from_clipboard().unwrap().text().unwrap();
            assert!(copied.contains("first trouble [hidden]"), "{copied}");
        });

        std::fs::write(&log, "1700000001 INFO  perihelion: later line\n").unwrap();
        cx.executor().advance_clock(LOG_EVERY);
        cx.run_until_parked();
        cx.update(|app| {
            let seen = &view.read(app).diagnostics.log;
            assert!(seen.lines[0].contains("later line"), "{seen:?}");
            assert!(seen.failures.is_empty());
        });

        // Another page: the reading stops.
        frame(cx, handle, |w, app| w.click("tab-About", app));
        frame(cx, handle, |_, _| {});
        for _ in 0..2 {
            cx.executor().advance_clock(LOG_EVERY);
            cx.run_until_parked();
        }
        cx.update(|app| assert!(!view.read(app).diagnostics.watching.get()));
    }

    #[test]
    fn export_does_not_overwrite_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("report.txt");
        assert!(save_report(&path, "first sanitized report").is_ok());
        assert!(save_report(&path, "second report").is_err());
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "first sanitized report"
        );
    }
}
