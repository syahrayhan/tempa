//! The swipe over the main content that runs Go back and Go forward, and the
//! round arrow that peeks in from the edge while it runs.

use std::cell::Cell;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{
    Bounds, DispatchPhase, HitboxBehavior, ScrollDelta, ScrollEvent, TouchPhase, canvas,
};
use perihelion_engine::{HistorySwipe, SwipeDirection, SwipePhase, SwipeProgress};

use super::*;

const CIRCLE: f32 = 56.;

thread_local! {
    /// Whether the scroll being handed out passed over something sideways.
    static SIDEWAYS: Cell<bool> = const { Cell::new(false) };
}

/// Goes in `on_scroll` of everything that scrolls sideways, as GPUI
/// neither stops nor marks a scroll it used. A test fails for one without it.
pub(crate) fn scrolls_sideways(_: &ScrollEvent, _: &mut Window, _: &mut App) {
    SIDEWAYS.set(true);
}

/// Watches the scrolls over its parent, and says whether each passed over
/// something sideways. It goes before the content it watches: bubble listeners
/// run in reverse paint order, so it hears a scroll after the content has.
fn swipe_watcher(
    watch: impl Fn(&ScrollEvent, Bounds<Pixels>, bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |area, window, _| window.insert_hitbox(area, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                // The capture phase comes before every mark.
                if phase == DispatchPhase::Capture {
                    SIDEWAYS.set(false);
                } else if hitbox.should_handle_scroll(window) {
                    watch(event, hitbox.bounds, SIDEWAYS.get(), window, cx);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[derive(Default)]
pub(super) struct SwipeState {
    swipe: HistorySwipe,
    /// The main content when the gesture began, which the arrow is placed in.
    area: Bounds<Pixels>,
}

impl Workspace {
    /// Watches the trackpad over the main content without taking the pointer
    /// from anything. It goes before that content.
    pub(super) fn history_swipe_watcher(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Elsewhere a tilting mouse wheel cannot be told from a swipe.
        if !cfg!(target_os = "macos") {
            return None;
        }
        let this = cx.weak_entity();
        Some(
            swipe_watcher(move |event, area, sideways, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.swipe_history(event, area, sideways, window, cx)
                });
            })
            .into_any_element(),
        )
    }

    /// The arrow of a swipe on its way, over the main content.
    pub(super) fn history_swipe_layer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let progress = self.swipe.swipe.progress()?;
        Some(
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .child(self.swipe_arrow(progress, cx))
                .into_any_element(),
        )
    }

    /// Something opened over the content takes a swipe on its way with it.
    pub(super) fn sync_history_swipe(&mut self) {
        if self.overlay_open() {
            self.swipe.swipe.cancel();
        }
    }

    fn swipe_history(
        &mut self,
        event: &ScrollEvent,
        area: Bounds<Pixels>,
        sideways: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.swipe.swipe.progress();
        // A mouse wheel counts lines; Shift and Ctrl turn a scroll into another thing.
        let ScrollDelta::Pixels(delta) = event.delta else {
            return;
        };
        let other = sideways || event.modifiers.shift || event.modifiers.control;
        let phase = match event.touch_phase {
            TouchPhase::Started => SwipePhase::Started,
            TouchPhase::Moved => SwipePhase::Moved,
            TouchPhase::Ended => SwipePhase::Ended,
            _ => {
                self.swipe.swipe.cancel();
                SwipePhase::Moved
            }
        };
        if other {
            self.swipe.swipe.cancel();
        }
        if phase == SwipePhase::Started {
            self.swipe.area = area;
        }
        let open = !self.overlay_open();
        let back = open && self.visited_before.iter().any(|id| self.visitable(id));
        let forward = open && self.visited_after.iter().any(|id| self.visitable(id));
        let go = self.swipe.swipe.scroll(
            phase,
            -f32::from(delta.x),
            -f32::from(delta.y),
            f32::from(event.position.y - area.top()),
            |direction| match direction {
                SwipeDirection::Back => back,
                SwipeDirection::Forward => forward,
            },
        );
        if other {
            self.swipe.swipe.cancel();
        }
        if let Some(direction) = go {
            self.visit_history(direction == SwipeDirection::Back, window, cx);
        }
        if go.is_some() || before != self.swipe.swipe.progress() {
            cx.notify();
        }
    }

    /// A circle at the edge of the main content that peeks in up to half.
    fn swipe_arrow(&self, progress: SwipeProgress, cx: &mut Context<Self>) -> AnyElement {
        let back = progress.direction == SwipeDirection::Back;
        let armed = progress.progress >= 1.;
        let shown = px(CIRCLE * progress.progress * 0.5);
        let height = f32::from(self.swipe.area.size.height);
        let top = (progress.y - CIRCLE / 2.).clamp(0., (height - CIRCLE).max(0.));
        let icon = if back {
            IconName::ArrowLeft
        } else {
            IconName::ArrowRight
        };
        h_flex()
            .id("swipe-arrow")
            .test_support()
            .absolute()
            .top(px(top))
            .size(px(CIRCLE))
            .items_center()
            .rounded_full()
            .bg(cx.theme().muted)
            .map(|this| {
                if back {
                    this.left(shown - px(CIRCLE)).justify_end().pr_2()
                } else {
                    this.right(shown - px(CIRCLE)).justify_start().pl_2()
                }
            })
            .child(
                Icon::new(icon)
                    .size(px(16.))
                    .text_color(cx.theme().foreground.opacity(if armed { 1. } else { 0.4 })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod marks {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point};

    struct Page(Rc<RefCell<Vec<bool>>>);

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let heard = self.0.clone();
            div()
                .size_full()
                .relative()
                .child(swipe_watcher(move |_, _, sideways, _, _| {
                    heard.borrow_mut().push(sideways)
                }))
                .child(
                    div()
                        .id("sideways")
                        .w(px(200.))
                        .h(px(50.))
                        .overflow_x_scroll()
                        .on_scroll(scrolls_sideways)
                        .child(div().w(px(800.)).h(px(50.))),
                )
        }
    }

    #[gpui_kit::test]
    fn a_scroll_over_something_sideways_is_heard_as_one(cx: &mut TestAppContext) {
        let heard = Rc::new(RefCell::new(Vec::new()));
        let page = heard.clone();
        let window = cx.add_window(|_, _| Page(page));
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        for y in [25., 300., 25.] {
            visual.simulate_event(ScrollEvent {
                position: point(px(50.), px(y)),
                delta: ScrollDelta::Pixels(point(px(-40.), px(0.))),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
        }
        assert_eq!(*heard.borrow(), [true, false, true]);
    }

    #[test]
    fn everything_that_scrolls_sideways_says_so() {
        fn check(dir: &std::path::Path, missing: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path, missing);
                    continue;
                }
                if path.ends_with("workspace/history_swipe.rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap_or_default();
                let scrollers: usize = [
                    ".overflow_x_scroll()",
                    ".overflow_scroll()",
                    ".overflow_x_scrollbar()",
                    ".overflow_scrollbar()",
                    "TabBar::new(",
                ]
                .iter()
                .map(|scroller| source.matches(scroller).count())
                .sum();
                if scrollers > source.matches(".on_scroll(scrolls_sideways)").count() {
                    missing.push(path.display().to_string());
                }
            }
        }
        let mut missing = Vec::new();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        check(&src, &mut missing);
        assert!(
            missing.is_empty(),
            "add `.on_scroll(scrolls_sideways)` in {missing:?}"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, test::TestWindowExt as _};

    fn scroll(visual: &mut VisualTestContext, x: f32, touch_phase: TouchPhase) {
        visual.simulate_event(ScrollEvent {
            position: point(px(700.), px(300.)),
            delta: ScrollDelta::Pixels(point(px(x), px(0.))),
            modifiers: Modifiers::default(),
            touch_phase,
            ..Default::default()
        });
    }

    fn arrow(visual: &mut VisualTestContext) -> bool {
        visual.run_until_parked();
        visual.update(|window, app| {
            window.render_frame(app);
            window.try_find("swipe-arrow").is_some()
        })
    }

    /// Two chats, the second open after the first.
    fn after_two_chats(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        gpui_kit::AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 2],
    ) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[1], window, cx));
            window.render_frame(app);
        })
        .unwrap();
        (owner, window, ids, dirs)
    }

    #[gpui_kit::test]
    fn a_swipe_to_the_right_goes_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = after_two_chats(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        scroll(&mut visual, 0., TouchPhase::Started);
        scroll(&mut visual, 80., TouchPhase::Moved);
        assert!(arrow(&mut visual));
        scroll(&mut visual, 60., TouchPhase::Moved);
        scroll(&mut visual, 0., TouchPhase::Ended);
        visual.run_until_parked();
        cx.update(|app| {
            assert_eq!(owner.read(app).open.as_ref().unwrap().thread.id, ids[0]);
        });
    }

    #[gpui_kit::test]
    fn no_arrow_when_the_chat_before_is_gone(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = after_two_chats(cx);
        cx.update(|app| {
            owner.update(app, |this, _| {
                for entry in &mut this.projects {
                    entry.threads.retain(|thread| thread.id != ids[0]);
                }
            })
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        scroll(&mut visual, 0., TouchPhase::Started);
        scroll(&mut visual, 80., TouchPhase::Moved);
        assert!(!arrow(&mut visual));
    }

    #[gpui_kit::test]
    fn an_overlay_opened_mid_swipe_ends_it(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = after_two_chats(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        scroll(&mut visual, 0., TouchPhase::Started);
        scroll(&mut visual, 140., TouchPhase::Moved);
        assert!(arrow(&mut visual));
        visual.update(|window, app| {
            owner.update(app, |this, cx| this.open_command_palette(window, cx))
        });
        assert!(!arrow(&mut visual));
        visual.update(|window, app| {
            owner.update(app, |this, cx| {
                this.palette = None;
                cx.notify();
            });
            window.render_frame(app);
        });
        scroll(&mut visual, 0., TouchPhase::Ended);
        visual.run_until_parked();
        cx.update(|app| {
            assert_eq!(owner.read(app).open.as_ref().unwrap().thread.id, ids[1]);
        });
    }
}
