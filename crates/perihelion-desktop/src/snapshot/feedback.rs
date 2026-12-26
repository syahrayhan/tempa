//! What tells the user a picture was taken: a sound, a flash over the captured
//! window and its picture flying to the composer. The two things to see are
//! drawn by one see-through window over that screen, gone after a moment.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, App, AppContext as _, AsyncApp, Bounds, Context, DisplayId,
    IntoElement, ObjectFit, ParentElement as _, Pixels, Render, Styled as _, StyledImage as _,
    Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, img, point,
    px, size, white,
};
use perihelion_engine::SnapShotSettings;

use super::{System, Taken};

const FLASH: Duration = Duration::from_millis(180);
const FLIGHT: Duration = Duration::from_millis(350);
const FLASH_OPACITY: f32 = 0.08;
/// The size the picture lands at: about that of its chip.
const LANDED: f32 = 56.;

/// The see-through window of one capture.
pub(crate) struct Overlay {
    pub(crate) flash: Option<Bounds<Pixels>>,
    /// The picture, where it starts and where it lands.
    pub(crate) flight: Option<(PathBuf, Bounds<Pixels>, Bounds<Pixels>)>,
}

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let place = |bounds: Bounds<Pixels>| {
            div()
                .absolute()
                .left(bounds.origin.x)
                .top(bounds.origin.y)
                .w(bounds.size.width)
                .h(bounds.size.height)
        };
        div()
            .relative()
            .size_full()
            .children(self.flight.clone().map(|(path, from, to)| {
                div().with_animation(
                    "snapshot-flight",
                    Animation::new(FLIGHT).with_easing(|t| 1. - (1. - t).powi(3)),
                    move |layer, t| {
                        let at = between(from, to, t);
                        layer.child(
                            place(at)
                                .rounded(px(12.))
                                .overflow_hidden()
                                .shadow_lg()
                                .child(img(path.clone()).size_full().object_fit(ObjectFit::Cover)),
                        )
                    },
                )
            }))
            .children(self.flash.map(|bounds| {
                place(bounds).bg(white()).with_animation(
                    "snapshot-flash",
                    Animation::new(FLASH),
                    |flash, t| flash.opacity(FLASH_OPACITY * (1. - t)),
                )
            }))
    }
}

fn between(from: Bounds<Pixels>, to: Bounds<Pixels>, t: f32) -> Bounds<Pixels> {
    let mix = |a: Pixels, b: Pixels| a + (b - a) * t;
    Bounds::new(
        point(
            mix(from.origin.x, to.origin.x),
            mix(from.origin.y, to.origin.y),
        ),
        size(
            mix(from.size.width, to.size.width),
            mix(from.size.height, to.size.height),
        ),
    )
}

/// Where the picture lands on a screen of `screen` size: low in the middle of
/// Perihelion's window, where the composer is, or of the screen when that
/// window is not on it.
// shortcut: the composer's place is taken from the window's size, not measured.
fn landing(screen: gpui_kit::Size<Pixels>, home: Option<Bounds<Pixels>>) -> Bounds<Pixels> {
    let within = home.unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), screen));
    Bounds::new(
        point(
            within.origin.x + within.size.width / 2. - px(LANDED / 2.),
            within.origin.y + within.size.height - px(LANDED + 64.),
        ),
        size(px(LANDED), px(LANDED)),
    )
}

/// The window Perihelion lives in, on the display `display`.
fn home_on(display: DisplayId, cx: &mut App) -> Option<Bounds<Pixels>> {
    let home = crate::workspace::incoming_window(cx)?;
    home.update(cx, |_, window, cx| {
        (window.display(cx)?.id() == display).then(|| window.bounds())
    })
    .ok()?
}

/// Shows the flash and the flight that `settings` ask for, unless the user
/// asked for less motion.
pub(super) fn show(
    taken: &Taken,
    settings: &SnapShotSettings,
    system: &Arc<dyn System>,
    cx: &mut App,
) {
    if (!settings.flash && !settings.animations) || cx.reduce_motion() {
        return;
    }
    let Some((display, screen)) = system.screen_of(&taken.bounds) else {
        return;
    };
    let display = DisplayId::new(display.into());
    let from = Bounds::new(
        point(
            px((taken.bounds.x - screen.x) as f32),
            px((taken.bounds.y - screen.y) as f32),
        ),
        size(
            px(taken.bounds.width as f32),
            px(taken.bounds.height as f32),
        ),
    );
    let screen = size(px(screen.width as f32), px(screen.height as f32));
    let overlay = Overlay {
        flash: settings.flash.then_some(from),
        flight: settings.animations.then(|| {
            let home = home_on(display, cx);
            (taken.path.clone(), from, landing(screen, home))
        }),
    };
    let lasts = if overlay.flight.is_some() {
        FLIGHT
    } else {
        FLASH
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            screen,
        ))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let system = system.clone();
    let opened = cx.open_window(options, move |window, cx| {
        system.pass_clicks(window);
        cx.new(|_| overlay)
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let Ok(opened) = opened.await else {
            return;
        };
        cx.background_executor().timer(lasts).await;
        let _ = opened.update(cx, |_, window, _| window.remove_window());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_flies_from_its_window_to_the_composer() {
        let screen = size(px(1440.), px(900.));
        let home = Bounds::new(point(px(100.), px(50.)), size(px(800.), px(600.)));
        let to = landing(screen, Some(home));
        assert_eq!(to.origin, point(px(472.), px(530.)));
        assert_eq!(landing(screen, None).origin, point(px(692.), px(780.)));
        let from = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(300.)));
        assert_eq!(between(from, to, 0.), from);
        assert_eq!(between(from, to, 1.), to);
        assert_eq!(between(from, to, 0.5).size, size(px(228.), px(178.)));
    }
}
