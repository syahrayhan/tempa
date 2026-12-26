//! What the menu bar does beyond the workspace's own commands: the app menu, full screen,
//! checking for updates and pasting as text.

use gpui_kit::component::input as edit;

use super::*;

gpui_kit::actions!(
    perihelion_menu,
    [
        About,
        CheckForUpdates,
        Hide,
        HideOthers,
        ShowAll,
        ToggleFullScreen,
        BringAllToFront
    ]
);

pub(super) fn init(cx: &mut App) {
    cx.on_action(|_: &About, _| {
        #[cfg(target_os = "macos")]
        mac::about();
    });
    cx.on_action(|_: &BringAllToFront, _| {
        #[cfg(target_os = "macos")]
        mac::bring_all_to_front();
    });
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &ToggleFullScreen, cx| {
        in_active_window(cx, |window, _| window.toggle_fullscreen())
    });
    // Nothing nearer took it, so the cursor is not in the composer or a terminal.
    cx.on_action(|_: &PasteInline, cx| {
        if cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .is_some()
        {
            in_active_window(cx, paste_as_text);
        }
    });
    #[cfg(target_os = "macos")]
    {
        cx.bind_keys([
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        ]);
        mac::no_second_full_screen_item();
    }
}

fn in_active_window(cx: &mut App, act: impl FnOnce(&mut Window, &mut App) + 'static) {
    // The window is still busy with the action.
    cx.defer(move |cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, cx| act(window, cx));
        }
    });
}

fn paste_as_text(window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "macos")]
    if mac::web_view_pastes_as_text() {
        return;
    }
    window.dispatch_action(Box::new(edit::Paste), cx);
}

impl Workspace {
    pub(super) fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::Settings {
            self.open_settings(window, cx);
        }
        if let Some((view, _)) = &self.settings_view {
            view.clone()
                .update(cx, |view, cx| view.check_for_updates(window, cx));
        }
    }
}

/// AppKit's part. Each does nothing off the main thread, as in tests.
#[cfg(target_os = "macos")]
mod mac {
    use objc2::{MainThreadMarker, rc::Retained, runtime::NSObjectProtocol as _, sel};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{NSUserDefaults, ns_string};

    fn app() -> Option<Retained<NSApplication>> {
        MainThreadMarker::new().map(NSApplication::sharedApplication)
    }

    pub(super) fn about() {
        if let Some(app) = app() {
            app.orderFrontStandardAboutPanel(None);
        }
    }

    pub(super) fn bring_all_to_front() {
        if let Some(app) = app() {
            app.arrangeInFront(None);
        }
    }

    /// AppKit would add "Enter Full Screen" to the View menu beside the app's own item.
    pub(super) fn no_second_full_screen_item() {
        if MainThreadMarker::new().is_some() {
            NSUserDefaults::standardUserDefaults()
                .setBool_forKey(false, ns_string!("NSFullScreenMenuItemEverywhere"));
        }
    }

    /// A web page with the cursor pastes plain text itself; GPUI has no part in it.
    pub(super) fn web_view_pastes_as_text() -> bool {
        let Some(app) = app() else {
            return false;
        };
        let Some(first) = app.keyWindow().and_then(|window| window.firstResponder()) else {
            return false;
        };
        let paste = sel!(pasteAsPlainText:);
        // SAFETY: the selector takes a sender, and the responder says it answers it.
        first.respondsToSelector(paste)
            && unsafe { app.sendAction_to_from(paste, Some(&first), None) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{ClipboardItem, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn check_for_updates_opens_the_page_that_has_the_check(cx: &mut TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        for _ in 0..2 {
            cx.dispatch_action(window, CheckForUpdates);
            cx.run_until_parked();
            cx.update_window(window, |_, window, _| {
                assert!(window.find("check-app-update").visible());
            })
            .unwrap();
            assert!(owner.read_with(cx, |view, _| view.panel == Panel::Settings));
        }
    }

    #[gpui_kit::test]
    fn paste_as_text_goes_where_the_cursor_is(cx: &mut TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("words".into())));
        let (composer, find) = owner.read_with(cx, |view, _| {
            (view.composer.clone(), view.find_input.clone())
        });
        // With the cursor in the chat's search, the message stays as it is.
        cx.update_window(window, |_, window, cx| {
            window.activate_window();
            owner.update(cx, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.open_thread_find(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.dispatch_action(window, PasteInline);
        cx.run_until_parked();
        assert_eq!(
            find.read_with(cx, |state, _| state.value().to_string()),
            "words"
        );
        assert_eq!(
            composer.read_with(cx, |state, _| state.value().to_string()),
            ""
        );
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn the_dock_badge_counts_posted_notices_and_clears_on_a_look(cx: &mut TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use crate::notifications::NoticeKind;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let notify = |cx: &mut TestAppContext| {
            owner.update(cx, |view, cx| {
                view.settings.desktop_notifications = true;
                view.settings.notification_sound = false;
                view.notify_thread(&ids[0], NoticeKind::Other, "waits", cx);
            });
            cx.read(crate::dock_badge::count)
        };
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        gpui_kit::VisualTestContext::from_window(window, cx).deactivate_window();
        assert_eq!(notify(cx), 1);
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(crate::dock_badge::count), 0);
        // In front, nothing is posted, so nothing is counted.
        assert_eq!(notify(cx), 0);
        gpui_kit::VisualTestContext::from_window(window, cx).deactivate_window();
        assert_eq!(notify(cx), 1);
        owner.update(cx, |view, cx| {
            let mut off = view.settings.clone();
            off.desktop_notifications = false;
            view.apply_settings(off, cx);
        });
        assert_eq!(cx.read(crate::dock_badge::count), 0);
    }
}
