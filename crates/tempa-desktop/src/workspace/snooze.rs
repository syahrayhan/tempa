//! The snooze menu, the snooze dialog, and waking chats whose time has come.

use super::*;
use gpui_kit::component::WindowExt as _;

/// How often snoozed chats are checked for their wake time.
const WAKE_CHECK: Duration = Duration::from_secs(5);

/// What the custom field accepts.
const CUSTOM_HINT: &str = "45m, 3h, 2d, 17:30 or 2026-12-31 09:00";

struct SnoozeDialog {
    owner: WeakEntity<Workspace>,
    thread: ThreadId,
    custom: Entity<InputState>,
    invalid: bool,
    _submit: Subscription,
}

impl SnoozeDialog {
    fn pick(&mut self, until: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        let thread = self.thread.clone();
        let _ = self
            .owner
            .update(cx, |ws, cx| ws.snooze_thread(&thread, until, cx));
        window.close_dialog(cx);
    }

    fn pick_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.custom.read(cx).value().to_string();
        match tempa_engine::parse_snooze_until(&text, now_ms()) {
            Some(until) => self.pick(Some(until), window, cx),
            None => {
                self.invalid = true;
                cx.notify();
            }
        }
    }
}

impl Render for SnoozeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let presets = tempa_engine::snooze_presets(now_ms());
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
                            .child(preset.label)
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
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick_custom(window, cx)),
                            ),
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
        let before = self.settings.placement(thread_id.as_str());
        match self.engine.snooze_thread(thread_id.as_str(), until) {
            Ok(settings) => {
                self.settings = settings;
                let revert = undo::Revert::Place(thread_id.clone(), before);
                self.offer_undo("Snoozed", revert, cx);
            }
            Err(error) => self.fail("Couldn't snooze the thread", error),
        }
        cx.notify();
    }

    pub(super) fn wake_thread(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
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
                let engine = engine.clone();
                let woken = cx
                    .background_spawn(async move { engine.wake_due_snoozes(now_ms()) })
                    .await;
                let alive = this.update(cx, |this, cx| match woken {
                    Ok(Some(settings)) => {
                        this.settings = settings;
                        cx.notify();
                    }
                    Ok(None) => {}
                    Err(error) => log::warn!("waking snoozed chats: {error}"),
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(WAKE_CHECK).await;
            }
        })
        .detach();
    }

    /// Every snooze choice at once, for the sidebar's hover button and the
    /// menu's "Custom…".
    pub(super) fn open_snooze_dialog(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let dialog = cx.new(|cx| {
            let custom = cx.new(|cx| InputState::new(window, cx).placeholder("Custom time"));
            let submit = cx.subscribe_in(
                &custom,
                window,
                |this: &mut SnoozeDialog, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.pick_custom(window, cx),
                    InputEvent::Change => {
                        this.invalid = false;
                        cx.notify();
                    }
                    _ => {}
                },
            );
            SnoozeDialog {
                owner,
                thread: thread_id,
                custom,
                invalid: false,
                _submit: submit,
            }
        });
        window.open_dialog(cx, move |frame, window, _| {
            frame
                .title("Snooze thread")
                .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(360.)))
                .child(dialog.clone())
        });
    }

    /// The snooze entry of a thread's menu.
    pub(super) fn snooze_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        snoozed: bool,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let (owner, id) = (owner.clone(), thread_id.clone());
        if snoozed {
            return menu.item(render::context_menu::command("Wake thread").on_click(
                move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.wake_thread(&id, cx));
                },
            ));
        }
        menu.submenu("Snooze thread", window, cx, move |menu, _, _| {
            let snooze = |label: SharedString, until: Option<i64>| {
                let (owner, id) = (owner.clone(), id.clone());
                render::context_menu::command(label).on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.snooze_thread(&id, until, cx));
                })
            };
            let menu =
                tempa_engine::snooze_presets(now_ms())
                    .into_iter()
                    .fold(menu, |menu, preset| {
                        let label = format!("{} ({})", preset.label, preset.when);
                        menu.item(snooze(label.into(), Some(preset.until)))
                    });
            let (owner, id) = (owner.clone(), id.clone());
            menu.separator()
                .item(
                    render::context_menu::command("Custom…").on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.open_snooze_dialog(id.clone(), window, cx)
                        });
                    }),
                )
                .item(snooze("Indefinitely".into(), None))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_dialog_snoozes_and_a_due_chat_wakes_by_itself(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_snooze_dialog(ids[0].clone(), window, cx)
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
}
