//! A chat followed in a window of its own (beta, off until switched on in Labs).
//! The window shows the transcript as it grows. The composer stays in the main
//! window, so one chat never has two of them.
// shortcut: turns and the background loops belong to the one Workspace. Give the
// window a composer, terminal and side panel once turns live outside it.

use super::*;
use gpui_kit::{AnyWindowHandle, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions, size};

/// A chat with a window of its own.
pub(super) struct Popout {
    pane: split::SplitPane,
    window: Option<AnyWindowHandle>,
}

struct PopoutView {
    // Weak, so that closing the main window ends the workspace and this one.
    owner: WeakEntity<Workspace>,
    thread: ThreadId,
    _subscriptions: [gpui_kit::Subscription; 3],
}

impl Workspace {
    /// The split pane and the window that follow `thread_id`.
    pub(super) fn panes_of<'a>(
        &'a mut self,
        thread_id: &'a ThreadId,
    ) -> impl Iterator<Item = &'a mut split::SplitPane> {
        self.split
            .iter_mut()
            .chain(self.popouts.values_mut().map(|popout| &mut popout.pane))
            .filter(move |pane| pane.thread.id == *thread_id)
    }

    /// Re-reads the followed chats from the store.
    pub(super) fn reload_popouts(&mut self) {
        for (thread_id, popout) in &mut self.popouts {
            if let Ok(view) = self.engine.thread_view(thread_id) {
                popout.pane.thread = view.thread;
                popout.pane.items = view.items;
                popout.pane.scroll_to_bottom();
            }
        }
    }

    /// Closes the windows of chats that went away.
    pub(super) fn drop_popouts(
        &mut self,
        gone: impl Fn(&ThreadId) -> bool,
        cx: &mut Context<Self>,
    ) {
        self.popouts.retain(|thread_id, _| !gone(thread_id));
        cx.notify();
    }

    pub(super) fn pop_out_open(&mut self, cx: &mut Context<Self>) {
        if let Some(thread_id) = self.open.as_ref().map(|open| open.thread.id.clone()) {
            self.pop_out(&thread_id, cx);
        }
    }

    pub(super) fn pop_out(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if !self.settings.thread_popout_windows {
            self.notice = Some("Turn on Thread pop-out windows in Settings, Labs.".into());
            return cx.notify();
        }
        if let Some(popout) = self.popouts.get(thread_id) {
            if let Some(window) = popout.window {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            }
            return;
        }
        let pane = match self.engine.thread_view(thread_id) {
            Ok(view) => split::SplitPane::new(view),
            Err(error) => {
                self.fail("Couldn't pop out the chat", error);
                return cx.notify();
            }
        };
        let title = SharedString::from(pane.thread.title.clone());
        self.unseen.remove(thread_id);
        self.popouts
            .insert(thread_id.clone(), Popout { pane, window: None });
        cx.notify();
        let (owner, thread_id) = (cx.entity(), thread_id.clone());
        // Opening a window draws it, which reads this view: not while it is being updated.
        cx.defer(move |cx| open_popout(owner, thread_id, title, cx));
    }

    /// Closes the window and shows its chat in the main one.
    fn return_popout(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        self.popouts.remove(thread_id);
        cx.notify();
        let (main, thread_id) = (self.window_handle, thread_id.clone());
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                window.activate_window();
                let _ = owner.update(cx, |this, cx| {
                    this.open_thread_inner(&thread_id, false, window, cx)
                });
            });
        });
    }

    pub(super) fn popout_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        cx: &mut App,
    ) -> PopupMenu {
        let Some((on, popped)) = owner.upgrade().map(|owner| {
            let this = owner.read(cx);
            (
                this.settings.thread_popout_windows,
                this.popouts.contains_key(thread_id),
            )
        }) else {
            return menu;
        };
        if !on && !popped {
            return menu;
        }
        let (owner, thread_id) = (owner.clone(), thread_id.clone());
        let label = if popped {
            "Return to main window"
        } else {
            "Pop out into window"
        };
        menu.item(
            render::context_menu::command(label).on_click(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    if popped {
                        this.return_popout(&thread_id, cx)
                    } else {
                        this.pop_out(&thread_id, cx)
                    }
                });
            }),
        )
    }

    fn render_popout(
        &mut self,
        thread_id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = &self.popouts.get(thread_id)?.pane;
        // The main window's copy is the fresher one while the chat is open there.
        let items = match &self.open {
            Some(open) if open.thread.id == *thread_id => &open.items,
            _ => &pane.items,
        };
        let (running, waiting) = self.split_state(thread_id);
        let status = if waiting {
            "Needs your answer in the main window"
        } else if running {
            "Working"
        } else {
            "You type in the main window"
        };
        let back = thread_id.clone();
        let header = h_flex()
            .flex_none()
            .min_w_0()
            .h(theme::layout::subbar_h())
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            )
            .child(
                Button::new("popout-return")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .label("Return to main window")
                    .on_click(cx.listener(move |this, _, _, cx| this.return_popout(&back, cx))),
            );
        let body = self.pane_body(pane, items, running, true, cx);
        Some(
            v_flex()
                .size_full()
                .min_w_0()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }
}

fn open_popout(owner: Entity<Workspace>, thread_id: ThreadId, title: SharedString, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(640.), px(760.)), cx)),
        window_min_size: Some(size(px(360.), px(320.))),
        app_id: Some("io.github.syahrayhan.perihelion".into()),
        titlebar: Some(TitlebarOptions {
            title: Some(title),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (holder, id) = (owner.clone(), thread_id.clone());
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| PopoutView::new(owner, thread_id, window, cx))
    });
    cx.spawn(async move |cx| {
        let (window, _) = opened.await?;
        cx.update(|cx| {
            holder.update(cx, |this, _| {
                if let Some(popout) = this.popouts.get_mut(&id) {
                    popout.window = Some(window);
                }
            })
        });
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

impl PopoutView {
    fn new(
        owner: Entity<Workspace>,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = [
            cx.observe_in(&owner, window, |this, owner, window, cx| {
                // Returned, deleted or archived.
                if !owner.read(cx).popouts.contains_key(&this.thread) {
                    window.remove_window();
                }
                cx.notify();
            }),
            // It closes with the main window.
            cx.observe_release_in(&owner, window, |_, _, window, _| window.remove_window()),
            // Closing it gives the chat up.
            cx.on_release(|this, cx| {
                let _ = this.owner.update(cx, |owner, cx| {
                    owner.popouts.remove(&this.thread);
                    cx.notify();
                });
            }),
        ];
        Self {
            owner: owner.downgrade(),
            thread,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for PopoutView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let thread = self.thread.clone();
        let body = self
            .owner
            .update(cx, |owner, cx| owner.render_popout(&thread, cx));
        div().size_full().children(body.ok().flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn a_chat_pops_out_once_and_returning_or_closing_gives_it_back(cx: &mut TestAppContext) {
        let (view, window, ids, _folders) = window_with_chats(cx, &["One", "Two"]);
        let before = cx.windows().len();
        let pop = |cx: &mut TestAppContext| {
            view.update(cx, |view, cx| view.pop_out(&ids[0], cx));
            cx.run_until_parked();
        };
        pop(cx);
        assert_eq!(cx.windows().len(), before, "off until switched on");
        view.update(cx, |view, _| view.settings.thread_popout_windows = true);
        pop(cx);
        pop(cx);
        assert_eq!(cx.windows().len(), before + 1);
        cx.update_window(window, |_, _, app| {
            view.update(app, |view, cx| view.return_popout(&ids[0], cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), before);
        view.read_with(cx, |view, _| {
            assert_eq!(view.open.as_ref().unwrap().thread.id, ids[0]);
        });
        // Closing the window gives it up too.
        pop(cx);
        let popped = view.read_with(cx, |view, _| view.popouts[&ids[0]].window.unwrap());
        cx.update_window(popped, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.popouts.is_empty()));
        // It goes with the main window.
        pop(cx);
        drop(view);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 0);
    }
}
