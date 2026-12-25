//! The window comes back where it was: kept as it moves, and restored only if it still lies
//! wholly on its screen, so that it is never out of sight.

use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui_kit::{App, Bounds, Context, DisplayId, Task, Window, WindowBounds, point, px, size};
use perihelion_engine::{Engine, SavedWindow};

/// The window's smallest size.
pub const SMALLEST: (f32, f32) = (820., 520.);
/// T3 Code's default size, for a first start and for a place that is gone.
const DEFAULT: (f32, f32) = (1100., 780.);

/// The screen and bounds to open the window with.
pub fn restore(engine: &Engine, cx: &mut App) -> (Option<DisplayId>, WindowBounds) {
    let found = engine.saved_window().and_then(|saved| {
        let screen = cx.displays().into_iter().find(|screen| {
            let room = screen.bounds().size;
            screen
                .uuid()
                .is_ok_and(|id| id.to_string() == saved.display)
                && saved.fits((room.width.into(), room.height.into()), SMALLEST)
        })?;
        Some((screen.id(), saved))
    });
    let Some((screen, saved)) = found else {
        let bounds = WindowBounds::centered(None, size(px(DEFAULT.0), px(DEFAULT.1)), cx);
        return (None, bounds);
    };
    let bounds = Bounds::new(
        point(px(saved.x), px(saved.y)),
        size(px(saved.width), px(saved.height)),
    );
    let bounds = if saved.fullscreen {
        WindowBounds::Fullscreen(bounds)
    } else if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    (Some(screen), bounds)
}

/// The window's place now. A maximised or full screen window keeps the bounds it goes back to.
fn place(window: &Window, cx: &App, last: Option<&SavedWindow>) -> Option<SavedWindow> {
    let display = window.display(cx)?.uuid().ok()?.to_string();
    let (maximized, fullscreen) = (window.is_maximized(), window.is_fullscreen());
    let (WindowBounds::Windowed(bounds)
    | WindowBounds::Maximized(bounds)
    | WindowBounds::Fullscreen(bounds)) = window.window_bounds();
    let normal = last.filter(|last| (maximized || fullscreen) && last.display == display);
    let (x, y, width, height) = match normal {
        Some(last) => (last.x, last.y, last.width, last.height),
        None => (
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
        ),
    };
    Some(SavedWindow {
        display,
        x,
        y,
        width,
        height,
        maximized,
        fullscreen,
    })
}

#[derive(Default)]
struct Kept {
    place: Option<SavedWindow>,
    unsaved: bool,
    save: Option<Task<()>>,
}

fn flush(engine: &Engine, kept: &RefCell<Kept>) {
    let mut kept = kept.borrow_mut();
    if std::mem::take(&mut kept.unsaved)
        && let Some(place) = &kept.place
        && let Err(error) = engine.save_window(place)
    {
        log::warn!("saving the window's place failed: {error}");
    }
}

/// Saves the window's place shortly after it changes, and when it closes or the app quits.
pub fn keep<V: 'static>(engine: Engine, window: &mut Window, cx: &mut Context<V>) {
    let kept = Rc::new(RefCell::new(Kept {
        place: engine.saved_window(),
        ..Kept::default()
    }));
    cx.observe_window_bounds(window, {
        let (engine, kept) = (engine.clone(), kept.clone());
        move |_, window, cx| {
            let last = kept.borrow().place.clone();
            let Some(place) = place(window, cx, last.as_ref()) else {
                return;
            };
            let (engine, later) = (engine.clone(), kept.clone());
            let save = cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                flush(&engine, &later);
            });
            let mut kept = kept.borrow_mut();
            kept.place = Some(place);
            kept.unsaved = true;
            kept.save = Some(save);
        }
    })
    .detach();
    cx.on_app_quit({
        let (engine, kept) = (engine.clone(), kept.clone());
        move |_, _| {
            flush(&engine, &kept);
            std::future::ready(())
        }
    })
    .detach();
    cx.on_release(move |_, _| flush(&engine, &kept)).detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    fn saved(display: String) -> SavedWindow {
        SavedWindow {
            display,
            x: 40.,
            y: 30.,
            width: 900.,
            height: 600.,
            maximized: false,
            fullscreen: false,
        }
    }

    #[gpui_kit::test]
    fn the_window_comes_back_only_onto_its_own_screen(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(folder.path()).unwrap();
        let display = cx.update(|cx| cx.displays()[0].uuid().unwrap().to_string());
        let open = |cx: &mut TestAppContext| cx.update(|cx| restore(&engine, cx));
        let centred = |(screen, bounds): (Option<DisplayId>, WindowBounds)| {
            assert_eq!(screen, None);
            let WindowBounds::Windowed(bounds) = bounds else {
                panic!("{bounds:?}");
            };
            assert_eq!(bounds.size, size(px(DEFAULT.0), px(DEFAULT.1)));
        };
        centred(open(cx));

        engine.save_window(&saved(display.clone())).unwrap();
        let (screen, bounds) = open(cx);
        assert!(screen.is_some());
        let WindowBounds::Windowed(bounds) = bounds else {
            panic!("{bounds:?}");
        };
        assert_eq!(bounds.origin, point(px(40.), px(30.)));
        assert_eq!(bounds.size, size(px(900.), px(600.)));

        let mut full = saved(display.clone());
        full.fullscreen = true;
        engine.save_window(&full).unwrap();
        assert!(matches!(open(cx).1, WindowBounds::Fullscreen(_)));
        full = saved(display.clone());
        full.maximized = true;
        engine.save_window(&full).unwrap();
        assert!(matches!(open(cx).1, WindowBounds::Maximized(_)));

        engine
            .save_window(&saved("a screen that is gone".into()))
            .unwrap();
        centred(open(cx));
        let mut off = saved(display);
        off.x = 100_000.;
        engine.save_window(&off).unwrap();
        centred(open(cx));
    }

    #[gpui_kit::test]
    fn a_moved_window_is_saved_shortly_after(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(folder.path()).unwrap();
        struct Blank;
        impl gpui_kit::Render for Blank {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                gpui_kit::Empty
            }
        }
        let window = cx.add_window({
            let engine = engine.clone();
            move |window, cx| {
                keep(engine, window, cx);
                Blank
            }
        });
        cx.simulate_window_resize(window.into(), size(px(930.), px(610.)));
        cx.run_until_parked();
        assert_eq!(engine.saved_window(), None, "not on every step of a drag");
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        let kept = engine.saved_window().unwrap();
        assert_eq!((kept.width, kept.height), (930., 610.));
    }
}
