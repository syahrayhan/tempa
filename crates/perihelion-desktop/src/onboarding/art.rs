//! A brief heat trace along the mark. The mark, content and controls never wait for it.

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, div, img, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, rgb,
};

const MARK: f32 = 96.;
const TRACE_DURATION: Duration = Duration::from_millis(420);
// Centers of the trace inside the bundled Heat Bend mark, in its 128px viewBox.
const FOLD: [(f32, f32); 4] = [(31., 87.), (53., 74.), (69., 54.), (96., 44.)];

fn heat_frame(t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0., 1.);
    // Ease through the bend rather than moving or scaling the mark itself.
    let travel = 1. - (1. - t).powi(2);
    let cursor = travel * (FOLD.len() - 1) as f32;
    let i = (cursor as usize).min(FOLD.len() - 2);
    let local = cursor - i as f32;
    let ((x, y), (a, b)) = (FOLD[i], FOLD[i + 1]);
    let opacity = (t / 0.14).min((1. - t) / 0.52).clamp(0., 1.) * 0.76;
    (
        (x + (a - x) * local) * MARK / 128.,
        (y + (b - y) * local) * MARK / 128.,
        opacity,
    )
}

pub(super) fn heat_bend(animate: bool) -> AnyElement {
    div()
        .relative()
        .id("onboarding-mark")
        .size(px(MARK))
        .flex_none()
        .child(img(crate::theme::logo_image()).size_full())
        .when(animate, |d| {
            d.child(
                div()
                    .absolute()
                    .w(px(12.))
                    .h(px(6.))
                    .rounded_full()
                    .opacity(0.)
                    .bg(linear_gradient(
                        18.,
                        linear_color_stop(rgb(0xfb803b), 0.),
                        linear_color_stop(rgb(0xffedcf), 1.),
                    ))
                    .with_animation(
                        "onboarding-heat-trace",
                        Animation::new(TRACE_DURATION),
                        |el, t| {
                            let (x, y, alpha) = heat_frame(t);
                            el.left(px(x - 6.)).top(px(y - 3.)).opacity(alpha)
                        },
                    ),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heat_advances_along_the_fold_and_cools_to_the_static_mark() {
        assert_eq!(heat_frame(0.), (31. * 0.75, 87. * 0.75, 0.));
        assert_eq!(heat_frame(1.), (96. * 0.75, 44. * 0.75, 0.));
        let (x0, y0, a0) = heat_frame(0.18);
        let (x1, y1, a1) = heat_frame(0.8);
        assert!(x1 > x0 && y1 < y0 && a0 > a1 && a1 > 0.);
    }
}
