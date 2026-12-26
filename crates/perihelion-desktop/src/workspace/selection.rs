//! Several chats at once in the sidebar, as in T3 Code: Cmd-click (Ctrl elsewhere)
//! adds or takes one, Shift-click a range, and Escape or a plain click lets go.

use std::collections::HashSet;

use gpui_kit::{Context, Modifiers, Window};
use perihelion_core::ThreadId;

use super::Workspace;
use super::sidebar::Entry;
use super::thread_row::RowKind;

/// The chats picked in the sidebar.
#[derive(Default)]
pub(super) struct Selection {
    ids: HashSet<ThreadId>,
    /// Where a Shift-click starts from.
    anchor: Option<ThreadId>,
}

impl Selection {
    pub(super) fn contains(&self, id: &ThreadId) -> bool {
        self.ids.contains(id)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }

    #[cfg(test)]
    pub(super) fn pick(&mut self, id: &ThreadId) {
        self.ids.insert(id.clone());
    }

    /// Lets go of the chats that are gone.
    pub(super) fn retain(&mut self, there: impl Fn(&ThreadId) -> bool) {
        self.ids.retain(&there);
        self.anchor = self.anchor.take().filter(there);
    }

    /// Cmd-click. The open chat looks selected, so a new selection starts from it.
    fn toggle(&mut self, id: &ThreadId, open: Option<&ThreadId>) {
        match open.filter(|open| self.ids.is_empty() && *open != id) {
            Some(open) => {
                self.ids.extend([open.clone(), id.clone()]);
            }
            None if self.ids.remove(id) => {
                self.anchor = self.anchor.take().filter(|anchor| anchor != id);
                return;
            }
            None => {
                self.ids.insert(id.clone());
            }
        }
        self.anchor = Some(id.clone());
    }

    /// Shift-click, over `order` as the rows are on screen.
    fn range(&mut self, id: &ThreadId, order: &[ThreadId], open: Option<&ThreadId>) {
        let anchor = if self.ids.is_empty() {
            open.cloned()
        } else {
            self.anchor.clone()
        };
        let at = |id: &ThreadId| order.iter().position(|row| row == id);
        match anchor.as_ref().and_then(at).zip(at(id)) {
            Some((from, to)) => {
                let span = &order[from.min(to)..=from.max(to)];
                self.ids.extend(span.iter().cloned());
                self.anchor = anchor;
            }
            None => {
                self.ids.insert(id.clone());
                self.anchor = Some(id.clone());
            }
        }
    }
}

impl Workspace {
    /// The rows that can be picked, top to bottom.
    pub(super) fn selectable(&self) -> Vec<ThreadId> {
        self.sidebar_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Row(_, _, RowKind::Draft) => None,
                Entry::Row((thread, _), ..) => Some(thread.id.clone()),
                _ => None,
            })
            .collect()
    }

    /// A click on a chat's row: with a modifier it picks, else it opens.
    pub(super) fn click_row(
        &mut self,
        id: &ThreadId,
        kind: RowKind,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let toggles = modifiers.secondary(cx);
        if kind == RowKind::Draft || !(toggles || modifiers.shift) {
            self.selection.clear();
            self.open_thread(id, window, cx);
            return;
        }
        let order = self.selectable();
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let open = open.filter(|open| order.contains(open));
        if toggles {
            self.selection.toggle(id, open.as_ref());
        } else {
            self.selection.range(id, &order, open.as_ref());
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::{press, window_with_chats};
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, SharedString, TestAppContext};

    fn id(name: &str) -> ThreadId {
        name.to_owned().into()
    }

    fn picked(selection: &Selection) -> Vec<String> {
        let mut ids: Vec<_> = selection.ids.iter().map(ToString::to_string).collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_toggle_starts_from_the_open_chat_and_takes_back() {
        let mut selection = Selection::default();
        selection.toggle(&id("b"), Some(&id("a")));
        assert_eq!(picked(&selection), ["a", "b"]);
        assert_eq!(selection.anchor, Some(id("b")));
        selection.toggle(&id("b"), Some(&id("a")));
        assert_eq!(picked(&selection), ["a"]);
        assert_eq!(selection.anchor, None);
        // Only a new selection takes the open chat along.
        selection.toggle(&id("c"), Some(&id("d")));
        assert_eq!(picked(&selection), ["a", "c"]);
        selection.clear();
        selection.toggle(&id("a"), Some(&id("a")));
        assert_eq!(picked(&selection), ["a"]);
    }

    #[test]
    fn a_range_keeps_its_anchor_and_needs_none() {
        let order = ["a", "b", "c", "d"].map(id);
        let mut selection = Selection::default();
        selection.range(&id("c"), &order, Some(&id("a")));
        assert_eq!(picked(&selection), ["a", "b", "c"]);
        assert_eq!(selection.anchor, Some(id("a")));
        selection.range(&id("d"), &order, None);
        assert_eq!(picked(&selection), ["a", "b", "c", "d"]);
        selection.clear();
        selection.range(&id("c"), &order, None);
        assert_eq!(picked(&selection), ["c"]);
        selection.range(&id("a"), &order, None);
        assert_eq!(picked(&selection), ["a", "b", "c"]);
        // A chat that is not listed is taken alone.
        selection.range(&id("z"), &order, None);
        assert_eq!(picked(&selection), ["a", "b", "c", "z"]);
        selection.retain(|chat| *chat != id("z"));
        assert_eq!((picked(&selection).len(), selection.anchor), (3, None));
    }

    fn click(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        chat: &ThreadId,
        modifiers: Modifiers,
    ) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let row = SharedString::from(format!("thread-{chat}"));
            let at = window.find(row).bounds().center();
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                    position: at,
                    modifiers,
                    button: gpui_kit::MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                app,
            );
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                    position: at,
                    modifiers,
                    button: gpui_kit::MouseButton::Left,
                    click_count: 1,
                }),
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn clicks_pick_rows_and_escape_or_a_plain_click_lets_go(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three", "Four"]);
        let ui = (&owner, window);
        let main = cx.update(|app| Modifiers::secondary_key(app));
        let count = |cx: &mut TestAppContext| owner.read_with(cx, |view, _| view.selection.len());
        click(cx, window, &ids[0], Modifiers::none());
        click(cx, window, &ids[2], Modifiers::shift());
        assert_eq!(count(cx), 3);
        owner.read_with(cx, |view, _| {
            assert_eq!(view.open.as_ref().unwrap().thread.id, ids[0]);
        });
        click(cx, window, &ids[1], main);
        assert_eq!(count(cx), 2);
        press(cx, ui, "escape");
        assert_eq!(count(cx), 0);
        click(cx, window, &ids[3], main);
        assert_eq!(count(cx), 2);
        click(cx, window, &ids[1], Modifiers::none());
        assert_eq!(count(cx), 0);
        click(cx, window, &ids[3], main);
        assert_eq!(count(cx), 2);
        press(cx, ui, "secondary-2");
        assert_eq!(count(cx), 0);
        // A chat that goes leaves the selection, and a filter starts over.
        click(cx, window, &ids[2], main);
        assert_eq!(count(cx), 2);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.engine.store().delete_thread(&ids[2]).unwrap();
                view.reload_projects();
                assert_eq!(view.selection.len(), 1);
                view.set_project_scope(Vec::new(), cx);
                assert!(view.selection.is_empty());
            })
        });
    }
}
