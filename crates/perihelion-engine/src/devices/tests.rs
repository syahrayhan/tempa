use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::*;

/// A hub in this process: answers `handle(request line, body)` as JSON.
fn serve(
    listener: TcpListener,
    seen: Arc<Mutex<Vec<String>>>,
    handle: impl Fn(&str) -> (u16, String) + Send + 'static,
) {
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&mut stream);
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let (mut line, mut length, mut head) = (String::new(), 0, String::new());
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && !line.trim().is_empty() {
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                head.push_str(&line);
                line.clear();
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let request = first.trim().trim_end_matches(" HTTP/1.1").to_owned();
            seen.lock().unwrap().push(format!(
                "{request} {}|{}",
                String::from_utf8_lossy(&body),
                if head.contains("Bearer secret") {
                    "auth"
                } else {
                    "anonymous"
                }
            ));
            let (status, body) = handle(&request);
            // Chunked, as the hub answers.
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                body.len()
            );
        }
    });
}

pub(super) fn fake_hub(
    handle: impl Fn(&str) -> (u16, String) + Send + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    serve(listener, seen.clone(), handle);
    (port, seen)
}

pub(super) fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `bin` first on the path, then the system's own tools for the fakes.
pub(super) fn env(dir: &Path) -> Env {
    Env {
        path: std::env::join_paths([dir.join("bin"), "/bin".into(), "/usr/bin".into()]).unwrap(),
        home: dir.join("home"),
        ..Env::default()
    }
}

const FAKE_NPM: &str = r#"echo "$@" >> "$(dirname "$0")/npm.log"
mkdir -p "$3/node_modules/expo-device-hub/dist/server"
echo entry > "$3/node_modules/expo-device-hub/dist/server/cli.mjs""#;

#[test]
fn installs_once_at_the_pinned_version() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("devices");
    let npm = dir.path().join("bin/npm");
    script(&npm, FAKE_NPM);
    let path = env(dir.path()).path;
    let entry = toolchain::ensure(&root, Some(npm.clone()), &path, &|_| {}).unwrap();
    assert!(entry.ends_with(
        "tools/expo-device-hub/0.26.1/node_modules/expo-device-hub/dist/server/cli.mjs"
    ));
    toolchain::ensure(&root, Some(npm.clone()), &path, &|_| {}).unwrap();
    let log = std::fs::read_to_string(dir.path().join("bin/npm.log")).unwrap();
    assert_eq!(log.lines().count(), 1);
    assert!(log.starts_with("install --prefix "));
    assert!(
        log.trim_end()
            .ends_with("--no-fund --no-audit expo-device-hub@0.26.1")
    );
    assert_eq!(
        toolchain::versions(&root, false),
        ToolVersions {
            required: "0.26.1",
            installed: vec!["0.26.1".into()],
            running: None,
        }
    );
    // Without the marker the folder is an interrupted install: it is redone.
    std::fs::remove_file(root.join("tools/expo-device-hub/0.26.1/.install-complete")).unwrap();
    assert!(toolchain::versions(&root, false).installed.is_empty());
    toolchain::ensure(&root, Some(npm), &path, &|_| {}).unwrap();
    let log = std::fs::read_to_string(dir.path().join("bin/npm.log")).unwrap();
    assert_eq!(log.lines().count(), 2);
}

#[test]
fn a_failed_install_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("devices");
    let npm = dir.path().join("bin/npm");
    script(&npm, "exit 3");
    let path = env(dir.path()).path;
    let error = toolchain::ensure(&root, Some(npm), &path, &|_| {}).unwrap_err();
    assert!(error.contains("running npm install"), "{error}");
    assert_eq!(
        std::fs::read_dir(root.join("tools/expo-device-hub"))
            .unwrap()
            .count(),
        0
    );
    let error = toolchain::ensure(&root, None, &path, &|_| {}).unwrap_err();
    assert!(error.contains("npm"), "{error}");
}

#[test]
fn node_must_be_present_and_new_enough() {
    let dir = tempfile::tempdir().unwrap();
    let node = dir.path().join("bin/node");
    assert!(toolchain::check_node(None).unwrap_err().contains("Node.js"));
    script(&node, "echo v20.11.1");
    let error = toolchain::check_node(Some(node.clone())).unwrap_err();
    assert!(
        error.contains("22.12") && error.contains("v20.11.1"),
        "{error}"
    );
    script(&node, "echo v22.12.0");
    assert_eq!(toolchain::check_node(Some(node.clone())).unwrap(), node);
}

#[test]
fn says_what_is_missing_for_android() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = env(dir.path());
    env.path = dir.path().join("bin").into();
    let report = host::report(&env);
    assert!(report.android_problem.unwrap().contains("ANDROID_HOME"));

    // A partial SDK in ANDROID_HOME loses to the complete one in the usual place.
    let partial = dir.path().join("partial");
    script(&partial.join("platform-tools/adb"), "true");
    let full = dir.path().join("home/Library/Android/sdk");
    script(&full.join("platform-tools/adb"), "true");
    script(&full.join("emulator/emulator"), "true");
    env.android_home = Some(partial.clone());
    let report = host::report(&env);
    assert_eq!(report.sdk.root.as_deref(), Some(full.as_path()));
    assert_eq!(report.android_problem, None);
    assert!(report.emulator_problem.unwrap().contains("ffmpeg"));

    std::fs::remove_dir_all(&full).unwrap();
    let report = host::report(&env);
    assert_eq!(report.sdk.root.as_deref(), Some(partial.as_path()));
    assert!(report.emulator_problem.unwrap().contains("Emulator"));
    let path = host::tool_path(&env, &report.sdk);
    assert_eq!(
        std::env::split_paths(&path).next(),
        Some(partial.join("platform-tools"))
    );
}

#[test]
fn the_users_emulator_arguments_come_last() {
    let dir = tempfile::tempdir().unwrap();
    let emulator = dir.path().join("sdk/emulator/emulator");
    script(&emulator, "echo 'modes: emulated webcam0'");
    let sdk = AndroidSdk {
        emulator: Some(emulator),
        ..AndroidSdk::default()
    };
    let mut env = env(dir.path());
    env.emulator_args = Some("-gpu auto".into());
    let args = host::emulator_args(&env, &sdk).unwrap();
    assert!(args.ends_with("-camera-back emulated -gpu auto"), "{args}");
    if cfg!(target_os = "macos") {
        assert!(args.starts_with("-gpu host "), "{args}");
    }
    assert_eq!(
        host::emulator_args(&env, &AndroidSdk::default()).as_deref(),
        Some("-gpu auto")
    );
}

pub(super) const HUB_LIST: &str = r#"{"simulators":[
{"id":"AAA","name":"iPhone 17","version":"iOS 27.0","platform":"ios","booted":false,"physical":false},
{"id":"BBB","name":"iPhone Air","version":"iOS 27.0","platform":"ios","booted":true,"physical":false}],
"emulators":[{"id":"emulator-5554","name":"Pixel","version":"Android 16","platform":"android","booted":true,"physical":false}],
"errors":[{"message":"[android-utils] no sdk"},{"message":"Simulators are slow","error":"Error: busy\n    at run (x.js:1)"}]}"#;

#[test]
fn reads_the_device_list_and_its_problems() {
    let parsed = list::parse(HUB_LIST.as_bytes(), false, false).unwrap();
    assert_eq!(parsed.warnings, ["Simulators are slow Error: busy"]);
    assert!(!parsed.avdmanager_failed);
    let mut devices = parsed.devices;
    list::add_avds(&mut devices, "INFO    | Storing crashdata\nPixel\nTablet\n");
    list::sort(&mut devices);
    let ids: Vec<_> = devices.iter().map(|d| (d.id.as_str(), d.booted)).collect();
    assert_eq!(
        ids,
        [
            ("BBB", true),
            ("AAA", false),
            ("emulator-5554", true),
            ("Tablet", false)
        ]
    );
    assert!(list::parse(b"{}", true, true).is_err());
    let adb = "List of devices attached\nemulator-5554 device model:sdk_phone\nR5C unauthorized\nX1 offline\nP1 device\n";
    assert_eq!(
        list::adb_devices(adb),
        [
            ("emulator-5554".to_owned(), Some("sdk phone".to_owned())),
            ("P1".to_owned(), None)
        ]
    );
}

fn ios(booted: bool) -> Device {
    Device {
        id: "AAA".into(),
        name: "iPhone 17".into(),
        version: "iOS 27.0".into(),
        platform: Platform::Ios,
        booted,
        physical: false,
        source: String::new(),
    }
}

#[test]
fn opens_and_powers_off_through_the_hub_with_its_token() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    assert_eq!(
        devices.list().unwrap_err(),
        "The device hub is not running."
    );
    let (port, seen) = fake_hub(|request| {
        if request.ends_with("/api/devices") {
            (200, HUB_LIST.to_owned())
        } else {
            (200, r#"{"ok":true}"#.to_owned())
        }
    });
    devices.attach(port, "secret");
    assert_eq!(devices.list().unwrap().devices.len(), 3);
    assert!(devices.open(&ios(false)).unwrap().booted);
    devices.shutdown(&ios(true)).unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter().all(|request| request.ends_with("|auth")),
        "{seen:?}"
    );
    let posts: Vec<_> = seen.iter().filter(|r| r.starts_with("POST ")).collect();
    assert_eq!(posts.len(), 3);
    assert!(posts[0].starts_with("POST /api/devices/boot {"));
    assert!(posts[1].starts_with(r#"POST /vendor/serve-sim/grid/api/start {"udid":"AAA"}"#));
    assert!(posts[2].starts_with(r#"POST /vendor/serve-sim/grid/api/shutdown {"udid":"AAA"}"#));
}

#[test]
fn a_refusal_says_why_unless_the_device_is_already_off() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let (port, _) = fake_hub(|request| {
        if request.ends_with("/api/devices") {
            (200, HUB_LIST.to_owned())
        } else {
            (200, r#"{"ok":false,"error":"no space left"}"#.to_owned())
        }
    });
    devices.attach(port, "secret");
    assert_eq!(devices.open(&ios(false)).unwrap_err(), "no space left");
    // AAA is listed as off, BBB as running.
    devices.shutdown(&ios(true)).unwrap();
    let running = Device {
        id: "BBB".into(),
        ..ios(true)
    };
    assert_eq!(devices.shutdown(&running).unwrap_err(), "no space left");
}

#[test]
fn stopping_ends_the_hub_and_its_helpers_only() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    script(&bin.join("npm"), FAKE_NPM);
    // Stands for the hub: prints the link, keeps a helper, and waits.
    script(
        &bin.join("node"),
        r#"[ "$1" = --version ] && { echo v22.12.0; exit 0; }
here="$(dirname "$0")"
env > "$here/hub.env"
sleep 60 & echo $! > "$here/helper.pid"
echo "  Local:   http://localhost:$3/?token=secret"
echo "$3" > "$here/port.tmp" && mv "$here/port.tmp" "$here/port"
wait"#,
    );
    let devices = Arc::new(Devices::with_env(dir.path(), env(dir.path())));
    let bin_copy = bin.clone();
    // Answers `/readyz` on the port the fake was given.
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(port) = std::fs::read_to_string(bin_copy.join("port"))
                && let Ok(listener) =
                    TcpListener::bind((Ipv4Addr::LOCALHOST, port.trim().parse().unwrap()))
            {
                return serve(listener, Arc::default(), |_| (200, "{}".into()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let steps = Mutex::new(Vec::new());
    let access = devices
        .start(&|step| steps.lock().unwrap().push(step.to_owned()))
        .unwrap();
    assert_eq!(access.token, "secret");
    assert!(!format!("{access:?}").contains("secret"));
    assert_eq!(
        *steps.lock().unwrap(),
        ["Installing device hub…", "Starting device hub…"]
    );
    assert_eq!(devices.start(&|_| {}).unwrap(), access);
    assert_eq!(devices.versions().running.as_deref(), Some("0.26.1"));
    let hub_env = std::fs::read_to_string(bin.join("hub.env")).unwrap();
    assert!(hub_env.contains("EXPO_DEVICE_HUB_STATE_DIR="));
    let helper = std::fs::read_to_string(bin.join("helper.pid")).unwrap();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", helper.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(alive());
    devices.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(), "the helper outlived the hub");
    assert_eq!(devices.access(), None);
}

#[test]
fn pairing_checks_its_input_and_reads_adb_s_answer() {
    let dir = tempfile::tempdir().unwrap();
    let sdk = dir.path().join("home/Library/Android/sdk");
    script(
        &sdk.join("platform-tools/adb"),
        r#"echo "$@" >> "$(dirname "$0")/adb.log"
if [ "$1" = pair ]; then read code; [ "$code" = 123456 ] && echo "Enter pairing code: Successfully paired to $2"
else echo "failed to connect to '$2': Connection refused"; fi"#,
    );
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    for address in ["-s:1", "host", "host:99999", "a b:1", ""] {
        assert!(devices.connect(address).is_err(), "{address}");
    }
    assert!(devices.pair("10.0.0.2:37000", "12ab56").is_err());
    let paired = devices.pair("10.0.0.2:37000", "123456").unwrap();
    assert_eq!(paired, "Successfully paired to 10.0.0.2:37000");
    let refused = devices.connect("10.0.0.2:5555").unwrap_err();
    assert!(refused.contains("Connection refused"), "{refused}");
    // The code went in on stdin, not on the command line.
    let log = std::fs::read_to_string(sdk.join("platform-tools/adb.log")).unwrap();
    assert!(!log.contains("123456"));
}

#[test]
fn turns_android_from_its_natural_side() {
    assert!(!is_landscape_native("Physical size: 1080x2400"));
    assert!(is_landscape_native("Physical size: 2560x1600"));
    assert!(!is_landscape_native(
        "Physical size: 2560x1600\nOverride size: 1600x2560"
    ));
    assert_eq!(
        find_token("  Local:   http://localhost:1/?token=ab.C_~-1\n").as_deref(),
        Some("ab.C_~-1")
    );
    assert_eq!(find_token("ready"), None);
}

#[test]
fn serves_only_the_page() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::new(dir.path());
    let url = devices.page_url("<html>page</html>").unwrap();
    assert_eq!(devices.page_url("<html>page</html>").unwrap(), url);
    let port: u16 = url
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    let get = |path| http::request(port, "GET", path, None, None, Duration::from_secs(2)).unwrap();
    assert_eq!(get("/").body, b"<html>page</html>");
    assert_eq!(get("/other").status, 404);
}

/// A `node` that stands for the hub: it says who it is, keeps running and
/// answers `/readyz` on the port it was given.
const FAKE_NODE: &str = r#"[ "$1" = --version ] && { echo v22.12.0; exit 0; }
here="$(dirname "$0")"
[ -f "$here/stubborn" ] && trap '' TERM
echo "$$" >> "$here/hubs"
while [ -f "$here/hold" ]; do sleep 0.05; done
echo "  Local:   http://localhost:$3/?token=secret"
echo "$3" > "$here/port.tmp" && mv "$here/port.tmp" "$here/port"
sleep 60 & wait"#;

/// Fake `npm` and `node`, with `/readyz` answered for every hub started.
fn hub_fixture(dir: &Path) -> Arc<Devices> {
    let bin = dir.join("bin");
    script(&bin.join("npm"), FAKE_NPM);
    script(&bin.join("node"), FAKE_NODE);
    let port_file = bin.join("port");
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut served = String::new();
        while Instant::now() < deadline {
            if let Ok(port) = std::fs::read_to_string(&port_file)
                && port != served
                && let Ok(listener) =
                    TcpListener::bind((Ipv4Addr::LOCALHOST, port.trim().parse().unwrap()))
            {
                serve(listener, Arc::default(), |_| (200, "{}".into()));
                served = port;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    Arc::new(Devices::with_env(dir, env(dir)))
}

/// The hubs `FAKE_NODE` started, as process ids.
fn hubs(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("bin/hubs"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn process_alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn records(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("devices/hub"))
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("perihelion-hub"))
        .collect();
    names.sort();
    names
}

#[test]
fn a_stop_during_the_probes_starts_no_hub() {
    let dir = tempfile::tempdir().unwrap();
    let devices = hub_fixture(dir.path());
    // The probe of the emulator's cameras runs between the start and the spawn.
    let sdk = dir.path().join("home/Library/Android/sdk");
    script(&sdk.join("platform-tools/adb"), "true");
    script(
        &sdk.join("emulator/emulator"),
        r#"touch "$(dirname "$0")/probing"; sleep 1"#,
    );
    let probing = sdk.join("emulator/probing");
    let stopping = devices.clone();
    let stopper = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !probing.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        stopping.stop();
    });
    assert_eq!(devices.start(&|_| {}).unwrap_err(), OFF);
    stopper.join().unwrap();
    assert!(hubs(dir.path()).is_empty(), "a hub was started");
    assert_eq!(devices.access(), None);
}

#[test]
fn an_old_stop_leaves_a_new_start_alone() {
    let dir = tempfile::tempdir().unwrap();
    let devices = hub_fixture(dir.path());
    devices.start(&|_| {}).unwrap();
    let end = devices.begin_stop();
    assert_eq!(devices.access(), None);
    // Turned on again before the background part of the stop ran.
    let access = devices.start(&|_| {}).unwrap();
    end();
    assert_eq!(devices.access(), Some(access));
    let hubs = hubs(dir.path());
    assert_eq!(hubs.len(), 2);
    assert!(process_alive(&hubs[1]));
    assert_eq!(records(dir.path()).len(), 1);
    devices.stop();
    assert!(records(dir.path()).is_empty());
}

#[test]
fn stopping_does_not_block_those_who_ask_for_the_hub() {
    let dir = tempfile::tempdir().unwrap();
    let devices = hub_fixture(dir.path());
    // Ignores TERM, so ending it takes the whole grace time.
    std::fs::write(dir.path().join("bin/stubborn"), "").unwrap();
    devices.start(&|_| {}).unwrap();
    let stopping = devices.clone();
    let stopper = std::thread::spawn(move || stopping.stop());
    std::thread::sleep(Duration::from_millis(500));
    let asked = Instant::now();
    assert_eq!(devices.access(), None);
    assert!(asked.elapsed() < Duration::from_secs(1), "access waited");
    stopper.join().unwrap();
}

#[test]
fn quitting_right_after_turning_devices_off_ends_the_hub() {
    // The background part of the stop is under way, or has not run at all.
    for under_way in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let devices = hub_fixture(dir.path());
        std::fs::write(dir.path().join("bin/stubborn"), "").unwrap();
        devices.start(&|_| {}).unwrap();
        let end = devices.begin_stop();
        let mut pending = Some(end);
        if under_way {
            std::thread::spawn(pending.take().unwrap());
            std::thread::sleep(Duration::from_millis(200));
        }
        let asked = Instant::now();
        devices.close();
        assert!(asked.elapsed() < Duration::from_secs(4), "quit waited");
        if let Some(end) = pending {
            // It finds the hub dead, or it would wait the whole grace time.
            let asked = Instant::now();
            end();
            assert!(asked.elapsed() < Duration::from_secs(3), "still alive");
        }
        let hub = hubs(dir.path()).remove(0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while process_alive(&hub) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!process_alive(&hub), "under way: {under_way}");
        assert!(records(dir.path()).is_empty());
        assert_eq!(devices.start(&|_| {}).unwrap_err(), OFF);
    }
}

/// Starts a held hub on another thread and returns once its process runs.
fn start_held(
    dir: &Path,
    devices: &Arc<Devices>,
) -> std::thread::JoinHandle<Result<HubAccess, String>> {
    std::fs::write(dir.join("bin/stubborn"), "").unwrap();
    std::fs::write(dir.join("bin/hold"), "").unwrap();
    let starting = devices.clone();
    let start = std::thread::spawn(move || starting.start(&|_| {}));
    let deadline = Instant::now() + Duration::from_secs(20);
    while hubs(dir).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    start
}

#[test]
fn stopping_a_hub_that_is_still_starting_removes_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let devices = hub_fixture(dir.path());
    let start = start_held(dir.path(), &devices);
    assert_eq!(records(dir.path()).len(), 1);
    devices.stop();
    assert!(records(dir.path()).is_empty());
    assert!(start.join().unwrap().is_err());
}

#[test]
fn quitting_while_a_late_hub_is_ending_ends_it_too() {
    let dir = tempfile::tempdir().unwrap();
    let devices = hub_fixture(dir.path());
    // Holding the slot lets a stop land after the hub became ready.
    let start = {
        let start = start_held(dir.path(), &devices);
        let slot = lock(&devices.hub);
        std::fs::remove_file(dir.path().join("bin/hold")).unwrap();
        devices.stops.fetch_add(1, Ordering::SeqCst);
        drop(slot);
        start
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while lock(&devices.spawned).is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    devices.close();
    let hub = hubs(dir.path()).remove(0);
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(&hub) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!process_alive(&hub), "the hub outlived the quit");
    assert!(records(dir.path()).is_empty());
    assert_eq!(start.join().unwrap().unwrap_err(), OFF);
}

#[test]
fn hubs_of_a_live_owner_are_left_and_of_a_dead_one_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let devices = hub_fixture(dir.path());
    let state = dir.path().join("devices/hub");
    std::fs::create_dir_all(&state).unwrap();
    let sleeper = || {
        std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap()
    };
    let (mut owner, mut gone) = (sleeper(), sleeper());
    gone.kill().unwrap();
    gone.wait().unwrap();
    let record = |owner: u32| format!(r#"{{"pid":1,"owner":{owner},"entry":"/no/such/cli.mjs"}}"#);
    // Another Perihelion's, under the name one record had for all of them.
    std::fs::write(state.join("perihelion-hub.json"), record(owner.id())).unwrap();
    std::fs::write(state.join("perihelion-hub-1-1.json"), record(gone.id())).unwrap();
    std::fs::write(state.join("tempa-hub-1-1.json"), record(gone.id())).unwrap();
    devices.start(&|_| {}).unwrap();
    assert!(!state.join("tempa-hub-1-1.json").exists());
    assert_eq!(records(dir.path()).len(), 2, "{:?}", records(dir.path()));
    devices.stop();
    assert_eq!(records(dir.path()), ["perihelion-hub.json"]);
    assert_eq!(
        std::fs::read_to_string(state.join("perihelion-hub.json")).unwrap(),
        record(owner.id())
    );
    owner.kill().unwrap();
    owner.wait().unwrap();
}

#[test]
fn an_install_another_perihelion_published_first_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("devices");
    let npm = dir.path().join("bin/npm");
    // Publishes the same install while "installing".
    script(
        &npm,
        &format!(
            "{FAKE_NPM}\nother=\"$(dirname \"$3\")/{DEVICE_HUB_VERSION}\"\n\
             mkdir -p \"$other\" && cp -R \"$3/node_modules\" \"$other/\"\n\
             echo {DEVICE_HUB_VERSION} > \"$other/.install-complete\""
        ),
    );
    let entry = toolchain::ensure(&root, Some(npm), &env(dir.path()).path, &|_| {}).unwrap();
    assert!(entry.is_file());
    assert_eq!(
        std::fs::read_dir(root.join("tools/expo-device-hub"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn prunes_dead_staging_folders_and_old_versions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("devices");
    let tools = root.join("tools/expo-device-hub");
    let install = |version: &str, age: u64| {
        let entry = toolchain::entry_path(&tools.join(version));
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, "entry").unwrap();
        let marker = tools.join(version).join(".install-complete");
        std::fs::write(&marker, version).unwrap();
        std::fs::File::options()
            .write(true)
            .open(marker)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    };
    install("0.1.0", 300);
    install("0.2.0", 200);
    install("0.3.0", 100);
    let mut dead = std::process::Command::new("true").spawn().unwrap();
    dead.wait().unwrap();
    let dead = tools.join(format!(".staging-{}", dead.id()));
    let live = format!(".staging-{}", std::process::id());
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::create_dir_all(tools.join(&live)).unwrap();
    let left = || {
        let mut names: Vec<String> = std::fs::read_dir(&tools)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    // Without the wanted version nothing complete goes.
    toolchain::prune(&root);
    assert_eq!(left(), [live.as_str(), "0.1.0", "0.2.0", "0.3.0"]);
    install(DEVICE_HUB_VERSION, 0);
    // A process runs from the oldest one.
    let mut user = std::process::Command::new("sh")
        .args(["-c", "sleep 60; :"])
        .arg(tools.join("0.1.0").join("cli.mjs"))
        .spawn()
        .unwrap();
    toolchain::prune(&root);
    assert_eq!(
        left(),
        [live.as_str(), "0.1.0", DEVICE_HUB_VERSION, "0.3.0"]
    );
    user.kill().unwrap();
    user.wait().unwrap();
}

#[test]
fn tool_variables_come_from_the_login_shell_too() {
    let env = Env::from_vars(
        |name| (name == "ANDROID_HOME").then(|| "/own".into()),
        |names| {
            assert!(!names.contains(&"ANDROID_HOME"));
            names
                .iter()
                .map(|name| ((*name).to_owned(), format!("/shell/{name}")))
                .collect()
        },
    );
    assert_eq!(env.android_home, Some("/own".into()));
    assert_eq!(env.android_sdk_root, Some("/shell/ANDROID_SDK_ROOT".into()));
    assert_eq!(env.ffmpeg, Some("/shell/SERVE_EMU_FFMPEG".into()));
    assert_eq!(
        env.emulator_args.as_deref(),
        Some("/shell/EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
    );
}

#[test]
fn says_why_a_phone_cannot_be_used() {
    let dir = tempfile::tempdir().unwrap();
    script(
        &dir.path()
            .join("home/Library/Android/sdk/platform-tools/adb"),
        r"printf 'List of devices attached\nR5C unauthorized\nX1 offline\nP1 device\n'",
    );
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let (port, _) = fake_hub(|_| (200, r#"{"simulators":[],"emulators":[]}"#.to_owned()));
    devices.attach(port, "secret");
    let warnings = devices.list().unwrap().warnings;
    assert_eq!(
        warnings,
        [
            "R5C: Unlock this Android device, approve USB debugging, then refresh.",
            "X1: Reconnect the device or start its emulator, then refresh.",
        ]
    );
}

/// A tool that writes every call to `log`, one argument a line in brackets.
fn recorder(path: &Path, log: &Path, then: &str) {
    script(
        path,
        &format!(
            "for a; do printf '[%s]' \"$a\"; done >> '{log}'; echo >> '{log}'\n{then}",
            log = log.display()
        ),
    );
}

fn calls(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let _ = std::fs::remove_file(log);
    text.lines().map(str::to_owned).collect()
}

fn android() -> Device {
    Device {
        id: "emulator-5554".into(),
        name: "Pixel".into(),
        version: "Android 16".into(),
        platform: Platform::Android,
        booted: true,
        physical: false,
        source: String::new(),
    }
}

const IOS_TOOL: &str = r#"case "$*" in
*"appearance") echo dark ;;
*"content_size") echo accessibility-medium ;;
*"increase_contrast") echo unsupported ;;
*"ax-settings status") echo '{"reduce-motion":"on","voiceover":"off","liquid-glass":"tinted","color-filter":"grayscale","show-borders":"?"}' ;;
*" push "*) cat >> "$(dirname "$0")/push.json" ;;
*"privacy"*"camera com.broken") printf 'An error occurred:\n\nno such app\n' >&2; exit 2 ;;
esac"#;

#[test]
fn simulator_tools_take_each_value_as_one_argument() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("xcrun.log");
    recorder(&dir.path().join("bin/xcrun"), &log, IOS_TOOL);
    recorder(
        &dir.path().join("bin/node"),
        &dir.path().join("node.log"),
        "",
    );
    let dist = dir.path().join(
        "devices/tools/expo-device-hub/0.26.1/node_modules/expo-device-hub/vendor/serve-sim/dist",
    );
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let device = ios(true);
    let go = AtomicBool::new(false);
    let act = |action: DeviceAction| devices.act(&device, &action, &go);

    // The accessibility tool comes with the hub, and is not there yet.
    let voice = DeviceAction::Toggle(Toggle::VoiceOver, true);
    assert!(act(voice.clone()).unwrap_err().contains("helper"));
    script(&dist.join("simax/serve-sim-ax-settings"), "");
    script(&dist.join("serve-sim.js"), "");

    act(DeviceAction::Appearance { dark: false }).unwrap();
    act(DeviceAction::TextSize(TextSize::Default)).unwrap();
    act(voice).unwrap();
    act(DeviceAction::Toggle(Toggle::IncreaseContrast, true)).unwrap();
    act(DeviceAction::SetLocation {
        latitude: 59.3,
        longitude: -18.,
    })
    .unwrap();
    act(DeviceAction::OpenUrl("  myapp://a b;reboot  ".into())).unwrap();
    act(DeviceAction::SendPush {
        app: "com.app".into(),
        text: "Say \"hi\"".into(),
    })
    .unwrap();
    let done = calls(&log);
    assert_eq!(done[0], "[simctl][ui][AAA][appearance][light]");
    assert_eq!(done[1], "[simctl][ui][AAA][content_size][large]");
    assert!(done[2].ends_with("serve-sim-ax-settings][set][voiceover][on]"));
    assert_eq!(done[3], "[simctl][ui][AAA][increase_contrast][enabled]");
    assert_eq!(done[4], "[simctl][location][AAA][set][59.3,-18]");
    assert_eq!(done[5], "[simctl][openurl][AAA][myapp://a b;reboot]");
    assert_eq!(done[6], "[simctl][push][AAA][com.app][-]");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("bin/push.json")).unwrap(),
        r#"{"aps":{"alert":"Say \"hi\""}}"#
    );

    act(DeviceAction::Permission {
        app: "com.app".into(),
        permission: Permission::Notifications,
        decision: Decision::Grant,
    })
    .unwrap();
    assert!(
        calls(&dir.path().join("node.log"))[0]
            .ends_with("serve-sim.js][permissions][grant][notifications][com.app][-d][AAA]")
    );
    let refused = DeviceAction::Permission {
        app: "com.broken".into(),
        permission: Permission::Camera,
        decision: Decision::Reset,
    };
    assert_eq!(act(refused).unwrap_err(), "An error occurred: no such app");

    calls(&log);
    for bad in [
        DeviceAction::Launch("--help".into()),
        DeviceAction::Terminate("  ".into()),
        DeviceAction::SetLocation {
            latitude: 91.,
            longitude: 0.,
        },
        DeviceAction::SetLocation {
            latitude: f64::NAN,
            longitude: 0.,
        },
        DeviceAction::Orientation(Orientation::Portrait),
        DeviceAction::Toggle(Toggle::Network, false),
    ] {
        assert!(act(bad.clone()).is_err(), "{bad:?}");
    }
    assert!(calls(&log).is_empty(), "nothing refused may run");

    let settings = devices.detail(&device, &go).settings;
    assert_eq!(
        settings,
        DeviceSettings {
            dark: Some(true),
            text_size: Some(TextSize::ExtraLarge),
            reduce_motion: Some(true),
            voice_over: Some(false),
            tinted_glass: Some(true),
            color_filter: Some(ColorFilter::Grayscale),
            ..DeviceSettings::default()
        }
    );
}

const ADB_TOOL: &str = r#"case "$*" in
*"uimode night") echo "Night mode: no" ;;
*"font_scale") echo 1.15 ;;
*"animator_duration_scale") echo 0.0 ;;
*"wifi_on") echo null ;;
*"dumpsys window") printf '  mCurrentFocus=null\n  mFocusedApp=ActivityRecord{1a2 u0 com.app/.Main t12}\n' ;;
*"wm size") echo "Physical size: 2560x1600" ;;
*"READ_EXTERNAL_STORAGE"*) echo "not declared" >&2; exit 255 ;;
*"CAMERA"*) echo "no camera here" >&2; exit 255 ;;
*"geo fix"*) echo "KO: not an emulator" ;;
esac"#;

#[test]
fn android_tools_quote_for_the_devices_shell_and_report_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("adb.log");
    let adb = dir
        .path()
        .join("home/Library/Android/sdk/platform-tools/adb");
    recorder(&adb, &log, ADB_TOOL);
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let device = android();
    let go = AtomicBool::new(false);
    let act = |action: DeviceAction| devices.act(&device, &action, &go);

    act(DeviceAction::OpenUrl("app://x?a=1&b=it's $(reboot)".into())).unwrap();
    assert_eq!(
        calls(&log),
        [concat!(
            "[-s][emulator-5554][shell][am][start][-a][android.intent.action.VIEW][-d]",
            r"['app://x?a=1&b=it'\''s $(reboot)']"
        )]
    );
    act(DeviceAction::Orientation(Orientation::Portrait)).unwrap();
    // A landscape-native tablet turns a quarter further for portrait.
    assert!(
        calls(&log)
            .last()
            .unwrap()
            .ends_with("[emu][sensor][set][acceleration][-9.81:0:0]")
    );
    // Photos asks for the old permission too; one of the two is enough.
    let grant = |permission| DeviceAction::Permission {
        app: "com.app".into(),
        permission,
        decision: Decision::Grant,
    };
    act(grant(Permission::Photos)).unwrap();
    assert_eq!(
        act(grant(Permission::Camera)).unwrap_err(),
        "no camera here"
    );
    assert!(act(grant(Permission::FaceId)).is_err());
    let at = DeviceAction::SetLocation {
        latitude: 1.,
        longitude: 2.,
    };
    assert_eq!(act(at).unwrap_err(), "KO: not an emulator");
    assert_eq!(
        calls(&log).last().unwrap(),
        "[-s][emulator-5554][emu][geo][fix][2][1]"
    );

    let detail = devices.detail(&device, &go);
    assert_eq!(detail.foreground.as_deref(), Some("com.app"));
    assert_eq!(
        detail.settings,
        DeviceSettings {
            dark: Some(false),
            text_size: Some(TextSize::Large),
            reduce_motion: Some(true),
            ..DeviceSettings::default()
        }
    );
    assert!(Permission::on(Platform::Android).all(|p| p != Permission::Reminders));
    assert_eq!(Permission::on(Platform::Ios).count(), 11);
}

#[test]
fn a_cancelled_or_turned_off_request_ends_the_command_that_waits() {
    let dir = tempfile::tempdir().unwrap();
    script(&dir.path().join("bin/xcrun"), "sleep 30");
    let devices = Arc::new(Devices::with_env(dir.path(), env(dir.path())));
    for turn_off in [false, true] {
        let cancel = Arc::new(AtomicBool::new(false));
        let (waiting, asked) = (devices.clone(), cancel.clone());
        let started = Instant::now();
        let work = std::thread::spawn(move || {
            waiting.act(&ios(true), &DeviceAction::ClearLocation, &asked)
        });
        std::thread::sleep(Duration::from_millis(200));
        if turn_off {
            devices.stop();
        } else {
            cancel.store(true, Ordering::SeqCst);
        }
        assert!(work.join().unwrap().unwrap_err().contains("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn reads_the_app_in_front_the_frames_and_the_events_from_the_hub() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let (port, seen) = fake_hub(|request| {
        if request.contains("/helper/BBB/ax") {
            return (500, r#"{"error":"uiautomator dump failed"}"#.to_owned());
        }
        let body = if request.contains("/helper/AAA/ax") {
            r#"[{"frame":{"x":0,"y":0,"width":400,"height":800},"children":[
                {"frame":{"x":100,"y":200,"width":200,"height":80},"AXLabel":"Go"}]}]"#
        } else if request.contains("/api/accessibility") {
            r#"{"nodes":[{"bounds":{"left":0,"top":0,"right":100,"bottom":200}},
                {"bounds":{"left":0,"top":0,"right":100,"bottom":200},"text":"whole"},
                {"bounds":{"left":10,"top":20,"right":60,"bottom":40},"clickable":true},
                {"bounds":{"left":1,"top":1,"right":2,"bottom":2}}]}"#
        } else {
            r#"{"events":[{"timestamp":"2026-12-26T10:11:12.5Z","msg":"tap"}]}"#
        };
        (200, body.to_owned())
    });
    devices.attach(port, "secret");
    let failed = devices.frames(&Device {
        id: "BBB".into(),
        ..ios(true)
    });
    assert_eq!(
        failed.unwrap_err(),
        "The device hub answered 500: uiautomator dump failed"
    );
    let go = devices.frames(&ios(true)).unwrap();
    assert_eq!(go.len(), 1);
    assert_eq!(
        (go[0].label.as_str(), go[0].x, go[0].y, go[0].width),
        ("Go", 0.25, 0.25, 0.5)
    );
    let clickable = devices.frames(&android()).unwrap();
    assert_eq!(clickable.len(), 1);
    assert_eq!((clickable[0].x, clickable[0].height), (0.1, 0.1));
    let events = devices.event_log(&ios(true)).unwrap();
    assert_eq!(
        (events[0].time.as_str(), events[0].summary.as_str()),
        ("10:11:12", "tap")
    );
    let odd = Device {
        id: "../x".into(),
        ..ios(true)
    };
    assert!(devices.frames(&odd).is_err());
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|request| request.ends_with("|auth") && request.starts_with("GET "))
    );
}

/// Takes one `appstate` stream and leaves it open.
fn accept_stream(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    assert!(first.starts_with("GET /vendor/serve-sim/appstate?device=AAA "));
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
            break;
        }
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n:\n\n\r\n"
    )
    .unwrap();
    stream
}

fn say(stream: &mut TcpStream, app: &str) {
    let event = format!("data: {{\"bundleId\":{app}}}\n\n");
    write!(stream, "{:x}\r\n{event}\r\n", event.len()).unwrap();
}

#[test]
fn follows_the_app_in_front_on_one_stream_and_opens_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Arc::new(Devices::with_env(dir.path(), env(dir.path())));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    devices.attach(listener.local_addr().unwrap().port(), "secret");
    let (send, heard) = mpsc::channel();
    let following = devices.clone();
    let watch = std::thread::spawn(move || {
        following.watch_foreground(&ios(true), &AtomicBool::new(false), |app| {
            send.send(app).unwrap();
        });
    });
    let next = || heard.recv_timeout(Duration::from_secs(5)).unwrap();

    let mut first = accept_stream(&listener);
    say(&mut first, r#""com.one""#);
    assert_eq!(next().as_deref(), Some("com.one"));
    // Quiet for longer than a stop check takes: still the same stream.
    std::thread::sleep(Duration::from_millis(700));
    say(&mut first, "null");
    assert_eq!(next(), None);
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "a second stream was opened");
    listener.set_nonblocking(false).unwrap();

    let dropped = Instant::now();
    first.shutdown(std::net::Shutdown::Both).unwrap();
    let mut second = accept_stream(&listener);
    assert!(dropped.elapsed() >= Duration::from_secs(1), "no pause");
    say(&mut second, r#""com.two""#);
    assert_eq!(next().as_deref(), Some("com.two"));

    // Turned off: the stream is closed and nothing follows any more.
    devices.stop();
    watch.join().unwrap();
    second
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    assert_eq!(second.read(&mut [0; 16]).unwrap(), 0);
}

#[test]
fn reads_and_moves_the_hinge_of_a_foldable() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let fold = |posture: &str| {
        format!(r#"{{"ok":true,"fold":{{"supported":true,"posture":{posture},"hingeAngle":90}}}}"#)
    };
    let (port, seen) = fake_hub(move |request| {
        if request.contains("device=broken") {
            (500, r#"{"error":"no hinge sensor"}"#.to_owned())
        } else if request.contains("device=silent") {
            (502, "gateway".to_owned())
        } else if request.contains("device=odd") {
            (200, r#"{"ok":true}"#.to_owned())
        } else if request.starts_with("POST") {
            (200, fold(r#""closed""#))
        } else {
            (200, fold(r#""half_opened""#))
        }
    });
    devices.attach(port, "secret");
    let device = |id: &str| Device {
        id: id.into(),
        ..android()
    };
    let read = devices.fold(&android(), None).unwrap();
    assert!(read.supported);
    assert_eq!(read.closed, None);
    let moved = devices.fold(&android(), Some(true)).unwrap();
    assert_eq!(moved.closed, Some(true));
    let refused = |id: &str| devices.fold(&device(id), Some(false)).unwrap_err();
    assert_eq!(refused("broken"), "no hinge sensor");
    assert_eq!(refused("silent"), "Fold command failed (502).");
    assert_eq!(refused("odd"), "Unexpected Android fold response.");
    assert!(devices.fold(&device("a&b"), None).is_err());
    let seen = seen.lock().unwrap();
    let path = "/vendor/serve-emu/api/fold?device=emulator-5554";
    assert_eq!(seen[0], format!("GET {path} |auth"));
    assert_eq!(
        seen[1],
        format!(r#"POST {path} {{"posture":"closed"}}|auth"#)
    );
    assert_eq!(seen.len(), 5, "an odd id never reaches the hub");
}

/// An `ssh` that reaches nothing. It plays the host script's answers, and its
/// tunnel says it holds once the test listens on the port it was given.
const FAKE_SSH: &str = r#"dir="$(cd "$(dirname "$0")/.." && pwd)"
printf '%s ' "$@" | tr '\n' ' ' >> "$dir/ssh.log"; echo >> "$dir/ssh.log"
if [ -f "$dir/refuse" ]; then cat "$dir/refuse" >&2; exit 255; fi
forward=""; previous=""; last=""
for argument; do
  [ "$previous" = "-L" ] && forward="$argument"
  previous="$argument"; last="$argument"
done
if [ -n "$forward" ]; then
  echo "$forward" > "$dir/forward.new"; mv "$dir/forward.new" "$dir/forward"
  if [ -f "$dir/babble" ]; then exec tr '\0' x < /dev/zero; fi
  while [ ! -f "$dir/bound" ]; do sleep 0.05; done
  echo perihelion-device-forwards-held
  cat > /dev/null
  echo ended > "$dir/tunnel.ended"
  exit 0
fi
platforms='[{"platform":"ios","available":true},{"platform":"android","available":false,"reason":"No SDK."}]'
if [ -f "$dir/flood" ]; then echo $$ > "$dir/flooding"; exec yes; fi
if [ -f "$dir/hang" ]; then echo $$ > "$dir/hanging"; exec sleep 30; fi
case "$last" in
  *screencap*) head -c 6000000 /dev/zero ;;
  *"exec node"*)
    case "$(cat)" in
      *'const mode="probe"'*) echo "{\"platforms\":$platforms,\"installed\":[]}" ;;
      *)
        if [ -f "$dir/slow" ]; then echo $$ > "$dir/installing"; exec sleep 30; fi
        echo "{\"platforms\":$platforms,\"installed\":[\"0.26.1\"],\"hubPort\":4000,\"hubToken\":\"secret\"}" ;;
    esac ;;
esac"#;

static NEVER: AtomicBool = AtomicBool::new(false);

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "no {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// An engine whose `ssh` is the fake, with one source on `user@mini`.
fn ssh_engine(dir: &Path) -> (crate::Engine, DeviceSource) {
    script(&dir.join("bin/ssh"), FAKE_SSH);
    let engine = crate::Engine::in_memory(&dir.join("data")).unwrap();
    assert!(engine.devices().env.set(env(dir)).is_ok());
    let source = DeviceSource::new(
        "Mac mini",
        DeviceSourceKind::Ssh {
            target: " user@mini ".into(),
            port: Some(2222),
            identity_file: None,
        },
    );
    engine.save_device_source(source, None).unwrap();
    let source = engine.device_sources().unwrap().remove(0);
    (engine, source)
}

fn use_devices(engine: &crate::Engine, on: bool) {
    let mut settings = engine.settings().unwrap();
    settings.use_devices = on;
    engine.save_settings(&settings).unwrap();
}

#[test]
fn a_machine_over_ssh_is_reached_only_while_devices_are_on_and_ends_with_them() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, source) = ssh_engine(dir.path());
    let devices = engine.devices();
    let log = dir.path().join("ssh.log");

    // Off: nothing is connected to, not even to test.
    let (_, listing) = devices.list_all(&|_| {}).unwrap();
    assert_eq!(listing.sources[0].error.as_deref(), Some(OFF));
    assert!(
        engine
            .test_device_source(source.clone(), None, &NEVER)
            .is_err()
    );
    assert!(!log.exists());

    use_devices(&engine, true);
    let state = engine
        .test_device_source(source.clone(), None, &NEVER)
        .unwrap();
    assert_eq!(state.platforms[0].reason, None);
    assert_eq!(state.platforms[1].reason.as_deref(), Some("No SDK."));
    let ran = std::fs::read_to_string(&log).unwrap();
    assert!(ran.contains("-o BatchMode=yes"), "{ran}");
    assert!(ran.contains("-o ServerAliveInterval=10"), "{ran}");
    assert!(ran.contains("-p 2222 -- user@mini sh -c "), "{ran}");
    assert!(!ran.contains("StrictHostKeyChecking"), "{ran}");

    let root = dir.path().to_owned();
    let hub = std::thread::spawn(move || {
        let forward = root.join("forward");
        wait_for("tunnel", || forward.exists());
        let forward = std::fs::read_to_string(forward).unwrap();
        let port = forward.split(':').nth(1).unwrap().parse().unwrap();
        assert!(forward.trim().ends_with(":127.0.0.1:4000"), "{forward}");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        serve(listener, seen.clone(), |_| {
            (
                200,
                r#"{"simulators":[{"id":"BBB","name":"iPhone Air","version":"iOS 27.0","platform":"ios","booted":true},
                   {"id":"-x","name":"bad","version":"","platform":"ios","booted":true}],"emulators":[]}"#
                    .to_owned(),
            )
        });
        std::fs::write(root.join("bound"), "").unwrap();
        seen
    });
    let (_, listing) = devices.list_all(&|_| {}).unwrap();
    let seen = hub.join().unwrap();
    assert_eq!(listing.sources[0].error, None);
    // The id that could be read as an option is dropped.
    let found: Vec<_> = listing
        .devices
        .iter()
        .map(|d| (d.source.as_str(), d.id.as_str()))
        .collect();
    assert_eq!(found, [(source.id.as_str(), "BBB")]);
    assert!(seen.lock().unwrap().iter().all(|r| r.ends_with("|auth")));
    assert!(devices.access_for(&source.id).is_some());
    let states = devices.source_states();
    assert_eq!(states[0].1.status, Some(SourceStatus::Ready));
    let tunnel = std::fs::read_to_string(&log).unwrap();
    for option in [
        "ExitOnForwardFailure=yes",
        "ControlMaster=no",
        "ControlPath=none",
    ] {
        assert!(tunnel.contains(option), "{tunnel}");
    }

    // Turning devices off closes the tunnel.
    use_devices(&engine, false);
    devices.stop();
    assert!(dir.path().join("tunnel.ended").exists());
    assert_eq!(devices.access_for(&source.id), None);
}

#[test]
fn removing_a_source_that_is_installing_ends_its_ssh() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, source) = ssh_engine(dir.path());
    use_devices(&engine, true);
    std::fs::write(dir.path().join("slow"), "").unwrap();
    let devices = engine.devices();
    let listing = {
        let devices = devices.clone();
        std::thread::spawn(move || devices.list_all(&|_| {}).unwrap().1)
    };
    let installing = dir.path().join("installing");
    wait_for("install", || {
        std::fs::read_to_string(&installing).is_ok_and(|pid| pid.ends_with('\n'))
    });
    let pid = std::fs::read_to_string(&installing)
        .unwrap()
        .trim()
        .to_owned();
    engine.remove_device_source(&source.id).unwrap();
    let listing = listing.join().unwrap();
    assert!(listing.sources[0].error.is_some());
    wait_for("end of ssh", || !process_alive(&pid));
    assert!(engine.device_sources().unwrap().is_empty());
    assert!(!dir.path().join("forward").exists());
}

#[test]
fn ssh_refusals_are_explained_and_bad_targets_are_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, source) = ssh_engine(dir.path());
    use_devices(&engine, true);
    for (said, explained) in [
        ("Host key verification failed.", "untrusted host key"),
        (
            "me@mini: Permission denied (publickey).",
            "SSH login failed",
        ),
        (
            "ssh: Could not resolve hostname mini: nodename nor servname provided",
            "Could not resolve the host name",
        ),
    ] {
        std::fs::write(dir.path().join("refuse"), format!("{said}\n")).unwrap();
        let why = engine
            .test_device_source(source.clone(), None, &NEVER)
            .unwrap_err();
        assert!(why.contains(explained), "{why}");
    }

    let ssh = |target: &str, port| {
        DeviceSource::new(
            "x",
            DeviceSourceKind::Ssh {
                target: target.into(),
                port,
                identity_file: None,
            },
        )
    };
    for bad in [
        ssh("-oProxyCommand=touch", None),
        ssh("user@host; rm", None),
        ssh("", None),
        ssh("mini", Some(0)),
    ] {
        assert!(engine.save_device_source(bad, None).is_err());
    }
    assert_eq!(engine.device_sources().unwrap(), [source]);
}

/// The process a fake `ssh` named in `file`, once it has.
fn named(file: &Path) -> String {
    wait_for("process", || {
        std::fs::read_to_string(file).is_ok_and(|pid| pid.ends_with('\n'))
    });
    let pid = std::fs::read_to_string(file).unwrap().trim().to_owned();
    std::fs::remove_file(file).unwrap();
    pid
}

#[test]
fn what_the_host_prints_has_a_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, source) = ssh_engine(dir.path());
    use_devices(&engine, true);
    std::fs::write(dir.path().join("flood"), "").unwrap();
    let why = engine
        .test_device_source(source.clone(), None, &NEVER)
        .unwrap_err();
    assert!(why.contains("printed more than"), "{why}");
    let pid = named(&dir.path().join("flooding"));
    wait_for("end of ssh", || !process_alive(&pid));
    std::fs::remove_file(dir.path().join("flood")).unwrap();

    // A screenshot may weigh more than an answer.
    let devices = engine.devices();
    let phone = Device {
        source: source.id.clone(),
        ..android()
    };
    let shot = devices.screenshot(&phone, dir.path()).unwrap();
    assert_eq!(std::fs::metadata(shot).unwrap().len(), 6_000_000);

    // A tunnel that never ends a line.
    std::fs::write(dir.path().join("babble"), "").unwrap();
    let (_, listing) = devices.list_all(&|_| {}).unwrap();
    let why = listing.sources[0].error.clone().unwrap();
    assert_eq!(why, "The device host printed too much.");
}

#[test]
fn a_connection_test_ends_with_its_dialog_devices_source_and_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, source) = ssh_engine(dir.path());
    use_devices(&engine, true);
    std::fs::write(dir.path().join("hang"), "").unwrap();
    let devices = engine.devices();
    let ends = |end: &dyn Fn(&AtomicBool)| {
        let cancel = Arc::new(AtomicBool::new(false));
        let test = {
            let (engine, source, cancel) = (engine.clone(), source.clone(), cancel.clone());
            std::thread::spawn(move || engine.test_device_source(source, None, &cancel))
        };
        let pid = named(&dir.path().join("hanging"));
        let asked = Instant::now();
        end(&cancel);
        assert!(test.join().unwrap().is_err());
        assert!(asked.elapsed() < Duration::from_secs(5));
        wait_for("end of ssh", || !process_alive(&pid));
    };
    ends(&|cancel| cancel.store(true, Ordering::SeqCst));
    ends(&|_| devices.stop());
    ends(&|_| engine.remove_device_source(&source.id).unwrap());
    engine.save_device_source(source.clone(), None).unwrap();
    ends(&|_| devices.close());
}

/// Runs the host script with the real Node.js, in a home of its own, with a hub
/// that only answers and an Android SDK that only exists. Gives what to run it
/// with and the hub's process.
fn host_start(dir: &Path, node: &Path, holder: &str, claim: Duration) -> String {
    let home = dir.join("home");
    let entry = home.join(format!(
        ".perihelion/device/tools/expo-device-hub@{DEVICE_HUB_VERSION}"
    ));
    let server = entry.join("node_modules/expo-device-hub/dist/server");
    std::fs::create_dir_all(&server).unwrap();
    std::fs::write(entry.join(".install-complete"), DEVICE_HUB_VERSION).unwrap();
    // Slower to listen than the claim is short: the wait counts from the answer.
    std::fs::write(
        server.join("cli.mjs"),
        r#"import http from "node:http";
const port = process.argv[process.argv.indexOf("--port") + 1];
console.log("http://localhost:" + port + "/?token=secret");
setTimeout(() => http.createServer((q, r) => r.end("ok")).listen(port, "127.0.0.1"), 2500);
"#,
    )
    .unwrap();
    for tool in [
        "bin/npm",
        "bin/xcrun",
        "sdk/platform-tools/adb",
        "sdk/emulator/emulator",
        "sdk/cmdline-tools/latest/bin/avdmanager",
    ] {
        script(&dir.join(tool), "exit 0");
    }
    let mut command = host_command(dir, node);
    command
        .args(["-c", "exec node"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let input = ssh::host_script("mine", "start", holder, claim);
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let record = home.join(".perihelion/device/hosts/mine/hub.json");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    record["pid"].to_string()
}

/// `sh` as the host would run it, with only the fakes and Node.js in reach.
fn host_command(dir: &Path, node: &Path) -> Command {
    let path = [
        dir.join("bin"),
        node.parent().unwrap().into(),
        "/bin".into(),
        "/usr/bin".into(),
    ];
    let mut command = Command::new("/bin/sh");
    command
        .env_clear()
        .env("HOME", dir.join("home"))
        .env("PATH", std::env::join_paths(path).unwrap())
        .env("ANDROID_HOME", dir.join("sdk"))
        // Or the shell setup looks for the Java of this computer.
        .env("JAVA_HOME", dir.join("java"));
    command
}

#[test]
fn the_host_ends_a_hub_no_tunnel_claims_and_keeps_a_claimed_one() {
    let Some(node) = Env::process().program("node") else {
        eprintln!("skipped: no Node.js");
        return;
    };
    let claim = Duration::from_secs(2);

    let lost = tempfile::tempdir().unwrap();
    let hub = host_start(lost.path(), &node, "gone", claim);
    assert!(process_alive(&hub));
    wait_for("end of the unclaimed hub", || !process_alive(&hub));

    let kept = tempfile::tempdir().unwrap();
    let hub = host_start(kept.path(), &node, "held", claim);
    let mut tunnel = host_command(kept.path(), &node)
        .args(["-c", &ssh::hold_script("mine", "held")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(tunnel.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "perihelion-device-forwards-held\n");
    std::thread::sleep(claim + Duration::from_secs(1));
    assert!(process_alive(&hub));
    // The tunnel's end still ends it.
    drop(tunnel.stdin.take());
    wait_for("end of the hub", || !process_alive(&hub));
    let _ = tunnel.wait();
}

/// Node for the pool: its version, the stream proxy, and `agent-device`.
const FAKE_POOL_NODE: &str = r#"dir="$(cd "$(dirname "$0")/.." && pwd)"
case "$1" in
  --version) echo v22.12.0; exit 0 ;;
  -e) read -r config; echo "$config" > "$dir/proxy.config"; echo 45555; cat > /dev/null; exit 0 ;;
esac
shift
echo "$* url=$AGENT_DEVICE_DAEMON_BASE_URL token=${AGENT_DEVICE_DAEMON_AUTH_TOKEN:+set}" >> "$dir/agent.log"
[ "$1" = open ] || exit 0
while [ $# -gt 1 ]; do [ "$1" = --session ] && session="$2"; shift; done
mkdir -p "$AGENT_DEVICE_STATE_DIR/remote-connections"
echo '{"leaseId":"lease-1"}' > "$AGENT_DEVICE_STATE_DIR/remote-connections/$session.json""#;

const FAKE_POOL_NPM: &str = r#"mkdir -p "$3/node_modules/agent-device/bin"
echo entry > "$3/node_modules/agent-device/bin/agent-device.mjs""#;

const TOKEN: &str = "secret-k7Q";

fn pool_gateway(lost: Arc<AtomicBool>) -> (u16, Arc<Mutex<Vec<String>>>) {
    fake_hub(move |request| {
        let body = match request.split_once(' ').unwrap().1 {
            "/v1/identity" => r#"{"name":"ci-agent","role":"agent"}"#,
            "/v1/catalog" => {
                r#"{"platforms":[
                {"platform":"ios","modelRuntimes":{"iPhone 17":["26.0","27.0"],"-x":["1"],"Watch":["1"]},"modelClasses":{"Watch":"watch"}},
                {"platform":"android","virtualDevices":false,"modelRuntimes":{}}]}"#
            }
            "/v1/status" => {
                r#"{"devices":[
                {"spec":{"platform":"android","model":"Pixel 9","osVersion":"16"},"state":"ready","physical":true,"workerId":"a"},
                {"spec":{"platform":"android","model":"Old","osVersion":"9"},"state":"ready","physical":true,"workerId":"b"}],
                "workers":[{"id":"a","connection":"connected","drained":false},{"id":"b","connection":"connected","drained":true}]}"#
            }
            path if path.ends_with("/renew") && lost.load(Ordering::SeqCst) => {
                return (404, "{}".into());
            }
            _ => "{}",
        };
        (200, body.to_owned())
    })
}

fn pool_source(port: u16, max_leases: u32) -> DeviceSource {
    DeviceSource::new(
        "Lab",
        DeviceSourceKind::Simlock {
            gateway_url: format!("http://127.0.0.1:{port}/"),
            max_leases,
            max_lease_minutes: 60,
        },
    )
}

fn pool_engine(dir: &Path) -> crate::Engine {
    script(&dir.join("bin/node"), FAKE_POOL_NODE);
    script(&dir.join("bin/npm"), FAKE_POOL_NPM);
    let engine = crate::Engine::in_memory(&dir.join("data")).unwrap();
    assert!(engine.devices().env.set(env(dir)).is_ok());
    engine
}

fn holds(dir: &Path, text: &str) -> bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            holds(&path, text)
        } else {
            std::fs::read(path).is_ok_and(|bytes| {
                bytes
                    .windows(text.len())
                    .any(|part| part == text.as_bytes())
            })
        }
    })
}

#[test]
fn a_pool_leases_up_to_its_limit_renews_and_returns_devices() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pool_engine(dir.path());
    use_devices(&engine, true);
    let lost = Arc::new(AtomicBool::new(false));
    let (port, seen) = pool_gateway(lost.clone());
    engine
        .save_device_source(pool_source(port, 1), Some(TOKEN))
        .unwrap();
    let devices = engine.devices();
    let list = || devices.list_all(&|_| {}).unwrap().1;

    let listing = list();
    assert_eq!(listing.sources[0].error, None);
    assert!(listing.sources[0].pooled);
    let offered: Vec<_> = listing
        .devices
        .iter()
        .map(|d| (d.name.as_str(), d.version.as_str(), d.physical))
        .collect();
    assert_eq!(
        offered,
        [
            ("iPhone 17", "iOS 27.0", false),
            ("Pixel 9", "Android 16", true)
        ]
    );
    let phone = listing.devices[1].clone();

    let leased = devices.open(&listing.devices[0]).unwrap();
    assert_eq!((leased.id.as_str(), leased.booted), ("lease-1", true));
    let source = leased.source.clone();
    assert_eq!(devices.access_for(&source).unwrap().port, 45555);
    let ran = std::fs::read_to_string(dir.path().join("agent.log")).unwrap();
    assert!(
        ran.contains("open --platform ios --device iPhone 17 --session p-"),
        "{ran}"
    );
    assert!(ran.contains(&format!(
        "url=http://127.0.0.1:{port}/v1/agent-device token=set"
    )));
    assert!(!ran.contains(TOKEN), "{ran}");
    // Kept in the secret store and passed on in memory, never in a file.
    assert!(!holds(&dir.path().join("data"), TOKEN));
    let limit = devices.open(&phone).unwrap_err();
    assert!(
        limit.starts_with("Lab is limited to 1 device at once."),
        "{limit}"
    );
    assert!(devices.screenshot(&leased, dir.path()).is_err());

    let said = |what: &str| seen.lock().unwrap().iter().any(|r| r.starts_with(what));
    wait_for("renewal", || said("POST /v1/leases/lease-1/renew "));
    assert!(seen.lock().unwrap().iter().all(|r| r.ends_with("|auth")));

    devices.shutdown(&leased).unwrap();
    assert!(list().devices.iter().all(|d| !d.booted));
    let ran = std::fs::read_to_string(dir.path().join("agent.log")).unwrap();
    assert!(ran.contains("close --session p-"), "{ran}");

    // The pool ended it: it stops being listed.
    let leased = devices.open(&phone).unwrap();
    assert!(leased.physical);
    let ran = std::fs::read_to_string(dir.path().join("agent.log")).unwrap();
    assert!(
        ran.contains("--device Pixel 9 --physical --os 16 "),
        "{ran}"
    );
    lost.store(true, Ordering::SeqCst);
    wait_for("forgotten lease", || {
        list().devices.iter().all(|d| !d.booted)
    });

    // Turning devices off gives the lease back.
    lost.store(false, Ordering::SeqCst);
    devices.open(&phone).unwrap();
    use_devices(&engine, false);
    devices.stop();
    assert!(said("DELETE /v1/leases/lease-1 "));
    assert_eq!(
        devices.list_all(&|_| {}).unwrap().1.sources[0]
            .error
            .as_deref(),
        Some(OFF)
    );
}

#[test]
fn a_pool_s_token_goes_only_to_its_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pool_engine(dir.path());
    use_devices(&engine, true);
    let (port, seen) = pool_gateway(Arc::default());
    let source = pool_source(port, 2);
    let test =
        |source: &DeviceSource, token| engine.test_device_source(source.clone(), token, &NEVER);
    assert_eq!(
        test(&source, None).unwrap_err(),
        "Add an agent token for Lab in Settings."
    );
    let state = test(&source, Some(TOKEN)).unwrap();
    assert_eq!(state.note.as_deref(), Some("Accepted as ci-agent."));
    assert_eq!(state.platforms[0].reason, None);
    // Testing leases nothing.
    assert!(seen.lock().unwrap().iter().all(|r| r.starts_with("GET ")));

    // Plain HTTP reaches this computer only.
    let mut far = source.clone();
    far.kind = DeviceSourceKind::Simlock {
        gateway_url: "http://gateway.example.net:4700".into(),
        max_leases: 2,
        max_lease_minutes: 60,
    };
    assert!(engine.save_device_source(far, Some(TOKEN)).is_err());
    assert!(
        engine
            .save_device_source(pool_source(port, 21), None)
            .is_err()
    );

    engine
        .save_device_source(source.clone(), Some(TOKEN))
        .unwrap();
    assert!(test(&source, None).is_ok());
    // Another gateway never gets the saved token, not even by saving it there.
    let wiring = engine.device_wiring();
    let saved_for = |port: u16| {
        let gateway = format!("http://127.0.0.1:{port}");
        (wiring.token)(&source.id, &gateway).unwrap()
    };
    assert_eq!(saved_for(port).as_deref(), Some(TOKEN));
    let (other, _) = pool_gateway(Arc::default());
    // A pool set up before the move asks for its own gateway's token, so it
    // never reads the new one.
    let mut there = pool_source(other, 2);
    there.id.clone_from(&source.id);
    engine
        .save_device_source(there, Some("for-the-other"))
        .unwrap();
    assert_eq!(saved_for(port), None);
    assert_eq!(saved_for(other).as_deref(), Some("for-the-other"));
    engine
        .save_device_source(source.clone(), Some(TOKEN))
        .unwrap();
    assert_eq!(saved_for(other), None);
    let mut moved = pool_source(other, 2);
    moved.id.clone_from(&source.id);
    assert!(test(&moved, None).is_err());
    engine.save_device_source(moved.clone(), None).unwrap();
    assert!(test(&moved, None).is_err());

    // This computer's agent-device token serves its own gateway only.
    let machine = Env {
        machine_gateway: Some(MachineGateway {
            base: format!("http://127.0.0.1:{port}/v1/agent-device/"),
            token: TOKEN.into(),
        }),
        ..Env::default()
    };
    let gateway = format!("http://127.0.0.1:{port}");
    assert_eq!(
        pool::resolve_token(None, &machine, &gateway).as_deref(),
        Some(TOKEN)
    );
    assert_eq!(
        pool::resolve_token(None, &machine, "http://127.0.0.1:1"),
        None
    );
    assert!(!format!("{machine:?}").contains(TOKEN));
}

/// Runs the real proxy when this computer has Node.js.
#[test]
fn the_stream_proxy_adds_the_token_and_refuses_strangers() {
    let Some(node) = Env::process().program("node") else {
        eprintln!("skipped: no Node.js");
        return;
    };
    let (port, seen) = fake_hub(|_| (200, "frames".into()));
    let mut child = Command::new(node)
        .args(["-e", include_str!("pool_proxy.cjs")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"gateway":"http://127.0.0.1:{port}","token":"{TOKEN}","local":"local-1"}}"#
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let proxy: u16 = line.trim().parse().unwrap();
    let get = |path: &str| {
        http::request(proxy, "GET", path, None, None, Duration::from_secs(5))
            .unwrap()
            .status
    };
    let stream = "/vendor/serve-sim/helper/lease-1/stream.avcc";
    assert_eq!(get(stream), 401);
    assert_eq!(get(&format!("{stream}?token=wrong")), 401);
    assert_eq!(get("/api/devices?token=local-1"), 404);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(get(&format!("{stream}?token=local-1")), 200);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["GET /v1/leases/lease-1/stream |auth"]
    );
    // It ends with its stdin.
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn one_device_that_will_not_stop_keeps_no_other_on() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::with_env(dir.path(), env(dir.path()));
    let (port, seen) = fake_hub(|request| {
        // Apple simulators stop, Android ones don't.
        let ok = !request.contains("shutdown") || request.contains("grid/api");
        (if ok { 200 } else { 500 }, r#"{"ok":true}"#.to_owned())
    });
    devices.attach(port, "secret");
    let named = |name: &str, device: Device| Device {
        name: name.into(),
        ..device
    };
    let why = devices
        .shutdown_all(&[
            named("stuck", android()),
            named("good", ios(true)),
            named("jammed", android()),
        ])
        .unwrap_err();
    assert!(why.starts_with("stuck: "), "{why}");
    assert!(why.contains("; jammed: "), "{why}");
    assert!(!why.contains("good"), "{why}");
    let asked = seen.lock().unwrap();
    assert!(asked.iter().any(|r| r.contains("grid/api")), "{asked:?}");
}
