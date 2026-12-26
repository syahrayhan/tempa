//! On-demand account quota. ACP context tokens belong to a chat, not to this meter.
//! Codex protocol: https://developers.openai.com/codex/app-server/#rate-limits-chatgpt
//! No session transcripts, login flows or model turns are needed. The other
//! agents are read only with usage access, see [`limits`].

mod limits;

pub(crate) use limits::{AgyHomes, parse_claude};

use std::io::{BufRead, BufReader, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::reset_credits::{ClaudeLogin, ResetDone, ResetFailure, ResetOutcome};
use crate::{Engine, ResetCredits, UsageProvider};
use perihelion_acp::{AgentLaunch, AuthMode, Profile};
use serde_json::{Value, json};

/// What a provider returned, not an extrapolation from Perihelion's own chats.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderUsage {
    /// A live response. Never returned with an empty list.
    Reported {
        source: &'static str,
        windows: Vec<UsageWindow>,
        /// Banked resets, where the provider says.
        credits: Option<ResetCredits>,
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

/// The system's `curl`, which reads the limits that have no CLI command.
const CURL: &str = if cfg!(unix) { "/usr/bin/curl" } else { "curl" };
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
/// How long Codex may take to spend a credit, as in T3.
const RESET_TIMEOUT: Duration = Duration::from_secs(20);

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
/// login shell's PATH. OpenCode and Cursor need none.
pub fn limits_cli(provider: &str) -> Option<PathBuf> {
    match provider {
        "claude-code" => perihelion_acp::resolve_program("claude"),
        "codex" => perihelion_acp::resolve_program("codex"),
        "antigravity" => perihelion_acp::resolve_program("agy"),
        "opencode" | "cursor" => Some(PathBuf::new()),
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
    /// `cli` is the agent's own command (`agy` for Antigravity, unused for OpenCode
    /// and Cursor). Cursor is read only for a login that has `CURSOR_API_KEY`.
    ///
    /// Unsupported until usage access is allowed for that agent; nothing is
    /// started before. Antigravity is read only for a Perihelion account.
    pub fn provider_usage(
        &self,
        provider: &str,
        account_id: Option<&str>,
        cli: &Path,
    ) -> ProviderUsage {
        let began = crate::reset_credits::tick();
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
        let sign_in = match self.sign_in(provider, account_id) {
            Ok(sign_in) => sign_in,
            Err(reason) => return ProviderUsage::Unavailable { reason },
        };
        let (dir, env) = (sign_in.dir, sign_in.env);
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
                let login = claude_login(dir, &env);
                let mut usage = claude_probe(claude_command(dir, cli, env), SLOW_TIMEOUT);
                if let ProviderUsage::Reported { credits, .. } = &mut usage {
                    *credits = login.and_then(|login| login.credits(None));
                }
                usage
            }
            (UsageProvider::Antigravity, Some(dir)) => {
                limits::antigravity(&self.inner.agy, dir, cli, &env, SLOW_TIMEOUT)
            }
            (UsageProvider::Antigravity, None) => ProviderUsage::Unsupported,
            (UsageProvider::OpenCode, dir) => limits::opencode(
                &limits::OpenCodeAuth::of(dir, &env),
                Path::new(CURL),
                Duration::from_secs(5),
            ),
            (UsageProvider::Cursor, _) => {
                limits::cursor(&env, Path::new(CURL), Duration::from_secs(10))
            }
            // These report no account limits.
            (UsageProvider::Pi | UsageProvider::Copilot | UsageProvider::Muse, _) => {
                ProviderUsage::Unsupported
            }
        };
        #[cfg(unix)]
        if guard.is_some_and(|(handle, dir)| !handle.matches(dir)) {
            return MISSING_PROFILE;
        }
        if matches!(result, ProviderUsage::Reported { .. }) {
            self.account_read(&scope, began);
        }
        result
    }

    /// The folder and variables one login runs with, and its hold on a named
    /// one: sign-out waits until it is dropped.
    fn sign_in(&self, provider: &str, account_id: Option<&str>) -> Result<SignIn, &'static str> {
        const MISSING: &str = "This Perihelion account is no longer available.";
        let profile = match account_id {
            Some(id) if crate::supported_named_provider(provider) => Some(
                self.use_provider_profile(provider, id)
                    .map_err(|_| MISSING)?,
            ),
            _ => None,
        };
        let dir = match account_id {
            Some(id) => {
                let account = self
                    .provider_accounts(provider)
                    .ok()
                    .and_then(|items| items.into_iter().find(|a| a.id == id))
                    .ok_or(MISSING)?;
                let dir = self.provider_account_dir(&account).map_err(|_| MISSING)?;
                if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                    return Err(MISSING);
                }
                Some(dir)
            }
            None => None,
        };
        // Each login runs with what the user set for it, as its chats do: a
        // `CODEX_HOME` on the terminal's is another account.
        let env = self
            .instance_env(&perihelion_core::provider_scope(provider, account_id))
            .map_err(|_| "The variables set for this agent in Settings can't be read.")?;
        Ok(SignIn {
            dir,
            env,
            _profile: profile,
        })
    }

    /// Sends the one request that spends a reset credit of an agent's own login.
    pub(crate) fn agent_reset(
        &self,
        provider: &str,
        account_id: Option<&str>,
        credit: Option<&str>,
        cli: &Path,
        request: &str,
    ) -> Result<ResetDone, ResetFailure> {
        let settled = |message: &str| ResetFailure::Settled(message.to_owned());
        let scope = perihelion_core::provider_scope(provider, account_id);
        if !self.settings().is_ok_and(|s| s.reads_usage(&scope)) {
            return Err(settled(
                "Allow usage access in Settings → Providers to use resets.",
            ));
        }
        let sign_in = self.sign_in(provider, account_id).map_err(settled)?;
        let dir = sign_in.dir.as_deref();
        match UsageProvider::from_id(provider) {
            Some(UsageProvider::Codex) => {
                let mut cmd = agent_command(provider, dir, cli, sign_in.env.clone());
                cmd.args(["app-server", "--listen", "stdio://"]);
                codex_consume(cmd, request, RESET_TIMEOUT)
            }
            Some(UsageProvider::Claude) => {
                let login = claude_login(dir, &sign_in.env)
                    .ok_or_else(|| settled("Sign in to Claude again to redeem resets."))?;
                let grant = credit.ok_or_else(|| settled("No reset credit left."))?;
                login.claim(None, grant, request)
            }
            _ => Err(settled("This agent has no reset credits.")),
        }
    }
}

struct SignIn {
    dir: Option<PathBuf>,
    env: Vec<(String, String)>,
    _profile: Option<crate::ProviderProfileUse>,
}

fn claude_login(dir: Option<&Path>, env: &[(String, String)]) -> Option<ClaudeLogin> {
    let var = |key: &str| {
        let set = env.iter().find(|(name, _)| name == key);
        set.map(|(_, value)| value.clone())
            .or_else(|| std::env::var(key).ok())
            .filter(|value| !value.trim().is_empty())
    };
    let home = PathBuf::from(var("HOME").unwrap_or_default());
    let set = dir
        .map(Path::to_path_buf)
        .or_else(|| var("CLAUDE_CONFIG_DIR").map(PathBuf::from));
    let (folder, account_file) = match set {
        Some(folder) => (folder.clone(), folder.join(".claude.json")),
        None => (home.join(".claude"), home.join(".claude.json")),
    };
    ClaudeLogin::of(&folder, &account_file)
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

enum NoAnswer {
    NotStarted,
    TimedOut,
}

// Keep the child alive until both requests are answered. Closing stdin immediately
// after writing would race app-server shutdown against the HTTP rate-limit read.
fn converse<T: Send + 'static>(
    mut cmd: Command,
    timeout: Duration,
    talk: impl FnOnce(&mut ChildStdin, &mut Input) -> T + Send + 'static,
) -> Result<T, NoAnswer> {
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
        return Err(NoAnswer::NotStarted);
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut input = BufReader::new(stdout.take(MAX_RESPONSE_BYTES));
        let _ = tx.send(talk(&mut stdin, &mut input));
    });
    let result = rx.recv_timeout(timeout).map_err(|_| NoAnswer::TimedOut);
    // Always reap our child; a wrapper may have started a helper which still owns the pipes.
    limits::kill(&mut child);
    result
}

fn probe(
    cmd: Command,
    timeout: Duration,
    cannot_start: &'static str,
    talk: impl FnOnce(&mut ChildStdin, &mut Input) -> Result<ProviderUsage, ProviderUsage>
    + Send
    + 'static,
) -> ProviderUsage {
    let talk =
        |stdin: &mut ChildStdin, input: &mut Input| talk(stdin, input).unwrap_or_else(|err| err);
    match converse(cmd, timeout, talk) {
        Ok(usage) => usage,
        Err(NoAnswer::NotStarted) => ProviderUsage::Unavailable {
            reason: cannot_start,
        },
        Err(NoAnswer::TimedOut) => ProviderUsage::Unavailable {
            reason: "Timed out reading account quota.",
        },
    }
}

/// The handshake `codex app-server` needs before any request.
fn codex_hello(stdin: &mut ChildStdin, input: &mut Input) -> Result<(), ProviderUsage> {
    send(
        stdin,
        &json!({"method":"initialize","id":1,"params":{"clientInfo":{"name":"perihelion","title":"Perihelion","version":env!("CARGO_PKG_VERSION")}}}),
    )?;
    response(input, 1)?;
    send(stdin, &json!({"method":"initialized"}))
}

/// Asks Codex once to spend a reset credit, under the id `request`.
fn codex_consume(
    cmd: Command,
    request: &str,
    timeout: Duration,
) -> Result<ResetDone, ResetFailure> {
    // Whether the request went out: before that nothing can have been spent.
    let asked = Arc::new(AtomicBool::new(false));
    let flag = asked.clone();
    let consume = json!({
        "method": "account/rateLimitResetCredit/consume",
        "id": 2,
        "params": { "idempotencyKey": request },
    });
    let answer = converse(cmd, timeout, move |stdin, input| {
        codex_hello(stdin, input)?;
        flag.store(true, Ordering::SeqCst);
        send(stdin, &consume)?;
        response(input, 2)
    });
    let lost = || {
        let message = "Codex could not redeem the reset credit.".to_owned();
        match asked.load(Ordering::SeqCst) {
            true => ResetFailure::Unknown(message),
            false => ResetFailure::Settled(message),
        }
    };
    let outcome = match answer {
        Ok(Ok(result)) => match result["outcome"].as_str() {
            Some("reset") => ResetOutcome::Reset,
            Some("nothingToReset") => ResetOutcome::NothingToReset,
            Some("noCredit") => ResetOutcome::NoCredit,
            Some("alreadyRedeemed") => ResetOutcome::AlreadyRedeemed,
            _ => return Err(lost()),
        },
        // The method is unknown to it: an older Codex, which spent nothing.
        Ok(Err(ProviderUsage::Unsupported)) => {
            return Err(ResetFailure::Settled(
                "Update Codex to use reset credits.".into(),
            ));
        }
        _ => return Err(lost()),
    };
    Ok(ResetDone {
        outcome,
        warning: None,
    })
}

fn codex_probe(cmd: Command, timeout: Duration) -> ProviderUsage {
    probe(
        cmd,
        timeout,
        "Could not start the installed Codex CLI.",
        |stdin, input| {
            codex_hello(stdin, input)?;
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
            credits: codex_credits(&result["rateLimitResetCredits"]),
        }
    }
}

/// How many resets Codex has banked, and when the next one lapses.
fn codex_credits(summary: &Value) -> Option<ResetCredits> {
    let available = summary["availableCount"].as_u64()?;
    let expires_at = summary["credits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|credit| credit["status"] == "available")
        .filter_map(|credit| credit["expiresAt"].as_i64().filter(|at| *at > 0))
        .min();
    Some(ResetCredits {
        available,
        expires_at,
        ..ResetCredits::default()
    })
}

#[cfg(test)]
mod tests;
