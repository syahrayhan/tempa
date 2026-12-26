//! Press "Settle", "Bring back" or "Wake" on a row and drag over its neighbours
//! to act on the whole range, as in T3 Code. Escape, or a release outside the
//! list, does nothing.

use super::sidebar::{Entry, thread_key};
use super::*;
use gpui_kit::{DragMoveEvent, Stateful};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepAction {
    Settle,
    Unsettle,
    Wake,
}

impl SweepAction {
    fn label(self) -> &'static str {
        match self {
            Self::Settle => "Settle",
            Self::Unsettle => "Bring back",
            Self::Wake => "Wake",
        }
    }
}

/// The button that was pressed: its action, its list and its chat.
#[derive(Clone)]
pub(super) struct SweepFrom {
    pub(super) action: SweepAction,
    pub(super) section: &'static str,
    pub(super) thread: ThreadId,
}

/// The drag in flight, drawn at the pointer. It lives as long as the drag does.
pub(super) struct Sweep {
    from: SweepFrom,
    /// The row the pointer was last over.
    to: (&'static str, ThreadId),
    /// The pointer is over the list.
    inside: bool,
    _escape: Subscription,
}

impl Render for Sweep {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_xs()
            .child(self.from.action.label())
    }
}

impl Workspace {
    /// `button` as the start of a sweep.
    pub(super) fn sweep_handle(
        &self,
        button: impl IntoElement,
        from: SweepFrom,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui_kit::Div> {
        let owner = cx.entity().downgrade();
        let id = format!("sweep-{}", thread_key(from.section, &from.thread));
        div()
            .id(SharedString::from(id))
            .on_drag(from, move |from, _, _, cx| {
                let from = from.clone();
                let sweep = cx.new(|cx| Sweep {
                    to: (from.section, from.thread.clone()),
                    from,
                    inside: true,
                    _escape: cx.intercept_keystrokes(|event, window, cx| {
                        if event.keystroke.key == "escape" && cx.stop_active_drag(window) {
                            cx.stop_propagation();
                        }
                    }),
                });
                let _ = owner.update(cx, |this, cx| {
                    this.sweep = Some(sweep.downgrade());
                    cx.notify();
                });
                sweep
            })
            .child(button)
    }

    /// The pointer of a sweep is over a row, or the list it left.
    pub(super) fn sweep_over<T>(
        &mut self,
        event: &DragMoveEvent<T>,
        row: Option<(&'static str, &ThreadId)>,
        cx: &mut Context<Self>,
    ) {
        let Some(sweep) = self.sweep.as_ref().and_then(|sweep| sweep.upgrade()) else {
            return;
        };
        let over = event.bounds.contains(&event.event.position);
        sweep.update(cx, |sweep, _| match row {
            Some((section, thread)) if over => sweep.to = (section, thread.clone()),
            Some(_) => {}
            None => sweep.inside = over,
        });
        cx.notify();
    }

    /// The rows a release would act on: from the pressed one to the one under the
    /// pointer, in the pressed row's list, where the action applies.
    pub(super) fn swept(&self, cx: &App) -> Vec<(&'static str, ThreadId)> {
        let Some(sweep) = self.sweep.as_ref().and_then(|sweep| sweep.upgrade()) else {
            return Vec::new();
        };
        let sweep = sweep.read(cx);
        if !sweep.inside {
            return Vec::new();
        }
        let rows: Vec<_> = self
            .sidebar_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Row((thread, _), section, _) => Some((section, thread)),
                _ => None,
            })
            .collect();
        let at = |section, id: &ThreadId| {
            rows.iter()
                .position(|(listed, thread)| *listed == section && thread.id == *id)
        };
        let (Some(from), Some(to)) = (
            at(sweep.from.section, &sweep.from.thread),
            at(sweep.to.0, &sweep.to.1),
        ) else {
            return Vec::new();
        };
        rows[from.min(to)..=from.max(to)]
            .iter()
            .filter(|(section, thread)| {
                let flags = self.thread_flags(thread);
                *section == sweep.from.section
                    && match sweep.from.action {
                        SweepAction::Settle => !flags.busy && !flags.snoozed && !flags.settled,
                        SweepAction::Unsettle => !flags.busy && !flags.snoozed && flags.settled,
                        SweepAction::Wake => flags.snoozed,
                    }
            })
            .map(|(section, thread)| (*section, thread.id.clone()))
            .collect()
    }

    /// The release over the list.
    pub(super) fn apply_sweep(&mut self, from: &SweepFrom, cx: &mut Context<Self>) {
        let mut swept = self.swept(cx);
        self.sweep = None;
        // The open chat last, so that the one gone on to is not about to settle.
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        swept.sort_by_key(|(_, id)| open.as_ref() == Some(id));
        for (_, id) in swept {
            match from.action {
                SweepAction::Settle => self.settle_thread(&id, true, cx),
                SweepAction::Unsettle => self.settle_thread(&id, false, cx),
                SweepAction::Wake => self.wake_thread(&id, cx),
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
        Point, TestAppContext,
    };

    /// Presses "Settle" on the first of three chats and drags to the second.
    fn sweep_two(
        owner: &Entity<Workspace>,
        window: AnyWindowHandle,
        ids: &[ThreadId],
        escape: bool,
        cx: &mut TestAppContext,
    ) {
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.hovered_row = Some(format!("row-thread-{}", ids[0]).into());
                cx.notify();
            })
        });
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let center =
                |window: &Window, id: String| window.find(SharedString::from(id)).bounds().center();
            let from = center(window, format!("settle-thread-{}", ids[0]));
            let to = center(window, format!("thread-{}", ids[1]));
            let send = |window: &mut Window, app: &mut App, event: PlatformInput| {
                window.dispatch_event(event, app);
                window.render_frame(app);
            };
            let moved = |position: Point<Pixels>| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                })
            };
            send(window, app, moved(from));
            let down = MouseDownEvent {
                position: from,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            };
            send(window, app, PlatformInput::MouseDown(down));
            send(window, app, moved(to));
            send(window, app, moved(to));
            assert_eq!(owner.read(app).swept(app).len(), 2);
            if escape {
                window.press("escape", app);
                window.render_frame(app);
                assert!(!app.has_active_drag());
            }
            let up = MouseUpEvent {
                position: to,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            };
            send(window, app, PlatformInput::MouseUp(up));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_drag_from_settle_settles_the_range_and_escape_leaves_it(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        let settled = |cx: &mut TestAppContext| {
            owner.read_with(cx, |view, _| {
                ids.iter()
                    .filter(|id| view.list_of(id) == Some(perihelion_engine::SidebarList::Settled))
                    .count()
            })
        };
        sweep_two(&owner, window, &ids, true, cx);
        assert_eq!(settled(cx), 0);
        sweep_two(&owner, window, &ids, false, cx);
        assert_eq!(settled(cx), 2);
        owner.read_with(cx, |view, _| {
            assert_ne!(
                view.list_of(&ids[2]),
                Some(perihelion_engine::SidebarList::Settled)
            );
        });
    }
}
