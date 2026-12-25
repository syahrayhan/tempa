//! "Edit from here": one dialog, with or without putting the files back.

use super::*;
use gpui_kit::NoAction;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::DialogFooter;

/// Around the dialog's buttons.
const BUTTONS: &str = "PerihelionEditFromHere";

/// Enter presses the button that has the focus: the dialog's own binding would
/// close it and leave the button unpressed.
pub(super) fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", NoAction, Some(BUTTONS))]);
}

impl Workspace {
    /// Checks whether the files can go back too, then asks.
    pub(super) fn edit_from_here(
        &mut self,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let (engine, thread) = (self.engine.clone(), open.thread.id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let (chat, item) = (thread.clone(), item_id.clone());
            let blocker = cx
                .background_executor()
                .spawn(async move { engine.file_rewind_blocker(&chat, &item) })
                .await
                .unwrap_or(Some(
                    "Files can't be reverted: the chat could not be checked.",
                ));
            let _ = this.update_in(cx, |this, window, cx| {
                let shown = this.open.as_ref();
                // A second press before the first was answered asks once.
                if shown.is_some_and(|open| open.thread.id == thread)
                    && !window.has_active_dialog(cx)
                {
                    this.ask_edit_from_here(item_id, blocker, window, cx);
                }
            });
        })
        .detach();
    }

    fn ask_edit_from_here(
        &mut self,
        item_id: ItemId,
        blocker: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut note = "Rewind chat to before this message. Your prompt returns to the \
                        composer. “Revert files too” also undoes your own edits."
            .to_owned();
        if let Some(why) = blocker {
            note = format!("{note} {why}");
        }
        let owner = cx.weak_entity();
        // Cancel takes the focus, as in T3 Code: Enter must not rewind.
        let cancel = cx.focus_handle();
        let focus = cancel.clone();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let rewind = |id: &'static str, label: &'static str, files: bool| {
                let (owner, item_id) = (owner.clone(), item_id.clone());
                Button::new(id).label(label).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ =
                        owner.update(cx, |this, cx| this.rewind_to(&item_id, files, window, cx));
                })
            };
            alert
                .title("Edit from here?")
                .description(note.clone())
                .footer(
                    div().w_full().key_context(BUTTONS).child(
                        DialogFooter::new()
                            .child(
                                Button::new("rewind-cancel")
                                    .outline()
                                    .label("Cancel")
                                    .track_focus(&focus)
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                rewind("rewind-revert-files", "Revert files too", true)
                                    .outline()
                                    .danger()
                                    .disabled(blocker.is_some()),
                            )
                            .child(
                                rewind("rewind-keep-changes", "Revert and keep changes", false)
                                    .primary(),
                            ),
                    ),
                )
        });
        // The dialog takes the focus as it opens.
        window.defer(cx, move |window, cx| cancel.focus(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::shortcuts::tests::window_with_chats;
    use gpui_kit::test::TestWindowExt as _;

    #[gpui_kit::test]
    fn the_dialog_says_why_files_stay_and_starts_on_cancel(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                let why = "Files can't be reverted: another chat works in this folder.";
                view.ask_edit_from_here(ItemId::generate(), Some(why), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(window.find("rewind-cancel").focused(), Some(true));
            assert_eq!(window.find("rewind-revert-files").disabled(), Some(true));
            assert_ne!(window.find("rewind-keep-changes").disabled(), Some(true));
            window.click("rewind-cancel", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("rewind-cancel").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn enter_presses_the_button_that_has_the_focus(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        // What each button leaves behind, `tabs` moves on from Cancel.
        let mut entered = |tabs: usize| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.open_thread(&ids[0], window, cx);
                    // A busy folder refuses a file revert, so the two differ.
                    let workdir = view.open.as_ref().unwrap().workdir.clone();
                    view.git_busy.update(cx, |busy, _| busy.insert(workdir));
                    view.notice = None;
                    view.ask_edit_from_here(ItemId::generate(), None, window, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            for _ in 0..tabs {
                cx.simulate_keystrokes(window, "tab");
            }
            let keystroke = gpui_kit::Keystroke::parse("enter").unwrap();
            let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
            visual.simulate_event(gpui_kit::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            visual.simulate_event(gpui_kit::KeyUpEvent { keystroke });
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                assert!(window.try_find("rewind-cancel").is_none(), "{tabs}");
            })
            .unwrap();
            cx.update(|app| owner.read(app).notice.clone().unwrap_or_default())
        };
        assert_eq!(entered(0), "");
        assert_eq!(entered(1), ANOTHER_GIT_STEP);
        assert!(entered(2).starts_with("Couldn't rewind the thread"));
    }
}
