//! Devices on another Mac or Linux machine, reached with the user's own `ssh`,
//! config and keys. The host runs its own hub on its loopback; one tunnel from
//! this computer's loopback reaches it. Follows T3 Code's `SshDeviceHost`.
//!
//! Nothing the host answers is run here or put into a shell string: its ports
//! are numbers, its token and device ids are checked against a fixed alphabet,
//! and tool paths are built from what Perihelion installed.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::sources::{Host, Remote};
use super::toolchain::DEVICE_HUB_VERSION;
use super::{
    Device, DeviceSource, Env, Helper, HubAccess, Listing, Platform, PlatformAvailability,
    SourceState, SourceStatus, Tool, Tools, http, hub, lock, process,
};

const HOST_SCRIPT: &str = include_str!("ssh_host.cjs");
const STOP_SCRIPT: &str = include_str!("ssh_stop.cjs");
const PROBE_TIMEOUT: Duration = Duration::from_secs(45);
/// Longer than the install on the host may take.
const START_TIMEOUT: Duration = Duration::from_secs(1300);
/// What a tool command may take on top of its own deadline to get there.
const CONNECT_EXTRA: Duration = Duration::from_secs(10);
const FORWARD_TIMEOUT: Duration = Duration::from_secs(15);
/// The host gives a silent connection up after six of these.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// For the host to see the tunnel close and end its hub.
const CLOSE_GRACE: Duration = Duration::from_millis(500);
/// The most a command on the host may print, and the most a screenshot may weigh.
const ANSWER_BYTES: usize = 4 * 1024 * 1024;
const SCREENSHOT_BYTES: usize = 64 * 1024 * 1024;
/// What the tunnel may print before it says that it holds.
const MARKER_BYTES: u64 = 64 * 1024;
const FORWARDS_HELD: &str = "perihelion-device-forwards-held";
/// How long the host keeps a hub no tunnel claimed, counted from its answer:
/// more than the three tries at a tunnel take.
const CLAIM_GRACE: Duration = Duration::from_secs(90);

/// Finds Node.js, the Android SDK and Java where a non-interactive shell does not.
const ENVIRONMENT: &str = r#"export PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
if [ -z "$ANDROID_HOME" ]; then
  if [ -n "$ANDROID_SDK_ROOT" ]; then export ANDROID_HOME="$ANDROID_SDK_ROOT";
  elif [ -d "$HOME/Library/Android/sdk" ]; then export ANDROID_HOME="$HOME/Library/Android/sdk";
  elif [ -d "$HOME/Android/Sdk" ]; then export ANDROID_HOME="$HOME/Android/Sdk"; fi
fi
if [ -n "$ANDROID_HOME" ]; then export PATH="$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH"; fi
if [ -z "$JAVA_HOME" ] && ! java -version >/dev/null 2>&1; then
  for device_java_home in "$HOME/.local/opt/android-studio/jbr" /opt/android-studio/jbr /Applications/Android\ Studio.app/Contents/jbr/Contents/Home "$HOME/Applications/Android Studio.app/Contents/jbr/Contents/Home"; do
    if [ -x "$device_java_home/bin/java" ]; then export JAVA_HOME="$device_java_home"; break; fi
  done
fi
if [ -n "$JAVA_HOME" ]; then export PATH="$JAVA_HOME/bin:$PATH"; fi
"#;

/// Where an SSH source connects to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub target: String,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
}

/// What it takes to run something on the host.
pub(super) struct Link {
    target: Target,
    /// Names Perihelion's folder on the host; letters, digits, `_` and `-`.
    owner: String,
    env: Arc<OnceLock<Env>>,
    /// Moves on each stop, so what runs gives up.
    stops: AtomicU64,
    /// Local `ssh` processes under way, ended at once on a stop.
    running: Mutex<Vec<u32>>,
}

impl Link {
    pub(super) fn new(target: Target, owner: String, env: Arc<OnceLock<Env>>) -> Self {
        Self {
            target,
            owner,
            env,
            stops: AtomicU64::new(0),
            running: Mutex::default(),
        }
    }

    fn command(&self) -> Result<Command, String> {
        let ssh = self
            .env
            .get_or_init(Env::process)
            .program("ssh")
            .ok_or("ssh was not found.")?;
        let mut command = Command::new(ssh);
        // No prompt, ever: a host key or a password question fails instead.
        command.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
        // A host alias's own command or terminal must not take the session over.
        command.args(["-o", "RemoteCommand=none", "-o", "RequestTTY=no"]);
        // A lost line ends ssh by itself, also one that nothing waits for.
        command.args([
            "-o",
            "ServerAliveInterval=10",
            "-o",
            "ServerAliveCountMax=3",
        ]);
        if let Some(port) = self.target.port {
            command.args(["-p", &port.to_string()]);
        }
        if let Some(identity) = &self.target.identity_file {
            command.args(["-i", identity]);
        }
        Ok(command)
    }

    /// Runs `script` in `sh` on the host.
    fn sh(
        &self,
        script: &str,
        input: Option<&str>,
        limit: usize,
        deadline: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Output, String> {
        let mut command = self.command()?;
        // After `--`, so no host name is read as an option.
        command.arg("--").arg(&self.target.target).args([
            "sh",
            "-c",
            &quote(&format!("{ENVIRONMENT}{script}")),
        ]);
        let stops = self.stops.load(Ordering::SeqCst);
        if cancelled() {
            return Err(super::OFF.into());
        }
        let pid = AtomicU64::new(0);
        let out = process::run_group(
            command,
            input,
            deadline,
            limit,
            &|started| {
                pid.store(u64::from(started), Ordering::SeqCst);
                lock(&self.running).push(started);
            },
            &|| cancelled() || self.stops.load(Ordering::SeqCst) != stops,
        );
        lock(&self.running).retain(|other| u64::from(*other) != pid.load(Ordering::SeqCst));
        let out = out?;
        // ssh exits 255 for its own failures; what runs there never does.
        if out.status.code() == Some(255) {
            return Err(explain(
                &String::from_utf8_lossy(&out.stderr),
                &self.target.target,
            ));
        }
        Ok(out)
    }

    /// Runs the host script and reads the line it answers.
    fn ask<T: for<'de> Deserialize<'de>>(
        &self,
        mode: &str,
        holder: &str,
        deadline: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<T, String> {
        let script = host_script(&self.owner, mode, holder, CLAIM_GRACE);
        let out = self.sh(
            "command -v node >/dev/null 2>&1 || \
             { echo \"Node is missing from the non-interactive SSH PATH\" >&2; exit 1; }; exec node",
            Some(&script),
            ANSWER_BYTES,
            deadline,
            cancelled,
        )?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let why: String = stderr.trim().chars().take(2000).collect();
            return Err(if why.is_empty() {
                format!("The device host failed ({}).", out.status)
            } else {
                why
            });
        }
        let answer = String::from_utf8_lossy(&out.stdout);
        serde_json::from_str(answer.trim().lines().last().unwrap_or_default())
            .map_err(|_| "The device host sent an unreadable answer.".to_owned())
    }

    /// Ends what runs, without waiting.
    pub(super) fn cancel(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
        for pid in lock(&self.running).drain(..) {
            process::signal_group(pid, "KILL");
        }
    }
}

/// The script `node` runs on the host.
pub(super) fn host_script(owner: &str, mode: &str, holder: &str, claim: Duration) -> String {
    let text = |value: &str| serde_json::Value::from(value).to_string();
    format!(
        "const owner={};\nconst mode={};\nconst holder={};\nconst hubVersion={};\n\
         const claimMs={};\nconst stopSource={};\n{HOST_SCRIPT}",
        text(owner),
        text(mode),
        text(holder),
        text(DEVICE_HUB_VERSION),
        claim.as_millis(),
        text(STOP_SCRIPT),
    )
}

/// What the tunnel's session runs: it claims the hub, then counts the ticks
/// without a line from here, and ends the hub and its own connection after six:
/// a silently lost link gives the host no end.
pub(super) fn hold_script(owner: &str, holder: &str) -> String {
    let folder = format!("$HOME/.perihelion/device/hosts/{owner}");
    let stop = format!("node \"{folder}/stop.cjs\" {holder}");
    format!(
        "{ENVIRONMENT}trap n=0 USR1; n=0; printf %s {holder} > \"{folder}/claimed\"; \
         echo {FORWARDS_HELD}; exec 3<&0 >/dev/null 2>&1; \
         (while read -r _ <&3; do kill -USR1 $$; done; {stop}; kill $$) & \
         while [ $n -lt 6 ]; do sleep 10; n=$((n+1)); done; kill $!; {stop}; kill $PPID"
    )
}

#[derive(Deserialize)]
struct Availability {
    platform: Platform,
    available: bool,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Probe {
    platforms: Vec<Availability>,
    installed: Vec<String>,
}

impl Probe {
    fn platforms(&self) -> Vec<PlatformAvailability> {
        self.platforms
            .iter()
            .map(|entry| PlatformAvailability {
                platform: entry.platform,
                reason: (!entry.available).then(|| {
                    let reason = entry.reason.as_deref().unwrap_or("Not available.");
                    reason.chars().take(500).collect()
                }),
            })
            .collect()
    }

    fn has(&self, platform: Platform) -> bool {
        self.platforms
            .iter()
            .any(|entry| entry.platform == platform && entry.available)
    }

    fn versions(&self, running: bool) -> String {
        let installed: Vec<&str> = self
            .installed
            .iter()
            .map(String::as_str)
            .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'))
            .collect();
        format!(
            "Running: {} · Required: {DEVICE_HUB_VERSION} · Installed: {}",
            if running {
                DEVICE_HUB_VERSION
            } else {
                "Not running"
            },
            if installed.is_empty() {
                "Not installed".to_owned()
            } else {
                installed.join(", ")
            },
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Started {
    #[serde(flatten)]
    probe: Probe,
    hub_port: u16,
    hub_token: String,
}

/// What "Test connection" shows: the checks passed, with what each platform has.
/// Ends when `link` is cancelled, or `cancelled` says so.
pub(super) fn test(link: &Link, cancelled: &dyn Fn() -> bool) -> Result<SourceState, String> {
    // A test link runs once, so one cancelled before it began never starts.
    let cancelled = || cancelled() || link.stops.load(Ordering::SeqCst) != 0;
    let probe: Probe = link.ask("probe", "", PROBE_TIMEOUT, &cancelled)?;
    Ok(SourceState {
        status: Some(SourceStatus::Ready),
        platforms: probe.platforms(),
        note: Some(probe.versions(false)),
    })
}

/// The tunnel's stdin, shared with its heartbeat: taking it ends the hub over there.
type Keep = Arc<Mutex<Option<ChildStdin>>>;

struct Conn {
    access: HubAccess,
    tunnel: Child,
    keep: Keep,
    android: bool,
}

impl Conn {
    fn alive(&mut self) -> bool {
        matches!(self.tunnel.try_wait(), Ok(None))
    }

    /// Lets the host see the end, then ends the tunnel whatever it did.
    fn close(mut self) {
        lock(&self.keep).take();
        let deadline = Instant::now() + CLOSE_GRACE;
        while self.alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        process::end_group(&mut self.tunnel, Duration::ZERO);
    }
}

pub(super) struct Ssh {
    source: DeviceSource,
    link: Arc<Link>,
    may_connect: Arc<dyn Fn() -> bool + Send + Sync>,
    retired: AtomicBool,
    /// One connect at a time.
    connecting: Mutex<()>,
    conn: Mutex<Option<Conn>>,
    state: Mutex<SourceState>,
}

impl Ssh {
    pub(super) fn new(
        source: DeviceSource,
        target: Target,
        env: Arc<OnceLock<Env>>,
        may_connect: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            link: Arc::new(Link::new(target, source.id.clone(), env)),
            source,
            may_connect,
            retired: AtomicBool::new(false),
            connecting: Mutex::new(()),
            conn: Mutex::new(None),
            state: Mutex::default(),
        }
    }

    fn connect(&self) -> Result<(), String> {
        let stops = self.link.stops.load(Ordering::SeqCst);
        let stopped = || self.link.stops.load(Ordering::SeqCst) != stops;
        let _one = lock(&self.connecting);
        if self.retired.load(Ordering::SeqCst) || !(self.may_connect)() {
            return Err(super::OFF.into());
        }
        if self.access().is_some() {
            return Ok(());
        }
        lock(&self.state).status = Some(SourceStatus::Starting);
        match self.open_connection(&stopped) {
            Ok((conn, probe)) => {
                let mut slot = lock(&self.conn);
                // Under the lock: a stop now finds the connection here.
                if stopped() {
                    drop(slot);
                    conn.close();
                    return Err(super::OFF.into());
                }
                *slot = Some(conn);
                drop(slot);
                *lock(&self.state) = SourceState {
                    status: Some(SourceStatus::Ready),
                    platforms: probe.platforms(),
                    note: Some(probe.versions(true)),
                };
                Ok(())
            }
            Err(error) => {
                lock(&self.state).status =
                    (!stopped()).then(|| SourceStatus::Failed(error.clone()));
                Err(error)
            }
        }
    }

    fn open_connection(&self, stopped: &dyn Fn() -> bool) -> Result<(Conn, Probe), String> {
        let gone = || Err(super::OFF.to_owned());
        let holder = uuid::Uuid::new_v4().simple().to_string();
        // Cheap checks first, so a missing tool is said before an install.
        let probe: Probe = self.link.ask("probe", "", PROBE_TIMEOUT, stopped)?;
        lock(&self.state).platforms = probe.platforms();
        if stopped() {
            return gone();
        }
        // shortcut: ending this while it installs leaves the npm on the host to
        // finish; the next connect reuses what it made.
        let started: Started = self.link.ask("start", &holder, START_TIMEOUT, stopped)?;
        let token = started.hub_token;
        let plain = |c: char| c.is_ascii_alphanumeric() || "._~-".contains(c);
        if started.hub_port == 0
            || token.is_empty()
            || token.len() > 512
            || !token.chars().all(plain)
        {
            return Err("The device host sent an unreadable answer.".into());
        }
        // ssh binds after the port was reserved, so a competing bind needs a new one.
        let mut last = String::new();
        for _ in 0..3 {
            if stopped() {
                return gone();
            }
            match self.forward(started.hub_port, &token, &holder, stopped) {
                Ok((tunnel, keep, access)) => {
                    let android = started.probe.has(Platform::Android);
                    let conn = Conn {
                        access,
                        tunnel,
                        keep,
                        android,
                    };
                    return Ok((conn, started.probe));
                }
                Err(error) => last = error,
            }
        }
        if !stopped() {
            // Nothing will hold the hub that just started.
            let stop = format!(
                "node \"$HOME/.perihelion/device/hosts/{}/stop.cjs\" {holder}",
                self.link.owner
            );
            let _ = self
                .link
                .sh(&stop, None, ANSWER_BYTES, PROBE_TIMEOUT, &|| false);
        }
        Err(last)
    }

    /// One tunnel from a free loopback port here to the hub's there.
    fn forward(
        &self,
        remote_port: u16,
        token: &str,
        holder: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Child, Keep, HubAccess), String> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(|e| format!("Could not reserve a port: {e}"))?
            .port();
        let hold = hold_script(&self.link.owner, holder);
        let mut command = self.link.command()?;
        for option in [
            "ExitOnForwardFailure=yes",
            // A user's config could clear the forward and still run the command.
            "ClearAllForwardings=no",
            // A shared connection would outlive this one.
            "ControlMaster=no",
            "ControlPath=none",
            "ControlPersist=no",
        ] {
            command.args(["-o", option]);
        }
        command
            .args(["-T", "-L"])
            .arg(format!("127.0.0.1:{port}:127.0.0.1:{remote_port}"))
            .arg("--")
            .arg(&self.link.target.target)
            // `exec` makes sshd, not a login shell, its parent.
            .args(["exec", "sh", "-c", &quote(&hold)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        process::own_group(&mut command);
        let mut child = command.spawn().map_err(|e| format!("ssh: {e}"))?;
        lock(&self.link.running).push(child.id());
        let held = self.wait_forward(&mut child, port, token, stopped);
        lock(&self.link.running).retain(|pid| *pid != child.id());
        let keep = Arc::new(Mutex::new(child.stdin.take()));
        match held {
            Ok(()) => {
                heartbeat(keep.clone());
                let access = HubAccess {
                    port,
                    token: token.to_owned(),
                };
                Ok((child, keep, access))
            }
            Err(error) => {
                lock(&keep).take();
                process::end_group(&mut child, Duration::ZERO);
                Err(error)
            }
        }
    }

    /// ssh binds its forwards before it runs the command, and exits when one
    /// cannot bind: nothing is sent to the port before the command reports.
    fn wait_forward(
        &self,
        child: &mut Child,
        port: u16,
        token: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let (held, marker) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || {
                // Bounded, so a host that never ends a line can't fill the memory.
                let mut said = BufReader::new(stdout.take(MARKER_BYTES));
                let found = (&mut said)
                    .lines()
                    .any(|line| line.is_ok_and(|line| line == FORWARDS_HELD));
                if found {
                    let _ = held.send(Ok(()));
                } else if said.into_inner().limit() == 0 {
                    let _ = held.send(Err("The device host printed too much.".to_owned()));
                }
            });
        }
        let said = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let said = said.clone();
            std::thread::spawn(move || {
                let mut chunk = [0; 1024];
                while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                    let mut said = lock(&said);
                    if said.len() < 4096 {
                        said.push_str(&String::from_utf8_lossy(&chunk[..read]));
                    }
                }
            });
        }
        let why = |fallback: &str| {
            let said = lock(&said).trim().to_owned();
            if said.is_empty() {
                fallback.to_owned()
            } else {
                explain(&said, &self.link.target.target)
            }
        };
        let deadline = Instant::now() + FORWARD_TIMEOUT;
        let mut held = false;
        while Instant::now() < deadline && !stopped() {
            if let Ok(said) = marker.try_recv() {
                said?;
                held = true;
            }
            let answers = held
                && http::request(
                    port,
                    "GET",
                    "/readyz",
                    Some(token),
                    None,
                    Duration::from_secs(2),
                )
                .is_ok_and(|answer| answer.status == 200);
            // Once ssh is gone anyone may take the port, and would get the token.
            if !matches!(child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(50));
                return Err(why("SSH exited and released its forwarded port."));
            }
            if answers {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(why("The forwarded port did not answer."))
    }

    fn tools_now(&self) -> Arc<dyn Tools> {
        Arc::new(SshTools(self.link.clone()))
    }
}

/// A line now and then, until the tunnel's stdin is taken away.
fn heartbeat(keep: Keep) {
    std::thread::spawn(move || {
        let mut since = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let mut slot = lock(&keep);
            let Some(stdin) = slot.as_mut() else { return };
            if since.elapsed() >= HEARTBEAT {
                since = Instant::now();
                if stdin.write_all(b"\n").is_err() {
                    return;
                }
            }
        }
    });
}

/// A device id from the host that is safe wherever it goes.
fn plain_id(id: &str) -> bool {
    !id.starts_with('-')
        && !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
}

impl Remote for Ssh {
    fn label(&self) -> String {
        self.source.label.clone()
    }

    fn source(&self) -> Option<&DeviceSource> {
        Some(&self.source)
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
    }

    fn list(&self) -> Result<Listing, String> {
        self.connect()?;
        let mut listing = hub::list(&self.host()?)?;
        listing.devices.retain(|device| plain_id(&device.id));
        Ok(listing)
    }

    fn access(&self) -> Option<HubAccess> {
        let mut slot = lock(&self.conn);
        if slot.as_mut().is_some_and(|conn| !conn.alive()) {
            let gone = slot.take();
            drop(slot);
            if let Some(conn) = gone {
                conn.close();
            }
            lock(&self.state).status = Some(SourceStatus::Failed(
                "The connection to the device host ended.".into(),
            ));
            return None;
        }
        slot.as_ref().map(|conn| conn.access.clone())
    }

    fn tools(&self) -> Option<Arc<dyn Tools>> {
        Some(self.tools_now())
    }

    fn state(&self) -> SourceState {
        // Notices a tunnel that died.
        let _ = self.access();
        lock(&self.state).clone()
    }

    fn host(&self) -> Result<Host, String> {
        let access = self.access();
        let android = lock(&self.conn).as_ref().is_some_and(|conn| conn.android);
        let access = access
            .ok_or_else(|| format!("{} is not connected. Reconnect it.", self.source.label))?;
        Ok(Host {
            access,
            tools: self.tools_now(),
            android,
            emulators: android,
        })
    }

    fn open(
        &self,
        device: &Device,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Device, String> {
        let opened = hub::open(&self.host()?, device, cancel)?;
        if !plain_id(&opened.id) {
            return Err("The device host sent an unreadable answer.".into());
        }
        Ok(opened)
    }

    fn begin_stop(&self) -> Box<dyn FnOnce() + Send> {
        self.link.cancel();
        let conn = lock(&self.conn).take();
        lock(&self.state).status = None;
        Box::new(move || {
            if let Some(conn) = conn {
                conn.close();
            }
        })
    }
}

/// Helper paths start with this, which becomes the host's own folder.
const HOST_FOLDER: &str = "@perihelion-device/";

struct SshTools(Arc<Link>);

impl Tools for SshTools {
    fn run(
        &self,
        tool: Tool,
        args: &[&str],
        input: Option<&str>,
        deadline: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Output, String> {
        let program = match tool {
            Tool::Adb => "adb",
            Tool::Emulator => "emulator",
            Tool::Xcrun => "xcrun",
            Tool::Node => "node",
        };
        let words: Vec<String> = args.iter().map(|arg| word(arg)).collect();
        let script = format!("exec {program} {}", words.join(" "));
        let deadline = deadline + CONNECT_EXTRA;
        self.0.sh(&script, input, ANSWER_BYTES, deadline, cancelled)
    }

    fn helper(&self, _root: &Path, helper: Helper) -> Option<String> {
        let file = match helper {
            Helper::AxSettings => "simax/serve-sim-ax-settings",
            Helper::SimCli => "serve-sim.js",
        };
        Some(format!(
            "{HOST_FOLDER}tools/expo-device-hub@{DEVICE_HUB_VERSION}/node_modules/\
             expo-device-hub/vendor/serve-sim/dist/{file}"
        ))
    }

    fn screenshot(&self, platform: Platform, id: &str, path: &Path) -> Result<(), String> {
        let id = word(id);
        let script = match platform {
            Platform::Ios => format!(
                "f=$(mktemp) || exit 1; trap 'rm -f \"$f\"' 0; \
                 xcrun simctl io {id} screenshot --type=png \"$f\" >/dev/null && cat \"$f\""
            ),
            Platform::Android => format!("exec adb -s {id} exec-out screencap -p"),
        };
        let deadline = Duration::from_secs(30);
        let out = self
            .0
            .sh(&script, None, SCREENSHOT_BYTES, deadline, &|| false)?;
        if !out.status.success() {
            return Err("The device host could not take a screenshot.".into());
        }
        std::fs::write(path, out.stdout).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// `value` as one word of the host's shell.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// [`quote`], with a helper's path made absolute on the host.
fn word(value: &str) -> String {
    match value.strip_prefix(HOST_FOLDER) {
        Some(rest) => format!("\"$HOME/.perihelion/device/\"{}", quote(rest)),
        None => quote(value),
    }
}

/// What ssh's own failure means and what to do about it.
fn explain(stderr: &str, target: &str) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).collect();
    let line = |wanted: &dyn Fn(&str) -> bool| lines.iter().copied().find(|line| wanted(line));
    let trimmed = |line: &str| line.trim_end_matches('.').to_owned();
    if line(&|l| l.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")).is_some() {
        return format!(
            "SSH encountered a changed host key while connecting to {target} from this computer. \
             Connect once with ssh from there to identify the affected host. If the change is \
             expected, remove that host's old key with `ssh-keygen -R`, then verify and accept \
             its new key."
        );
    }
    if line(&|l| l == "Host key verification failed.").is_some() {
        return format!(
            "SSH encountered an untrusted host key while connecting to {target} from this \
             computer. Connect once with ssh from there to identify the host and verify its key \
             before accepting it."
        );
    }
    if let Some(found) = line(&|l| {
        l.contains(": Permission denied (")
            || l.contains("No supported authentication methods")
            || l.ends_with(": Too many authentication failures")
    }) {
        return format!(
            "SSH login failed while connecting to {target}: {}. SSH from this computer must log \
             in without a prompt.",
            trimmed(found)
        );
    }
    if let Some(found) = line(&|l| l.starts_with("ssh: Could not resolve hostname ")) {
        return format!(
            "Could not resolve the host name {target} from this computer: {}.",
            trimmed(found)
        );
    }
    if let Some(found) = line(&|l| l.starts_with("ssh: connect to host ")) {
        return format!(
            "Could not reach {target} from this computer: {}. Check that the host is on, its SSH \
             server is running, and the address and port are right.",
            trimmed(found)
        );
    }
    let why: String = stderr.trim().chars().take(500).collect();
    format!("SSH to {target} failed: {why}")
}
