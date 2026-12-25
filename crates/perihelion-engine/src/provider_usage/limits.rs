//! Limits of Claude, Antigravity and OpenCode, each by the route T3 Code uses:
//! `claudeUsageLimits.ts`, `antigravityUsageLimits.ts` and OpenCode's
//! `usageLimits.ts` (MIT). Only reached once the user allowed usage access.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{ProviderUsage, UNAVAILABLE, UsageAmount, UsageWindow};

const SESSION_MINUTES: u64 = 5 * 60;
const WEEK_MINUTES: u64 = 7 * 24 * 60;
const MAX_OUTPUT_BYTES: u64 = 512 * 1024;

const AGY_SIGN_IN: ProviderUsage = ProviderUsage::Unavailable {
    reason: "Sign in with Google to see Antigravity limits.",
};
const AGY_UPDATE: ProviderUsage = ProviderUsage::Unavailable {
    reason: "Update Antigravity to 1.5.22 or newer to see limits.",
};
const AGY_FAILED: ProviderUsage = ProviderUsage::Unavailable {
    reason: "Could not read Antigravity limits. Refresh provider status to retry.",
};

fn window(label: impl Into<String>, used: f64, minutes: Option<u64>) -> UsageWindow {
    UsageWindow {
        label: label.into(),
        amount: UsageAmount::UsedPercent(used.clamp(0., 100.)),
        window_minutes: minutes,
        resets_at: None,
    }
}

/// An ISO time in Unix seconds. The epoch means the window has not started.
fn seconds(value: &Value) -> Option<i64> {
    let time: jiff::Timestamp = value.as_str()?.parse().ok()?;
    Some(time.as_second()).filter(|s| *s > 0)
}

fn reported(source: &'static str, windows: Vec<UsageWindow>) -> ProviderUsage {
    if windows.is_empty() {
        UNAVAILABLE
    } else {
        ProviderUsage::Reported {
            source,
            windows,
            credits: None,
        }
    }
}

/// The answer to Claude Code's `get_usage` control request.
pub(crate) fn parse_claude(response: &Value) -> ProviderUsage {
    if response["rate_limits_available"] == false {
        return ProviderUsage::Unsupported;
    }
    let limits = &response["rate_limits"];
    let mut windows = Vec::new();
    let mut add = |label: &str, minutes, data: &Value| {
        if let Some(used) = data["utilization"].as_f64() {
            windows.push(UsageWindow {
                resets_at: seconds(&data["resets_at"]),
                ..window(label, used, minutes)
            });
        }
    };
    add("Session", Some(SESSION_MINUTES), &limits["five_hour"]);
    add("Weekly", Some(WEEK_MINUTES), &limits["seven_day"]);
    for scoped in limits["model_scoped"].as_array().into_iter().flatten() {
        if let Some(name) = scoped["display_name"].as_str() {
            add(name, Some(WEEK_MINUTES), scoped);
        }
    }
    let share = |used: &Value, limit: &Value| {
        let (used, limit) = (used.as_f64()?, limit.as_f64()?);
        (used >= 0. && limit > 0.).then(|| used / limit * 100.)
    };
    let spend = &limits["spend"];
    let (used, limit) = (&spend["used"], &spend["limit"]);
    let spent = (spend["enabled"] == true
        && used["currency"] == limit["currency"]
        && used["exponent"] == limit["exponent"])
        .then(|| share(&used["amount_minor"], &limit["amount_minor"]))
        .flatten();
    let extra = &limits["extra_usage"];
    let spent = spent.or_else(|| {
        (extra["is_enabled"] == true)
            .then(|| {
                share(&extra["used_credits"], &extra["monthly_limit"])
                    .or_else(|| extra["utilization"].as_f64().filter(|n| *n >= 0.))
            })
            .flatten()
    });
    if let Some(used) = spent {
        windows.push(window("Monthly spend", used, None));
    }
    reported("Claude account usage", windows)
}

/// The two control requests that read limits without a model turn.
pub(super) fn claude_request(id: &str, subtype: &str) -> Value {
    json!({"type":"control_request","request_id":id,"request":{"subtype":subtype}})
}

/// Ends the group `pid` leads.
#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub(super) fn kill(child: &mut Child) {
    // Our child leads its own group; a wrapper may have left a helper behind.
    #[cfg(unix)]
    kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

struct Run {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs `command`, started by `spawn`, with `input` on stdin, bounded in time
/// and output.
fn run(
    mut command: Command,
    input: &str,
    timeout: Duration,
    spawn: impl FnOnce(&mut Command) -> Option<Child>,
) -> Option<Run> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn(&mut command)?;
    let deadline = Instant::now() + timeout;
    // The inputs are a header line at most, so this cannot block.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let read = |pipe: Box<dyn std::io::Read + Send>| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.take(MAX_OUTPUT_BYTES).read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        rx
    };
    let stdout = read(Box::new(child.stdout.take()?));
    let stderr = read(Box::new(child.stderr.take()?));
    let left = || deadline.saturating_duration_since(Instant::now());
    let output = stdout
        .recv_timeout(left())
        .ok()
        .zip(stderr.recv_timeout(left()).ok());
    let mut status = None;
    while output.is_some() && status.is_none() && Instant::now() < deadline {
        status = child.try_wait().ok()?;
        if status.is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    kill(&mut child);
    let (stdout, stderr) = output?;
    Some(Run {
        success: status?.success(),
        stdout,
        stderr,
    })
}

/// `agy usage --json`.
pub(super) fn parse_antigravity(output: &str) -> ProviderUsage {
    let Ok(output) = serde_json::from_str::<Value>(output.trim()) else {
        return AGY_FAILED;
    };
    if output["status"] != "SUCCESS" || output["command"]["name"] != "usage" {
        return AGY_FAILED;
    }
    let mut windows = Vec::new();
    let groups = output["command"]["data"]["groups"].as_array();
    for group in groups.into_iter().flatten() {
        let name = group["name"].as_str().map(str::trim).unwrap_or_default();
        let name = match name.to_ascii_lowercase().as_str() {
            "gemini models" | "claude and gpt models" => &name[..name.len() - " models".len()],
            _ => name,
        };
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let Some(left) = bucket["remaining_fraction"].as_f64() else {
                continue;
            };
            let id = bucket["id"].as_str().unwrap_or_default();
            let family = match name {
                "" if id.starts_with("gemini-") => "Gemini",
                "" if id.starts_with("3p-") => "Claude and GPT",
                "" => "Antigravity",
                name => name,
            };
            let kind = match bucket["window"].as_str() {
                Some("5h") => Some(("Session", "session", SESSION_MINUTES)),
                Some("weekly") => Some(("Weekly", "weekly", WEEK_MINUTES)),
                _ => None,
            };
            let label = match kind {
                Some((alone, ..)) if family.eq_ignore_ascii_case("gemini") => alone.to_owned(),
                Some((_, kind, _)) => format!("{family} {kind}"),
                None => format!(
                    "{family} {}",
                    bucket["name"].as_str().map(str::trim).unwrap_or("quota")
                ),
            };
            windows.push(UsageWindow {
                resets_at: seconds(&bucket["reset_time"]),
                ..window(label, (1. - left) * 100., kind.map(|k| k.2))
            });
        }
    }
    reported("Antigravity account usage", windows)
}

/// The throwaway homes `agy` runs in, all under one private folder of Perihelion's
/// data folder, so a copy of a sign-in left behind can be found and removed.
///
/// Each home is locked by the process that made it for as long as it is used:
/// an unlocked one was left behind, and a second Perihelion keeps off a locked one.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct AgyHomes {
    root: PathBuf,
    running: Mutex<Running>,
}

#[derive(Default)]
#[cfg_attr(not(unix), allow(dead_code))]
struct Running {
    quitting: bool,
    /// This process's homes, with their `agy` once it runs.
    homes: HashMap<PathBuf, Option<u32>>,
}

/// Locks the folder `dir` until the returned handle is dropped.
#[cfg(unix)]
fn locked(dir: &Path, operation: rustix::fs::FlockOperation) -> Option<std::fs::File> {
    let handle = std::fs::File::open(dir).ok()?;
    rustix::fs::flock(&handle, operation).ok()?;
    Some(handle)
}

impl AgyHomes {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            running: Mutex::default(),
        }
    }

    fn running(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Removes the homes that no running Perihelion holds.
    pub(crate) fn sweep(&self) {
        #[cfg(unix)]
        {
            use rustix::fs::FlockOperation::{LockExclusive, NonBlockingLockExclusive};
            // No home is made while this looks at them.
            let Some(_one_at_a_time) = locked(&self.root, LockExclusive) else {
                return;
            };
            for entry in std::fs::read_dir(&self.root)
                .into_iter()
                .flatten()
                .flatten()
            {
                if let Some(_unused) = locked(&entry.path(), NonBlockingLockExclusive) {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
    }

    /// Stops every running `agy` and removes its home. None starts afterwards.
    pub(crate) fn quit(&self) {
        {
            let mut running = self.running();
            running.quitting = true;
            for (home, agy) in running.homes.drain() {
                #[cfg(unix)]
                if let Some(pid) = agy {
                    kill_group(pid);
                }
                #[cfg(not(unix))]
                let _ = agy;
                let _ = std::fs::remove_dir_all(home);
            }
        }
        self.sweep();
    }

    /// A new home, removed when dropped.
    #[cfg(unix)]
    fn home(&self) -> Option<TempHome<'_>> {
        use rustix::fs::FlockOperation::{LockExclusive, NonBlockingLockExclusive};
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let mut builder = std::fs::DirBuilder::new();
        builder
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .ok()?;
        std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700)).ok()?;
        let _one_at_a_time = locked(&self.root, LockExclusive)?;
        let dir = self.root.join(uuid::Uuid::now_v7().to_string());
        builder.recursive(false).create(&dir).ok()?;
        let home = TempHome {
            lock: locked(&dir, NonBlockingLockExclusive)?,
            homes: self,
            dir,
        };
        let mut running = self.running();
        if running.quitting {
            drop(running);
            return None;
        }
        running.homes.insert(home.dir.clone(), None);
        drop(running);
        Some(home)
    }
}

#[cfg(unix)]
struct TempHome<'a> {
    homes: &'a AgyHomes,
    dir: PathBuf,
    #[expect(dead_code, reason = "held for its lock")]
    lock: std::fs::File,
}

#[cfg(unix)]
impl TempHome<'_> {
    /// Starts `command` as this home's `agy`, unless Perihelion is quitting.
    fn spawn(&self, command: &mut Command) -> Option<Child> {
        // Held across the start, so quitting cannot miss the child.
        let mut running = self.homes.running();
        if running.quitting {
            return None;
        }
        let child = command.spawn().ok()?;
        running.homes.insert(self.dir.clone(), Some(child.id()));
        Some(child)
    }
}

#[cfg(unix)]
impl Drop for TempHome<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        self.homes.running().homes.remove(&self.dir);
    }
}

/// Runs `agy usage` against a throwaway home holding a private copy of the
/// account's sign-in, as T3 does, so `agy` cannot write to the real one. The
/// copy goes with the folder on every path.
#[cfg(unix)]
pub(super) fn antigravity(
    homes: &AgyHomes,
    account: &Path,
    agy: &Path,
    set: &[(String, String)],
    timeout: Duration,
) -> ProviderUsage {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    const LEGACY: &str = "antigravity-oauth-token";
    const UNIFIED: &str = "antigravity-oauth-token-unified";
    const MARKER: &str = "antigravity-oauth-token-unified-session";
    let profile = account.join("antigravity-acp");
    let allow_unified = std::env::var("AGY_UNIFIED_LOGIN").map_or(true, |v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "1" | "true" | "on"
        )
    });
    let active = || {
        if allow_unified && profile.join(MARKER).exists() {
            UNIFIED
        } else {
            LEGACY
        }
    };
    let token = active();
    let original = profile.join(token);
    if !original.is_file() {
        return AGY_SIGN_IN;
    }
    // Kept in memory only, to tell whether it changed while `agy` ran.
    let Ok(signed_in) = std::fs::read(&original) else {
        return AGY_FAILED;
    };
    let Some(home) = homes.home() else {
        return AGY_FAILED;
    };
    let dir = home.dir.join(".gemini/antigravity-cli");
    let copied = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .and_then(|_| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(token))?
                .write_all(&signed_in)
        })
        .and_then(|_| match token {
            UNIFIED => std::fs::write(dir.join(MARKER), ""),
            _ => Ok(()),
        });
    if copied.is_err() {
        return AGY_FAILED;
    }
    let mut command = Command::new(agy);
    command.env_clear();
    for key in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    // What the user set for the account; what keeps the run apart comes after.
    command
        .envs(set.iter().map(|(name, value)| (name, value)))
        .args(["--log-file"])
        .arg(home.dir.join("usage.log"))
        .args(["usage", "--json"])
        .current_dir(&home.dir)
        .env("PATH", perihelion_acp::login_path())
        .env("HOME", &home.dir)
        .env("USERPROFILE", &home.dir)
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        // Stops `agy` from opening a browser to sign in.
        .env("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0");
    let Some(run) = run(command, "", timeout, |c| home.spawn(c)) else {
        return AGY_FAILED;
    };
    // A session may have signed in again meanwhile: that answer is not ours.
    if active() != token || std::fs::read(&original).ok().as_ref() != Some(&signed_in) {
        return AGY_FAILED;
    }
    let stderr = run.stderr.to_ascii_lowercase();
    if stderr.contains("please sign in") {
        AGY_SIGN_IN
    } else if stderr.contains("unexpected argument \"usage\"") {
        AGY_UPDATE
    } else if run.success {
        parse_antigravity(&run.stdout)
    } else {
        AGY_FAILED
    }
}

#[cfg(not(unix))]
pub(super) fn antigravity(
    _: &AgyHomes,
    _: &Path,
    _: &Path,
    _: &[(String, String)],
    _: Duration,
) -> ProviderUsage {
    ProviderUsage::Unsupported
}

/// Where OpenCode keeps its sign-ins, and the environment's keys for the
/// terminal login.
#[derive(Default)]
pub(super) struct OpenCodeAuth {
    pub data: PathBuf,
    pub database: Option<PathBuf>,
    pub content: Option<String>,
    pub api_key: Option<String>,
}

impl OpenCodeAuth {
    /// `account` is Perihelion's own OpenCode account folder, `None` the terminal
    /// with the variables `set` for OpenCode in Settings.
    pub(super) fn of(account: Option<&Path>, set: &[(String, String)]) -> Self {
        let env = |key: &str| {
            let own = set.iter().find(|(name, _)| name == key);
            own.map(|(_, value)| value.clone())
                .or_else(|| std::env::var(key).ok())
                .filter(|v| !v.trim().is_empty())
        };
        if let Some(account) = account {
            return Self {
                data: account.join("data/opencode"),
                ..Self::default()
            };
        }
        let data = env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from(env("HOME").unwrap_or_default()).join(".local/share"))
            .join("opencode");
        Self {
            database: env("OPENCODE_DB").map(|p| data.join(p)),
            content: env("OPENCODE_AUTH_CONTENT"),
            api_key: env("OPENCODE_API_KEY"),
            data,
        }
    }

    /// The newest active key stored for `integration`: `None` when there is no
    /// entry, empty when the entry must not be used with OpenCode's own host.
    fn stored(&self, database: &rusqlite::Connection, integration: &str) -> Option<String> {
        let (value, active): (String, Option<i64>) = database
            .query_row(
                "SELECT value, active FROM credential WHERE integration_id = ? \
                 ORDER BY active IS NOT 0 DESC, active DESC, time_created DESC, id DESC LIMIT 1",
                [integration],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()?;
        let value: Value = serde_json::from_str(&value).unwrap_or_default();
        let elsewhere = value["metadata"]["server"]
            .as_str()
            .is_some_and(|s| s != "https://opencode.ai/console");
        let usable = active != Some(0) && value["type"] == "key" && !elsewhere;
        Some(
            value["key"]
                .as_str()
                .filter(|_| usable)
                .unwrap_or_default()
                .to_owned(),
        )
    }

    /// Keys to try, in T3's order.
    pub(super) fn keys(&self) -> Vec<String> {
        let auth = self
            .content
            .clone()
            .or_else(|| std::fs::read_to_string(self.data.join("auth.json")).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or_default();
        let file_key = Some(&auth["opencode-go"])
            .filter(|v| v["type"] == "api")
            .and_then(|v| v["key"].as_str())
            .map(str::to_owned);
        let path = self
            .database
            .clone()
            .unwrap_or_else(|| self.data.join("opencode.db"));
        // An inline sign-in replaces the stored ones.
        let database = self.content.is_none().then(|| {
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()
        });
        let database = database.flatten();
        let stored = |integration| {
            database
                .as_ref()
                .and_then(|db| self.stored(db, integration))
        };
        let console = stored("opencode");
        let go = stored("opencode-go");
        let environment = self
            .api_key
            .clone()
            .filter(|_| go.as_deref().is_some_and(|k| !k.is_empty()) && console.is_none());
        let mut keys: Vec<String> = Vec::new();
        for key in [console, environment, go, file_key.or(self.api_key.clone())]
            .into_iter()
            .flatten()
        {
            // A line break would add a second header.
            if !key.is_empty() && !key.chars().any(char::is_control) && !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }
}

pub(super) fn parse_opencode(body: &str) -> ProviderUsage {
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    let mut windows = Vec::new();
    for (key, label, minutes) in [
        ("rolling", "Go session", Some(SESSION_MINUTES)),
        ("weekly", "Go weekly", Some(WEEK_MINUTES)),
        ("monthly", "Go monthly", None),
    ] {
        let data = &body["usage"][key];
        if let Some(used) = data["percent"].as_f64() {
            windows.push(UsageWindow {
                resets_at: seconds(&data["resetsAt"]),
                ..window(label, used, minutes)
            });
        }
    }
    reported("OpenCode Go usage", windows)
}

/// Asks OpenCode's own host with the system `curl`. The key goes through
/// stdin, so it never appears in a process list, and redirects stay off.
pub(super) fn opencode(auth: &OpenCodeAuth, curl: &Path, timeout: Duration) -> ProviderUsage {
    const URL: &str = "https://opencode.ai/zen/go/v1/usage";
    let keys = auth.keys();
    if keys.is_empty() {
        return ProviderUsage::Unavailable {
            reason: "Sign in to OpenCode Go to see limits.",
        };
    }
    let mut refused = ProviderUsage::Unavailable {
        reason: "OpenCode did not accept the stored Go key.",
    };
    for key in keys {
        let mut command = Command::new(curl);
        // `-q` must come first: it stops curl reading `.curlrc`.
        command
            .args(["-q", "--silent", "--proto", "=https", "--max-time"])
            .arg(timeout.as_secs().max(1).to_string())
            .args(["--header", "@-", "--write-out", "\n%{http_code}", URL]);
        let input = format!("Authorization: Bearer {key}\n");
        let limit = timeout + Duration::from_secs(1);
        let Some(run) = run(command, &input, limit, |c| c.spawn().ok()) else {
            return UNAVAILABLE;
        };
        let Some((body, status)) = run.stdout.rsplit_once('\n') else {
            return UNAVAILABLE;
        };
        match status {
            "200" => return parse_opencode(body),
            "401" => {}
            "403" => refused = ProviderUsage::Unsupported,
            _ => return UNAVAILABLE,
        }
    }
    refused
}
