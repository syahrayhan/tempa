//! A fake hub, a fake daemon, a fake npm and a fake node: nothing is
//! downloaded and no device is touched.

use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::Isolation;
use crate::devices::tests::{HUB_LIST, env, fake_hub, script};
use perihelion_core::ProjectId;

const NPM: &str = r#"echo "$@" >> "$(dirname "$0")/npm.log"
mkdir -p "$3/node_modules/agent-device/bin"
echo entry > "$3/node_modules/agent-device/bin/agent-device.mjs""#;

/// A PNG header of 8 by 16, which is all the tool reads.
const XCRUN: &str = r#"for last; do :; done
case "$*" in *screenshot*) printf '\211PNG\r\n\032\n\000\000\000\015IHDR\000\000\000\010\000\000\000\020' > "$last";; esac"#;

struct Fixture {
    dir: tempfile::TempDir,
    engine: Engine,
    project: ProjectId,
    /// What the fake daemon was asked.
    daemon: Arc<Mutex<Vec<String>>>,
    /// What the hub and the daemon were asked, in the order it arrived.
    order: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let asked = order.clone();
        let (hub, _) = fake_hub(move |request| {
            lock(&asked).push(request.to_owned());
            match request.ends_with("/api/devices") {
                true => (200, HUB_LIST.to_owned()),
                false => (200, r#"{"ok":true}"#.to_owned()),
            }
        });
        let asked = order.clone();
        let (port, daemon) = fake_hub(move |request| {
            lock(&asked).push(request.to_owned());
            (200, "{}".to_owned())
        });
        let bin = dir.path().join("bin");
        script(&bin.join("npm"), NPM);
        script(&bin.join("xcrun"), XCRUN);
        script(
            &bin.join("node"),
            &format!(
                r#"case "$1" in --version) echo v22.12.0;; *)
echo "$2 $AGENT_DEVICE_DAEMON_SERVER_MODE" >> "$(dirname "$0")/node.log"
printf '{{"httpPort":{port},"token":"secret-daemon","version":"0.22.0","pid":999999999}}' > "$AGENT_DEVICE_STATE_DIR/daemon.json";;
esac"#
            ),
        );
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        engine.devices().use_env(env(dir.path()));
        engine.devices().attach(hub, "secret");
        engine
            .update_settings(|s| {
                s.use_devices = true;
                s.devices_set_up = true;
                s.agent_device_access = true;
            })
            .unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir_all(&folder).unwrap();
        let project = engine.add_project(&folder).unwrap().id;
        Self {
            dir,
            engine,
            project,
            daemon,
            order,
        }
    }

    fn chat(&self, title: &str) -> ThreadId {
        self.engine
            .create_thread(&self.project, title, Isolation::ProjectRoot)
            .unwrap()
            .id
    }

    fn ask(&self, chat: &ThreadId, tool: &str, args: Value) -> Result<DeviceOutcome, String> {
        self.engine
            .device_request(chat, tool, &args, &DeviceContext::default())
    }

    /// A turn of `chat`, under way for as long as this is held.
    fn turn(&self, chat: &ThreadId) -> crate::TurnRecorder {
        let demo = self.engine.agents().into_iter().find(|agent| agent.offline);
        let plan = self.engine.begin_turn(chat, &demo.unwrap(), "go", false);
        self.engine.recorder(&plan.unwrap())
    }

    /// The sessions the daemon was told to close.
    fn released(&self) -> usize {
        let asked = self.daemon.lock().unwrap();
        asked
            .iter()
            .filter(|r| r.starts_with("POST /rpc") && r.contains(r#""command":"close""#))
            .inspect(|r| assert!(r.ends_with("|auth"), "{r}"))
            .count()
    }
}

/// A program that runs until it is ended, as a daemon does.
fn idle(script_at: &Path, cwd: &Path) -> std::process::Child {
    script(script_at, "while :; do sleep 0.1; done");
    std::fs::create_dir_all(cwd).unwrap();
    Command::new(script_at).current_dir(cwd).spawn().unwrap()
}

fn ends(child: &mut std::process::Child) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn read(outcome: &DeviceOutcome) -> Value {
    serde_json::from_str(outcome.content[0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn an_agent_opens_looks_at_and_closes_a_device_of_its_chat() {
    let fixture = Fixture::new();
    let (one, two) = (fixture.chat("One"), fixture.chat("Two"));

    let listed = read(&fixture.ask(&one, "device_list", json!({})).unwrap());
    assert_eq!(listed["hosts"][0]["id"], "local");
    assert_eq!(listed["devices"].as_array().unwrap().len(), 3);
    assert_eq!(listed["open"], json!([]));
    // Looking installs nothing.
    assert!(!fixture.dir.path().join("bin/npm.log").exists());

    let opened = fixture
        .ask(&one, "device_open", json!({"deviceId": "AAA"}))
        .unwrap();
    assert!(opened.opened.as_ref().unwrap().booted);
    let answered = read(&opened);
    let text = answered.to_string();
    assert!(!text.contains("secret"), "no token in the answer: {text}");
    let command = PathBuf::from(answered["agentDevice"]["command"].as_str().unwrap());
    assert!(command.starts_with(fixture.dir.path()) && command.is_file());
    let launcher =
        std::fs::read_to_string(command.with_file_name("agent-device-launcher.mjs")).unwrap();
    assert!(launcher.contains(r#""bound":["--platform","ios","--udid","AAA","--config""#));
    assert!(!launcher.contains("secret"));
    let config = fixture.dir.path().join("data/devices/agent/host.json");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(
        std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("secret-daemon")
    );
    let log = std::fs::read_to_string(fixture.dir.path().join("bin/npm.log")).unwrap();
    assert!(log.trim_end().ends_with("agent-device@0.22.0"), "{log}");
    let started = std::fs::read_to_string(fixture.dir.path().join("bin/node.log")).unwrap();
    assert_eq!(started.trim(), "devices http");

    // The other chat holds nothing.
    let other = fixture.ask(&two, "device_screenshot", json!({"deviceId": "AAA"}));
    assert!(other.unwrap_err().contains("not open in this chat"));
    let none = fixture.ask(&two, "device_screenshot", json!({}));
    assert!(none.unwrap_err().contains("No device is open"));
    let shot = fixture.ask(&one, "device_screenshot", json!({})).unwrap();
    assert_eq!(read(&shot)["screenshot"]["width"], 8);
    assert_eq!(read(&shot)["screenshot"]["height"], 16);
    assert_eq!(shot.content[1]["mimeType"], "image/png");

    // While the first chat runs, the second is warned; once idle it takes over.
    let turn = fixture.turn(&one);
    let shared = fixture
        .ask(&two, "device_open", json!({"deviceId": "AAA"}))
        .unwrap();
    let start = read(&shared)["quickStart"].as_str().unwrap().to_owned();
    assert!(start.starts_with("Chat 'One' ("), "{start}");
    assert_eq!(fixture.released(), 0);
    drop(turn);
    let taken = fixture
        .ask(&two, "device_open", json!({"deviceId": "AAA"}))
        .unwrap();
    assert!(
        !read(&taken)["quickStart"]
            .as_str()
            .unwrap()
            .contains("'One'")
    );
    assert_eq!(fixture.released(), 1);
    assert!(!command.exists(), "the released launcher is gone");

    let closed = fixture.ask(&two, "device_close", json!({})).unwrap();
    assert_eq!(closed.closed.len(), 1);
    assert_eq!(fixture.released(), 2);
    let listed = read(&fixture.ask(&two, "device_list", json!({})).unwrap());
    assert_eq!(listed["open"], json!([]));
}

#[test]
fn turning_access_off_ends_what_agents_hold_and_a_planning_chat_only_looks() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    let opened = fixture
        .ask(&chat, "device_open", json!({"deviceId": "BBB"}))
        .unwrap();
    let command = PathBuf::from(read(&opened)["agentDevice"]["command"].as_str().unwrap());

    fixture
        .engine
        .store()
        .set_setting(&format!("chat_interaction:{chat}"), "plan")
        .unwrap();
    for (tool, args) in [
        ("device_open", json!({"deviceId": "BBB"})),
        ("device_close", json!({})),
    ] {
        let planning = fixture.ask(&chat, tool, args);
        assert!(planning.unwrap_err().contains("planning"), "{tool}");
    }
    assert!(fixture.ask(&chat, "device_list", json!({})).is_ok());
    assert!(fixture.ask(&chat, "device_screenshot", json!({})).is_ok());

    fixture
        .engine
        .update_settings(|s| s.agent_device_access = false)
        .unwrap();
    let off = fixture.ask(&chat, "device_list", json!({}));
    assert!(off.unwrap_err().contains("Agents can use devices"));
    fixture.engine.devices().end_agents();
    assert_eq!(fixture.released(), 1);
    assert!(!command.exists());
    assert!(
        !fixture
            .dir
            .path()
            .join("data/devices/agent/host.json")
            .exists()
    );
}

#[test]
fn a_closed_tab_releases_and_other_machines_are_refused() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    fixture
        .ask(&chat, "device_open", json!({"deviceId": "BBB"}))
        .unwrap();
    let local = fixture.engine.devices().held(&chat, &[], None)[0].0.clone();
    let remote = Device {
        source: "mini".into(),
        ..local.clone()
    };
    // The tab of another machine's device that closes releases nothing here.
    fixture
        .engine
        .devices()
        .release_agent_device(&chat, &remote);
    assert_eq!(fixture.released(), 0);
    fixture.engine.devices().release_agent_device(&chat, &local);
    assert_eq!(fixture.released(), 1);

    let unknown = fixture.ask(&chat, "device_open", json!({"hostId": "mini"}));
    assert!(unknown.unwrap_err().contains("No device host mini"));
    let pooled = Device {
        id: "P1".into(),
        name: "Pixel".into(),
        version: "Android 16".into(),
        platform: Platform::Android,
        booted: true,
        physical: false,
        source: "pool".into(),
    };
    let context = DeviceContext {
        open: vec![pooled],
        ..DeviceContext::default()
    };
    let shot = fixture
        .engine
        .device_request(&chat, "device_screenshot", &json!({}), &context);
    assert!(shot.is_err());

    let stopped = DeviceContext::default();
    stopped.stopped.store(true, Ordering::SeqCst);
    let late =
        fixture
            .engine
            .device_request(&chat, "device_open", &json!({"deviceId": "BBB"}), &stopped);
    assert!(late.is_err());
    assert!(fixture.engine.devices().held(&chat, &[], None).is_empty());
}

#[test]
fn a_device_is_picked_as_t3_code_picks_it_and_bad_arguments_stay_out() {
    let device = |id: &str, platform, booted, name: &str| Device {
        id: id.into(),
        name: name.into(),
        version: String::new(),
        platform,
        booted,
        physical: false,
        source: String::new(),
    };
    let devices = [
        device("A", Platform::Ios, false, "iPhone"),
        device("B", Platform::Ios, true, "Air"),
        device("emulator-5554", Platform::Android, true, "Pixel_9"),
    ];
    let found = |id, platform| pick(&devices, id, platform).map(|d| d.id);
    assert_eq!(found(None, Some(Platform::Ios)).unwrap(), "B");
    assert_eq!(found(Some("Pixel_9"), None).unwrap(), "emulator-5554");
    assert!(found(None, None).unwrap_err().contains("pass platform"));
    assert!(found(Some("Z"), None).unwrap_err().contains("No device Z"));
    assert!(pick(&[], None, None).unwrap_err().contains("No simulators"));

    for (tool, args) in [
        ("device_open", json!({"deviceId": ""})),
        ("device_open", json!({"deviceId": "x".repeat(257)})),
        ("device_open", json!({"platform": "windows"})),
        ("device_close", json!({"shutdown": "yes"})),
        ("device_erase", json!({})),
    ] {
        assert!(Request::parse(tool, &args).is_err(), "{tool} {args}");
    }
    assert_eq!(shell_word("/a b/it's"), r#"'/a b/it'"'"'s'"#);
}

/// The launcher itself, with a real `node` when this machine has one.
#[test]
fn the_launcher_adds_its_device_and_refuses_to_change_the_connection() {
    let found = Command::new("node").arg("--version").output();
    if !found.is_ok_and(|out| out.status.success()) {
        eprintln!("skipped: no node on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::new(&dir.path().join("data with space"));
    let entry = dir.path().join("entry.mjs");
    std::fs::write(&entry, "console.log(process.argv.slice(2).join(' '))").unwrap();
    let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("node"))
        .find(|node| node.is_file())
        .unwrap();
    let (port, _) = fake_hub(|_| (200, "{}".to_owned()));
    let daemon = Daemon {
        port,
        token: "secret-daemon".into(),
        pid: None,
    };
    let device = Device {
        id: "AAA".into(),
        name: "iPhone".into(),
        version: String::new(),
        platform: Platform::Ios,
        booted: true,
        physical: false,
        source: String::new(),
    };
    let command = devices
        .write_launcher("s1", &node, &entry, &device, &daemon)
        .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(&command).args(args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned(),
        )
    };
    let (ok, said) = run(&["snapshot", "-i"]);
    assert!(ok, "{said}");
    assert!(
        said.starts_with("snapshot -i --platform ios --udid AAA --config "),
        "{said}"
    );
    assert!(said.trim_end().ends_with("--session s1"), "{said}");
    assert!(!said.contains("secret-daemon"));
    for args in [&["daemon", "stop"][..], &["connect"], &["device", "status"]] {
        let (ok, said) = run(args);
        assert!(!ok, "{args:?}: {said}");
    }
}

#[test]
fn a_session_is_given_devices_only_while_the_switch_is_on() {
    let fixture = Fixture::new();
    let engine = &fixture.engine;
    engine.set_builtin_mcp(Some(perihelion_acp::McpServerSpec {
        name: "perihelion".into(),
        command: "/bin/true".into(),
        args: vec![],
        env: vec![],
        url: String::new(),
        sse: false,
        headers: vec![],
    }));
    let _calls = engine.start_bridge().unwrap();
    let chat = fixture.chat("One");
    let tools = |launch: &crate::McpLaunch| {
        launch.servers.first().and_then(|server| {
            server
                .env
                .iter()
                .find(|(name, _)| name == "PERIHELION_BRIDGE_TOOLS")
                .map(|(_, value)| value.clone())
        })
    };
    let mut launch = crate::McpLaunch::default();
    engine.offer_browser_tools(&mut launch, &chat);
    engine.offer_device_tools(&mut launch, &chat);
    assert_eq!(tools(&launch).as_deref(), Some("devices,browser"));
    assert_eq!(launch.servers.len(), 1);

    engine
        .update_settings(|s| s.agent_device_access = false)
        .unwrap();
    let mut launch = crate::McpLaunch::default();
    engine.offer_device_tools(&mut launch, &chat);
    assert!(launch.servers.is_empty() && launch.bridge.is_none());
}

#[test]
fn a_daemon_left_by_an_earlier_run_is_ended() {
    let fixture = Fixture::new();
    let root = fixture.dir.path().join("data/devices");
    let state = root.join("agent-device");
    let elsewhere = fixture.dir.path().join("elsewhere");
    let mut own = idle(&fixture.dir.path().join("own/daemon.sh"), &elsewhere);
    let mut left = idle(
        &root.join("tools/agent-device/0.22.0/daemon.sh"),
        &elsewhere,
    );
    std::fs::create_dir_all(&state).unwrap();
    let registered = |pid: u32| {
        let file = json!({"httpPort": 1, "token": "t", "pid": pid});
        std::fs::write(state.join("daemon.json"), file.to_string()).unwrap();
    };

    // A number that is someone else's by now.
    registered(own.id());
    fixture.engine.devices().end_agents();
    assert!(own.try_wait().unwrap().is_none());

    registered(left.id());
    fixture.engine.devices().end_agents();
    assert!(ends(&mut left), "the daemon of the run before still runs");
    assert!(!state.join("daemon.json").exists());
    own.kill().unwrap();
    own.wait().unwrap();
}

/// `agent-device` starts its daemon detached and in the state folder, then
/// waits for it to register. This one never does.
const SLOW_START: &str = r#"case "$1" in --version) echo v22.12.0;; *)
d="$(dirname "$1")/daemon.sh"
printf 'while :; do sleep 0.1; done\n' > "$d"
perl -MPOSIX -e 'setsid(); exec "/bin/sh", $ARGV[0]' "$d" >/dev/null 2>&1 &
echo $! > "$(dirname "$0")/daemon.pid"
sleep 30;; esac"#;

fn alive(pid: &str) -> bool {
    let out = Command::new("kill").args(["-0", pid]).output().unwrap();
    out.status.success()
}

#[test]
fn a_daemon_is_not_left_when_its_start_is_given_up() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    let bin = fixture.dir.path().join("bin");
    script(&bin.join("node"), SLOW_START);
    // Neither is a daemon of this data folder: the user's own `agent-device`
    // that happens to work in it, and one of ours that works elsewhere.
    let root = fixture.dir.path().join("data/devices");
    let mut own = idle(
        &fixture.dir.path().join("own/daemon.sh"),
        &root.join("agent-device"),
    );
    let mut pool = idle(
        &root.join("tools/agent-device/other.sh"),
        &fixture.dir.path().join("elsewhere"),
    );
    let context = DeviceContext::default();
    let pid = std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            let args = json!({"deviceId": "BBB"});
            fixture
                .engine
                .device_request(&chat, "device_open", &args, &context)
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let pid = loop {
            let text = std::fs::read_to_string(bin.join("daemon.pid")).unwrap_or_default();
            if text.ends_with('\n') {
                break text.trim().to_owned();
            }
            assert!(std::time::Instant::now() < deadline, "no daemon started");
            std::thread::sleep(Duration::from_millis(20));
        };
        // Until it is `sh` on the daemon's script, not the program before it.
        std::thread::sleep(Duration::from_millis(500));
        assert!(alive(&pid));
        context.stopped.store(true, Ordering::SeqCst);
        assert!(asked.join().unwrap().is_err());
        pid
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while alive(&pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left = alive(&pid);
    if left {
        process::signal(pid.parse().unwrap(), "KILL");
    }
    assert!(!left, "the daemon still runs");
    for other in [&mut own, &mut pool] {
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
    }
}

/// `emulator-5554` and the like are on every machine.
#[test]
fn another_machines_device_with_the_same_id_is_another_device() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    let local = Device {
        id: "emulator-5554".into(),
        name: "Pixel".into(),
        version: "Android 16".into(),
        platform: Platform::Android,
        booted: true,
        physical: false,
        source: LOCAL_SOURCE.into(),
    };
    let remote = Device {
        source: "mac".into(),
        ..local.clone()
    };
    // Both in tabs the user opened.
    let context = DeviceContext {
        open: vec![local.clone(), remote],
        ..DeviceContext::default()
    };
    let args = json!({"deviceId": "emulator-5554"});
    let closed = fixture
        .engine
        .device_request(&chat, "device_close", &args, &context)
        .unwrap();
    assert_eq!(closed.closed, [local]);
}

/// Which chats run is asked once the claims are settled, not when the call
/// arrives: a turn may start while the device installs and boots.
#[test]
fn a_chat_that_started_running_meanwhile_keeps_its_device() {
    let fixture = Fixture::new();
    let (one, two) = (fixture.chat("One"), fixture.chat("Two"));
    let args = json!({"deviceId": "BBB"});
    fixture.ask(&one, "device_open", args.clone()).unwrap();
    let devices = fixture.engine.devices();
    let (turn, shared) = std::thread::scope(|scope| {
        let held = lock(&devices.agents.lifecycle);
        let asked = scope.spawn(|| fixture.ask(&two, "device_open", args.clone()));
        let turn = fixture.turn(&one);
        drop(held);
        (turn, asked.join().unwrap().unwrap())
    });
    let start = read(&shared)["quickStart"].as_str().unwrap().to_owned();
    assert!(start.starts_with("Chat 'One' ("), "{start}");
    assert_eq!(fixture.released(), 0);
    drop(turn);
    fixture.ask(&two, "device_open", args).unwrap();
    assert_eq!(fixture.released(), 1);
}

/// agent-device can only close its app on a device that is still on.
#[test]
fn a_power_off_ends_the_agents_session_while_the_device_is_still_on() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    let args = json!({"deviceId": "BBB"});
    fixture.ask(&chat, "device_open", args).unwrap();
    let devices = fixture.engine.devices();
    let device = devices.held(&chat, &[], None)[0].0.clone();
    devices.shutdown(&device).unwrap();
    let order = lock(&fixture.order);
    let at = |what: &str| order.iter().position(|request| request.contains(what));
    // The daemon is asked nothing here but to close the session.
    let (closed, off) = (at("/rpc"), at("shutdown"));
    assert!(closed.is_some() && off.is_some(), "{order:?}");
    assert!(closed < off, "{order:?}");
}

#[test]
fn removing_a_project_releases_what_its_chats_agents_hold() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    let args = json!({"deviceId": "BBB"});
    fixture.ask(&chat, "device_open", args).unwrap();
    fixture.engine.remove_project(&fixture.project).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while fixture.released() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fixture.released(), 1);
}

#[test]
fn a_stop_ends_the_install_of_agent_device() {
    let fixture = Fixture::new();
    let chat = fixture.chat("One");
    let bin = fixture.dir.path().join("bin");
    script(
        &bin.join("npm"),
        r#"echo $$ > "$(dirname "$0")/npm.pid"
sleep 30"#,
    );
    let context = DeviceContext::default();
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            let args = json!({"deviceId": "BBB"});
            fixture
                .engine
                .device_request(&chat, "device_open", &args, &context)
        });
        while !bin.join("npm.pid").exists() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        context.stopped.store(true, Ordering::SeqCst);
        assert!(asked.join().unwrap().is_err());
    });
    assert!(started.elapsed() < Duration::from_secs(25), "npm ran on");
}
