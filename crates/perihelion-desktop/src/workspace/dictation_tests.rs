use std::sync::Arc;

use super::super::shortcuts::tests::window_with_chats;
use super::*;
use crate::voice::fake::Fake;
use gpui_kit::{AnyWindowHandle, TestAppContext, test::TestWindowExt as _};

type Owner = Entity<Workspace>;

struct Setup {
    owner: Owner,
    window: AnyWindowHandle,
    ids: Vec<ThreadId>,
    fake: Fake,
    _dirs: Box<dyn std::any::Any>,
}

fn setup(cx: &mut TestAppContext, destination: Option<Destination>) -> Setup {
    let (owner, window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
    let fake = Fake::default();
    cx.update(|app| voice::install(Arc::new(fake.clone()), app));
    cx.update_window(window, |_, w, app| {
        owner.update(app, |view, cx| {
            view.settings = view
                .engine
                .update_settings(|s| s.voice.destination = destination)
                .unwrap();
            view.open_thread(&ids[0], w, cx);
            view.composer.update(cx, |input, cx| {
                input.focus(w, cx);
                // Typed, so the cursor is after it.
                input.replace("Please".to_owned(), w, cx);
            });
        });
        w.render_frame(app);
    })
    .unwrap();
    Setup {
        owner,
        window,
        ids,
        fake,
        _dirs: Box::new(dirs),
    }
}

impl Setup {
    fn step(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window, |_, w, app| {
            act(w, app);
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(self.window, |_, w, app| w.render_frame(app))
            .unwrap();
    }

    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |w, app| w.click(id, app));
    }

    fn draft(&self, cx: &mut TestAppContext) -> String {
        cx.update(|app| self.owner.read(app).composer.read(app).value().to_string())
    }

    fn open_microphones(&self) -> usize {
        self.fake.0.lock().unwrap().open
    }
}

#[gpui_kit::test]
fn without_a_destination_the_button_opens_setup_and_records_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, None);
    t.click(cx, "dictate");
    cx.update(|app| assert!(t.owner.read(app).panel == Panel::Settings));
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
}

#[gpui_kit::test]
fn stop_writes_at_the_cursor_and_sends_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    t.click(cx, "dictation-stop");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    cx.update(|app| {
        let view = t.owner.read(app).engine.thread_view(&t.ids[0]).unwrap();
        assert!(view.items.is_empty(), "nothing was sent");
    });
}

#[gpui_kit::test]
fn escape_discards_and_leaving_the_chat_releases_the_microphone(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.step(cx, |w, app| w.press("escape", app));
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please");

    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cx.update_window(t.window, |_, w, app| {
        t.owner
            .update(app, |view, cx| view.open_thread(&t.ids[1], w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.fake.0.lock().unwrap().recognized, 0);
}

#[gpui_kit::test]
fn the_shortcut_toggles_and_a_hold_ends_on_release(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let chord = if cfg!(target_os = "macos") {
        "cmd-shift-d"
    } else {
        "ctrl-shift-d"
    };
    let press = |cx: &mut TestAppContext| t.step(cx, |w, app| w.press(chord, app));
    let release = |cx: &mut TestAppContext| {
        cx.update_window(t.window, |_, w, app| {
            t.owner
                .update(app, |view, cx| view.dictation_key_released(w, cx));
        })
        .unwrap();
        cx.run_until_parked();
    };
    // A tap keeps recording; the next tap stops.
    press(cx);
    release(cx);
    assert_eq!(t.open_microphones(), 1);
    press(cx);
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    release(cx);

    cx.update(|app| {
        t.owner.update(app, |view, _| {
            view.settings.voice.shortcut = perihelion_engine::ShortcutMode::Hold;
        })
    });
    // Key down alone: `press` also lets go.
    cx.update_window(t.window, |_, w, app| {
        t.owner
            .update(app, |view, cx| view.toggle_dictation(true, w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    release(cx);
    assert_eq!(t.open_microphones(), 0);
}

#[gpui_kit::test]
fn a_refused_microphone_offers_system_settings(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().deny_microphone = true;
    t.click(cx, "dictate");
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
    cx.update(|app| {
        let dictation = &t.owner.read(app).dictation;
        assert!(dictation.denied.is_some() && dictation.session.is_none());
    });
}

#[gpui_kit::test]
fn off_hides_the_button_and_ignores_the_shortcut(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Off));
    cx.update_window(t.window, |_, w, app| {
        assert!(w.try_find("dictate").is_none());
        w.press("cmd-shift-d", app);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
}

#[test]
fn a_recording_is_written_only_to_be_attached() {
    let path = write_recording(&[1, 2, 3]).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        perihelion_engine::wav(&[1, 2, 3])
    );
    std::fs::remove_file(path).unwrap();
}
