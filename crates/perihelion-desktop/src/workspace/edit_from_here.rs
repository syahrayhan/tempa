//! "Edit from here": one dialog, with or without putting the files back.

use super::*;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::DialogFooter;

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
                if this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread)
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
}
