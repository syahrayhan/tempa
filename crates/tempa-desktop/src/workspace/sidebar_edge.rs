//! The edge of the sidebar: dragging it far enough in hides the sidebar, and a
//! handle at the window's edge brings it back. Both are remembered.

use super::*;
use gpui_kit::{
    HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, TestSupportExt as _,
    canvas,
};

/// Dragged narrower than this share of its smallest width, the sidebar hides.
const HIDE_SHARE: f32 = 0.25;
/// How near the edge a press counts as a press on it.
const GRAB: Pixels = px(5.);
/// The room the chat keeps beside the widest sidebar.
const MAIN_MIN_W: Pixels = px(640.);
const KEY: &str = "sidebar";

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct SavedSidebar {
    pub(super) open: bool,
    pub(super) width: f32,
}

impl SavedSidebar {
    pub(super) fn load(engine: &Engine) -> Self {
        let saved = engine.store().get_setting(KEY).ok().flatten();
        saved
            .and_then(|saved| serde_json::from_str(&saved).ok())
            .filter(|saved: &Self| saved.width.is_finite())
            .unwrap_or(Self {
                open: true,
                width: theme::layout::sidebar_w().into(),
            })
    }

    /// The columns with the sidebar at its saved width, also when it starts hidden.
    pub(super) fn columns(self, cx: &mut Context<Workspace>) -> Entity<ResizableState> {
        let width = px(self.width).max(theme::layout::sidebar_min_w());
        cx.new(|cx| {
            let mut columns = ResizableState::default();
            columns.insert_panel(Some(width), None, cx);
            columns
        })
    }
}

pub(super) fn max_width(window: &Window) -> Pixels {
    (window.viewport_size().width - MAIN_MIN_W).max(theme::layout::sidebar_min_w())
}

impl Workspace {
    /// How wide the sidebar is on screen: a window that shrank squeezes it
    /// without changing the width it goes back to.
    pub(super) fn sidebar_on_screen(&self, window: &Window, cx: &App) -> Pixels {
        match self.columns.read(cx).sizes().first() {
            _ if !self.sidebar_open => px(0.),
            Some(width) => (*width).min(max_width(window)),
            None => theme::layout::sidebar_w(),
        }
    }

    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_sidebar(cx);
        self.show_sidebar(!self.sidebar_open, window, cx);
        // The key wins over a drag that still goes on.
        self.sidebar_drag = false;
        self.save_sidebar(cx);
    }

    fn show_sidebar(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A sidebar on its way out must not take what the user types.
        if !open && self.focused_area(window, cx) == Some(focus::Area::Sidebar) {
            self.focus_content(window, cx);
        }
        self.sidebar_open = open;
        cx.notify();
    }

    /// Ends a drag, also one whose release never came.
    fn end_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sidebar_drag) {
            self.save_sidebar(cx);
        }
    }

    pub(super) fn save_sidebar(&mut self, cx: &mut Context<Self>) {
        // A hidden sidebar has no width of its own; its last one stays.
        if let Some(&width) = self.columns.read(cx).sizes().first()
            && self.sidebar_open
            && width > px(0.)
        {
            self.sidebar_width = width;
        }
        let saved = SavedSidebar {
            open: self.sidebar_open,
            width: self.sidebar_width.into(),
        };
        let saved = serde_json::to_string(&saved).expect("two plain fields");
        if let Err(error) = self.engine.store().set_setting(KEY, &saved) {
            self.fail("Couldn't remember the sidebar", error);
        }
    }

    fn drag_sidebar_to(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let open = x >= theme::layout::sidebar_min_w() * HIDE_SHARE;
        let width = x.clamp(theme::layout::sidebar_min_w(), max_width(window));
        // One dragged away went through its smallest width, and comes back so.
        // A pull too short to open a hidden one leaves its width alone.
        if open || self.sidebar_open {
            self.sidebar_width = width;
        }
        if self.sidebar_open != open {
            self.show_sidebar(open, window, cx);
        } else if open && !self.columns.read(cx).is_resizing() {
            // Hiding the column ended the kit's own drag; go on with it here.
            self.columns
                .update(cx, |columns, cx| columns.resize_panel(0, width, window, cx));
        }
    }

    /// Gives the sidebar its width when it or the right panel comes or goes.
    /// The kit squeezes a column that starts hidden, and a drag beside a hidden
    /// column leaves it with another width to go back to. Both are known only
    /// once that frame is laid out.
    pub(super) fn place_sidebar(
        &mut self,
        right_dock: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = (self.sidebar_open, right_dock);
        if std::mem::replace(&mut self.columns_shown, shown) == shown || !self.sidebar_open {
            return;
        }
        cx.defer_in(window, |this, window, cx| {
            let widest = max_width(window);
            let width = this.sidebar_width.min(widest);
            let now = this.columns.read(cx).sizes().first().copied();
            if this.sidebar_open && now.is_some_and(|now| now.min(widest) != width) {
                this.columns
                    .update(cx, |columns, cx| columns.resize_panel(0, width, window, cx));
            }
        });
    }

    /// Watches the pointer on the edge. It draws nothing and blocks nothing.
    pub(super) fn sidebar_edge(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        canvas(
            |area, window, _| window.insert_hitbox(area, HitboxBehavior::Normal),
            move |_, edge, window, _| {
                window.on_mouse_event({
                    let this = this.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if !phase.capture() || event.button != MouseButton::Left {
                            return;
                        }
                        let on_edge = edge.is_hovered(window);
                        let _ = this.update(cx, |this, cx| {
                            this.end_sidebar_drag(cx);
                            if !on_edge {
                                return;
                            }
                            if this.sidebar_open && event.click_count == 2 {
                                let width = theme::layout::sidebar_w();
                                this.columns.update(cx, |columns, cx| {
                                    columns.resize_panel(0, width, window, cx)
                                });
                                this.save_sidebar(cx);
                                // The kit would go on and drag it from here.
                                cx.stop_propagation();
                            } else {
                                this.sidebar_drag = this.sidebar_open;
                            }
                        });
                    }
                });
                window.on_mouse_event({
                    let this = this.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let _ = this.update(cx, |this, cx| {
                            if event.pressed_button != Some(MouseButton::Left) {
                                this.end_sidebar_drag(cx);
                            } else if this.sidebar_drag {
                                this.drag_sidebar_to(event.position.x, window, cx);
                            }
                        });
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| this.end_sidebar_drag(cx));
                });
            },
        )
        .absolute()
        .top_0()
        .h_full()
        .left((width - GRAB).max(px(0.)))
        .w(GRAB * 2.)
    }

    /// Shown by the pointer at the window's edge while the sidebar is hidden.
    pub(super) fn sidebar_handle(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        (!self.sidebar_open && self.page() != Panel::Onboarding).then(|| {
            div()
                .absolute()
                .left(px(8.))
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div()
                        .id("show-sidebar")
                        .test_support()
                        .group("show-sidebar")
                        .occlude()
                        .w(px(16.))
                        .h(px(64.))
                        .cursor_e_resize()
                        .aria_label("Show sidebar")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.sidebar_drag = true;
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            if !this.sidebar_open {
                                this.toggle_sidebar(window, cx)
                            }
                        }))
                        .child(
                            div()
                                .w(px(8.))
                                .h_full()
                                .rounded_md()
                                .group_hover("show-sidebar", |bar| {
                                    bar.bg(cx.theme().sidebar_border)
                                }),
                        ),
                )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{
        AnyWindowHandle, InputEvent as _, Modifiers, TestAppContext, point,
        test::TestWindowExt as _,
    };

    fn at(x: f32) -> gpui_kit::Point<Pixels> {
        point(px(x), px(390.))
    }

    fn hover(cx: &mut TestAppContext, window: AnyWindowHandle, x: f32) {
        let hover = MouseMoveEvent {
            position: at(x),
            ..Default::default()
        };
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.dispatch_event(hover.to_platform_input(), app);
        })
        .unwrap();
    }

    fn down(cx: &mut TestAppContext, window: AnyWindowHandle, x: f32, click_count: usize) {
        let down = MouseDownEvent {
            position: at(x),
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        };
        cx.update_window(window, |_, window, app| {
            window.dispatch_event(down.to_platform_input(), app);
            window.render_frame(app);
        })
        .unwrap();
    }

    fn press(cx: &mut TestAppContext, window: AnyWindowHandle, x: f32) {
        hover(cx, window, x);
        down(cx, window, x, 1);
    }

    /// Draws until nothing deferred is left.
    fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) {
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
        }
    }

    /// Moves with the button held through `path`, a frame for each step.
    fn pull(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[f32]) {
        for &x in path {
            let held = MouseMoveEvent {
                position: at(x),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            };
            cx.update_window(window, |_, window, app| {
                window.dispatch_event(held.to_platform_input(), app);
                window.render_frame(app);
            })
            .unwrap();
        }
    }

    fn release(cx: &mut TestAppContext, window: AnyWindowHandle, x: f32) {
        let up = MouseUpEvent {
            position: at(x),
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        };
        cx.update_window(window, |_, window, app| {
            window.dispatch_event(up.to_platform_input(), app);
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn drag(cx: &mut TestAppContext, window: AnyWindowHandle, from: f32, path: &[f32]) {
        press(cx, window, from);
        pull(cx, window, path);
        release(cx, window, *path.last().unwrap());
    }

    /// Whether the sidebar is open, how wide it is, and what is remembered.
    fn state(cx: &mut TestAppContext, owner: &Entity<Workspace>) -> (bool, Pixels, SavedSidebar) {
        cx.update(|app| {
            let this = owner.read(app);
            let width = this.columns.read(app).sizes()[0];
            (this.sidebar_open, width, SavedSidebar::load(&this.engine))
        })
    }

    #[gpui_kit::test]
    fn dragging_the_edge_hides_the_sidebar_and_its_handle_brings_it_back(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        let state = |cx: &mut TestAppContext| state(cx, &owner);

        drag(cx, window, 256., &[280., 300.]);
        let (open, width, saved) = state(cx);
        assert!(open && width > px(280.), "a normal resize: {width}");
        assert_eq!(px(saved.width), width, "the width is remembered");

        let edge = width.as_f32();
        drag(cx, window, edge, &[120., 60.]);
        assert!(state(cx).0, "only narrow so far");

        // Past the point where it hides, back out, and in again.
        let edge = state(cx).1.as_f32();
        drag(cx, window, edge, &[40., 230., 240., 20.]);
        let (open, _, saved) = state(cx);
        assert!(!open && !saved.open);

        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("show-sidebar", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| window.render_frame(app))
            .unwrap();
        let (open, width, saved) = state(cx);
        assert!(open, "a click on the handle");
        assert_eq!(width, theme::layout::sidebar_min_w());
        assert_eq!(px(saved.width), width, "a restart shows the same");

        cx.update_window(window, |_, window, app| window.click("toggle-sidebar", app))
            .unwrap();
        drag(cx, window, 12., &[20., 30.]);
        assert!(!state(cx).0, "not far enough");
        drag(cx, window, 12., &[60., 230., 250.]);
        let (open, width, saved) = state(cx);
        assert!(open && saved.open);
        assert_eq!(width, px(250.), "it follows the pointer");
    }

    #[gpui_kit::test]
    fn a_handle_that_is_barely_pulled_opens_at_the_kept_width(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        drag(cx, window, 256., &[300., 320.]);
        let kept = state(cx, &owner).1;
        cx.update_window(window, |_, window, app| window.click("toggle-sidebar", app))
            .unwrap();
        settle(cx, window);

        // A pull that is too short to open it.
        drag(cx, window, 12., &[20., 30.]);
        assert_eq!(state(cx, &owner).2.width, kept.as_f32());
        // A click whose hand trembled.
        drag(cx, window, 12., &[13.]);
        settle(cx, window);
        let (open, width, saved) = state(cx, &owner);
        assert!(open && saved.open);
        assert_eq!((width, px(saved.width)), (kept, kept));
    }

    #[gpui_kit::test]
    fn a_hidden_sidebar_stays_hidden_after_a_restart_and_keeps_its_width(cx: &mut TestAppContext) {
        let saved = SavedSidebar {
            open: false,
            width: 300.,
        };
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            let engine = owner.read(app).engine.clone();
            let saved = serde_json::to_string(&saved).unwrap();
            engine.store().set_setting(KEY, &saved).unwrap();
            assert_eq!(SavedSidebar::load(&engine).width, 300.);
            engine.store().set_setting(KEY, "{\"open\":1}").unwrap();
            assert!(SavedSidebar::load(&engine).open, "unreadable: the default");
        });
        // The columns a restart makes.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.sidebar_open = saved.open;
                this.columns_shown = (saved.open, false);
                this.sidebar_width = px(saved.width);
                this.columns = saved.columns(cx);
            });
            window.render_frame(app);
            owner.update(app, |this, cx| this.toggle_sidebar(window, cx));
            window.render_frame(app);
            window.render_frame(app);
        })
        .unwrap();
        cx.update(|app| {
            let this = owner.read(app);
            assert_eq!(this.columns.read(app).sizes()[0], px(300.));
        });
    }

    #[gpui_kit::test]
    fn a_sidebar_wider_than_the_window_allows_is_dragged_where_it_is_drawn(
        cx: &mut TestAppContext,
    ) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        let wide = SavedSidebar {
            open: true,
            width: 900.,
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.sidebar_width = px(wide.width);
                this.columns = wide.columns(cx);
            });
            window.render_frame(app);
        })
        .unwrap();
        let drawn = 1200. - MAIN_MIN_W.as_f32();

        drag(cx, window, drawn, &[450., 390.]);
        let (open, width, saved) = state(cx, &owner);
        assert!(open);
        assert_eq!(width, px(390.));
        assert_eq!(saved.width, 390., "the new width is remembered");

        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| this.columns = wide.columns(cx));
        })
        .unwrap();
        drag(cx, window, drawn, &[300., 20.]);
        assert!(!state(cx, &owner).0, "it can still be dragged away");
    }

    #[gpui_kit::test]
    fn a_width_dragged_beside_a_closed_panel_stays_when_the_panel_opens(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        let wide = SavedSidebar {
            open: true,
            width: 900.,
        };
        let toggle_panel = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                window.click("toggle-right-panel", app);
            })
            .unwrap();
            settle(cx, window);
        };
        let toggle_sidebar = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |this, cx| this.toggle_sidebar(window, cx));
            })
            .unwrap();
            settle(cx, window);
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.sidebar_width = px(wide.width);
                this.columns = wide.columns(cx);
            });
            window.render_frame(app);
        })
        .unwrap();
        toggle_panel(cx);
        toggle_panel(cx);
        drag(cx, window, 1200. - MAIN_MIN_W.as_f32(), &[450., 390.]);
        for toggle in [&toggle_panel as &dyn Fn(&mut TestAppContext), &toggle_panel] {
            toggle(cx);
            assert_eq!(state(cx, &owner).1, px(390.));
        }
        toggle_sidebar(cx);
        assert_eq!(state(cx, &owner).2.width, 390.);
        toggle_sidebar(cx);
        assert_eq!(state(cx, &owner).1, px(390.));
    }

    #[gpui_kit::test]
    fn a_double_click_resets_the_width_also_when_the_pointer_trembles(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        drag(cx, window, 256., &[300., 400.]);
        press(cx, window, 400.);
        release(cx, window, 400.);
        down(cx, window, 400., 2);
        pull(cx, window, &[401., 405., 406.]);
        release(cx, window, 406.);
        let (_, width, saved) = state(cx, &owner);
        assert_eq!(width, theme::layout::sidebar_w());
        assert_eq!(px(saved.width), width);
    }

    #[gpui_kit::test]
    fn one_quick_pull_on_the_handle_opens_the_sidebar_at_the_pointer(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |this, cx| this.toggle_sidebar(window, cx));
        })
        .unwrap();
        settle(cx, window);
        press(cx, window, 12.);
        pull(cx, window, &[300.]);
        settle(cx, window);
        release(cx, window, 300.);
        let (open, width, saved) = state(cx, &owner);
        assert!(open);
        assert_eq!(width, px(300.));
        assert_eq!(saved.width, 300.);
    }

    #[gpui_kit::test]
    fn the_key_ends_a_drag_and_so_does_a_lost_release(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        press(cx, window, 256.);
        pull(cx, window, &[270.]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.toggle_sidebar(window, cx));
            window.render_frame(app);
        })
        .unwrap();
        pull(cx, window, &[271.]);
        assert!(!state(cx, &owner).0, "the key's answer stays");
        release(cx, window, 271.);

        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.toggle_sidebar(window, cx));
            window.render_frame(app);
        })
        .unwrap();
        let edge = state(cx, &owner).1.as_f32();
        press(cx, window, edge);
        pull(cx, window, &[230., 20.]);
        assert!(!state(cx, &owner).0);
        // No release came. The next press in the chat is about something else.
        down(cx, window, 700., 1);
        pull(cx, window, &[720.]);
        let (open, _, saved) = state(cx, &owner);
        assert!(!open && !saved.open);
    }

    #[gpui_kit::test]
    fn hiding_the_sidebar_hands_its_focus_to_the_chat(cx: &mut TestAppContext) {
        let (owner, window, _, _folders) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |this, cx| {
                this.areas.sidebar.focus(window, cx);
                assert_eq!(this.focused_area(window, cx), Some(focus::Area::Sidebar));
                this.toggle_sidebar(window, cx);
                assert_eq!(this.focused_area(window, cx), Some(focus::Area::Composer));
            });
        })
        .unwrap();
    }
}
