//! Moving around with the keyboard: F6 and Shift+F6 between the window's
//! areas, and the focus of the sidebar's list.

use super::*;
use gpui_kit::{FocusHandle, ScrollHandle, component::WindowExt as _};
use std::cell::RefCell;

/// A part of the window that F6 moves to, in the order it visits them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Area {
    Sidebar,
    Conversation,
    Composer,
    Dock,
    Terminal,
    /// The toasts, while one is up.
    Toasts,
}

/// The focus handles of the window's areas and of the sidebar's lines.
pub(super) struct Areas {
    pub(super) sidebar: FocusHandle,
    pub(super) conversation: FocusHandle,
    pub(super) dock: FocusHandle,
    pub(super) terminal: FocusHandle,
    /// What had the focus in each area when F6 left it, by [`Area`].
    last: [Option<FocusHandle>; 6],
    /// The active shell when F6 left the shells.
    last_shell: Option<gpui_kit::EntityId>,
    /// Each line of the sidebar's list by element id, with its place there.
    rows: RefCell<HashMap<SharedString, (FocusHandle, usize)>>,
    /// The line the keyboard is on, itself or through one of its buttons.
    pub(super) keyboard_row: Option<SharedString>,
    pub(super) list_scroll: ScrollHandle,
}

impl Areas {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            sidebar: cx.focus_handle(),
            conversation: cx.focus_handle(),
            dock: cx.focus_handle(),
            terminal: cx.focus_handle(),
            last: Default::default(),
            last_shell: None,
            rows: Default::default(),
            keyboard_row: None,
            list_scroll: ScrollHandle::new(),
        }
    }

    /// The focus handle of the list line `key`, drawn as the list's `at`th child.
    pub(super) fn row(&self, key: &SharedString, at: usize, cx: &mut App) -> FocusHandle {
        let mut rows = self.rows.borrow_mut();
        let row = rows
            .entry(key.clone())
            .or_insert_with(|| (cx.focus_handle().tab_stop(true), at));
        row.1 = at;
        row.0.clone()
    }

    pub(super) fn row_is_focused(&self, key: &SharedString, window: &Window) -> bool {
        self.rows
            .borrow()
            .get(key)
            .is_some_and(|(handle, _)| handle.is_focused(window))
    }

    /// Focuses the line `key` and scrolls it into view.
    pub(super) fn focus_row(&self, key: &SharedString, window: &mut Window, cx: &mut App) {
        if let Some((handle, at)) = self.rows.borrow().get(key) {
            self.list_scroll.scroll_to_item(*at);
            handle.focus(window, cx);
        }
    }

    /// Notes which line holds the focus, so it can show its buttons.
    pub(super) fn note_focused_row(&mut self, window: &Window, cx: &App) {
        self.keyboard_row = self
            .rows
            .borrow()
            .iter()
            .find(|(_, (handle, _))| handle.contains_focused(window, cx))
            // A row that was clicked keeps the focus too, but not its buttons.
            .filter(|(_, (handle, _))| {
                window.last_input_was_keyboard() || !handle.is_focused(window)
            })
            .map(|(key, _)| key.clone());
    }
}

impl Workspace {
    /// Whether no control has the focus, so that keys meant for the chat apply.
    pub(super) fn idle_focus(&self, window: &Window) -> bool {
        [
            &self.focus_handle,
            &self.areas.sidebar,
            &self.areas.conversation,
            &self.areas.dock,
            &self.areas.terminal,
        ]
        .into_iter()
        .any(|handle| handle.is_focused(window))
    }

    fn area_shown(&self, area: Area, window: &Window) -> bool {
        match area {
            Area::Sidebar => self.sidebar_open,
            Area::Dock => self.right_panel_shown(),
            Area::Toasts => self.toasts.any(&self.chats_on_screen()),
            _ if self.chat_covered(window) => false,
            Area::Conversation => true,
            Area::Composer => self.panel == Panel::Chat && self.open.is_some(),
            Area::Terminal => self.terminal_open && self.active_terminal_view().is_some(),
        }
    }

    /// Gives the focus a place when the control holding it left the screen:
    /// without one, no shortcut would reach the window.
    pub(super) fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The kit looks after its own.
        if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
            return;
        }
        match window.focus_lost_restore_target(cx) {
            Some(near) if near != self.focus_handle => near.focus(window, cx),
            _ => self.focus_content(window, cx),
        }
    }

    pub(super) fn area_handle(&self, area: Area, cx: &App) -> FocusHandle {
        match area {
            Area::Sidebar => self.areas.sidebar.clone(),
            Area::Conversation => self.areas.conversation.clone(),
            Area::Composer => self.composer.read(cx).focus_handle(cx),
            Area::Dock => self.areas.dock.clone(),
            Area::Terminal => self.areas.terminal.clone(),
            Area::Toasts => self.toasts.focus.clone(),
        }
    }

    /// The area holding the focus. The composer sits inside the conversation,
    /// so it is asked first.
    pub(super) fn focused_area(&self, window: &Window, cx: &App) -> Option<Area> {
        use Area::*;
        [Composer, Sidebar, Dock, Terminal, Conversation, Toasts]
            .into_iter()
            .find(|area| {
                self.area_shown(*area, window)
                    && self.area_handle(*area, cx).contains_focused(window, cx)
            })
    }

    /// Moves the focus to the next (`forward`) or previous area on screen.
    pub(super) fn cycle_area(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.covered(cx) {
            return;
        }
        use Area::*;
        let areas: Vec<Area> = [Sidebar, Conversation, Composer, Dock, Terminal, Toasts]
            .into_iter()
            .filter(|area| self.area_shown(*area, window))
            .collect();
        let from = self.focused_area(window, cx);
        if let Some(from) = from {
            self.areas.last[from as usize] = window.focused(cx);
            if self.shows_shells(from) {
                self.areas.last_shell = self.active_terminal_view().map(Entity::entity_id);
            }
        }
        let len = areas.len();
        let ix = match from.and_then(|from| areas.iter().position(|area| *area == from)) {
            Some(ix) if forward => (ix + 1) % len,
            Some(ix) => (ix + len - 1) % len,
            None if forward => 0,
            None => len - 1,
        };
        self.focus_area(areas[ix], window, cx);
        cx.notify();
    }

    pub(super) fn shows_shells(&self, area: Area) -> bool {
        area == Area::Terminal || area == Area::Dock && self.surface() == Some(Surface::Terminal)
    }

    /// Focuses what `area` last had, or its main control.
    fn focus_area(&mut self, area: Area, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.area_handle(area, cx);
        let shell = self
            .active_terminal_view()
            .filter(|_| self.shows_shells(area))
            .cloned();
        // Another pane may be the active one by now: keys go to that one.
        let moved = shell
            .as_ref()
            .is_some_and(|shell| self.areas.last_shell != Some(shell.entity_id()));
        if !moved
            && let Some(last) = &self.areas.last[area as usize]
            && handle.contains(last, window)
        {
            last.clone().focus(window, cx);
            return;
        }
        if area == Area::Sidebar
            && let Some(row) = self.current_row()
        {
            self.areas.focus_row(&row, window, cx);
            return;
        }
        if let Some(terminal) = shell {
            terminal.read(cx).focus_handle().focus(window, cx);
            return;
        }
        if area == Area::Toasts
            && let Some(toast) = self.toasts.front_focus(&self.chats_on_screen())
        {
            toast.focus(window, cx);
            return;
        }
        handle.focus(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn f6_visits_the_areas_on_screen_and_back(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let mut press = |key: &str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
                window.render_frame(app);
                owner.read(app).focused_area(window, app)
            })
            .unwrap()
        };
        let visited: Vec<_> = (0..4).map(|_| press("f6")).collect();
        use Area::*;
        // A new window starts in the composer.
        let expected = [Sidebar, Conversation, Composer, Sidebar].map(Some);
        assert_eq!(visited, expected);
        assert_eq!(press("shift-f6"), Some(Composer));
    }

    #[gpui_kit::test]
    fn the_keyboard_browses_the_sidebar(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let mut press = |key: &str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let view = owner.read(app);
                let open = view.open.as_ref().unwrap().thread.id.clone();
                let row = view.areas.keyboard_row.clone();
                // Whether the row itself holds the focus, not something in it.
                let on_row = row
                    .as_ref()
                    .is_some_and(|row| view.areas.row_is_focused(row, window));
                (open, row, view.renaming_thread.is_some(), on_row)
            })
            .unwrap()
        };
        let row = |ix: usize| Some(SharedString::from(format!("thread-{}", ids[ix])));
        // F6 from the composer to the list lands on the open chat.
        assert_eq!(press("f6"), (ids[0].clone(), row(0), false, true));
        assert_eq!(press("down"), (ids[0].clone(), row(1), false, true));
        assert_eq!(press("down"), (ids[0].clone(), row(1), false, true));
        assert_eq!(press("up"), (ids[0].clone(), row(0), false, true));
        press("down");
        assert_eq!(press("enter").0, ids[1]);
        // Enter focused the composer; F6 returns to the row left behind.
        assert_eq!(press("f6").1, row(1));
        // Shift+F10 opens the row's menu, which takes the focus until Escape.
        assert!(!press("shift-f10").3);
        assert!(press("escape").3);
        // Tab goes on from the row to its buttons, which stay on show.
        assert_eq!(press("tab").1, row(1));
        press("shift-tab");
        assert!(press("f2").2, "F2 renames the focused chat");
    }

    #[gpui_kit::test]
    fn a_nudge_of_the_mouse_keeps_the_focused_button_of_a_row_on_show(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        for key in ["f6", "tab"] {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
            })
            .unwrap();
            cx.run_until_parked();
        }
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.hover(SharedString::from(format!("thread-{}", ids[1])), app);
            window.render_frame(app);
            window.render_frame(app);
            assert!(!window.last_input_was_keyboard());
            let row = SharedString::from(format!("thread-{}", ids[0]));
            assert_eq!(owner.read(app).areas.keyboard_row, Some(row.clone()));
            let button = SharedString::from(format!("snooze-{row}"));
            assert!(window.try_find(button).is_some());
        })
        .unwrap();
    }
}
