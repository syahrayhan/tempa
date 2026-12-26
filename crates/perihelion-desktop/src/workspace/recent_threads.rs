//! The recent-chat switcher: a tap goes to the previous chat, a held Ctrl shows
//! the list and releasing it opens the highlighted row.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{WindowExt as _, kbd::Kbd};
use gpui_kit::{Keystroke, Modifiers, MouseDownEvent, Role, ScrollHandle, Task};
use perihelion_engine::{
    Switcher, SwitcherEvent, SwitcherResult, recent_thread_list, record_visit, switcher_key,
};

use super::*;
use crate::command_palette::{PALETTE_HEIGHT, PALETTE_WIDTH};
use crate::keybindings;

gpui_kit::actions!(perihelion, [RecentThreadNext, RecentThreadPrevious]);

/// How long Ctrl is held before the list appears.
const SHOW_DELAY: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(super) struct RecentThreads {
    /// This window's visits, latest first.
    visits: Vec<ThreadId>,
    open: Option<OpenSwitcher>,
}

struct OpenSwitcher {
    switcher: Switcher,
    scroll: ScrollHandle,
    /// Takes every key while the list is open.
    _keys: Subscription,
    _show: Task<()>,
}

impl RecentThreads {
    pub(super) fn visit(&mut self, id: &ThreadId) {
        record_visit(&mut self.visits, id);
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Whether the list is drawn. A tap draws nothing, so it must not blink
    /// the native views.
    pub(super) fn lists(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.switcher.shown)
    }
}

impl Workspace {
    pub(super) fn on_recent_threads(
        &self,
        root: gpui_kit::Stateful<gpui_kit::Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        root.on_action(
            cx.listener(|this, _: &RecentThreadNext, window, cx| {
                this.open_recent(false, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &RecentThreadPrevious, window, cx| {
            this.open_recent(true, window, cx)
        }))
    }

    fn open_recent(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered(cx) || window.has_active_dialog(cx) || self.recent.is_open() {
            return;
        }
        let recent: Vec<(ThreadId, i64)> = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| !self.is_unsent(thread))
            .map(|thread| (thread.id.clone(), thread.updated_at))
            .collect();
        let (order, own) = recent_thread_list(&self.recent.visits, &recent);
        // The first row can be chosen unless the window is already on it.
        let covered = self.panel != Panel::Chat
            || order.first() != self.open.as_ref().map(|open| &open.thread.id);
        let Some(mut switcher) = Switcher::open(order, backwards, covered, own) else {
            return;
        };
        // Only Ctrl is held for the list; any other binding switches at once.
        if !window.modifiers().control {
            if let SwitcherResult::Closed(Some(id)) = switcher.update(SwitcherEvent::Commit) {
                self.switch_to_recent(&id, window, cx);
            }
            return;
        }
        let workspace = cx.weak_entity();
        let own_window = window.window_handle();
        let keys = cx.intercept_keystrokes(move |event, window, app| {
            if window.window_handle() == own_window {
                app.stop_propagation();
                let _ = workspace.update(app, |this, cx| {
                    this.recent_key(&event.keystroke, window, cx)
                });
            }
        });
        let show = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SHOW_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.recent_event(SwitcherEvent::Show, window, cx)
            });
        });
        self.recent.open = Some(OpenSwitcher {
            switcher,
            scroll: ScrollHandle::new(),
            _keys: keys,
            _show: show,
        });
        cx.notify();
    }

    fn recent_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let chords = keybindings::effective(crate::keybindings_file::rules(cx));
        let is = |id: &str| {
            chords
                .get(id)
                .and_then(|chord| chord.as_deref())
                .and_then(|chord| keybindings::keystroke(chord, cx))
                .is_some_and(|bound| bound.key == key.key && bound.modifiers == key.modifiers)
        };
        let command = if is("thread.recent.next") {
            Some(false)
        } else if is("thread.recent.previous") {
            Some(true)
        } else {
            None
        };
        if let Some(event) = switcher_key(
            &key.key,
            key.modifiers.control,
            key.modifiers.shift,
            command,
        ) {
            self.recent_event(event, window, cx);
        }
    }

    /// Releasing Ctrl opens the highlighted chat.
    pub(super) fn recent_modifiers(
        &mut self,
        held: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !held.control {
            self.recent_event(SwitcherEvent::Commit, window, cx);
        }
    }

    pub(super) fn recent_event(
        &mut self,
        event: SwitcherEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.recent.open else {
            return;
        };
        if let SwitcherResult::Closed(target) = open.switcher.update(event) {
            self.recent.open = None;
            if let Some(id) = target {
                self.switch_to_recent(&id, window, cx);
            }
        } else {
            open.scroll.scroll_to_item(open.switcher.highlight);
        }
        cx.notify();
    }

    /// A chat archived or deleted while the list was open is not opened.
    fn switch_to_recent(&mut self, id: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let listed = self
            .projects
            .iter()
            .any(|entry| entry.threads.iter().any(|thread| thread.id == *id));
        if listed {
            self.open_thread(id, window, cx);
            self.focus_content(window, cx);
        }
    }

    pub(super) fn render_recent_switcher(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.recent.open.as_ref()?;
        let cancel = cx.listener(|this, _: &MouseDownEvent, window, cx| {
            this.recent_event(SwitcherEvent::Cancel, window, cx)
        });
        let overlay = div()
            .id("recent-switcher")
            .test_support()
            .absolute()
            .inset_0()
            .occlude()
            .on_any_mouse_down(cancel);
        // Until Ctrl has been held for a moment, a tap shows nothing.
        if !open.switcher.shown {
            return Some(overlay.into_any_element());
        }
        let rows: Vec<AnyElement> = (0..open.switcher.order.len())
            .filter_map(|ix| self.recent_row(&open.switcher, ix, cx))
            .collect();
        let muted = cx.theme().muted_foreground;
        let hint = |key: &'static str, what: &'static str| {
            h_flex()
                .gap_1p5()
                .items_center()
                .children(Keystroke::parse(key).ok().map(Kbd::new))
                .child(what)
        };
        let card = v_flex()
            .w_full()
            .max_w(px(PALETTE_WIDTH))
            .max_h(px(PALETTE_HEIGHT))
            .overflow_hidden()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(theme::dialog_line(cx))
            .bg(cx.theme().background)
            .shadow(theme::dialog_shadow(cx))
            // A press on the list keeps it open.
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .font_medium()
                    .text_color(muted)
                    .child("Recent threads"),
            )
            .child(
                v_flex()
                    .id("recent-switcher-list")
                    .role(Role::ListBox)
                    .aria_label("Recent threads")
                    .min_h_0()
                    .p_2()
                    .overflow_y_scroll()
                    .track_scroll(&open.scroll)
                    .children(rows),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(muted)
                    .child(hint("ctrl", "Release to open"))
                    .child(hint("escape", "Cancel")),
            );
        // Where the palette stands, but over the page as it is.
        let height = f32::from(window.viewport_size().height);
        Some(
            overlay
                .flex()
                .justify_center()
                .items_start()
                .pt(px(super::render::palette_top(height)))
                .pb(px(height * 0.1))
                .px_4()
                .child(card)
                .into_any_element(),
        )
    }

    fn recent_row(
        &self,
        switcher: &Switcher,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = switcher.order.get(ix)?;
        let (thread, project) = self.projects.iter().find_map(|entry| {
            let thread = entry.threads.iter().find(|thread| thread.id == *id)?;
            Some((thread, &entry.project))
        })?;
        let row = self.chat_row((thread, project), self.thread_flags(thread), cx);
        let current = ix == 0 && !switcher.covered;
        let selected = ix == switcher.highlight;
        let quiet = theme::palette(cx).text_secondary;
        let status = row.status.clone();
        let when: SharedString = match &status {
            Some(status) => status.label.clone(),
            None if current => "Current".into(),
            None => row.time.clone(),
        };
        let spoken = format!(
            "{}, {}{}{}, {} of {}",
            row.title,
            row.project,
            status.map_or(String::new(), |status| format!(", {}", status.label)),
            if current { ", current" } else { "" },
            ix + 1,
            switcher.order.len(),
        );
        let choose = cx.listener(move |this, _: &MouseDownEvent, window, cx| {
            this.recent_event(SwitcherEvent::Choose(ix), window, cx)
        });
        Some(
            h_flex()
                .id(("recent-thread", ix))
                .test_support()
                .role(Role::ListBoxOption)
                .aria_label(spoken)
                .aria_selected(selected)
                .w_full()
                .flex_none()
                .px_2()
                .py_1p5()
                .gap_2p5()
                .items_center()
                .rounded(cx.theme().radius)
                .when(selected, |this| this.bg(cx.theme().accent))
                // Ctrl is held, so on macOS a click arrives as a right click.
                .on_any_mouse_down(choose)
                .child(identity::project_tile(
                    &row.project,
                    row.icon.as_ref(),
                    16.,
                    cx,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .font_medium()
                                        .child(row.title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(row.status.as_ref().map_or(quiet, |s| s.color))
                                        .child(when),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .text_xs()
                                .text_color(quiet)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(row.project.clone()),
                                )
                                .children(row.provider.as_ref().map(|provider| {
                                    let mark = identity::provider_mark(
                                        provider,
                                        14.,
                                        cx.theme().muted_foreground,
                                    );
                                    identity::with_accent(mark, row.accent, cx.theme().popover)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_tap_switches_back_and_a_held_ctrl_picks_from_the_list(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        let shown = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update(|app| owner.read(app).open.as_ref().unwrap().thread.id.clone())
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_thread(&ids[1], window, cx);
                this.open_thread(&ids[2], window, cx);
                // Without Ctrl held it is a tap, to the chat before this one.
                this.open_recent(false, window, cx);
            });
        })
        .unwrap();
        assert_eq!(shown(cx), ids[1]);

        let hold = Modifiers {
            control: true,
            ..Default::default()
        };
        VisualTestContext::from_window(window, cx).simulate_modifiers_change(hold);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.open_recent(false, window, cx));
            window.render_frame(app);
            assert!(window.try_find(("recent-thread", 0usize)).is_none());
        })
        .unwrap();
        cx.background_executor.advance_clock(SHOW_DELAY);
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find(("recent-thread", 2usize)).is_some());
            // Tab goes one further down: the third row.
            window.press("ctrl-tab", app);
        })
        .unwrap();
        VisualTestContext::from_window(window, cx).simulate_modifiers_change(Modifiers::default());
        assert_eq!(shown(cx), ids[0]);
        cx.update(|app| assert!(!owner.read(app).recent.is_open()));
    }
}
