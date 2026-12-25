//! On-demand account quota. ACP context tokens belong to a chat, not to this meter.
//! Codex protocol: https://developers.openai.com/codex/app-server/#rate-limits-chatgpt
//! No session transcripts, login flows or model turns are needed. The other
//! agents are read only with usage access, see [`limits`].

mod limits;

pub(crate) use limits::{AgyHomes, parse_claude};

use std::io::{BufRead, BufReader, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::{Engine, UsageProvider};
use perihelion_acp::{AgentLaunch, AuthMode, Profile};
use serde_json::{Value, json};

/// What a provider returned, not an extrapolation from Perihelion's own chats.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderUsage {
    /// A live response. Never returned with an empty list.
    Reported {
        source: &'static str,
        windows: Vec<UsageWindow>,
    },
    /// No account-scoped reader for this provider or installed version.
    Unsupported,
    /// Could not obtain a valid reading. Reasons never contain vendor output.
    Unavailable { reason: &'static str },
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    /// Provider's bucket name and window.
    pub label: String,
    pub amount: UsageAmount,
    /// Actual reported duration, never inferred from primary vs secondary.
    pub window_minutes: Option<u64>,
    /// Unix timestamp in seconds, not milliseconds or a duration.
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UsageAmount {
    UsedPercent(f64),
    RemainingPercent(f64),
    RemainingCount(u64),
}

const UNAVAILABLE: ProviderUsage = ProviderUsage::Unavailable {
    reason: "The provider did not return account quota for this sign-in.",
};
const PROTOCOL_ERROR: ProviderUsage = ProviderUsage::Unavailable {
    reason: "The installed provider did not return a readable quota response.",
};
const MISSING_PROFILE: ProviderUsage = ProviderUsage::Unavailable {
    reason: "This Perihelion account is no longer available.",
};
const TIMEOUT: Duration = Duration::from_secs(12);
const MAX_RESPONSE_BYTES: u64 = 512 * 1024;
/// `claude` starts slowly, and `agy` asks its server first.
const SLOW_TIMEOUT: Duration = Duration::from_secs(30);

// A provider account ID can be removed and reused while the process is running.
// Keep a handle to the original directory until the reading is delivered, so a
// replacement cannot inherit its inode. This is directory metadata only.
#[cfg(unix)]
struct ProfileGuard(std::fs::File);
#[cfg(unix)]
impl ProfileGuard {
    fn open(dir: &Path) -> Option<Self> {
        let guard = Self(std::fs::File::open(dir).ok()?);
        guard.matches(dir).then_some(guard)
    }
    fn matches(&self, dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.0
            .metadata()
            .ok()
            .zip(std::fs::symlink_metadata(dir).ok())
            .is_some_and(|(old, now)| {
                old.is_dir() && now.is_dir() && old.dev() == now.dev() && old.ino() == now.ino()
            })
    }
}

/// The command [`Engine::provider_usage`] runs for a provider's limits, on the
/// login shell's PATH. OpenCode needs none.
pub fn limits_cli(provider: &str) -> Option<PathBuf> {
    match provider {
        "claude-code" => perihelion_acp::resolve_program("claude"),
        "codex" => perihelion_acp::resolve_program("codex"),
        "antigravity" => perihelion_acp::resolve_program("agy"),
        "opencode" => Some(PathBuf::new()),
        _ => None,
    }
}

impl Engine {
    /// Removes the copies of Antigravity sign-ins that an earlier run left.
    /// Call it at startup, before any limits are read.
    pub fn sweep_sign_in_copies(&self) {
        self.inner.agy.sweep();
    }

    /// Stops the running `agy` and removes its copy of the sign-in. Call it
    /// when the app quits.
    pub fn stop_usage_reads(&self) {
        self.inner.agy.quit();
    }

    /// Blocking, read-only, explicitly requested quota of one sign-in. `None` selects
    /// only the terminal account. No cache, active-account lookup or cross-profile fallback.
    /// `cli` is the agent's own command (`agy` for Antigravity, unused for OpenCode).
    ///
    /// Unsupported until usage access is allowed for that agent; nothing is
    /// started before. Antigravity is read only for a Perihelion account.
    pub fn provider_usage(
        &self,
        provider: &str,
        account_id: Option<&str>,
        cli: &Path,
    ) -> ProviderUsage {
        let scope = perihelion_core::provider_scope(provider, account_id);
        let allowed = || self.settings().is_ok_and(|s| s.reads_usage(&scope));
        let usage = match UsageProvider::from_id(provider) {
            Some(usage) if allowed() => usage,
            _ => return ProviderUsage::Unsupported,
        };
        // Bare "agy usage" targets the terminal's own sign-in store, which
        // cannot be read without writing to it.
        if account_id.is_none() && usage == UsageProvider::Antigravity {
            return ProviderUsage::Unavailable {
                reason: "Antigravity limits need an account added in Perihelion.",
            };
        }
        // Hold this named login until the quota request returns. Sign-out
        // uses an exclusive reservation; the terminal login borrows nothing.
        let _profile_use = match account_id {
            Some(id) if crate::supported_named_provider(provider) => {
                match self.use_provider_profile(provider, id) {
                    Ok(lease) => Some(lease),
                    Err(_) => return MISSING_PROFILE,
                }
            }
            _ => None,
        };
        let dir = if let Some(id) = account_id {
            let Some(account) = self
                .provider_accounts(provider)
                .ok()
                .and_then(|items| items.into_iter().find(|a| a.id == id))
            else {
                return MISSING_PROFILE;
            };
            let Ok(dir) = self.provider_account_dir(&account) else {
                return MISSING_PROFILE;
            };
            if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                return MISSING_PROFILE;
            }
            Some(dir)
        } else {
            None
        };
        // Each login runs with what the user set for it, as its chats do: a
        // `CODEX_HOME` on the terminal's is another account.
        let Ok(env) = self.instance_env(&scope) else {
            return ProviderUsage::Unavailable {
                reason: "The variables set for this agent in Settings can't be read.",
            };
        };
        #[cfg(unix)]
        let guard = match dir.as_ref() {
            Some(dir) => match ProfileGuard::open(dir) {
                Some(handle) => Some((handle, dir)),
                None => return MISSING_PROFILE,
            },
            None => None,
        };
        let result = match (usage, dir.as_deref()) {
            (UsageProvider::Codex, dir) => {
                let mut cmd = agent_command(provider, dir, cli, env);
                cmd.args(["app-server", "--listen", "stdio://"]);
                codex_probe(cmd, TIMEOUT)
            }
            (UsageProvider::Claude, dir) => {
                claude_probe(claude_command(dir, cli, env), SLOW_TIMEOUT)
            }
            (UsageProvider::Antigravity, Some(dir)) => {
                limits::antigravity(&self.inner.agy, dir, cli, &env, SLOW_TIMEOUT)
            }
            (UsageProvider::Antigravity, None) => ProviderUsage::Unsupported,
            (UsageProvider::OpenCode, dir) => {
                let curl = if cfg!(unix) { "/usr/bin/curl" } else { "curl" };
                limits::opencode(
                    &limits::OpenCodeAuth::of(dir, &env),
                    Path::new(curl),
                    Duration::from_secs(5),
                )
            }
        };
        #[cfg(unix)]
        if guard.is_some_and(|(handle, dir)| !handle.matches(dir)) {
            return MISSING_PROFILE;
        }
        result
    }
}

/// The agent's command, isolated to the account in `dir`. `env` is what the
/// user set for the agent.
fn agent_command(
    provider: &str,
    dir: Option<&Path>,
    cli: &Path,
    env: Vec<(String, String)>,
) -> Command {
    let profile = Profile {
        dir,
        mode: AuthMode::OfficialCli,
    };
    let mut launch = AgentLaunch::default();
    perihelion_acp::isolate(provider, &mut launch, &profile);
    let mut cmd = Command::new(cli);
    for k in &launch.env_remove {
        cmd.env_remove(k);
    }
    cmd.envs(launch.env)
        .env("PATH", perihelion_acp::login_path())
        .envs(env);
    // Do not discover configuration from the open repository.
    if let Some(root) = cli.ancestors().last().filter(|p| p.is_absolute()) {
        cmd.current_dir(root);
    }
    cmd
}

/// Claude Code as T3's probe runs it: none of the user's hooks, MCP servers or
/// IDE connections, and no saved session.
fn claude_command(dir: Option<&Path>, cli: &Path, env: Vec<(String, String)>) -> Command {
    let mut cmd = agent_command("claude-code", dir, cli, env);
    cmd.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--setting-sources",
        "user",
        "--strict-mcp-config",
        "--no-session-persistence",
    ])
    .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
    .env("CLAUDE_CODE_AUTO_CONNECT_IDE", "0")
    .env("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL", "1");
    cmd
}

type Input = BufReader<std::io::Take<ChildStdout>>;

// Keep the child alive until both requests are answered. Closing stdin immediately
// after writing would race app-server shutdown against the HTTP rate-limit read.
fn probe(
    mut cmd: Command,
    timeout: Duration,
    cannot_start: &'static str,
    talk: impl FnOnce(&mut ChildStdin, &mut Input) -> Result<ProviderUsage, ProviderUsage>
    + Send
    + 'static,
) -> ProviderUsage {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let Ok(mut child) = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ProviderUsage::Unavailable {
            reason: cannot_start,
        };
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut input = BufReader::new(stdout.take(MAX_RESPONSE_BYTES));
        let result = talk(&mut stdin, &mut input);
        let _ = tx.send(result.unwrap_or_else(|err| err));
    });
    let result = rx
        .recv_timeout(timeout)
        .unwrap_or(ProviderUsage::Unavailable {
            reason: "Timed out reading account quota.",
        });
    // Always reap our child; a wrapper may have started a helper which still owns the pipes.
    limits::kill(&mut child);
    result
}

fn codex_probe(cmd: Command, timeout: Duration) -> ProviderUsage {
    probe(
        cmd,
        timeout,
        "Could not start the installed Codex CLI.",
        |stdin, input| {
            send(
                stdin,
                &json!({"method":"initialize","id":1,"params":{"clientInfo":{"name":"perihelion","title":"Perihelion","version":env!("CARGO_PKG_VERSION")}}}),
            )?;
            response(input, 1)?;
            send(stdin, &json!({"method":"initialized"}))?;
            send(stdin, &json!({"method":"account/rateLimits/read","id":2}))?;
            Ok(parse_codex(&response(input, 2)?))
        },
    )
}

/// Claude Code's stream-json control protocol: no prompt, so no model turn.
fn claude_probe(cmd: Command, timeout: Duration) -> ProviderUsage {
    probe(
        cmd,
        timeout,
        "Could not start the installed Claude Code.",
        |stdin, input| {
            send(
                stdin,
                &limits::claude_request("perihelion-init", "initialize"),
            )?;
            control_response(input, "perihelion-init")?;
            send(
                stdin,
                &limits::claude_request("perihelion-usage", "get_usage"),
            )?;
            Ok(limits::parse_claude(&control_response(
                input,
                "perihelion-usage",
            )?))
        },
    )
}

fn control_response(input: &mut impl BufRead, id: &str) -> Result<Value, ProviderUsage> {
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(|_| PROTOCOL_ERROR)? == 0 {
            return Err(PROTOCOL_ERROR);
        }
        // Skip system messages and anything a hook printed.
        let Ok(mut msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if msg["type"] != "control_response" || msg["response"]["request_id"] != id {
            continue;
        }
        if msg["response"]["subtype"] != "success" {
            return Err(UNAVAILABLE);
        }
        return Ok(msg["response"]["response"].take());
    }
}

fn send(out: &mut impl Write, message: &Value) -> Result<(), ProviderUsage> {
    writeln!(out, "{message}")
        .and_then(|_| out.flush())
        .map_err(|_| PROTOCOL_ERROR)
}

fn response(input: &mut impl BufRead, id: u64) -> Result<Value, ProviderUsage> {
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(|_| PROTOCOL_ERROR)? == 0 {
            return Err(PROTOCOL_ERROR);
        }
        let msg: Value = serde_json::from_str(&line).map_err(|_| PROTOCOL_ERROR)?;
        // Skip notifications and messages for a different request.
        if msg.get("method").is_some() || msg["id"].as_u64() != Some(id) {
            continue;
        }
        if let Some(error) = msg.get("error") {
            return Err(if error["code"].as_i64() == Some(-32601) {
                ProviderUsage::Unsupported
            } else {
                UNAVAILABLE
            });
        }
        return msg
            .get("result")
            .filter(|r| r.is_object())
            .cloned()
            .ok_or(PROTOCOL_ERROR);
    }
}

fn parse_codex(result: &Value) -> ProviderUsage {
    let mut windows = Vec::new();
    let mut bucket = |key: &str, bucket: &Value| {
        let name = [
            bucket["limitName"].as_str(),
            bucket["limitId"].as_str(),
            Some(key),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty() && s.len() <= 80 && !s.chars().any(char::is_control))
        .unwrap_or("Codex");
        for (field, label) in [("primary", "Primary"), ("secondary", "Secondary")] {
            let w = &bucket[field];
            let Some(pct) = w["usedPercent"]
                .as_f64()
                .filter(|n| (0.0..=100.0).contains(n))
            else {
                continue;
            };
            windows.push(UsageWindow {
                label: format!("{name} · {label}"),
                amount: UsageAmount::UsedPercent(pct),
                window_minutes: w["windowDurationMins"].as_u64().filter(|n| *n > 0),
                resets_at: w["resetsAt"].as_i64().filter(|n| *n > 0),
            });
        }
    };
    if let Some(map) = result["rateLimitsByLimitId"]
        .as_object()
        .filter(|m| !m.is_empty())
    {
        for (id, b) in map {
            bucket(id, b);
        }
    } else {
        bucket("Codex", &result["rateLimits"]);
    }
    if windows.is_empty() {
        UNAVAILABLE
    } else {
        ProviderUsage::Reported {
            source: "Codex account rate limits",
            windows,
        }
    }
}

#[cfg(test)]
mod tests;
