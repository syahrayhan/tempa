//! Simulators, emulators and phones for the device panel. As T3 Code does,
//! Perihelion does not talk to them itself: it installs `expo-device-hub` at a
//! pinned version and runs it with Node as a child that listens on loopback
//! only. Everything here blocks: call from a background thread.

mod agent;
mod capture;
mod config;
mod host;
mod http;
mod hub;
mod list;
mod pool;
mod process;
mod run;
mod sources;
mod ssh;
mod toolchain;
mod tools;

#[cfg(test)]
mod tests;

use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub(crate) use agent::Request as DeviceRequest;
pub use agent::{DeviceContext, DeviceOutcome};
pub use capture::clear_screenshot_files;
pub use config::{DeviceSource, DeviceSourceKind};
pub use host::{AndroidSdk, Env, HostReport, MachineGateway};
pub(crate) use run::{Helper, Tool, Tools};
pub use sources::{LOCAL_SOURCE, PlatformAvailability, SourceListing, SourceState, SourceStatus};
pub use toolchain::{AGENT_DEVICE_VERSION, DEVICE_HUB_PACKAGE, DEVICE_HUB_VERSION, ToolVersions};
pub use tools::{
    ColorFilter, Decision, DeviceAction, DeviceDetail, DeviceEventLine, DeviceSettings, Fold,
    Orientation, Permission, ScreenFrame, TextSize, Toggle,
};

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_GRACE: Duration = Duration::from_secs(5);
/// Shorter: the app waits for it while it quits.
const QUIT_GRACE: Duration = Duration::from_secs(1);
const LIST_TIMEOUT: Duration = Duration::from_secs(40);
/// Longer than the hub's own waits, so its error arrives first.
const IOS_BOOT_TIMEOUT: Duration = Duration::from_secs(130);
const ANDROID_BOOT_TIMEOUT: Duration = Duration::from_secs(240);
const ANDROID_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(45);
const ANDROID_BOOT_COMPLETED_TIMEOUT: Duration = Duration::from_secs(120);
const ADB_TIMEOUT: Duration = Duration::from_secs(10);
const OFF: &str = "Devices were turned off.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Ios,
    Android,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Device {
    /// Simulator UDID, adb serial, or the name of a virtual device that is off.
    pub id: String,
    pub name: String,
    /// `iOS 27.0`, `Android 16.0`, ...
    pub version: String,
    pub platform: Platform,
    pub booted: bool,
    #[serde(default)]
    pub physical: bool,
    /// The source it is on, [`LOCAL_SOURCE`] for this computer. Never read from
    /// what a hub answers.
    #[serde(skip)]
    pub source: String,
}

impl Device {
    /// The same device: ids repeat between sources, as `emulator-5554` does.
    pub fn same(&self, other: &Device) -> bool {
        self.id == other.id && self.source == other.source
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub devices: Vec<Device>,
    /// Problems the hub or the tools reported while listing.
    pub warnings: Vec<String>,
    /// Sources other than this computer.
    pub sources: Vec<SourceListing>,
}

/// Where the running hub is. The token is kept in memory only.
#[derive(Clone, PartialEq, Eq)]
pub struct HubAccess {
    pub port: u16,
    pub token: String,
}

impl HubAccess {
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl std::fmt::Debug for HubAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubAccess")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

struct Hub {
    /// `None` for a hub Perihelion did not start.
    child: Option<Child>,
    access: HubAccess,
}

#[derive(Serialize, Deserialize)]
struct HubRecord {
    pid: u32,
    /// The Perihelion process that started it.
    owner: u32,
    entry: PathBuf,
}

/// The device helper of one data folder.
pub struct Devices {
    root: PathBuf,
    env: Arc<OnceLock<Env>>,
    hub: Mutex<Option<Hub>>,
    starting: Mutex<()>,
    /// The group of a child that is not the hub yet: npm, or a hub starting up.
    spawned: Mutex<Option<u32>>,
    /// Moves on each [`Devices::stop`], so a start under way gives up.
    stops: AtomicU64,
    /// The groups a [`Devices::begin_stop`] has not seen end yet.
    ending: Arc<Mutex<Vec<u32>>>,
    closed: Arc<AtomicBool>,
    page: Mutex<Option<u16>>,
    remotes: Mutex<Vec<(String, Arc<dyn sources::Remote>)>>,
    /// "Test connection" runs under way, by the id of the source tested.
    testing: Mutex<Vec<(String, Arc<ssh::Link>)>>,
    /// What agents hold of the devices.
    agents: agent::Agents,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Devices {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("devices"),
            env: Arc::default(),
            hub: Mutex::new(None),
            starting: Mutex::new(()),
            spawned: Mutex::new(None),
            stops: AtomicU64::new(0),
            ending: Arc::default(),
            closed: Arc::default(),
            page: Mutex::new(None),
            remotes: Mutex::default(),
            testing: Mutex::default(),
            agents: agent::Agents::default(),
        }
    }

    /// Looks tools up in `env` instead of the process environment.
    pub fn with_env(data_dir: &Path, env: Env) -> Self {
        let devices = Self::new(data_dir);
        devices.use_env(env);
        devices
    }

    /// [`Devices::with_env`] for the devices an engine already has, for tests.
    #[doc(hidden)]
    pub fn use_env(&self, env: Env) {
        let _ = self.env.set(env);
    }

    fn env(&self) -> &Env {
        self.env.get_or_init(Env::process)
    }

    /// What this computer has for each platform.
    pub fn report(&self) -> HostReport {
        host::report(self.env())
    }

    pub fn versions(&self) -> ToolVersions {
        toolchain::versions(&self.root, self.access().is_some())
    }

    /// Uses a hub that already listens on loopback, for tests.
    #[doc(hidden)]
    pub fn attach(&self, port: u16, token: &str) {
        *lock(&self.hub) = Some(Hub {
            child: None,
            access: HubAccess {
                port,
                token: token.to_owned(),
            },
        });
    }

    /// The running hub, `None` when it is stopped or has exited.
    pub fn access(&self) -> Option<HubAccess> {
        let mut slot = lock(&self.hub);
        let exited = slot
            .as_mut()
            .and_then(|hub| hub.child.as_mut())
            .is_some_and(|child| !matches!(child.try_wait(), Ok(None)));
        if exited && let Some(mut hub) = slot.take().and_then(|hub| hub.child) {
            process::end_group(&mut hub, Duration::ZERO);
        }
        slot.as_ref().map(|hub| hub.access.clone())
    }

    fn running(&self) -> Result<HubAccess, String> {
        self.access()
            .ok_or_else(|| "The device hub is not running.".to_owned())
    }

    /// Installs the hub if needed and starts it, unless it already runs. The
    /// caller asks the user first: this downloads and starts a program.
    pub fn start(&self, progress: &dyn Fn(&str)) -> Result<HubAccess, String> {
        let stops = self.stops.load(Ordering::SeqCst);
        let _one = lock(&self.starting);
        let stopped =
            || self.closed.load(Ordering::SeqCst) || self.stops.load(Ordering::SeqCst) != stops;
        if stopped() {
            return Err(OFF.into());
        }
        if let Some(access) = self.access() {
            return Ok(access);
        }
        let env = self.env();
        let sdk = host::android_sdk(env);
        let path = host::tool_path(env, &sdk);
        let node = toolchain::check_node(env.program("node"))?;
        if toolchain::installed_entry(&self.root).is_none() {
            progress("Installing device hub…");
        }
        let entry = toolchain::ensure(&self.root, env.program("npm"), &path, &|pid| {
            let mut spawned = lock(&self.spawned);
            if stopped() {
                process::signal_group(pid, "KILL");
            } else {
                *spawned = Some(pid);
            }
        });
        *lock(&self.spawned) = None;
        let entry = entry?;
        if stopped() {
            return Err(OFF.into());
        }
        progress("Starting device hub…");
        let (mut child, access) = self.spawn_hub(&node, &entry, &sdk, path, &stopped)?;
        let mut slot = lock(&self.hub);
        if stopped() {
            // Listed before it leaves `spawned`, so a quit meanwhile still ends
            // a hub that ignores TERM.
            lock(&self.ending).push(child.id());
            *lock(&self.spawned) = None;
            drop(slot);
            process::end_group(&mut child, STOP_GRACE);
            let _ = std::fs::remove_file(self.record_path(child.id()));
            lock(&self.ending).retain(|pid| *pid != child.id());
            return Err(OFF.into());
        }
        *lock(&self.spawned) = None;
        *slot = Some(Hub {
            child: Some(child),
            access: access.clone(),
        });
        drop(slot);
        toolchain::prune(&self.root);
        Ok(access)
    }

    /// Ends the hub and its helpers. Devices stay powered on.
    pub fn stop(&self) {
        self.begin_stop()();
    }

    /// Cancels at once what runs or starts now, without waiting, and returns
    /// the part that waits for it to end. A later [`Devices::start`] is not
    /// touched by it, so that part may run in the background.
    pub fn begin_stop(&self) -> impl FnOnce() + Send + use<> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        for (_, link) in lock(&self.testing).iter() {
            link.cancel();
        }
        let spawned = lock(&self.spawned).take();
        // Its own statement: `access` must not wait for the hub to end.
        let child = lock(&self.hub).take().and_then(|hub| hub.child);
        // Also the record of a hub that was still starting.
        let records: Vec<PathBuf> = child
            .as_ref()
            .map(Child::id)
            .into_iter()
            .chain(spawned)
            .map(|pid| self.record_path(pid))
            .collect();
        let hub = child.as_ref().map(Child::id);
        let ending = self.ending.clone();
        lock(&ending).extend(spawned.into_iter().chain(hub));
        let remotes: Vec<_> = self
            .remotes()
            .into_iter()
            .map(|(_, remote)| remote.begin_stop())
            .collect();
        move || {
            let remotes: Vec<_> = remotes.into_iter().map(std::thread::spawn).collect();
            if let Some(pid) = spawned {
                process::signal_group(pid, "KILL");
            }
            if let Some(mut child) = child {
                process::end_group(&mut child, STOP_GRACE);
            }
            for record in records {
                let _ = std::fs::remove_file(record);
            }
            lock(&ending).retain(|pid| Some(*pid) != spawned && Some(*pid) != hub);
            for remote in remotes {
                let _ = remote.join();
            }
        }
    }

    /// Ends everything because Perihelion quits, also what an earlier stop still
    /// waits for, within about [`QUIT_GRACE`]. Nothing starts after it.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.kill_agent_daemon();
        // Their own stop may not have run yet.
        for pid in lock(&self.ending).iter() {
            process::signal_group(*pid, "TERM");
        }
        let end = self.begin_stop();
        let remote = !self.remotes().is_empty();
        if !remote && lock(&self.ending).is_empty() {
            return;
        }
        let ended = std::thread::spawn(end);
        let deadline = Instant::now() + QUIT_GRACE;
        while !(lock(&self.ending).is_empty() && ended.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        for pid in lock(&self.ending).drain(..) {
            process::signal_group(pid, "KILL");
            let _ = std::fs::remove_file(self.record_path(pid));
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("hub")
    }

    /// One file per hub, so two running apps that share a data folder keep theirs apart.
    fn record_path(&self, hub: u32) -> PathBuf {
        self.state_dir()
            .join(format!("perihelion-hub-{}-{hub}.json", std::process::id()))
    }

    /// Ends the hubs a Perihelion that died left listening, also from when it was called Tempa.
    /// The process must still be the recorded script: the number may belong to someone else by
    /// now.
    fn reap_stale(&self) {
        let records: Vec<(PathBuf, HubRecord)> = std::fs::read_dir(self.state_dir())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        ["perihelion-hub", "tempa-hub"]
                            .iter()
                            .any(|start| name.starts_with(start))
                            && name.ends_with(".json")
                    })
            })
            .filter_map(|path| {
                let record = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
                Some((path, record))
            })
            .collect();
        if records.is_empty() {
            return;
        }
        let Some(running) = process::processes() else {
            return;
        };
        let command_of = |pid: u32| {
            let found = running.iter().find(|(other, _)| *other == pid);
            found.map(|(_, command)| command.as_str())
        };
        for (path, record) in records {
            if record.owner != std::process::id() && command_of(record.owner).is_some() {
                continue;
            }
            let entry = record.entry.to_string_lossy();
            if command_of(record.pid).is_some_and(|command| command.contains(&*entry)) {
                process::signal_group(record.pid, "TERM");
            }
            let _ = std::fs::remove_file(path);
        }
    }

    fn spawn_hub(
        &self,
        node: &Path,
        entry: &Path,
        sdk: &AndroidSdk,
        path: std::ffi::OsString,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Child, HubAccess), String> {
        let fail = |step: &str, e: &dyn std::fmt::Display| {
            format!("The device hub failed while {step}: {e}")
        };
        self.reap_stale();
        let state_dir = self.state_dir();
        // The hub writes its token here.
        private_dir(&state_dir).map_err(|e| fail("preparing its folder", &e))?;
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(|e| fail("reserving a port", &e))?
            .port();
        let mut command = Command::new(node);
        command
            .arg(entry)
            .args(["--port", &port.to_string(), "--host", "127.0.0.1"])
            .args(["--require-token", "--hide-sidebar", "--hide-boot-device"]);
        // Only a Mac can list Apple simulators.
        if !cfg!(target_os = "macos") {
            command.args(["--platform", "android"]);
        }
        command
            .current_dir(&state_dir)
            .env("PATH", path)
            .env("FORCE_COLOR", "0")
            .env("NO_COLOR", "1")
            .env("EXPO_DEVICE_HUB_STATE_DIR", &state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(root) = &sdk.root {
            command.env("ANDROID_HOME", root);
        }
        if let Some(args) = host::emulator_args(self.env(), sdk) {
            command.env("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS", args);
        }
        process::own_group(&mut command);
        // Held over the spawn: a stop either comes first and no hub starts, or
        // it finds the hub here.
        let mut child = {
            let mut spawned = lock(&self.spawned);
            if stopped() {
                return Err(OFF.into());
            }
            let child = command.spawn().map_err(|e| fail("starting", &e))?;
            *spawned = Some(child.id());
            let record = HubRecord {
                pid: child.id(),
                owner: std::process::id(),
                entry: entry.to_owned(),
            };
            if let Ok(json) = serde_json::to_vec(&record) {
                let _ = std::fs::write(self.record_path(child.id()), json);
            }
            child
        };
        // The hub prints its token in its startup link; nothing is logged.
        let (send, token) = mpsc::channel();
        watch_output(child.stdout.take(), send.clone());
        watch_output(child.stderr.take(), send);
        let ready = wait_ready(&mut child, port, &token);
        match ready {
            Ok(token) => Ok((child, HubAccess { port, token })),
            Err(e) => {
                *lock(&self.spawned) = None;
                process::end_group(&mut child, Duration::ZERO);
                let _ = std::fs::remove_file(self.record_path(child.id()));
                Err(e)
            }
        }
    }

    fn local_tools(&self) -> Arc<dyn Tools> {
        Arc::new(run::Local(self.env().clone()))
    }

    fn local_host(&self) -> Result<sources::Host, String> {
        let report = self.report();
        let android = report.android_problem.is_none();
        Ok(sources::Host {
            access: self.running()?,
            tools: self.local_tools(),
            android,
            emulators: android && report.sdk.emulator.is_some(),
        })
    }

    /// The devices of this computer. [`Devices::list_all`] adds the other sources.
    pub fn list(&self) -> Result<Listing, String> {
        hub::list(&self.local_host()?)
    }

    /// Boots the device if it is off and readies its stream. Gives the device
    /// as it runs now: an emulator trades its name for a serial.
    pub fn open(&self, device: &Device) -> Result<Device, String> {
        self.open_while(device, &|| false)
    }

    /// [`Devices::open`] that also gives up once `given_up` says so.
    fn open_while(
        &self,
        device: &Device,
        given_up: &(dyn Fn() -> bool + Sync),
    ) -> Result<Device, String> {
        let cancel = AtomicBool::new(false);
        // A turn-off must end the wait for an emulator.
        let stops = self.stops.load(Ordering::SeqCst);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    if self.stops.load(Ordering::SeqCst) != stops || given_up() {
                        cancel.store(true, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let opened = if device.source == LOCAL_SOURCE {
                self.local_host()
                    .and_then(|host| hub::open(&host, device, &cancel))
            } else {
                self.remote(&device.source)
                    .and_then(|remote| remote.open(device, &cancel))
            };
            done.store(true, Ordering::SeqCst);
            opened.map(|opened| Device {
                source: device.source.clone(),
                ..opened
            })
        })
    }

    /// Powers the device off.
    pub fn shutdown(&self, device: &Device) -> Result<(), String> {
        if device.source == LOCAL_SOURCE {
            let host = self.local_host()?;
            // Its agent sessions end first, while the device is still on for
            // agent-device to close its app: a failed close keeps its claim.
            self.release_agent_claims(&device.id);
            hub::shutdown(&host, device)
        } else {
            self.remote(&device.source)?.shutdown(device)
        }
    }

    /// Powers each device off on its own, so one that fails keeps no other on.
    pub fn shutdown_all(&self, devices: &[Device]) -> Result<(), String> {
        let failed: Vec<String> = std::thread::scope(|scope| {
            let running: Vec<_> = devices
                .iter()
                .map(|device| (device, scope.spawn(move || self.shutdown(device))))
                .collect();
            running
                .into_iter()
                .filter_map(|(device, ended)| {
                    let ended = ended
                        .join()
                        .unwrap_or_else(|_| Err("Stopping it failed.".into()));
                    Some(format!("{}: {}", device.name, ended.err()?))
                })
                .collect()
        });
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        }
    }

    /// Captures the screen to a PNG in `dir`. Works without the hub.
    pub fn screenshot(&self, device: &Device, dir: &Path) -> Result<PathBuf, String> {
        let tools = self.tools_of(&device.source)?;
        capture::screenshot(tools.as_ref(), device.platform, &device.id, dir)
    }

    /// Turns an Android device to portrait or landscape. An emulator turns for
    /// real by tilting its sensor; a phone by locking the rotation.
    pub fn rotate_android(&self, device: &Device, landscape: bool) -> Result<(), String> {
        let tools = self.tools_of(&device.source)?;
        let serial = device.id.as_str();
        let adb = |args: &[&str]| {
            run::text(
                tools.as_ref(),
                Tool::Adb,
                &[&["-s", serial][..], args].concat(),
                ADB_TIMEOUT,
            )
        };
        let size = adb(&["shell", "wm", "size"]).unwrap_or_default();
        // 0 portrait, 1 landscape, as Android counts from the natural side.
        let turns = match (landscape, is_landscape_native(&size)) {
            (false, false) => 0,
            (true, false) => 1,
            (false, true) => 3,
            (true, true) => 0,
        };
        if serial.starts_with("emulator-") {
            adb(&[
                "shell",
                "settings",
                "put",
                "system",
                "accelerometer_rotation",
                "1",
            ])?;
            adb(&["shell", "cmd", "window", "user-rotation", "free"])?;
            let gravity = ["0:9.81:0", "9.81:0:0", "0:-9.81:0", "-9.81:0:0"][turns];
            adb(&["emu", "sensor", "set", "acceleration", gravity])?;
        } else {
            let turns = turns.to_string();
            adb(&["shell", "cmd", "window", "user-rotation", "lock", &turns])?;
        }
        Ok(())
    }

    /// `adb pair`. The code goes in on stdin and is never logged.
    pub fn pair(&self, address: &str, code: &str) -> Result<String, String> {
        let address = check_address(address)?;
        let code = code.trim();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Enter the six digit pairing code.".into());
        }
        self.adb_network(
            &["pair", address],
            Some(&format!("{code}\n")),
            "Successfully paired",
        )
    }

    /// `adb connect`.
    pub fn connect(&self, address: &str) -> Result<String, String> {
        let address = check_address(address)?;
        self.adb_network(&["connect", address], None, "connected to")
    }

    /// adb exits 0 on many failures, so the text decides.
    fn adb_network(
        &self,
        args: &[&str],
        input: Option<&str>,
        done: &str,
    ) -> Result<String, String> {
        let sdk = host::android_sdk(self.env());
        let adb = sdk.adb.ok_or("adb was not found.")?;
        let mut command = Command::new(adb);
        command.args(args);
        let out = process::run(command, input, Duration::from_secs(30))?;
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let line = |wanted: &str| {
            text.lines().find(|line| line.contains(wanted)).map(|line| {
                line.rsplit("code: ")
                    .next()
                    .unwrap_or(line)
                    .trim()
                    .to_owned()
            })
        };
        if let Some(line) = line(done) {
            return Ok(line);
        }
        Err(text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("adb failed.")
            .to_owned())
    }

    /// The address of the video page, served from loopback.
    pub fn page_url(&self, page: &'static str) -> Result<String, String> {
        let mut slot = lock(&self.page);
        let port = match *slot {
            Some(port) => port,
            None => *slot.insert(http::serve_page(page)?),
        };
        Ok(format!("http://127.0.0.1:{port}/"))
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.close();
    }
}

/// `host:port`, and nothing adb could read as an option.
fn check_address(address: &str) -> Result<&str, String> {
    let address = address.trim();
    let valid = address
        .rsplit_once(':')
        .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
        && !address.starts_with('-')
        && address
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_:[]%".contains(c));
    valid
        .then_some(address)
        .ok_or_else(|| "Enter an address like 192.168.1.20:5555.".to_owned())
}

/// `wm size` prints the natural size; an override, printed last, wins.
fn is_landscape_native(wm_size: &str) -> bool {
    wm_size
        .lines()
        .rev()
        .find_map(|line| {
            let (width, height) = line.rsplit_once("size: ")?.1.trim().split_once('x')?;
            Some(width.parse::<u32>().ok()? > height.parse().ok()?)
        })
        .unwrap_or(false)
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Reads the hub's output to its end, sending on the token it prints.
fn watch_output(pipe: Option<impl Read + Send + 'static>, token: mpsc::Sender<String>) {
    let Some(pipe) = pipe else { return };
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = Vec::new();
        while reader
            .read_until(b'\n', &mut line)
            .is_ok_and(|read| read > 0)
        {
            if let Some(found) = find_token(&String::from_utf8_lossy(&line)) {
                let _ = token.send(found);
            }
            line.clear();
        }
    });
}

fn find_token(line: &str) -> Option<String> {
    let token: String = line
        .split_once("token=")?
        .1
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || "._~-".contains(*c))
        .collect();
    (!token.is_empty()).then_some(token)
}

fn wait_ready(
    child: &mut Child,
    port: u16,
    token: &mpsc::Receiver<String>,
) -> Result<String, String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("The device hub exited as it started ({status})."));
        }
        let answers = http::request(port, "GET", "/readyz", None, None, Duration::from_secs(2))
            .is_ok_and(|answer| answer.status == 200);
        if answers {
            break;
        }
        if Instant::now() >= deadline {
            return Err("The device hub did not answer in time.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    token
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| "The device hub did not print a session token.".to_owned())
}
