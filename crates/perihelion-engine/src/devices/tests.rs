use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::sync::{Arc, Mutex};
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

fn fake_hub(
    handle: impl Fn(&str) -> (u16, String) + Send + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    serve(listener, seen.clone(), handle);
    (port, seen)
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `bin` first on the path, then the system's own tools for the fakes.
fn env(dir: &Path) -> Env {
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

const HUB_LIST: &str = r#"{"simulators":[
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
