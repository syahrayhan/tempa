//! Settings → Providers → Usage access: which agents' histories and sign-ins
//! the Usage page may read, and how long scanned history is kept.

use super::*;
use perihelion_engine::{UsageProvider, UsageSettings};

impl SettingsView {
    /// Saves through the engine, and marks the copy as unedited so a later
    /// save of this view keeps what the Usage page stored.
    fn change_usage(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut UsageSettings)) {
        let saved = self
            .engine
            .update_usage_settings(change)
            .and_then(|_| self.engine.settings());
        self.adopt_usage(saved, false, cx);
    }

    /// The "Usage access" switch of one instance.
    pub(super) fn set_usage_access(&mut self, scope: &str, on: bool, cx: &mut Context<Self>) {
        let saved = self.engine.set_instance_usage_access(scope, on);
        let saved_flags = saved.is_ok();
        self.adopt_instances(cx);
        self.adopt_usage(saved, saved_flags, cx);
    }

    /// The "Usage access" switch of a whole agent.
    fn set_agent_usage_access(
        &mut self,
        provider: UsageProvider,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        let saved = self.engine.set_agent_usage_access(provider, on);
        self.adopt_instances(cx);
        self.adopt_usage(saved, true, cx);
    }

    /// Takes what a change stored. `instances` says that which instances are
    /// read may have changed too.
    pub(super) fn adopt_usage(
        &mut self,
        saved: perihelion_engine::Result<perihelion_engine::AppSettings>,
        instances: bool,
        cx: &mut Context<Self>,
    ) {
        match saved {
            Ok(current) => {
                let access = self.settings.usage.access != current.usage.access;
                if access {
                    let engine = self.engine.clone();
                    cx.background_spawn(async move {
                        if let Err(error) = engine.purge_usage() {
                            // The next scan removes it too.
                            log::warn!("Couldn't remove usage history: {error}");
                        }
                    })
                    .detach();
                }
                if access || instances {
                    cx.emit(SettingsEvent::UsageAccessChanged);
                }
                self.settings.usage = current.usage.clone();
                self.saved_settings.usage = current.usage;
                self.notice = None;
            }
            Err(error) => self.notice = Some(format!("Couldn't save settings: {error}").into()),
        }
        cx.notify();
    }

    /// Sets how long history is kept, asking first when that would delete some.
    fn keep_history(&mut self, days: u32, window: &mut Window, cx: &mut Context<Self>) {
        // The last press wins over one still looking at the history.
        self.retention_press += 1;
        let press = self.retention_press;
        let kept = self.settings.usage.retention_days;
        if days == 0 || (kept != 0 && days >= kept) {
            return self.change_usage(cx, |usage| usage.retention_days = days);
        }
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            // A history that can't be read is asked about too.
            let older = cx
                .background_spawn(async move { engine.usage_history_past(days).unwrap_or(true) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.retention_press != press {
                    return;
                }
                if !older {
                    return this.change_usage(cx, |usage| usage.retention_days = days);
                }
                let view = cx.weak_entity();
                crate::motion::alert(window, cx, move |alert, _, _| {
                    let view = view.clone();
                    alert
                        .title("Delete older usage history?")
                        .description(format!(
                            "Usage from before the last {days} days is deleted and can't be \
                             brought back."
                        ))
                        .button_props(
                            DialogButtonProps::default()
                                .ok_text("Delete older history")
                                .ok_variant(ButtonVariant::Danger)
                                .show_cancel(true),
                        )
                        .on_ok(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.change_usage(cx, |usage| usage.retention_days = days)
                            });
                            true
                        })
                });
            });
        })
        .detach();
    }

    pub(super) fn render_usage_access(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look(cx);
        let usage = &self.settings.usage;
        let mut rows: Vec<AnyElement> = UsageProvider::ALL
            .into_iter()
            .map(|provider| {
                let toggle = Switch::new(SharedString::from(format!(
                    "usage-access-{}",
                    provider.id()
                )))
                .accessibility_label(format!("Usage access for {}", provider.label()))
                .checked(usage.allowed(provider))
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    this.set_agent_usage_access(provider, *on, cx)
                }));
                setting_row(
                    &look,
                    provider.label(),
                    Some(provider.reads().into()),
                    toggle,
                )
            })
            .collect();
        let kept = usage.retention_days;
        let choices = h_flex().gap_1().flex_wrap().children(
            [
                (30, "30 days"),
                (perihelion_engine::DEFAULT_RETENTION_DAYS, "92 days"),
                (365, "1 year"),
                (0, "Keep all"),
            ]
            .map(|(days, label)| {
                Button::new(SharedString::from(format!("usage-retention-{days}")))
                    .small()
                    .label(label)
                    .accessibility_label(format!("Keep usage history: {label}"))
                    .when(kept == days, |b| b.primary())
                    .when(kept != days, |b| b.outline())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.keep_history(days, window, cx)),
                    )
            }),
        );
        rows.push(setting_row(
            &look,
            "Usage history",
            Some("How long scanned usage is kept, even after an agent deletes its own.".into()),
            choices,
        ));
        self.section(&look, Group::UsageAccess, rows).1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn a_later_save_of_this_view_keeps_what_the_usage_page_stored(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let window =
            cx.add_window(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        window
            .update(cx, |view, _, cx| {
                view.change_usage(cx, |usage| {
                    usage.access.insert("codex".into(), true);
                });
                engine
                    .update_usage_settings(|usage| usage.retention_days = 30)
                    .unwrap();
                view.set(cx, |settings| settings.dark_mode = !settings.dark_mode);
            })
            .unwrap();
        let stored = engine.settings().unwrap().usage;
        assert!(stored.allowed(UsageProvider::Codex));
        assert_eq!(stored.retention_days, 30);
    }

    #[gpui_kit::test]
    fn shortening_history_asks_only_when_something_would_go(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(gpui_kit::size(px(800.), px(600.)), |window, cx| {
            let settings = cx.new(|cx| SettingsView::new(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            gpui_kit::base::Root::new(settings, window, cx)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| view.keep_history(30, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(engine.settings().unwrap().usage.retention_days, 30);
        // Nor is a history that can't be read deleted without a yes.
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| view.keep_history(0, window, cx));
        })
        .unwrap();
        std::fs::create_dir(data.path().join("usage-history.json")).unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| view.keep_history(30, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            assert!(window.has_active_dialog(app));
        })
        .unwrap();
        assert_eq!(engine.settings().unwrap().usage.retention_days, 0);
    }

    #[gpui_kit::test]
    fn a_later_press_wins_over_one_still_reading_the_history(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let window =
            cx.add_window(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        window
            .update(cx, |view, window, cx| {
                view.keep_history(30, window, cx);
                view.keep_history(0, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(engine.settings().unwrap().usage.retention_days, 0);
    }

    #[gpui_kit::test]
    fn the_instance_switch_answers_for_its_agent(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let window =
            cx.add_window(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        window
            .update(cx, |view, _, cx| {
                view.set_usage_access("codex", true, cx);
                assert!(view.settings.reads_usage("codex"));
                view.set_usage_access("codex", false, cx);
                assert!(!view.settings.reads_usage("codex"));
            })
            .unwrap();
        let stored = engine.settings().unwrap().usage;
        assert!(!stored.allowed(UsageProvider::Codex));
    }
}
