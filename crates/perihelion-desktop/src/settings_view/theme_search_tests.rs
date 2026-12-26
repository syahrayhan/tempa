//! The search of "Add a theme" against recorded answers from this computer.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{App, AppContext as _, TestAppContext, Window, px};
use perihelion_engine::{CustomTheme, Engine, ThemeRegistry};

use super::super::{SettingsTab, SettingsView};
use super::{compact, icon_of};

type Answers = Arc<Mutex<Vec<(String, u16, String)>>>;

/// Answers a `GET` or `HEAD` by path, and counts what was asked.
fn serve() -> (u16, Answers, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answers = Answers::default();
    let asked = Arc::new(Mutex::new(0));
    let (routes, count) = (answers.clone(), asked.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut header = String::new();
            while reader.read_line(&mut header).unwrap() > 2 {
                header.clear();
            }
            let mut parts = line.split_whitespace();
            let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let path = target.split('?').next().unwrap_or_default();
            *count.lock().unwrap() += 1;
            let (status, body) = routes
                .lock()
                .unwrap()
                .iter()
                .find(|(route, ..)| route == path)
                .map_or((404, String::new()), |(_, status, body)| {
                    (*status, body.clone())
                });
            let _ = write!(
                stream,
                "HTTP/1.1 {status} x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                if method == "HEAD" { "" } else { &body }
            );
        }
    });
    (port, answers, asked)
}

fn publish(port: u16, answers: &Answers) {
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    let manifest = r#"{"license":"MIT","contributes":{"themes":[{"path":"a.json"}]}}"#;
    let detail = serde_json::json!({
        "namespace": "ada", "name": "night", "version": "1", "license": "MIT",
        "files": {"manifest": url("/manifest"), "sha256": url("/sha256"),
                  "download": url("/vsix")}
    });
    *answers.lock().unwrap() = vec![
        (
            "/api/-/search".into(),
            200,
            r#"{"extensions":[{"namespace":"ada","name":"night"}]}"#.into(),
        ),
        ("/api/ada/night".into(), 200, detail.to_string()),
        ("/manifest".into(), 200, manifest.into()),
        ("/vsix".into(), 200, "package".into()),
        ("/sha256".into(), 200, "0".repeat(64)),
    ];
}

#[gpui_kit::test]
fn nothing_is_asked_before_a_search_and_a_failed_one_can_be_retried(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let mut view = None;
    let window = cx.open_window(gpui_kit::size(px(1200.), px(900.)), |window, app| {
        let settings = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
        view = Some(settings.clone());
        Root::new(settings, window, app)
    });
    let (view, window) = (view.unwrap(), window.into());
    let frame = |cx: &mut TestAppContext, act: &dyn Fn(&mut Window, &mut App)| {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            act(window, app);
        })
        .unwrap();
        // The debounce, then the search itself.
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    };
    let (port, answers, asked) = serve();

    frame(cx, &|w, app| {
        view.update(app, |view, cx| {
            view.select_tab(SettingsTab::Appearance, w, cx);
            view.toggle_import(w, cx);
            let search = view.appearance.search.as_mut().unwrap();
            search.registry = ThemeRegistry::local(port);
        })
    });
    assert_eq!(
        *asked.lock().unwrap(),
        0,
        "no request before the user searches"
    );

    let search_for = |words: &'static str| {
        let view = view.clone();
        move |w: &mut Window, app: &mut App| {
            view.update(app, |view, cx| {
                let input = view.appearance.search.as_ref().unwrap().input.clone();
                input.update(cx, |input, cx| input.set_value(words, w, cx));
                view.theme_query_changed(w, cx);
            })
        }
    };
    answers
        .lock()
        .unwrap()
        .push(("/api/-/search".into(), 500, String::new()));
    frame(cx, &search_for("night"));
    cx.update(|app| {
        let search = view.read(app).appearance.search.as_ref().unwrap();
        let (error, retry) = search.error.as_ref().unwrap();
        assert_eq!(error.as_ref(), "Open VSX search is unavailable right now.");
        assert!(retry);
    });

    publish(port, &answers);
    frame(cx, &|w, app| w.click("theme-search-retry", app));
    frame(cx, &|w, _| {
        assert!(w.try_find("theme-install-ada.night").is_some())
    });

    // A download that fails its check is not installed, and says why.
    frame(cx, &|w, app| w.click("theme-install-ada.night", app));
    cx.update(|app| {
        let search = view.read(app).appearance.search.as_ref().unwrap();
        let (error, retry) = search.error.as_ref().unwrap();
        assert_eq!(
            error.as_ref(),
            "That Open VSX theme failed its integrity check."
        );
        assert!(!retry);
        assert!(search.installing.is_none());
    });
    assert!(engine.custom_themes().unwrap().is_empty());

    // Words typed while an install runs are searched when it ends.
    let before = *asked.lock().unwrap();
    frame(cx, &|w, app| {
        view.update(app, |view, cx| {
            let search = view.appearance.search.as_ref().unwrap();
            let extension = search.results.as_ref().unwrap()[0].extension.clone();
            let input = search.input.clone();
            view.install_extension(extension, w, cx);
            input.update(cx, |input, cx| input.set_value("nord", w, cx));
            view.theme_query_changed(w, cx);
        })
    });
    cx.update(|app| {
        let search = view.read(app).appearance.search.as_ref().unwrap();
        assert_eq!(search.query, "nord");
        assert!(search.results.is_some() && !search.searching);
        let error = &search.error.as_ref().expect("the install's error stays").0;
        assert_eq!(
            error.as_ref(),
            "That Open VSX theme failed its integrity check."
        );
    });
    assert!(*asked.lock().unwrap() > before + 3, "searched again");

    // Closing the panel ends what is in flight.
    let stopped = cx.update(|app| {
        view.read(app)
            .appearance
            .search
            .as_ref()
            .unwrap()
            .stop
            .0
            .clone()
    });
    frame(cx, &|w, app| {
        view.update(app, |view, cx| {
            view.toggle_import(w, cx);
            view.toggle_import(w, cx);
        })
    });
    assert!(stopped.load(std::sync::atomic::Ordering::Relaxed));
    frame(cx, &|w, app| {
        view.update(app, |view, cx| {
            let search = view.appearance.search.as_mut().unwrap();
            search.registry = ThemeRegistry::local(port);
            let input = search.input.clone();
            input.update(cx, |input, cx| input.set_value("night", w, cx));
            view.theme_query_changed(w, cx);
        })
    });

    // Installed before: it asks first.
    engine
        .add_custom_theme(CustomTheme {
            name: "Night".into(),
            dark: Some(Default::default()),
            collection: Some("open-vsx:ada.night".into()),
            ..Default::default()
        })
        .unwrap();
    frame(cx, &|_, app| {
        view.update(app, |view, cx| {
            view.appearance.themes = view.engine.custom_themes().unwrap();
            cx.notify();
        })
    });
    let before = *asked.lock().unwrap();
    frame(cx, &|w, app| w.click("theme-install-ada.night", app));
    frame(cx, &|w, app| assert!(w.has_active_dialog(app)));
    assert_eq!(*asked.lock().unwrap(), before, "nothing downloaded yet");
}

#[test]
fn downloads_are_written_as_t3_writes_them() {
    for (n, text) in [
        (0, "0"),
        (999, "999"),
        (1_234, "1.2K"),
        (950_000, "950K"),
        (999_999, "1M"),
        (12_300_000, "12.3M"),
    ] {
        assert_eq!(compact(n), text);
    }
}

/// A WebP of `frames` pictures, `side` pixels on a side.
fn animated(side: u32, frames: usize) -> Vec<u8> {
    let mut still = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut still)
        .encode(
            &vec![0x80; (side * side * 4) as usize],
            side,
            side,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    let chunk = |name: &[u8; 4], data: &[u8]| {
        let mut out = name.to_vec();
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out.resize(out.len() + data.len() % 2, 0);
        out
    };
    let size = |n: u32| (n - 1).to_le_bytes()[..3].to_vec();
    let canvas = [size(side), size(side)].concat();
    let mut body = b"WEBP".to_vec();
    body.extend(chunk(b"VP8X", &[&[2, 0, 0, 0][..], &canvas].concat()));
    body.extend(chunk(b"ANIM", &[0; 6]));
    for _ in 0..frames {
        // The frame's chunk follows the file header of the still picture.
        let frame = [&[0; 6][..], &canvas, &[10, 0, 0, 0], &still[12..]].concat();
        body.extend(chunk(b"ANMF", &frame));
    }
    chunk(b"RIFF", &body)
}

#[test]
fn an_icon_is_drawn_as_one_small_still_picture() {
    let moving = animated(512, 60);
    let icon = icon_of(&moving).expect("the first frame is shown");
    let drawn = image::load_from_memory_with_format(&icon.bytes, image::ImageFormat::Png)
        .expect("a PNG, which holds no animation here");
    assert_eq!((drawn.width(), drawn.height()), (80, 80));
    // A side past the limit, a side of 0, an SVG, another kind of picture and
    // what is no picture have no icon.
    let empty = b"GIF89a\0\0\x10\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\0\0\x10\0\0\x02\x01\x2c\0;";
    assert!(icon_of(empty).is_none());
    assert!(icon_of(b"farbfeld\0\0\0\x01\0\0\0\x01\0\0\0\0\0\0\xff\xff").is_none());
    assert!(icon_of(&animated(2049, 1)).is_none());
    assert!(icon_of(br#"<svg xmlns="http://www.w3.org/2000/svg" width="1e9"/>"#).is_none());
    assert!(icon_of(b"not a picture").is_none());
}
