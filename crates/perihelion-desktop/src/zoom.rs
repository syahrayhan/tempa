//! The zoom of the whole window: View's menu items, their keys and Ctrl+wheel, with T3 Code's
//! steps. macOS only: the drawing lives in `vendor/gpui-pre-macos`.

use gpui_kit::{
    App, DispatchPhase, Global, IntoElement, KeyBinding, ScrollDelta, ScrollEvent, Styled as _,
    Task, canvas,
};
use perihelion_engine::{Engine, clamp_zoom_steps, zoom_factor};

use crate::later::Later;

gpui_kit::actions!(perihelion_zoom, [ActualSize, ZoomInApp, ZoomOutApp]);

/// Precise scrolling adds up to this much before it counts as a wheel notch.
const NOTCH: f32 = 50.;

struct Zoom {
    steps: i8,
    later: Later<i8>,
    save: Option<Task<()>>,
    scrolled: f32,
}

impl Global for Zoom {}

/// How much larger than its natural size the window is drawn; for what is measured in points.
pub(crate) fn factor() -> f32 {
    #[cfg(test)]
    return TEST_FACTOR.get();
    #[cfg(all(not(test), target_os = "macos"))]
    return gpui_macos::content_zoom();
    #[cfg(all(not(test), not(target_os = "macos")))]
    1.
}

// A test has its own factor: the real one is a process global it must not leave behind.
#[cfg(test)]
thread_local!(static TEST_FACTOR: std::cell::Cell<f32> = const { std::cell::Cell::new(1.) });

pub(crate) fn set_factor(factor: f32) {
    #[cfg(test)]
    TEST_FACTOR.set(factor);
    #[cfg(all(not(test), target_os = "macos"))]
    gpui_macos::set_content_zoom(factor);
    #[cfg(all(not(test), not(target_os = "macos")))]
    let _ = factor;
}

/// Applies the saved zoom and listens for its keys. Call before the window opens, after
/// `gpui_kit::init`.
pub fn install(engine: &Engine, cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let steps = engine.zoom_steps();
    let engine = engine.clone();
    let later = Later::new(move |steps| {
        if let Err(error) = engine.set_zoom_steps(steps) {
            log::warn!("saving the zoom failed: {error}");
        }
    });
    cx.on_app_quit({
        let later = later.clone();
        move |_| {
            later.flush();
            std::future::ready(())
        }
    })
    .detach();
    cx.set_global(Zoom {
        steps,
        later,
        save: None,
        scrolled: 0.,
    });
    // Under the root of every window, dialogs too. A preview's own zoom keys are deeper and win.
    let bind = |key: &'static str| match key {
        "cmd-0" => KeyBinding::new(key, ActualSize, Some("Root")),
        "cmd--" => KeyBinding::new(key, ZoomOutApp, Some("Root")),
        _ => KeyBinding::new(key, ZoomInApp, Some("Root")),
    };
    cx.bind_keys(["cmd-shift-=", "cmd-+", "cmd-=", "cmd--", "cmd-0"].map(bind));
    cx.on_action(|_: &ActualSize, cx| step(None, cx));
    cx.on_action(|_: &ZoomInApp, cx| step(Some(1), cx));
    cx.on_action(|_: &ZoomOutApp, cx| step(Some(-1), cx));
    apply(steps, cx);
}

/// One step in or out, or back to 100%.
fn step(by: Option<i8>, cx: &mut App) {
    let Some(zoom) = cx.try_global::<Zoom>() else {
        return;
    };
    let steps = clamp_zoom_steps(by.map_or(0, |by| zoom.steps.saturating_add(by)));
    let save = zoom.later.clone().set(steps, cx);
    let zoom = cx.global_mut::<Zoom>();
    zoom.steps = steps;
    zoom.save = Some(save);
    apply(steps, cx);
}

fn apply(steps: i8, cx: &mut App) {
    set_factor(zoom_factor(steps));
    // The window that asked is still being updated.
    cx.defer(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, cx| {
                window.set_traffic_light_position(crate::workspace::traffic_light_position());
                window.bounds_changed(cx);
            });
        }
    });
}

/// Takes Ctrl+wheel before anything under it scrolls. An empty element: put it anywhere in the
/// window's first child.
pub(crate) fn wheel() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|event: &ScrollEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture || !event.modifiers.control {
                    return;
                }
                if !cx.has_global::<Zoom>() {
                    return;
                }
                cx.stop_propagation();
                let zoom = cx.global_mut::<Zoom>();
                let by = match event.delta {
                    ScrollDelta::Lines(lines) => lines.y,
                    ScrollDelta::Pixels(pixels) => {
                        zoom.scrolled += pixels.y.as_f32();
                        if zoom.scrolled.abs() < NOTCH {
                            return;
                        }
                        zoom.scrolled
                    }
                };
                zoom.scrolled = 0.;
                if by != 0. {
                    step(Some(if by > 0. { 1 } else { -1 }), cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn zoom_steps_are_kept_and_reset(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&engine, cx);
        });
        let settle = |cx: &mut TestAppContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(600));
            cx.run_until_parked();
        };
        cx.update(|cx| cx.dispatch_action(&ZoomInApp));
        cx.update(|cx| cx.dispatch_action(&ZoomInApp));
        assert!((factor() - 1.2).abs() < 1e-6);
        assert_eq!(engine.zoom_steps(), 0, "not a write for every step");
        settle(cx);
        assert_eq!(engine.zoom_steps(), 2);
        cx.update(|cx| cx.dispatch_action(&ActualSize));
        settle(cx);
        assert_eq!(engine.zoom_steps(), 0);
        cx.update(|cx| cx.dispatch_action(&ZoomOutApp));
        // Quitting right after keeps it.
        cx.quit();
        assert_eq!(engine.zoom_steps(), -1);
        set_factor(1.);
    }
}
