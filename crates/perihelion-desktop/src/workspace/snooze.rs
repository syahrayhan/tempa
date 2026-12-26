//! The snooze menu, the snooze dialog, and waking chats whose time has come.

use super::*;
use crate::menus::Entry;
use gpui_kit::component::WindowExt as _;
use perihelion_engine::AppSettings;

/// How often snoozed chats are checked for their wake time.
const WAKE_CHECK: Duration = Duration::from_secs(5);

/// What the custom field accepts.
const CUSTOM_HINT: &str = "45m, 3h, 2d, 17:30 or 2026-12-31 09:00";

struct SnoozeDialog {
    owner: WeakEntity<Workspace>,
    threads: Vec<ThreadId>,
    custom: Entity<InputState>,
    invalid: bool,
    _typed: Subscription,
}

impl SnoozeDialog {
    fn pick(&mut self, until: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        let threads = self.threads.clone();
        let _ = self
            .owner
            .update(cx, |ws, cx| ws.snooze_all(&threads, until, cx));
        window.close_dialog(cx);
    }

    /// Snoozes until the typed time; `false` when it can't be read.
    fn submit_custom(&mut self, cx: &mut Context<Self>) -> bool {
        let text = self.custom.read(cx).value().to_string();
        let Some(until) = perihelion_engine::parse_snooze_until(&text, now_ms()) else {
            self.invalid = true;
            cx.notify();
            return false;
        };
        let threads = self.threads.clone();
        let _ = self
            .owner
            .update(cx, |ws, cx| ws.snooze_all(&threads, Some(until), cx));
        true
    }
}

impl Render for SnoozeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let presets = self.owner.upgrade().map_or_else(Vec::new, |owner| {
            perihelion_engine::snooze_presets(&owner.read(cx).settings.snooze_presets, now_ms())
        });
        v_flex()
            .gap_1()
            .children(presets.into_iter().enumerate().map(|(ix, preset)| {
                Button::new(("snooze-preset", ix))
                    .ghost()
                    .small()
                    .w_full()
                    .accessibility_label(format!("{}, {}", preset.label, preset.when))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .child(preset.label.clone())
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(preset.when),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick(Some(preset.until), window, cx)
                    }))
            }))
            .child(
                Button::new("snooze-indefinitely")
                    .ghost()
                    .small()
                    .w_full()
                    .label("Indefinitely")
                    .on_click(cx.listener(|this, _, window, cx| this.pick(None, window, cx))),
            )
            .child(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.custom).small()),
                    )
                    .child(
                        Button::new("snooze-custom")
                            .primary()
                            .small()
                            .label("Snooze")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.submit_custom(cx) {
                                    window.close_dialog(cx);
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(if self.invalid {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(if self.invalid {
                        format!("Enter a time in the future: {CUSTOM_HINT}.")
                    } else {
                        format!("Custom: {CUSTOM_HINT}.")
                    }),
            )
    }
}

impl Workspace {
    pub(super) fn snooze_thread(
        &mut self,
        thread_id: &ThreadId,
        until: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        self.snooze_all(std::slice::from_ref(thread_id), until, cx);
    }

    /// [`Self::snooze_thread`] for several chats, with one Undo for all.
    pub(super) fn snooze_all(
        &mut self,
        ids: &[ThreadId],
        until: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        // The row leaves with its menu, which then never says it closed.
        self.snoozing_row = None;
        // The dialog may have been open when a chat started to ask.
        let asking: HashSet<&ThreadId> = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| thread.status == ThreadStatus::NeedsApproval)
            .map(|thread| &thread.id)
            .collect();
        let (held, ids): (Vec<_>, Vec<_>) = ids.iter().cloned().partition(|id| asking.contains(id));
        if !held.is_empty() {
            let why = if held.len() == 1 {
                "Answer the approval request before snoozing this thread."
            } else {
                "Answer the approval requests before snoozing these threads."
            };
            self.notice = Some(why.into());
        }
        for group in self.open_last(&ids) {
            let onward = self.onward(&group[0], true);
            let reverts: Vec<_> = group
                .iter()
                .map(|id| undo::Revert::Place(id.clone(), self.settings.placement(id.as_str())))
                .collect();
            let listed: Vec<_> = group.iter().map(|id| id.as_str()).collect();
            match self.engine.snooze_threads(&listed, until) {
                Ok(settings) => {
                    self.settings = settings;
                    self.selection.retain(|id| !group.contains(id));
                    self.offer_undos("Snoozed", reverts, cx);
                    if let Some(onward) = onward {
                        self.go_onward(onward, cx);
                    }
                }
                Err(error) => self.fail("Couldn't snooze the thread", error),
            }
        }
        cx.notify();
    }

    pub(super) fn wake_thread(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        self.undo.forget(thread_id);
        match self.engine.wake_thread(thread_id.as_str()) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't wake the thread", error),
        }
        cx.notify();
    }

    /// Wakes due chats now and for as long as the window lives.
    pub(super) fn start_snooze_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let finder = engine.clone();
                let due = cx
                    .background_spawn(async move { finder.due_snoozes(now_ms()) })
                    .await;
                // The write happens here, like every other settings change.
                let alive = this.update(cx, |this, cx| {
                    this.sync_busy_terminals(cx);
                    let woken = due.and_then(|due| {
                        let settings = engine.wake_snoozed(&due, now_ms())?;
                        Ok(settings.map(|settings| (settings, due)))
                    });
                    match woken {
                        Ok(Some((settings, due))) => {
                            for (id, _) in due {
                                this.undo.forget(&id.into());
                            }
                            this.settings = settings;
                            cx.notify();
                        }
                        Ok(None) => {}
                        Err(error) => log::warn!("waking snoozed chats: {error}"),
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(WAKE_CHECK).await;
            }
        })
        .detach();
    }

    /// Every snooze choice at once, for the menu's "Custom…".
    pub(super) fn open_snooze_dialog(
        &mut self,
        thread_ids: Vec<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let dialog = cx.new(|cx| {
            let custom = cx.new(|cx| InputState::new(window, cx).placeholder("Custom time"));
            let typed = cx.subscribe_in(
                &custom,
                window,
                |this: &mut SnoozeDialog, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.invalid = false;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } if this.submit_custom(cx) => {
                        window.close_dialog(cx)
                    }
                    _ => {}
                },
            );
            SnoozeDialog {
                owner,
                threads: thread_ids,
                custom,
                invalid: false,
                _typed: typed,
            }
        });
        let title = match dialog.read(cx).threads.len() {
            1 => "Snooze thread",
            _ => "Snooze threads",
        };
        crate::dialogs::form(window, cx, move |form, _, _| {
            form.title(title)
                .description("Choose when snoozed threads return to your inbox.")
                .width(px(448.))
                .child(dialog.clone())
        });
    }

    /// When a thread can come back.
    pub(super) fn snooze_entries(
        owner: &WeakEntity<Self>,
        thread_ids: &[ThreadId],
        settings: &AppSettings,
        now: i64,
    ) -> Vec<Entry> {
        let snooze = |label: SharedString, until: Option<i64>| {
            let (owner, ids) = (owner.clone(), thread_ids.to_vec());
            Entry::new(label).run(move |_, cx| {
                let _ = owner.update(cx, |this, cx| this.snooze_all(&ids, until, cx));
            })
        };
        let presets = perihelion_engine::snooze_presets(&settings.snooze_presets, now);
        let mut rows: Vec<Entry> = presets
            .into_iter()
            .map(|preset| snooze(preset.label.into(), Some(preset.until)).detail(Some(preset.when)))
            .collect();
        let (owner_, ids) = (owner.clone(), thread_ids.to_vec());
        let custom = Entry::new("Custom…").run(move |window, cx| {
            let _ = owner_.update(cx, |this, cx| {
                this.open_snooze_dialog(ids.clone(), window, cx)
            });
        });
        rows.push(if rows.is_empty() {
            custom
        } else {
            custom.separated()
        });
        rows.push(snooze("Indefinitely".into(), None));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_dialog_offers_the_saved_options(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.settings.snooze_presets =
                    vec![perihelion_engine::SnoozePresetSetting::After { minutes: 30 }];
                view.open_snooze_dialog(vec![ids[0].clone()], window, cx)
            });
            window.render_frame(app);
            assert!(window.try_find(("snooze-preset", 0usize)).is_some());
            assert!(window.try_find(("snooze-preset", 1usize)).is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_dialog_snoozes_and_a_due_chat_wakes_by_itself(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_snooze_dialog(vec![ids[0].clone()], window, cx)
            });
            window.render_frame(app);
            window.click("snooze-indefinitely", app);
            window.render_frame(app);
            let settings = &owner.read(app).settings;
            assert_eq!(settings.snoozed_threads, [ids[0].to_string()]);
            assert_eq!(settings.snooze_marks[ids[0].as_str()].until, None);
            owner.update(app, |view, cx| view.snooze_thread(&ids[0], Some(1), cx));
        })
        .unwrap();
        cx.executor().advance_clock(WAKE_CHECK * 2);
        cx.run_until_parked();
        cx.update(|app| assert!(owner.read(app).settings.snoozed_threads.is_empty()));
    }

    #[gpui_kit::test]
    fn enter_on_a_bad_custom_time_keeps_the_dialog(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_snooze_dialog(vec![ids[0].clone()], window, cx)
            });
            window.render_frame(app);
            // The field sits left of its button.
            let button = window.find("snooze-custom").bounds();
            let field = gpui_kit::point(button.left() - px(60.), button.center().y);
            window.drag(field, field, app);
        })
        .unwrap();
        // Whether the dialog is still open after these keys, and the chat snoozed.
        let mut press = |keys: &[&str]| {
            for key in keys {
                cx.update_window(window, |_, window, app| {
                    window.render_frame(app);
                    window.press(key, app);
                })
                .unwrap();
                cx.run_until_parked();
            }
            cx.update_window(window, |_, window, app| {
                let snoozed = !owner.read(app).settings.snoozed_threads.is_empty();
                (window.has_active_dialog(app), snoozed)
            })
            .unwrap()
        };
        assert_eq!(press(&["n", "o", "enter"]), (true, false));
        let good = press(&["backspace", "backspace", "4", "5", "m", "enter"]);
        assert_eq!(good, (false, true));
        owner.read_with(cx, |view, _| {
            let mark = &view.settings.snooze_marks[ids[0].as_str()];
            assert!(mark.until.is_some());
        });
    }

    #[gpui_kit::test]
    fn a_chat_waiting_for_approval_can_t_be_snoozed(cx: &mut TestAppContext) {
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                let mut thread = view.engine.store().get_thread(&ids[0]).unwrap().unwrap();
                thread.status = ThreadStatus::NeedsApproval;
                view.engine.store().update_thread(&thread).unwrap();
                view.reload_projects();
                view.snooze_thread(&ids[0], None, cx);
                assert!(view.settings.snoozed_threads.is_empty());
                assert!(!view.undo.pending());
            });
        });
    }
}
