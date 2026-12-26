//! Added by Perihelion: a zoom of everything a window draws and takes. GPUI is told a smaller
//! viewport and a larger scale factor, and every position that crosses the platform boundary is
//! converted here, so layout, drawing and hit testing stay in one coordinate space.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{
    Bounds, FileDropEvent, Pixels, PlatformInput, Point, ScrollDelta, Size, point, px, size,
};

static ZOOM: AtomicU32 = AtomicU32::new(f32::to_bits(1.));

/// How many native points one GPUI pixel covers, in every window.
pub fn content_zoom() -> f32 {
    f32::from_bits(ZOOM.load(Ordering::Relaxed))
}

/// Sets [`content_zoom`]. Each open window then needs `Window::bounds_changed`.
pub fn set_content_zoom(zoom: f32) {
    if zoom.is_finite() && zoom > 0. {
        ZOOM.store(zoom.to_bits(), Ordering::Relaxed);
    }
}

pub(crate) fn point_in(native: Point<Pixels>) -> Point<Pixels> {
    let zoom = content_zoom();
    point(px(native.x.as_f32() / zoom), px(native.y.as_f32() / zoom))
}

pub(crate) fn size_in(native: Size<Pixels>) -> Size<Pixels> {
    let zoom = content_zoom();
    size(
        px(native.width.as_f32() / zoom),
        px(native.height.as_f32() / zoom),
    )
}

pub(crate) fn size_out(logical: Size<Pixels>) -> Size<Pixels> {
    let zoom = content_zoom();
    size(
        px(logical.width.as_f32() * zoom),
        px(logical.height.as_f32() * zoom),
    )
}

pub(crate) fn bounds_out(logical: Bounds<Pixels>) -> Bounds<Pixels> {
    let zoom = content_zoom();
    Bounds {
        origin: point(
            px(logical.origin.x.as_f32() * zoom),
            px(logical.origin.y.as_f32() * zoom),
        ),
        size: size_out(logical.size),
    }
}

/// An event as AppKit gave it, in GPUI's pixels.
pub(crate) fn input_in(mut event: PlatformInput) -> PlatformInput {
    if content_zoom() == 1. {
        return event;
    }
    let scroll = |delta: &mut ScrollDelta| {
        if let ScrollDelta::Pixels(pixels) = delta {
            *pixels = point_in(*pixels);
        }
    };
    match &mut event {
        PlatformInput::KeyDown(_)
        | PlatformInput::KeyUp(_)
        | PlatformInput::ModifiersChanged(_) => {}
        PlatformInput::MouseDown(event) => event.position = point_in(event.position),
        PlatformInput::MouseUp(event) => event.position = point_in(event.position),
        PlatformInput::MouseMove(event) => event.position = point_in(event.position),
        PlatformInput::MousePressure(event) => event.position = point_in(event.position),
        PlatformInput::MouseExited(event) => event.position = point_in(event.position),
        PlatformInput::Pinch(event) => event.position = point_in(event.position),
        PlatformInput::Scroll(event) => {
            event.position = point_in(event.position);
            scroll(&mut event.delta);
        }
        PlatformInput::FileDrop(
            FileDropEvent::Entered { position, .. }
            | FileDropEvent::Pending { position }
            | FileDropEvent::Submit { position },
        ) => *position = point_in(*position),
        _ => {}
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{MouseDownEvent, ScrollEvent};

    #[test]
    fn positions_and_sizes_shrink_as_the_window_zooms_in() {
        set_content_zoom(1.5);
        let at = point(px(300.), px(150.));
        let down = input_in(PlatformInput::MouseDown(MouseDownEvent {
            position: at,
            ..Default::default()
        }));
        assert!(matches!(down, PlatformInput::MouseDown(e) if e.position == point(px(200.), px(100.))));
        let scroll = input_in(PlatformInput::Scroll(ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(0.), px(30.))),
            ..Default::default()
        }));
        assert!(matches!(
            scroll,
            PlatformInput::Scroll(e)
                if matches!(e.delta, ScrollDelta::Pixels(d) if d == point(px(0.), px(20.)))
        ));
        assert_eq!(size_in(size(px(1200.), px(600.))), size(px(800.), px(400.)));
        assert_eq!(bounds_out(Bounds::new(at, size(px(10.), px(10.)))).origin, point(px(450.), px(225.)));
        set_content_zoom(0.);
        assert_eq!(content_zoom(), 1.5);
        set_content_zoom(1.);
    }
}
