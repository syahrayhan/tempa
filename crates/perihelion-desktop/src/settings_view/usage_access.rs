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
    fn adopt_usage(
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change_usage(cx, |usage| usage.retention_days = days)
                    }))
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
