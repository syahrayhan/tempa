//! What the device tools of an agent do, and what the agent holds: one claim
//! per chat and device, each with its own `agent-device` session and launcher.
//! `agent-device` and its daemon are installed and started on first use, only
//! while "Agents can use devices" is on. Follows T3 Code's device toolkit and
//! `DeviceService`. Everything here blocks: call from a background thread.
//!
//! Agents reach the devices of this computer only. The daemon's token is kept
//! in a file only this user reads, never in an argument, a log or a chat.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use perihelion_core::ThreadId;
use serde_json::{Value, json};

use super::{Device, Devices, LOCAL_SOURCE, Platform, host, http, lock, process, toolchain};
use crate::engine::Engine;
use crate::sha256;

const LAUNCHER: &str = include_str!("agent_launcher.mjs");
const STALE: &str = "This agent-device command is out of date because Perihelion moved or updated \
                     its runtime. Call device_open again for a fresh one.";
const DAEMON_TIMEOUT: Duration = Duration::from_secs(60);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const RELEASE_TIMEOUT: Duration = Duration::from_secs(15);
/// A screenshot above this does not fit the answer to the agent.
const MAX_SHOT: u64 = 8 * 1024 * 1024;
/// How the tools name this computer.
const LOCAL_HOST: &str = "local";
const LOCAL_LABEL: &str = "This machine";
const STOPPED: &str = "The request was stopped before the device was ready.";
const TURNED_OFF: &str = "Agent device access was turned off while the device was opening.";
const OFF: &str = "Device support is off. Ask the user to turn on \"Use devices\" in Perihelion's \
                   Settings and finish the setup in the Device panel.";
const NO_ACCESS: &str = "Agent device access is off. Ask the user to turn on \"Agents can use \
                         devices\" in Perihelion's Settings, under Devices; it applies when the \
                         agent session next starts.";
const PLANNING: &str = "This chat is planning, so Perihelion did not open or close a device. Leave \
                        plan mode and ask again.";

/// agent-device 0.22.0's flags that take a value, so the launcher can find the
/// command past them.
const VALUE_FLAGS: &str = "--activity --all --android-device-allowlist --app --app-url \
    --appium-version --artifact --artifacts-dir --aws-app-arn --aws-device-arn \
    --aws-interaction-mode --aws-project-arn --aws-region -b --baseline --bearer-token \
    --bundle-url --button --capture-backend --config --count --crop-on --custom-network -d \
    --daemon-auth-token --daemon-base-url --daemon-server-mode --daemon-transport --delay-ms \
    --depth --device --device-baseline --device-mode --device-orientation --dsym --duration-ms -e \
    --env --form --fps --from --geo-location --header --hold-ms --host --image-tag --in-app \
    --include --interval-ms --ios-simulator-device-set --ios-xctest-derived-data-path \
    --ios-xctest-env-dir --ios-xctestrun-file --jitter-px --keyframes --kind --language \
    --launch-args --launch-console --launch-url --lease-backend --lease-id --level --listen-host \
    --locale --max-minutes --max-passes --max-steps --max-usd --metro-host --metro-kind \
    --metro-port --needs --network-profile --on-error --os --os-version --out --pattern \
    --pause-ms --pick --pixel-density --pixels --plan-digest --platform --pointer-count --port \
    --probe-timeout-ms --project-root --provider --provider-app --provider-appium-version \
    --provider-build --provider-custom-network --provider-device-orientation \
    --provider-device-type --provider-geo-location --provider-language --provider-locale \
    --provider-network-hosts --provider-network-profile --provider-os-version --provider-project \
    --provider-session --provider-session-name --provider-timezone --proxy-base-url \
    --public-base-url --public-origin --quality --reason --record-as --remote-config --reporter \
    --report-junit --retention-ms --retries --run-id --runtime-file -s --scale --scope \
    --screen-mask --search-path --serial --session --session-isolation --session-lock \
    --settle-quiet --shard-all --shard-split --startup-timeout-ms --state-dir --status-host \
    --steps --steps-file --surface --system --target --target-app --template --tenant --threshold \
    --timeout --timezone --ttl-ms --udid --until --vendor --wait";

/// What the app knows about the chat that asks.
#[derive(Default)]
pub struct DeviceContext {
    /// Devices the user or this agent has in Device tabs of the chat.
    pub open: Vec<Device>,
    /// Set once the user stops the turn or the agent's session ends.
    pub stopped: Arc<AtomicBool>,
}

/// The answer to a device tool, and what the app has to show for it.
#[derive(Debug, Default)]
pub struct DeviceOutcome {
    pub content: Vec<Value>,
    /// Opened for the chat: show it.
    pub opened: Option<Device>,
    /// Closed for the chat: close their tabs.
    pub closed: Vec<Device>,
}

/// A device tool with its arguments checked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    List {
        host: Option<String>,
    },
    Open {
        device: Option<String>,
        platform: Option<Platform>,
        host: Option<String>,
    },
    Screenshot {
        device: Option<String>,
        host: Option<String>,
    },
    Close {
        device: Option<String>,
        host: Option<String>,
        shutdown: bool,
    },
}

impl Request {
    pub(crate) fn parse(tool: &str, args: &Value) -> Result<Self, String> {
        let text = |key: &str, most: usize| match &args[key] {
            Value::Null => Ok(None),
            Value::String(value) if !value.trim().is_empty() && value.len() <= most => {
                Ok(Some(value.trim().to_owned()))
            }
            _ => Err(format!("{key} must be a text of 1 to {most} characters.")),
        };
        let device = || text("deviceId", 256);
        let host = text("hostId", 128)?;
        Ok(match tool {
            "device_list" => Self::List { host },
            "device_open" => Self::Open {
                device: device()?,
                platform: match &args["platform"] {
                    Value::Null => None,
                    value => Some(
                        serde_json::from_value(value.clone())
                            .map_err(|_| "platform must be \"ios\" or \"android\".")?,
                    ),
                },
                host,
            },
            "device_screenshot" => Self::Screenshot {
                device: device()?,
                host,
            },
            "device_close" => Self::Close {
                device: device()?,
                host,
                shutdown: match &args["shutdown"] {
                    Value::Null => false,
                    Value::Bool(on) => *on,
                    _ => return Err("shutdown must be true or false.".into()),
                },
            },
            _ => return Err(format!("unknown tool {tool}")),
        })
    }
}

#[derive(Clone)]
struct Claim {
    chat: ThreadId,
    device: Device,
    /// The id it was opened by: booting trades an AVD name for a serial.
    opened_as: String,
    session: String,
}

#[derive(Clone)]
struct Daemon {
    port: u16,
    token: String,
    pid: Option<u32>,
}

#[derive(Default)]
pub(super) struct Agents {
    claims: Mutex<Vec<Claim>>,
    /// One open or close at a time.
    lifecycle: Mutex<()>,
    daemon: Mutex<Option<Daemon>>,
    /// The npm that installs `agent-device` now.
    installing: Mutex<Option<u32>>,
    /// Moves when agents lose their devices, so an open under way gives up.
    ends: AtomicU64,
}

/// Whether `id` names `device`: by its id, or a running emulator by its AVD.
fn names(device: &Device, opened_as: &str, id: &str) -> bool {
    device.id == id
        || opened_as == id
        || (device.platform == Platform::Android && !device.physical && device.name == id)
}

fn session_name(chat: &ThreadId, device: &str) -> String {
    let key = json!([chat.to_string(), LOCAL_HOST, device]).to_string();
    let mut hex = sha256::hex(key.as_bytes());
    hex.truncate(24);
    format!("perihelion-{hex}")
}

fn summary(device: &Device) -> Value {
    json!({
        "hostId": LOCAL_HOST,
        "id": device.id,
        "platform": device.platform,
        "name": device.name,
        "version": device.version,
        "booted": device.booted,
        "physical": device.physical,
    })
}

/// One word of a POSIX shell.
fn shell_word(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:-".contains(c));
    match plain {
        true => value.to_owned(),
        false => format!("'{}'", value.replace('\'', "'\"'\"'")),
    }
}

/// What `device_open` tells the agent about the command it returns.
fn quick_start(device: &Device, command: &str) -> String {
    let executable = shell_word(command);
    let run = |args: &str| format!("{executable} {args}");
    let ios = device.platform == Platform::Ios;
    [
        format!(
            "The user is watching {} ({}) in the Device panel.",
            device.name, device.version
        ),
        format!(
            "Drive it with {executable}. It is bound to this device and session, so it needs no \
             --platform, --udid, --serial, --config or --session flags. Use this exact path; login \
             shells may reset PATH."
        ),
        "Every app launch, deep link, tap, text entry, alert, setting, screenshot and recording \
         on this device goes through it. Run open <bundle-or-package-id> (apps lists them) before \
         snapshots, CLI screenshots or input; it starts the session they need. Use \
         device_screenshot just to look."
            .to_owned(),
        format!(
            "  {}  # restarts the app; Expo dev clients connect to their Metro, --metro-port \
             <port> picks it",
            run("open <bundle-or-package-id> --relaunch")
        ),
        format!("  {}", run("open <bundle-or-package-id> <deep-link-url>")),
        format!("  {}  # accessibility tree with @eN refs", run("snapshot -i")),
        format!("  {}", run("press \"@e3\" --settle")),
        format!("  {}", run("fill \"@e5\" \"text\" --settle")),
        format!("  {}", run("alert accept")),
        format!(
            "  {}  # also text-size, permission grant <name>",
            run("settings appearance dark")
        ),
        format!(
            "  {}  # {}or call device_screenshot to look",
            run("screenshot /tmp/shot.png"),
            match ios {
                true =>
                    "iOS saves 1x points; add --pixel-density <n> (3 on most iPhones) for device \
                     resolution, ",
                false => "",
            }
        ),
        format!("  {}  # then record stop", run("record start --scope device /tmp/run.mp4")),
        format!("  {}", run("install <app> <path-to-.app-or-.apk>")),
        format!(
            "Prefer snapshot refs over coordinates. Run {executable} help <command> for flags and \
             {executable} help workflow for guides."
        ),
        "Do not use simctl, idb, adb or ssh for those actions. They stay fine for builds, installs, \
         code sync, Metro, port forwards, logs, test runners and what this command cannot do; come \
         back to it for every UI action and screenshot so the user can watch."
            .to_owned(),
        "Each device_open returns its own command; opening another device does not retarget this \
         one."
            .to_owned(),
        "The command is removed when the device closes or Perihelion restarts. If it is missing, \
         call device_open again."
            .to_owned(),
        match ios {
            true => "First use builds an XCTest runner and can take a couple of minutes; later \
                     commands are fast.",
            false => "The Android snapshot helper installs itself on first use.",
        }
        .to_owned(),
    ]
    .join("\n")
}

/// Width and height from a PNG's header, zeros when it is not one.
fn png_size(png: &[u8]) -> (u32, u32) {
    let at = |offset: usize| {
        png.get(offset..offset + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
    };
    match (png.starts_with(b"\x89PNG\r\n\x1a\n"), at(16), at(20)) {
        (true, Some(width), Some(height)) => (width, height),
        _ => (0, 0),
    }
}

/// Writes `content` so that only this user can read it, all at once.
fn write_private(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write as _;
    let temporary = path.with_extension("new");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(&temporary)?.write_all(content)?;
    std::fs::rename(temporary, path)
}

impl Devices {
    /// Where the daemon keeps its state.
    fn daemon_dir(&self) -> PathBuf {
        self.root.join("agent-device")
    }

    /// The config and the launchers handed to agents.
    fn agent_dir(&self) -> PathBuf {
        self.root.join("agent")
    }

    fn daemon_file(&self) -> Option<(Daemon, Option<String>)> {
        let text = std::fs::read(self.daemon_dir().join("daemon.json")).ok()?;
        let file: Value = serde_json::from_slice(&text).ok()?;
        let daemon = Daemon {
            port: u16::try_from(file["httpPort"].as_u64()?).ok()?,
            token: file["token"].as_str()?.to_owned(),
            pid: file["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()),
        };
        Some((daemon, file["version"].as_str().map(str::to_owned)))
    }

    /// The running daemon, installing and starting it first if needed.
    fn agent_daemon(
        &self,
        node: &Path,
        entry: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Daemon, String> {
        let healthy = |port: u16| {
            http::request(port, "GET", "/health", None, None, HEALTH_TIMEOUT)
                .is_ok_and(|answer| answer.status == 200)
        };
        let mut slot = lock(&self.agents.daemon);
        if let Some(daemon) = slot.as_ref().filter(|daemon| healthy(daemon.port)) {
            return Ok(daemon.clone());
        }
        let dir = self.daemon_dir();
        super::private_dir(&dir)
            .map_err(|e| format!("agent-device's folder could not be made: {e}"))?;
        if let Some((daemon, version)) = self.daemon_file() {
            let alive = healthy(daemon.port);
            if alive && version.is_none_or(|v| v == toolchain::AGENT_DEVICE_VERSION) {
                *slot = Some(daemon.clone());
                return Ok(daemon);
            }
            // A live daemon of another pin is retired by the pinned CLI below.
            if !alive {
                let _ = std::fs::remove_file(dir.join("daemon.json"));
            }
        }
        let env = self.env();
        let mut command = Command::new(node);
        // There is no `daemon start`; `devices` is the cheapest command that starts one.
        command
            .arg(entry)
            .args(["devices", "--json"])
            .current_dir(&dir)
            .env("PATH", host::tool_path(env, &host::android_sdk(env)))
            .env("AGENT_DEVICE_STATE_DIR", &dir)
            .env("AGENT_DEVICE_DAEMON_SERVER_MODE", "http")
            // Perihelion ends it, not an idle timer.
            .env("AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS", "0")
            .env("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1")
            .env("FORCE_COLOR", "0")
            .env("NO_COLOR", "1");
        for name in [
            "AGENT_DEVICE_CONFIG",
            "AGENT_DEVICE_SESSION",
            "AGENT_DEVICE_DAEMON_BASE_URL",
            "AGENT_DEVICE_DAEMON_AUTH_TOKEN",
        ] {
            command.env_remove(name);
        }
        let ran = process::run_while(command, None, DAEMON_TIMEOUT, cancelled);
        match self.daemon_file() {
            Some((daemon, _)) if !cancelled() && healthy(daemon.port) => {
                *slot = Some(daemon.clone());
                Ok(daemon)
            }
            left => {
                // It runs detached: ending the program's group did not reach it.
                self.end_daemons(left.and_then(|(daemon, _)| daemon.pid));
                Err(match ran {
                    Err(error) => format!("agent-device could not start: {error}"),
                    Ok(out) => format!("agent-device could not start ({}).", out.status),
                })
            }
        }
    }

    /// Node and the installed `agent-device`, installing it on first use.
    fn agent_cli(&self, cancelled: &dyn Fn() -> bool) -> Result<(PathBuf, PathBuf), String> {
        let env = self.env();
        let node = toolchain::check_node(env.program("node"))?;
        let path = host::tool_path(env, &host::android_sdk(env));
        let entry = toolchain::ensure_agent_device(
            &self.root,
            env.program("npm"),
            &path,
            // Quitting ends it by its number: no thread is left to watch then.
            &|pid| *lock(&self.agents.installing) = Some(pid),
            cancelled,
        );
        *lock(&self.agents.installing) = None;
        Ok((node, entry?))
    }

    /// Writes the launcher bound to `session` and returns the path agents run.
    fn write_launcher(
        &self,
        session: &str,
        node: &Path,
        entry: &Path,
        device: &Device,
        daemon: &Daemon,
    ) -> Result<String, String> {
        let failed = |e: std::io::Error| format!("The agent-device command could not be made: {e}");
        let dir = self.agent_dir();
        let target = dir.join("targets").join(session);
        for dir in [&dir, &dir.join("targets"), &target] {
            super::private_dir(dir).map_err(failed)?;
        }
        let config = dir.join("host.json");
        let endpoint = json!({
            "daemonBaseUrl": format!("http://127.0.0.1:{}", daemon.port),
            "daemonAuthToken": daemon.token,
            "stateDir": self.daemon_dir(),
        });
        write_private(&config, endpoint.to_string().as_bytes(), 0o600).map_err(failed)?;
        let platform = match device.platform {
            Platform::Ios => ["--platform", "ios", "--udid"],
            Platform::Android => ["--platform", "android", "--serial"],
        };
        let mut bound: Vec<&str> = platform.to_vec();
        let config = config.to_string_lossy();
        bound.extend([
            device.id.as_str(),
            "--config",
            &config,
            "--session",
            session,
        ]);
        let options = json!({
            "entry": entry,
            "bound": bound,
            "valueFlags": VALUE_FLAGS.split_whitespace().collect::<Vec<_>>(),
            "staleRuntime": STALE,
            "node": node,
        });
        let launcher = target.join("agent-device-launcher.mjs");
        let source = LAUNCHER.replacen("__options__", &options.to_string(), 1);
        write_private(&launcher, source.as_bytes(), 0o600).map_err(failed)?;
        let quoted = |path: &Path| shell_word(&path.to_string_lossy());
        let script = format!(
            "#!/bin/sh\n[ -x {node} ] || {{ echo {stale} >&2; exit 1; }}\nexec {node} {launcher} \"$@\"\n",
            node = quoted(node),
            stale = shell_word(STALE),
            launcher = quoted(&launcher),
        );
        let command = target.join("agent-device");
        write_private(&command, script.as_bytes(), 0o700).map_err(failed)?;
        Ok(command.to_string_lossy().into_owned())
    }

    /// Ends the session of `claim` on the daemon and removes its launcher.
    fn release(&self, claim: &Claim) {
        let _ = std::fs::remove_dir_all(self.agent_dir().join("targets").join(&claim.session));
        let Some(daemon) = lock(&self.agents.daemon).clone() else {
            return;
        };
        let body = json!({
            "jsonrpc": "2.0",
            "id": claim.session,
            "method": "agent_device.command",
            "params": {"command": "close", "session": claim.session, "positionals": [], "flags": {}},
        });
        let answer = http::request(
            daemon.port,
            "POST",
            "/rpc",
            Some(&daemon.token),
            Some(&body.to_string()),
            RELEASE_TIMEOUT,
        );
        // A session that is already gone answers 404.
        if !answer.is_ok_and(|a| (200..300).contains(&a.status) || a.status == 404) {
            log::warn!("agent-device did not release a device session");
        }
    }

    /// Takes the claims `gone` picks off the list, to be released.
    fn take_claims(&self, gone: impl Fn(&Claim) -> bool) -> Vec<Claim> {
        let mut claims = lock(&self.agents.claims);
        let (taken, kept) = std::mem::take(&mut *claims)
            .into_iter()
            .partition(|claim| gone(claim));
        *claims = kept;
        taken
    }

    /// Releases what `chat`'s agent holds of `device`, as when its tab closes.
    pub fn release_agent_device(&self, chat: &ThreadId, device: &Device) {
        let taken = self.take_claims(|claim| {
            claim.chat == *chat
                && claim.device.source == device.source
                && names(&claim.device, &claim.opened_as, &device.id)
        });
        taken.iter().for_each(|claim| self.release(claim));
    }

    /// Releases every chat's claim on the device `id`, which was turned off.
    pub(super) fn release_agent_claims(&self, id: &str) {
        let taken = self.take_claims(|claim| claim.device.id == id);
        taken.iter().for_each(|claim| self.release(claim));
    }

    /// Releases what the agents of chats that are gone hold.
    pub fn release_agent_chats(&self, gone: impl Fn(&ThreadId) -> bool) {
        let taken = self.take_claims(|claim| gone(&claim.chat));
        taken.iter().for_each(|claim| self.release(claim));
    }

    /// Ends everything agents hold and the daemon, as when they lose the access.
    pub fn end_agents(&self) {
        self.agents.ends.fetch_add(1, Ordering::SeqCst);
        if let Some(pid) = lock(&self.agents.installing).take() {
            process::signal_group(pid, "KILL");
        }
        let _one = lock(&self.agents.lifecycle);
        let taken = self.take_claims(|_| true);
        taken.iter().for_each(|claim| self.release(claim));
        self.kill_agent_daemon();
    }

    /// Ends the daemon without waiting, and removes the files with its token.
    pub(super) fn kill_agent_daemon(&self) {
        self.agents.ends.fetch_add(1, Ordering::SeqCst);
        if let Some(pid) = lock(&self.agents.installing).take() {
            process::signal_group(pid, "KILL");
        }
        lock(&self.agents.claims).clear();
        let _ = std::fs::remove_dir_all(self.agent_dir());
        // One an earlier run left behind is known by its file only.
        let daemon = lock(&self.agents.daemon)
            .take()
            .or_else(|| self.daemon_file().map(|(daemon, _)| daemon));
        self.end_daemons(daemon.and_then(|daemon| daemon.pid));
    }

    /// Ends the daemons of this data folder: the one with `pid`, and any that
    /// works in its state folder, as one that has not registered yet does. The
    /// command must be of the `agent-device` installed here, so the user's own
    /// is never ended.
    fn end_daemons(&self, pid: Option<u32>) {
        // No folder: nothing of ours was ever started.
        let Ok(state) = self.daemon_dir().canonicalize() else {
            return;
        };
        // Node names its script by the real path.
        let ours = [Some(self.root.clone()), self.root.canonicalize().ok()]
            .map(|root| root.map(|root| root.join("tools/agent-device")));
        let mut ended = false;
        for (other, command) in process::processes().unwrap_or_default() {
            let installed_here = ours
                .iter()
                .flatten()
                .any(|ours| command.contains(&*ours.to_string_lossy()));
            // The number in `daemon.json` may be someone else's by now.
            if installed_here
                && (Some(other) == pid || process::cwd(other).as_ref() == Some(&state))
            {
                process::signal(other, "TERM");
                ended = true;
            }
        }
        if ended {
            let _ = std::fs::remove_file(state.join("daemon.json"));
        }
    }

    /// The devices of this computer, starting the hub.
    fn agent_listing(&self) -> Result<Vec<Device>, String> {
        self.start(&|_| {})?;
        Ok(self.list()?.devices)
    }

    /// Refuses the sources agents cannot use; `Ok` for this computer.
    fn local_only(&self, host: Option<&str>) -> Result<(), String> {
        let Some(host) = host else { return Ok(()) };
        if host == LOCAL_HOST || host.eq_ignore_ascii_case(LOCAL_LABEL) {
            return Ok(());
        }
        let sources = self.sources();
        match sources
            .iter()
            .find(|source| source.id == host || source.label.eq_ignore_ascii_case(host))
        {
            Some(source) => Err(not_local(&source.label, source.pooled)),
            None => Err(format!(
                "No device host {}. Known hosts: {LOCAL_LABEL} ({LOCAL_HOST}).",
                host.chars().take(128).collect::<String>()
            )),
        }
    }

    fn agent_list(&self, chat: &ThreadId, open: &[Device]) -> Result<DeviceOutcome, String> {
        let devices = self.agent_listing()?;
        let report = self.report();
        let platforms = [
            (Platform::Ios, &report.ios_problem),
            (Platform::Android, &report.android_problem),
        ]
        .map(|(platform, problem)| match problem {
            Some(reason) => json!({"platform": platform, "available": false, "reason": reason}),
            None => json!({"platform": platform, "available": true}),
        });
        let mut hosts = vec![json!({
            "id": LOCAL_HOST, "label": LOCAL_LABEL, "kind": "local", "platforms": platforms,
        })];
        let mut statuses = json!({LOCAL_HOST: {"status": "ready"}});
        for source in self.sources() {
            let kind = if source.pooled { "simlock" } else { "ssh" };
            statuses[&source.id] = json!({
                "status": "disabled", "detail": not_local(&source.label, source.pooled),
            });
            hosts.push(json!({"id": source.id, "label": source.label, "kind": kind}));
        }
        let mut held: Vec<String> = lock(&self.agents.claims)
            .iter()
            .filter(|claim| claim.chat == *chat)
            .map(|claim| claim.device.id.clone())
            .collect();
        for device in open.iter().filter(|d| d.source == LOCAL_SOURCE) {
            if !held.contains(&device.id) {
                held.push(device.id.clone());
            }
        }
        let held: Vec<Value> = held
            .into_iter()
            .map(|id| json!({"hostId": LOCAL_HOST, "deviceId": id}))
            .collect();
        Ok(answer(json!({
            "hostStatuses": statuses,
            "hosts": hosts,
            "devices": devices.iter().map(summary).collect::<Vec<_>>(),
            "open": held,
        })))
    }

    /// What `chat` has open under `id`, or last: of this computer when one is.
    fn held(&self, chat: &ThreadId, open: &[Device], id: Option<&str>) -> Vec<(Device, String)> {
        let mut held: Vec<(Device, String)> = open
            .iter()
            .map(|device| (device.clone(), device.id.clone()))
            .collect();
        // Claims come last: the newest is what the agent opened last.
        for claim in lock(&self.agents.claims).iter() {
            if claim.chat == *chat {
                held.retain(|(device, _)| !device.same(&claim.device));
                held.push((claim.device.clone(), claim.opened_as.clone()));
            }
        }
        held.retain(|(device, opened_as)| id.is_none_or(|id| names(device, opened_as, id)));
        if held.iter().any(|(device, _)| device.source == LOCAL_SOURCE) {
            held.retain(|(device, _)| device.source == LOCAL_SOURCE);
        }
        held
    }

    fn agent_screenshot(
        &self,
        chat: &ThreadId,
        open: &[Device],
        id: Option<&str>,
    ) -> Result<DeviceOutcome, String> {
        let Some((device, _)) = self.held(chat, open, id).pop() else {
            return Err(match id {
                None => "No device is open in this chat. Call device_open first.".into(),
                Some(id) => {
                    format!("Device {id} is not open in this chat. Call device_open first.")
                }
            });
        };
        if device.source != LOCAL_SOURCE {
            self.local_only(Some(&device.source))?;
        }
        let path = self.screenshot(&device, &self.root.join("agent-shots"))?;
        let bytes = std::fs::metadata(&path)
            .map_err(|e| e.to_string())
            .and_then(|file| match file.len() <= MAX_SHOT {
                true => std::fs::read(&path).map_err(|e| e.to_string()),
                false => Err("The screenshot is too large to send.".into()),
            });
        let _ = std::fs::remove_file(&path);
        let bytes = bytes?;
        let (width, height) = png_size(&bytes);
        let mut out = answer(json!({
            "device": summary(&device),
            "screenshot": {"mimeType": "image/png", "width": width, "height": height},
        }));
        out.content.push(json!({
            "type": "image", "data": crate::voice::base64_encode(&bytes), "mimeType": "image/png",
        }));
        Ok(out)
    }

    fn agent_open(
        &self,
        engine: &Engine,
        chat: &ThreadId,
        context: &DeviceContext,
        id: Option<&str>,
        platform: Option<Platform>,
    ) -> Result<DeviceOutcome, String> {
        let ends = self.agents.ends.load(Ordering::SeqCst);
        let cancelled = || {
            context.stopped.load(Ordering::SeqCst)
                || self.agents.ends.load(Ordering::SeqCst) != ends
        };
        let listed = self.agent_listing()?;
        let target = pick(&listed, id, platform)?;
        // Before anything boots: agent-device and its daemon must be there.
        let (node, entry) = self.agent_cli(&cancelled)?;
        let daemon = self.agent_daemon(&node, &entry, &cancelled)?;
        let given_up = || match context.stopped.load(Ordering::SeqCst) {
            true => Err(STOPPED),
            false if cancelled() => Err(TURNED_OFF),
            false => Ok(()),
        };
        given_up()?;
        let opened = self.open_while(&target, &cancelled)?;
        let _one = lock(&self.agents.lifecycle);
        given_up()?;
        // agent-device refuses a device another session holds: the claims of
        // chats that no longer run are let go.
        let mut holders = Vec::new();
        // Which chats run is asked here, under the lock: a turn may have
        // started while the device installed and booted.
        let idle = self.take_claims(|claim| {
            claim.chat != *chat && claim.device.id == opened.id && !engine.turn_running(&claim.chat)
        });
        idle.iter().for_each(|claim| self.release(claim));
        for claim in lock(&self.agents.claims).iter() {
            if claim.chat != *chat && claim.device.id == opened.id {
                let title = engine.store().get_thread(&claim.chat).ok().flatten();
                holders.push(match title {
                    Some(thread) => format!(
                        "'{}' ({})",
                        thread.title.chars().take(64).collect::<String>(),
                        claim.chat
                    ),
                    None => claim.chat.to_string(),
                });
            }
        }
        let session = session_name(chat, &opened.id);
        let command = self.write_launcher(&session, &node, &entry, &opened, &daemon)?;
        let mut claims = lock(&self.agents.claims);
        claims.retain(|claim| claim.chat != *chat || claim.device.id != opened.id);
        claims.push(Claim {
            chat: chat.clone(),
            device: opened.clone(),
            opened_as: target.id.clone(),
            session: session.clone(),
        });
        drop(claims);
        let mut start = Vec::new();
        if !holders.is_empty() {
            let (chats, have, them) = match holders.len() {
                1 => ("Chat", "has", "that chat"),
                _ => ("Chats", "have", "those chats"),
            };
            start.push(format!(
                "{chats} {} also {have} this device open and may be driving it. If a command fails \
                 with DEVICE_IN_USE, open another device from device_list or wait for {them}.",
                holders.join(", ")
            ));
        }
        start.push(quick_start(&opened, &command));
        let mut out = answer(json!({
            "device": summary(&opened),
            "agentDevice": {"command": command, "targetArgs": [], "session": session},
            "quickStart": start.join("\n"),
        }));
        out.opened = Some(opened);
        Ok(out)
    }

    fn agent_close(
        &self,
        chat: &ThreadId,
        open: &[Device],
        id: Option<&str>,
        shutdown: bool,
    ) -> Result<DeviceOutcome, String> {
        let _one = lock(&self.agents.lifecycle);
        let mut closing = self.held(chat, open, id);
        if id.is_some()
            && let Some((device, _)) = closing.iter().find(|(d, _)| d.source != LOCAL_SOURCE)
        {
            self.local_only(Some(&device.source))?;
        }
        closing.retain(|(device, _)| device.source == LOCAL_SOURCE);
        let taken = self.take_claims(|claim| {
            closing.iter().any(|(device, _)| {
                claim.device.id == device.id && (claim.chat == *chat || shutdown)
            })
        });
        taken.iter().for_each(|claim| self.release(claim));
        let closed: Vec<Device> = closing.into_iter().map(|(device, _)| device).collect();
        if shutdown {
            // A phone is not turned off.
            let off: Vec<Device> = closed.iter().filter(|d| !d.physical).cloned().collect();
            self.shutdown_all(&off)?;
        }
        let mut out = answer(json!({}));
        out.closed = closed;
        Ok(out)
    }
}

fn answer(value: Value) -> DeviceOutcome {
    DeviceOutcome {
        content: vec![json!({"type": "text", "text": value.to_string()})],
        ..DeviceOutcome::default()
    }
}

fn not_local(label: &str, pooled: bool) -> String {
    let kind = match pooled {
        true => "a device pool",
        false => "a machine over SSH",
    };
    format!(
        "Perihelion's agents can only use devices of this machine for now. \"{label}\" is {kind}: \
         ask the user to drive it in the Device panel."
    )
}

/// The device `id` names, else the booted one of `platform`, else the first.
fn pick(
    devices: &[Device],
    id: Option<&str>,
    platform: Option<Platform>,
) -> Result<Device, String> {
    if let Some(id) = id {
        let exact = devices.iter().find(|device| device.id == id);
        let running = || {
            devices
                .iter()
                .find(|device| device.booted && names(device, "", id))
        };
        return exact.or_else(running).cloned().ok_or_else(|| {
            format!("No device {id} on {LOCAL_LABEL}. Call device_list for current ids.")
        });
    }
    let candidates: Vec<&Device> = devices
        .iter()
        .filter(|device| platform.is_none_or(|wanted| device.platform == wanted))
        .collect();
    let Some(first) = candidates.first() else {
        return Err("No simulators or emulators were found. Call device_list to see why.".into());
    };
    if candidates.iter().any(|d| d.platform != first.platform) {
        return Err(
            "Both iOS and Android devices are available; pass platform or deviceId.".into(),
        );
    }
    let booted = candidates.iter().find(|device| device.booted);
    Ok((*booted.unwrap_or(first)).clone())
}

impl Engine {
    fn turn_running(&self, chat: &ThreadId) -> bool {
        lock(&self.inner.turns).contains(chat)
    }

    /// Releases what the agents of chats that are removed hold; off this thread,
    /// as the daemon may take a moment.
    pub(crate) fn release_devices_of(&self, gone: Vec<ThreadId>) {
        let devices = self.devices();
        std::thread::spawn(move || devices.release_agent_chats(|chat| gone.contains(chat)));
    }

    /// Whether agents may use devices now: devices are on and set up, and the
    /// switch for agents is on.
    pub fn agent_device_access(&self) -> bool {
        self.settings()
            .is_ok_and(|s| s.use_devices && s.devices_set_up && s.agent_device_access)
    }

    /// Runs one device tool for the agent of `chat`. Blocks, for minutes when a
    /// tool is installed or a device boots.
    pub fn device_request(
        &self,
        chat: &ThreadId,
        tool: &str,
        args: &Value,
        context: &DeviceContext,
    ) -> Result<DeviceOutcome, String> {
        let request = Request::parse(tool, args)?;
        let settings = self.settings().map_err(|e| e.to_string())?;
        if !settings.use_devices || !settings.devices_set_up {
            return Err(OFF.into());
        }
        if !settings.agent_device_access {
            return Err(NO_ACCESS.into());
        }
        let changes = matches!(request, Request::Open { .. } | Request::Close { .. });
        if changes && self.forge_write_refusal(Some(chat)).is_some() {
            return Err(PLANNING.into());
        }
        let devices = self.devices();
        match request {
            Request::List { host } => {
                devices.local_only(host.as_deref())?;
                devices.agent_list(chat, &context.open)
            }
            Request::Open {
                device,
                platform,
                host,
            } => {
                devices.local_only(host.as_deref())?;
                devices.agent_open(self, chat, context, device.as_deref(), platform)
            }
            Request::Screenshot { device, host } => {
                devices.local_only(host.as_deref())?;
                devices.agent_screenshot(chat, &context.open, device.as_deref())
            }
            Request::Close {
                device,
                host,
                shutdown,
            } => {
                devices.local_only(host.as_deref())?;
                devices.agent_close(chat, &context.open, device.as_deref(), shutdown)
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
