use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, TestAppContext, WindowHandle, size};
use perihelion_engine::DeviceEnv;

use super::*;

/// A hub with one stopped simulator, which boots and powers off.
fn fake_hub() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    std::thread::spawn(move || {
        let mut booted = false;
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
            let _ = reader.read_exact(&mut vec![0; length]);
            if first.starts_with("POST /api/devices/boot") {
                booted = true;
            }
            if first.starts_with("POST /api/devices/shutdown")
                || first.contains("grid/api/shutdown")
            {
                booted = false;
            }
            requests.lock().unwrap().push(first.trim().to_owned());
            let body = if first.starts_with("GET /api/devices") {
                format!(
                    r#"{{"simulators":[{{"id":"AAA","name":"Fixture","version":"iOS 27.0","platform":"ios","booted":{booted},"physical":false}}],"emulators":[]}}"#
                )
            } else {
                r#"{"ok":true}"#.into()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
}

fn harness(cx: &mut TestAppContext, set_up: bool) -> Harness {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    if set_up {
        let mut settings = engine.settings().unwrap();
        settings.use_devices = true;
        settings.devices_set_up = true;
        engine.save_settings(&settings).unwrap();
    }
    let devices = Arc::new(Devices::with_env(data.path(), fake_xcrun(data.path())));
    let (port, seen) = fake_hub();
    devices.attach(port, "secret");
    cx.update(gpui_kit::init);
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
    }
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
    assert!(matches!(&events[0], DeviceEvent::Opened(id) if id == "AAA"));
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
