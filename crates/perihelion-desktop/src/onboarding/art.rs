//! A brief light along the orbit of the mark. The mark, content and controls never wait for it.

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, div, img, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, rgb,
};

const MARK: f32 = 96.;
const LIGHT: f32 = 8.;
const TRACE_DURATION: Duration = Duration::from_millis(700);
// The orbit in the mark's own drawing, 124 wide without its margin: half axes, turn, and the
// angles where its line starts and where the planet is.
const AXES: (f32, f32) = (45., 36.);
const TURN: f32 = -38.;
const ARC: (f32, f32) = (60., 340.);

/// Where the middle of the light is at `t`, and how bright it is.
fn orbit_frame(t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0., 1.);
    let travel = 1. - (1. - t).powi(2);
    let angle = (ARC.0 + (ARC.1 - ARC.0) * travel).to_radians();
    let (x, y) = (AXES.0 * angle.cos(), AXES.1 * angle.sin());
    let (sin, cos) = TURN.to_radians().sin_cos();
    let place = |from_middle: f32| (62. + from_middle) * MARK / 124.;
    let opacity = (t / 0.14).min((1. - t) / 0.52).clamp(0., 1.) * 0.76;
    (place(x * cos - y * sin), place(x * sin + y * cos), opacity)
}

pub(super) fn mark(animate: bool) -> AnyElement {
    div()
        .relative()
        .id("onboarding-mark")
        .size(px(MARK))
        .flex_none()
        .child(img(crate::theme::logo_image(MARK)).size_full())
        .when(animate, |d| {
            d.child(
                div()
                    .absolute()
                    .size(px(LIGHT))
                    .rounded_full()
                    .opacity(0.)
                    .bg(linear_gradient(
                        18.,
                        linear_color_stop(rgb(0xfb803b), 0.),
                        linear_color_stop(rgb(0xffedcf), 1.),
                    ))
                    .with_animation(
                        "onboarding-trace",
                        Animation::new(TRACE_DURATION),
                        |el, t| {
                            let (x, y, alpha) = orbit_frame(t);
                            el.left(px(x - LIGHT / 2.))
                                .top(px(y - LIGHT / 2.))
                                .opacity(alpha)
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
    fn the_light_goes_round_the_orbit_to_the_planet_and_fades() {
        let near = |frame: (f32, f32, f32), x: f32, y: f32| {
            let at = |v: f32| (v - 2.) * MARK / 124.;
            (frame.0 - at(x)).hypot(frame.1 - at(y)) < 0.5
        };
        // The thin end of the line and the planet, as `logo-source.svg` has them.
        assert!(near(orbit_frame(0.), 100.9, 74.7) && near(orbit_frame(1.), 89.7, 28.3));
        assert_eq!((orbit_frame(0.).2, orbit_frame(1.).2), (0., 0.));
        // It goes the long way round, by the left side.
        assert!(orbit_frame(0.3).0 < MARK / 3. && orbit_frame(0.3).2 > orbit_frame(0.8).2);
    }
}
