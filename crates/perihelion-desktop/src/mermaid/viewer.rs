//! Local-only expanded view of the already parsed scene. No transcript state
//! or scroll handle is shared between the dialog and the virtualized chat.
use super::{Scene, draw};
use crate::{motion::Button, theme};
use gpui_kit::{
    App, AppContext as _, Context, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Render, SharedString, Styled as _, Window,
    base::TestSupportExt as _,
    component::{Disableable as _, WindowExt as _, h_flex, v_flex},
    div, px,
};
use std::sync::Arc;

use super::camera::{Camera, Geometry, MAX, MIN};
struct Viewer {
    scene: Arc<Scene>,
    camera: Camera,
    drag: Option<(f32, f32)>,
}
pub(super) fn open(scene: Arc<Scene>, window: &mut Window, cx: &mut App) {
    let viewer = cx.new(|_| Viewer {
        scene,
        camera: Camera::default(),
        drag: None,
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .title("Mermaid diagram")
            .centered()
            .w(px(dialog_width(window)))
            .child(viewer.clone())
    });
}
fn dialog_width(window: &Window) -> f32 {
    (f32::from(window.viewport_size().width) - 40.).clamp(100., 1250.)
}
impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let g = Geometry {
            w: (dialog_width(window) - 64.).max(40.),
            h: (f32::from(window.viewport_size().height) - 230.).clamp(50., 800.),
            sx: self.scene.width,
            sy: self.scene.height,
        };
        g.clamp(&mut self.camera);
        let z = g.scale(self.camera);
        let mut bar = h_flex().flex_wrap().gap_1();
        for (id, label, name, next, disabled) in [
            ("mermaid-zoom-out", "−", "Zoom out", Some(z / 1.5), z <= MIN),
            ("mermaid-zoom-in", "+", "Zoom in", Some(z * 1.5), z >= MAX),
            ("mermaid-zoom-fit", "Fit", "Fit whole diagram", None, false),
            (
                "mermaid-zoom-actual",
                "100%",
                "Actual size",
                Some(1.),
                false,
            ),
        ] {
            let entity = cx.entity();
            bar = bar.child(
                Button::new(id)
                    .outline()
                    .label(label)
                    .accessibility_label(name)
                    .disabled(disabled)
                    .on_click(move |_, _, app| {
                        entity.update(app, |this, cx| {
                            g.change(&mut this.camera, next);
                            cx.notify();
                        })
                    }),
            );
        }
        bar = bar.child(
            div()
                .id("mermaid-zoom-value")
                .test_support()
                .text_xs()
                .child(format!(
                    "{:.0}% · {}",
                    z * 100.,
                    if self.camera.zoom.is_none() {
                        "Fit"
                    } else {
                        "Zoom"
                    }
                )),
        );
        let pos = self.camera;
        let stage = div()
            .id("mermaid-expanded-viewport")
            .test_support()
            .relative()
            .w(px(g.w))
            .h(px(g.h))
            .overflow_hidden()
            .bg(theme::palette(cx).inset)
            .on_scroll(
                cx.listener(move |this, event: &gpui_kit::ScrollEvent, _, app| {
                    let delta = event.delta.pixel_delta(px(28.));
                    this.camera.x -= f32::from(delta.x);
                    this.camera.y -= f32::from(delta.y);
                    g.clamp(&mut this.camera);
                    app.stop_propagation();
                    app.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, app| {
                    this.drag = Some((event.position.x.into(), event.position.y.into()));
                    app.stop_propagation();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui_kit::MouseMoveEvent, _, app| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.drag = None;
                        return;
                    }
                    let now = (f32::from(event.position.x), f32::from(event.position.y));
                    if let Some((x, y)) = this.drag {
                        this.drag = Some(now);
                        this.camera.x += x - now.0;
                        this.camera.y += y - now.1;
                        g.clamp(&mut this.camera);
                        app.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .child(
                div()
                    .absolute()
                    .left(px((g.w - g.sx * z).max(0.) / 2. - pos.x))
                    .top(px((g.h - g.sy * z).max(0.) / 2. - pos.y))
                    .child(draw::drawing(
                        &self.scene,
                        theme::palette(cx),
                        "expanded",
                        Some(z),
                    )),
            );
        let mut pan = h_flex().gap_1().flex_wrap();
        for (id, label, name, dx, dy) in [
            ("left", "←", "Pan left", -1., 0.),
            ("right", "→", "Pan right", 1., 0.),
            ("up", "↑", "Pan up", 0., -1.),
            ("down", "↓", "Pan down", 0., 1.),
        ] {
            let entity = cx.entity();
            let mut next = pos;
            next.x += dx * g.w * 0.65;
            next.y += dy * g.h * 0.65;
            g.clamp(&mut next);
            pan = pan.child(
                Button::new(SharedString::from(format!("mermaid-pan-{id}")))
                    .outline()
                    .label(label)
                    .accessibility_label(name)
                    .disabled(next.x == pos.x && next.y == pos.y)
                    .on_click(move |_, _, app| {
                        entity.update(app, |this, cx| {
                            this.camera.x = next.x;
                            this.camera.y = next.y;
                            cx.notify();
                        })
                    }),
            );
        }
        pan = pan.child(
            Button::new("mermaid-expanded-close")
                .outline()
                .label("Close")
                .on_click(|_, w, cx| w.close_dialog(cx)),
        );
        v_flex().gap_2().child(bar).child(stage).child(pan)
    }
}
