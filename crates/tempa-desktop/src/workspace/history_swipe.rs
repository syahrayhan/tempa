//! The swipe over the main content that runs Go back and Go forward, and the
//! round arrow that peeks in from the edge while it runs.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{
    Bounds, DispatchPhase, HitboxBehavior, ScrollDelta, ScrollEvent, TouchPhase, canvas,
};
use tempa_engine::{HistorySwipe, SwipeDirection, SwipePhase, SwipeProgress};

use super::*;

const CIRCLE: f32 = 56.;

#[derive(Default)]
pub(super) struct SwipeState {
    swipe: HistorySwipe,
    /// The main content when the gesture began, which the arrow is placed in.
    area: Bounds<Pixels>,
}

impl Workspace {
    /// Lies over the main content. It draws the arrow and watches the trackpad
    /// without taking the pointer from anything.
    pub(super) fn history_swipe_layer(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        // Elsewhere a tilting mouse wheel cannot be told from a swipe.
        let watch = cfg!(target_os = "macos");
        let watcher = canvas(
            |area, window, _| window.insert_hitbox(area, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                if !watch {
                    return;
                }
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    // Anything that scrolls sideways has taken the event by now.
                    if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                        let _ = this.update(cx, |this, cx| {
                            this.swipe_history(event, hitbox.bounds, window, cx)
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full();
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(watcher)
            .children(
                self.swipe
                    .swipe
                    .progress()
                    .map(|progress| self.swipe_arrow(progress, cx)),
            )
            .into_any_element()
    }

    fn swipe_history(
        &mut self,
        event: &ScrollEvent,
        area: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.swipe.swipe.progress();
        // A mouse wheel counts lines; Shift and Ctrl turn a scroll into another thing.
        let ScrollDelta::Pixels(delta) = event.delta else {
            return;
        };
        let other = event.modifiers.shift || event.modifiers.control;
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
        let (back, forward) = (
            !self.visited_before.is_empty() && self.palette.is_none(),
            !self.visited_after.is_empty() && self.palette.is_none(),
        );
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_swipe_to_the_right_goes_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[1], window, cx));
            window.render_frame(app);
        })
        .unwrap();
        let mut visual = VisualTestContext::from_window(window, cx);
        let scroll = |visual: &mut VisualTestContext, x: f32, touch_phase| {
            visual.simulate_event(ScrollEvent {
                position: point(px(700.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(x), px(0.))),
                modifiers: Modifiers::default(),
                touch_phase,
                ..Default::default()
            });
        };
        scroll(&mut visual, 0., TouchPhase::Started);
        scroll(&mut visual, 80., TouchPhase::Moved);
        visual.update(|window, app| {
            window.render_frame(app);
            assert!(window.try_find("swipe-arrow").is_some());
        });
        scroll(&mut visual, 60., TouchPhase::Moved);
        scroll(&mut visual, 0., TouchPhase::Ended);
        visual.run_until_parked();
        cx.update(|app| {
            assert_eq!(owner.read(app).open.as_ref().unwrap().thread.id, ids[0]);
        });
    }
}
