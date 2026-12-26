use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, TestAppContext, WindowHandle, size};
use perihelion_engine::{DeviceEnv, DeviceSource, DeviceSourceKind, DeviceSourceListing};

use super::*;

/// What the hub's `appstate` streams say, and how many are open.
#[derive(Default)]
struct Apps {
    front: Mutex<String>,
    streams: AtomicUsize,
}

/// Tells `stream` the app in front, at once and each time it changes, until the
/// other end is gone.
fn follow(mut stream: std::net::TcpStream, apps: Arc<Apps>) {
    apps.streams.fetch_add(1, Ordering::SeqCst);
    let _ = write!(stream, "HTTP/1.1 200 OK\r\n\r\n");
    let mut told = String::new();
    loop {
        let front = apps.front.lock().unwrap().clone();
        let line = if front == told {
            ":\n".to_owned()
        } else {
            told = front;
            format!("data: {{\"bundleId\":\"{told}\"}}\n\n")
        };
        if stream.write_all(line.as_bytes()).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    apps.streams.fetch_sub(1, Ordering::SeqCst);
}

/// A hub with one stopped simulator, which boots and powers off.
fn fake_hub(apps: Arc<Apps>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    std::thread::spawn(move || {
        let (mut booted, mut closed) = (false, false);
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&mut stream);
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let (mut line, mut length) = (String::new(), 0);
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && !line.trim().is_empty() {
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                line.clear();
            }
            let mut sent = vec![0; length];
            let _ = reader.read_exact(&mut sent);
            if first.starts_with("GET /vendor/serve-sim/appstate") {
                requests.lock().unwrap().push(first.trim().to_owned());
                let apps = apps.clone();
                std::thread::spawn(move || follow(stream, apps));
                continue;
            }
            if first.starts_with("POST /api/devices/boot") {
                booted = true;
            }
            if first.starts_with("POST /api/devices/shutdown")
                || first.contains("grid/api/shutdown")
            {
                booted = false;
            }
            requests.lock().unwrap().push(first.trim().to_owned());
            if first.starts_with("POST /vendor/serve-emu/api/fold") {
                closed = String::from_utf8_lossy(&sent).contains("closed");
            }
            let mut status = "200 OK";
            let body = if first.contains("api/fold?device=broken") && first.starts_with("POST") {
                status = "500 Broken";
                r#"{"error":"no hinge sensor"}"#.into()
            } else if first.contains("event-log?device=AAA") {
                r#"{"events":[{"timestamp":"2026-12-26T10:11:12Z","msg":"tap"}]}"#.into()
            } else if first.contains("api/fold") {
                let posture = if closed { "closed" } else { "opened" };
                format!(r#"{{"ok":true,"fold":{{"supported":true,"posture":"{posture}"}}}}"#)
            } else if first.starts_with("GET /api/devices") {
                format!(
                    r#"{{"simulators":[{{"id":"AAA","name":"Fixture","version":"iOS 27.0","platform":"ios","booted":{booted},"physical":false}}],"emulators":[]}}"#
                )
            } else {
                r#"{"ok":true}"#.into()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

/// `xcrun` that writes a picture where the screenshot was asked for.
fn fake_xcrun(dir: &Path) -> DeviceEnv {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let xcrun = bin.join("xcrun");
    std::fs::write(
        &xcrun,
        "#!/bin/sh\nfor last; do :; done\necho png > \"$last\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&xcrun, std::fs::Permissions::from_mode(0o755)).unwrap();
    DeviceEnv {
        path: std::env::join_paths([bin, "/bin".into(), "/usr/bin".into()]).unwrap(),
        home: dir.join("home"),
        ..DeviceEnv::default()
    }
}

struct Harness {
    _data: tempfile::TempDir,
    engine: Engine,
    devices: Arc<Devices>,
    view: Entity<DeviceView>,
    frame: WindowHandle<Root>,
    events: Rc<RefCell<Vec<DeviceEvent>>>,
    seen: Arc<Mutex<Vec<String>>>,
    apps: Arc<Apps>,
}

fn harness(cx: &mut TestAppContext, set_up: bool) -> Harness {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let env = fake_xcrun(data.path());
    let devices = Arc::new(Devices::with_env(data.path(), env));
    build(cx, data, engine, devices, set_up)
}

fn build(
    cx: &mut TestAppContext,
    data: tempfile::TempDir,
    engine: Engine,
    devices: Arc<Devices>,
    set_up: bool,
) -> Harness {
    if set_up {
        let mut settings = engine.settings().unwrap();
        settings.use_devices = true;
        settings.devices_set_up = true;
        engine.save_settings(&settings).unwrap();
    }
    let apps: Arc<Apps> = Arc::default();
    let (port, seen) = fake_hub(apps.clone());
    devices.attach(port, "secret");
    cx.update(gpui_kit::init);
    // A source listed again answers from a thread of its own.
    cx.executor().allow_parking();
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut view = None;
    let shots = data.path().join("screenshots");
    let frame = cx.open_window(size(px(900.), px(720.)), |w, cx| {
        let entity =
            cx.new(|cx| DeviceView::empty(engine.clone(), devices.clone(), shots.clone(), cx));
        let captured = events.clone();
        cx.subscribe(&entity, move |_, _, event: &DeviceEvent, _| {
            captured.borrow_mut().push(event.clone());
        })
        .detach();
        view = Some(entity.clone());
        Root::new(entity, w, cx)
    });
    Harness {
        _data: data,
        engine,
        devices,
        view: view.unwrap(),
        frame,
        events,
        seen,
        apps,
    }
}

/// A harness whose `xcrun` is [`SIMULATOR`].
fn simulator(cx: &mut TestAppContext) -> Harness {
    let data = tempfile::tempdir().unwrap();
    let env = fake_xcrun(data.path());
    std::fs::write(data.path().join("bin/xcrun"), SIMULATOR).unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let devices = Arc::new(Devices::with_env(data.path(), env));
    let h = build(cx, data, engine, devices, true);
    // Tall enough to show the whole drawer.
    cx.simulate_window_resize(h.frame.into(), size(px(900.), px(2000.)));
    h
}

impl Harness {
    fn click(&self, cx: &mut TestAppContext, id: impl Into<gpui_kit::ElementId>) {
        let id = id.into();
        cx.update_window(self.frame.into(), |_, w, app| {
            w.render_frame(app);
            w.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn render(&self, cx: &mut TestAppContext) {
        cx.update_window(self.frame.into(), |_, w, app| w.render_frame(app))
            .unwrap();
    }

    /// Waits for what another thread brings.
    fn until(
        &self,
        cx: &mut TestAppContext,
        what: &str,
        done: impl Fn(&mut TestAppContext) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[gpui_kit::test]
fn nothing_runs_until_enabled_then_setup_leads_to_the_list(cx: &mut TestAppContext) {
    let h = harness(cx, false);
    h.render(cx);
    cx.run_until_parked();
    assert!(h.seen.lock().unwrap().is_empty());
    h.click(cx, "device-enable");
    assert!(h.engine.settings().unwrap().use_devices);
    assert!(h.view.read_with(cx, |view, _| view.hub_ready));
    assert!(!h.engine.settings().unwrap().agent_device_access);
    h.click(cx, "device-agents");
    assert!(h.engine.settings().unwrap().agent_device_access);
    h.click(cx, "device-setup-done");
    assert!(h.engine.settings().unwrap().devices_set_up);
    assert!(h.view.read_with(cx, |view, _| view.set_up()));
    h.click(cx, ("device-open", 0usize));
    assert_eq!(
        h.view.read_with(cx, |view, _| view.title()),
        Some("Fixture".into())
    );
}

#[gpui_kit::test]
fn opens_captures_attaches_and_powers_off(cx: &mut TestAppContext) {
    let h = harness(cx, true);
    h.view.update(cx, |view, cx| view.refresh(cx));
    cx.run_until_parked();
    h.click(cx, ("device-open", 0usize));
    assert_eq!(
        h.view
            .read_with(cx, |view, _| view.device_id().map(str::to_owned)),
        Some("AAA".into())
    );
    // Nothing to attach before a shot was saved.
    h.render(cx);
    cx.update_window(h.frame.into(), |_, w, _| {
        assert_eq!(w.find("device-attach").disabled(), Some(true));
    })
    .unwrap();
    h.click(cx, "device-attach");
    h.click(cx, "device-shot");
    let path = h
        .view
        .read_with(cx, |view, _| view.shot.as_ref().unwrap().path.clone());
    assert!(path.exists());
    h.click(cx, "device-attach");
    h.click(cx, "device-float");
    h.click(cx, "device-power-off");
    assert!(h.view.read_with(cx, |view, _| view.device.is_none()));
    let events = h.events.borrow();
    assert!(matches!(&events[0], DeviceEvent::Opened(device) if device.id == "AAA"));
    assert!(matches!(&events[1], DeviceEvent::AttachScreenshot(shot) if *shot == path));
    assert!(matches!(events[2], DeviceEvent::Float));
    assert!(matches!(events[3], DeviceEvent::Close));
    let seen = h.seen.lock().unwrap();
    assert!(seen.iter().any(|r| r.starts_with("POST /api/devices/boot")));
    assert!(seen.iter().any(|r| r.contains("grid/api/shutdown")));
}

#[gpui_kit::test]
fn turning_devices_off_returns_to_setup(cx: &mut TestAppContext) {
    let h = harness(cx, true);
    h.view.update(cx, |view, cx| view.refresh(cx));
    cx.run_until_parked();
    let mut settings = h.engine.settings().unwrap();
    settings.use_devices = false;
    h.view
        .update(cx, |view, cx| view.apply_settings(&settings, cx));
    assert!(!h.view.read_with(cx, |view, _| view.set_up()));
    assert!(h.view.read_with(cx, |view, _| view.listing.is_none()));
    assert!(h.devices.access().is_some(), "the workspace stops the hub");
}

#[gpui_kit::test]
fn turning_devices_on_elsewhere_starts_nothing_before_the_setup(cx: &mut TestAppContext) {
    let h = harness(cx, false);
    let mut settings = h.engine.settings().unwrap();
    settings.use_devices = true;
    h.view
        .update(cx, |view, cx| view.apply_settings(&settings, cx));
    cx.run_until_parked();
    assert!(h.seen.lock().unwrap().is_empty());
    // Accepted in another tab: this one lists the devices too.
    settings.devices_set_up = true;
    h.view
        .update(cx, |view, cx| view.apply_settings(&settings, cx));
    cx.run_until_parked();
    assert!(h.view.read_with(cx, |view, _| view.listing.is_some()));
}

#[gpui_kit::test]
fn a_failed_save_starts_nothing_and_stays_on_screen(cx: &mut TestAppContext) {
    let h = harness(cx, false);
    rusqlite::Connection::open(h._data.path().join("perihelion.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER full BEFORE UPDATE ON kv BEGIN SELECT RAISE(FAIL, 'full'); END;
             CREATE TRIGGER new BEFORE INSERT ON kv BEGIN SELECT RAISE(FAIL, 'full'); END;",
        )
        .unwrap();
    h.click(cx, "device-enable");
    assert!(h.seen.lock().unwrap().is_empty());
    h.view.read_with(cx, |view, _| {
        let (message, failed) = view.status.as_ref().unwrap();
        assert!(*failed && message.contains("full"), "{message}");
    });
}

#[gpui_kit::test]
fn device_action_status_follows_the_real_clear_without_replaying(cx: &mut TestAppContext) {
    let h = harness(cx, true);
    let dir = tempfile::tempdir().unwrap();
    let shot = dir.path().join("device-test.png");
    std::fs::write(&shot, b"fixture").unwrap();
    h.view
        .update(cx, |view, _| view.screenshot_dir = dir.path().into());
    let (panel, frame) = (h.view.clone(), h.frame);
    for reduced in [false, true] {
        cx.update_window(frame.into(), |_, w, app| {
            app.set_reduce_motion(reduced);
            if reduced {
                // Use a file as the directory to exercise an actual I/O failure.
                let invalid = dir.path().join("not-a-directory");
                std::fs::write(&invalid, b"keep").unwrap();
                panel.update(app, |view, _| view.screenshot_dir = invalid);
            }
            w.render_frame(app);
            w.click("device-clear-shots", app);
            w.render_frame(app);
            assert_eq!(
                panel.read(app).busy.as_deref(),
                Some("Clearing screenshots")
            );
            assert_eq!(w.find("device-clear-shots").disabled(), Some(true));
            assert_eq!(panel.read(app).action_motion.opacity() == 1., reduced);
            for _ in 0..16 {
                if w.find("device-close").focused() == Some(true) {
                    break;
                }
                w.focus_next(app);
                w.render_frame(app);
            }
            assert_eq!(w.find("device-close").focused(), Some(true));
            if let Some(tree) = w.debug_a11y_tree_json() {
                assert!(
                    tree.contains(r#""value": "Clearing screenshots""#),
                    "{tree}"
                );
            }
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            w.render_frame(app);
            assert_eq!(w.find("device-close").focused(), Some(true));
            assert!(panel.read(app).busy.is_none());
            let (message, failed) = panel.read(app).status.as_ref().unwrap();
            assert_eq!(*failed, reduced);
            if reduced {
                assert!(message.starts_with("Device action failed: "));
            } else {
                assert_eq!(message.as_ref(), "Removed 1 screenshot");
                assert!(!shot.exists());
            }
            if let Some(tree) = w.debug_a11y_tree_json() {
                assert!(tree.contains(&format!(r#""value": "{message}""#)), "{tree}");
            }
            assert_ne!(w.find("device-clear-shots").disabled(), Some(true));
            assert_eq!(panel.read(app).action_motion.opacity() == 1., reduced);
        })
        .unwrap();
        cx.background_executor
            .advance_clock(Duration::from_millis(200));
        cx.update_window(frame.into(), |_, w, app| {
            w.render_frame(app);
            w.render_frame(app);
            assert_eq!(panel.read(app).action_motion.opacity(), 1.);
        })
        .unwrap();
    }
}

/// `xcrun` of a simulator that keeps its appearance, and whose contrast cannot
/// be turned on. It writes every call to `calls`.
const SIMULATOR: &str = r#"#!/bin/sh
here="$(dirname "$0")"
echo "$*" >> "$here/calls"
case "$*" in
"simctl ui AAA appearance") cat "$here/appearance" 2>/dev/null || echo dark ;;
"simctl ui AAA appearance "*) echo "$5" > "$here/appearance" ;;
"simctl ui AAA content_size") cat "$here/size" 2>/dev/null || echo large ;;
"simctl ui AAA content_size "*) echo "$5" > "$here/size" ;;
"simctl ui AAA increase_contrast") echo disabled ;;
"simctl ui AAA increase_contrast enabled") echo "not on this runtime" >&2; exit 1 ;;
"simctl privacy AAA grant camera "*) echo "refused for $6" >&2; exit 1 ;;
esac
"#;

#[gpui_kit::test]
fn the_tools_drawer_shows_what_the_device_has(cx: &mut TestAppContext) {
    let h = simulator(cx);
    let bin = h._data.path().join("bin");
    h.view.update(cx, |view, cx| view.refresh(cx));
    cx.run_until_parked();
    h.click(cx, ("device-open", 0usize));
    let detail = |cx: &mut TestAppContext| {
        h.view.read_with(cx, |view, _| {
            let drawer = view.drawer.as_ref().unwrap();
            assert!(!drawer.pending);
            (
                drawer.detail.clone().unwrap().settings,
                drawer.error.clone(),
            )
        })
    };

    h.click(cx, "device-tools-toggle");
    let (read, error) = detail(cx);
    assert_eq!(
        (read.dark, read.increase_contrast),
        (Some(true), Some(false))
    );
    // What the hub's helper would say is not guessed without it.
    assert_eq!((read.voice_over, error), (None, None));
    h.render(cx);
    cx.run_until_parked();
    h.click(cx, "device-light");
    assert_eq!(detail(cx).0.dark, Some(false));
    h.click(cx, "device-text-size");
    h.click(cx, ("device-text-size", 2usize));
    assert_eq!(
        detail(cx).0.text_size,
        Some(perihelion_engine::DeviceTextSize::Large)
    );

    // A change that failed says why, and the switch shows the device again.
    h.click(cx, "device-contrast");
    let (read, error) = detail(cx);
    assert_eq!(read.increase_contrast, Some(false));
    assert_eq!(
        error.as_deref(),
        Some("Device action failed: not on this runtime")
    );
    h.click(cx, "device-tools-close");
    assert!(h.view.read_with(cx, |view, _| view.drawer.is_none()));
    h.click(cx, "device-tools-toggle");

    // The tab closes while a change waits: it is told to end, and never runs.
    let cancel = h
        .view
        .read_with(cx, |view, _| view.drawer.as_ref().unwrap().cancel.clone());
    let calls = || std::fs::read_to_string(bin.join("calls")).unwrap();
    std::fs::remove_file(bin.join("calls")).unwrap();
    cx.update_window(h.frame.into(), |_, w, app| {
        w.render_frame(app);
        w.click("device-dark", app);
        w.remove_window();
    })
    .unwrap();
    let Harness { view, _data, .. } = h;
    drop(view);
    cx.update(|_| {});
    cx.run_until_parked();
    assert!(cancel.load(Ordering::SeqCst));
    assert!(!std::fs::exists(bin.join("calls")).unwrap(), "{}", calls());
}

#[gpui_kit::test]
fn a_foldable_emulator_folds_unfolds_and_says_why_not(cx: &mut TestAppContext) {
    let h = harness(cx, true);
    let emulator = |id: &str| Device {
        id: id.into(),
        name: "Fold".into(),
        version: "Android 16".into(),
        platform: perihelion_engine::Platform::Android,
        booted: true,
        physical: false,
        source: String::new(),
    };
    let show = |cx: &mut TestAppContext, id: &str| {
        h.view.update(cx, |view, cx| {
            view.forget_device();
            view.device = Some(emulator(id));
            view.read_fold(cx);
        });
        cx.run_until_parked();
    };
    let closed = |cx: &mut TestAppContext| {
        h.view
            .read_with(cx, |view, _| view.hinge.fold.and_then(|fold| fold.closed))
    };
    show(cx, "emulator-5554");
    assert_eq!(closed(cx), Some(false));
    h.click(cx, "device-fold");
    assert_eq!(closed(cx), Some(true));
    h.click(cx, "device-unfold");
    assert_eq!(closed(cx), Some(false));
    // The command fails after the hinge moved: the posture is read again.
    show(cx, "broken");
    assert_eq!(closed(cx), Some(false));
    h.click(cx, "device-fold");
    assert_eq!(closed(cx), Some(true));
    assert_eq!(
        h.view.read_with(cx, |view, _| view.status.clone()),
        Some(("no hinge sensor".into(), true))
    );
    h.view.update(cx, |view, _| view.forget_device());
    assert!(h.view.read_with(cx, |view, _| view.hinge.fold.is_none()));
}

#[gpui_kit::test]
fn the_app_in_front_comes_over_one_stream_and_is_the_one_acted_on(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let h = simulator(cx);
    let calls = h._data.path().join("bin/calls");
    let front = |app: &str| *h.apps.front.lock().unwrap() = app.into();
    let streams = |count| {
        let apps = h.apps.clone();
        move |_: &mut TestAppContext| apps.streams.load(Ordering::SeqCst) == count
    };
    let opened = || {
        let seen = h.seen.lock().unwrap();
        seen.iter()
            .filter(|line| line.contains("/appstate"))
            .count()
    };
    // The drawer's app, and the one the App ID field offers.
    let named = |app: &'static str| {
        let view = h.view.clone();
        move |cx: &mut TestAppContext| {
            view.read_with(cx, |view, cx| {
                let drawer = view.drawer.as_ref().unwrap();
                drawer.foreground.as_deref() == Some(app)
                    && drawer.grant_app.read(cx).presentation().placeholder() == app
            })
        }
    };
    front("com.first");
    h.view.update(cx, |view, cx| {
        view.set_shown(true, cx);
        view.refresh(cx);
    });
    cx.run_until_parked();
    h.click(cx, ("device-open", 0usize));
    h.click(cx, "device-tools-toggle");
    h.render(cx);
    h.until(cx, "the first app", named("com.first"));

    front("com.second");
    h.until(cx, "the second app", named("com.second"));
    h.click(cx, "device-grant");
    assert_eq!(
        h.view
            .read_with(cx, |view, _| view.drawer.as_ref().unwrap().error.clone()),
        Some("Device action failed: refused for com.second".into())
    );
    assert!(
        std::fs::read_to_string(&calls)
            .unwrap()
            .contains("simctl privacy AAA grant camera com.second\n")
    );
    assert_eq!(opened(), 1, "one stream for all of it");

    // Another tab takes the place, then this one is back, then it closes.
    h.view.update(cx, |view, cx| view.set_shown(false, cx));
    h.until(cx, "no stream while hidden", streams(0));
    h.view.update(cx, |view, cx| view.set_shown(true, cx));
    h.render(cx);
    h.until(cx, "a stream again", streams(1));
    h.click(cx, "device-tools-close");
    h.until(cx, "no stream after closing", streams(0));
    assert_eq!(opened(), 2);
}

#[gpui_kit::test]
fn buttons_wait_for_a_value_and_late_events_stay_with_their_device(cx: &mut TestAppContext) {
    let h = simulator(cx);
    h.view.update(cx, |view, cx| view.refresh(cx));
    cx.run_until_parked();
    h.click(cx, ("device-open", 0usize));
    h.click(cx, "device-tools-toggle");
    h.render(cx);
    cx.run_until_parked();
    let off = |cx: &mut TestAppContext, ids: &[&'static str]| {
        cx.update_window(h.frame.into(), |_, w, app| {
            w.render_frame(app);
            ids.iter()
                // An enabled button says nothing.
                .map(|id| w.find(*id).disabled() == Some(true))
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    let buttons = [
        "device-open-url",
        "device-launch",
        "device-set-location",
        "device-grant",
        "device-revoke",
    ];
    // No app is in front: there is nothing to grant to either.
    assert_eq!(off(cx, &buttons), [true; 5]);
    let fill = |cx: &mut TestAppContext, latitude: &str| {
        cx.update_window(h.frame.into(), |_, w, app| {
            h.view.update(app, |view, cx| {
                let drawer = view.drawer.as_ref().unwrap();
                for (input, value) in [
                    (&drawer.url, "app://x"),
                    (&drawer.app, "com.app"),
                    (&drawer.grant_app, "com.app"),
                    (&drawer.latitude, latitude),
                    (&drawer.longitude, "18"),
                ] {
                    input.update(cx, |input, cx| input.set_value(value.to_owned(), w, cx));
                }
                cx.notify();
            });
        })
        .unwrap();
    };
    fill(cx, "ninety");
    assert_eq!(off(cx, &buttons), [false, false, true, false, false]);
    fill(cx, "90.5");
    assert_eq!(off(cx, &["device-set-location"]), [true]);
    fill(cx, "59.3");
    assert_eq!(off(cx, &["device-set-location"]), [false]);
    // Drawn in the order the keyboard walks.
    cx.update_window(h.frame.into(), |_, w, app| {
        w.render_frame(app);
        assert!(w.find("device-light").bounds().origin.x < w.find("device-dark").bounds().origin.x);
    })
    .unwrap();

    // The log is asked for, then another device takes the drawer.
    cx.update_window(h.frame.into(), |_, w, app| {
        h.view.update(app, |view, cx| {
            view.toggle_events(cx);
            let other = Device {
                id: "BBB".into(),
                ..view.device.clone().unwrap()
            };
            view.forget_device();
            view.device = Some(other);
            view.toggle_tools(w, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    h.view.read_with(cx, |view, _| {
        assert!(view.drawer.as_ref().unwrap().events.is_empty());
    });
    assert!(
        h.seen
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("event-log?device=AAA"))
    );
}

#[gpui_kit::test]
fn a_leased_device_is_given_back_and_offers_no_tools(cx: &mut TestAppContext) {
    let h = simulator(cx);
    let phone = Device {
        id: "lease-1".into(),
        name: "Pixel 9".into(),
        version: "Android 16".into(),
        platform: Platform::Android,
        booted: true,
        physical: true,
        source: "pool".into(),
    };
    cx.update(|cx| {
        h.view.update(cx, |view, cx| {
            view.listing = Some(Listing {
                devices: vec![phone.clone()],
                sources: vec![DeviceSourceListing {
                    id: "pool".into(),
                    label: "Lab".into(),
                    pooled: true,
                    ..DeviceSourceListing::default()
                }],
                ..Listing::default()
            });
            view.device = Some(phone);
            cx.notify();
        });
    });
    cx.update_window(h.frame.into(), |_, w, app| {
        w.render_frame(app);
        // Also a phone, which is not turned off but given back.
        for shown in [
            "device-home",
            "device-back",
            "device-recents",
            "device-return",
        ] {
            assert!(w.try_find(shown).is_some(), "{shown}");
        }
        for hidden in [
            "device-rotate",
            "device-tools-toggle",
            "device-shot",
            "device-attach",
            "device-power-off",
        ] {
            assert!(w.try_find(hidden).is_none(), "{hidden}");
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_source_that_hangs_hides_no_local_device(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let data = tempfile::tempdir().unwrap();
    let env = fake_xcrun(data.path());
    // An `ssh` that reaches nothing and never answers.
    let ssh = data.path().join("bin/ssh");
    std::fs::write(&ssh, "#!/bin/sh\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let engine = Engine::in_memory(&data.path().join("data")).unwrap();
    engine.devices().use_env(env);
    let devices = engine.devices();
    let h = build(cx, data, engine, devices, true);
    let host = DeviceSource::new(
        "Mac mini",
        DeviceSourceKind::Ssh {
            target: "me@mini".into(),
            port: None,
            identity_file: None,
        },
    );
    h.engine.save_device_source(host, None).unwrap();
    h.view.update(cx, |view, cx| view.refresh(cx));
    cx.run_until_parked();
    h.view.read_with(cx, |view, _| {
        let listing = view.listing.as_ref().expect("the local devices");
        assert_eq!(listing.devices.len(), 1);
        assert!(listing.sources[0].loading);
        assert_eq!(view.busy, None);
    });
    h.click(cx, ("device-open", 0usize));
    assert_eq!(
        h.view.read_with(cx, |view, _| view.title()),
        Some("Fixture".into())
    );
    h.click(cx, "device-power-off");
    assert!(h.view.read_with(cx, |view, _| view.device.is_none()));
    // Ends the `ssh`: the source then answers why it has nothing.
    h.devices.stop();
    h.until(cx, "the source's answer", |cx| {
        h.view.read_with(cx, |view, _| view.asking.is_empty())
    });
}
