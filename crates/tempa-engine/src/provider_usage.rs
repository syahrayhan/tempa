//! On-demand account quota. ACP context tokens belong to a chat, not to this meter.
//! Codex protocol: https://developers.openai.com/codex/app-server/#rate-limits-chatgpt
//! No credential files, session transcripts, login flows or model turns are needed.

use std::io::{BufRead, BufReader, Read as _, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::Engine;
use serde_json::{Value, json};
use tempa_acp::{AgentLaunch, AuthMode, Profile};

/// What a provider returned, not an extrapolation from Tempa's own chats.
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
    reason: "This Tempa account is no longer available.",
};
const TIMEOUT: Duration = Duration::from_secs(12);
const MAX_RESPONSE_BYTES: u64 = 512 * 1024;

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

impl Engine {
    /// Blocking, read-only, explicitly requested quota of one sign-in. `None` selects
    /// only the terminal account. No cache, active-account lookup or cross-profile fallback.
    pub fn provider_usage(
        &self,
        provider: &str,
        account_id: Option<&str>,
        cli: &Path,
    ) -> ProviderUsage {
        if provider != "codex" {
            // In particular, bare "agy usage" targets the terminal login, not
            // the Tempa-managed ACP profile, and OpenCode stats are local activity.
            return ProviderUsage::Unsupported;
        }
        // A user-triggered scoped quota read cannot overlap disconnection of
        // that same login. Terminal usage does not borrow any named profile.
        let _profile_use = if let Some(id) = account_id {
            match self.use_provider_profile(provider, id) {
                Ok(lease) => Some(lease),
                Err(_) => return MISSING_PROFILE,
            }
        } else {
            None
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
        #[cfg(unix)]
        let guard = match dir.as_ref() {
            Some(dir) => match ProfileGuard::open(dir) {
                Some(handle) => Some((handle, dir)),
                None => return MISSING_PROFILE,
            },
            None => None,
        };
        let profile = Profile {
            dir: dir.as_deref(),
            mode: AuthMode::OfficialCli,
        };
        let mut launch = AgentLaunch::default();
        tempa_acp::isolate(provider, &mut launch, &profile);
        let mut cmd = Command::new(cli);
        cmd.args(["app-server", "--listen", "stdio://"]);
        for k in &launch.env_remove {
            cmd.env_remove(k);
        }
        cmd.envs(launch.env).env("PATH", tempa_acp::login_path());
        // Do not discover configuration from the open repository.
        if let Some(root) = cli.ancestors().last().filter(|p| p.is_absolute()) {
            cmd.current_dir(root);
        }
        let result = codex_probe(cmd, TIMEOUT);
        #[cfg(unix)]
        if guard.is_some_and(|(handle, dir)| !handle.matches(dir)) {
            return MISSING_PROFILE;
        }
        result
    }
}

// Keep the child alive until both requests are answered. Closing stdin immediately
// after writing would race app-server shutdown against the HTTP rate-limit read.
fn codex_probe(mut cmd: Command, timeout: Duration) -> ProviderUsage {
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
            reason: "Could not start the installed Codex CLI.",
        };
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut input = BufReader::new(stdout.take(MAX_RESPONSE_BYTES));
        let result = (|| {
            send(
                &mut stdin,
                &json!({"method":"initialize","id":1,"params":{"clientInfo":{"name":"tempa","title":"Tempa","version":env!("CARGO_PKG_VERSION")}}}),
            )?;
            response(&mut input, 1)?;
            send(&mut stdin, &json!({"method":"initialized"}))?;
            send(
                &mut stdin,
                &json!({"method":"account/rateLimits/read","id":2}),
            )?;
            Ok(parse_codex(&response(&mut input, 2)?))
        })();
        let _ = tx.send(result.unwrap_or_else(|err| err));
    });
    let result = rx
        .recv_timeout(timeout)
        .unwrap_or(ProviderUsage::Unavailable {
            reason: "Timed out reading account quota.",
        });
    // Always reap our child; a wrapper may have started a helper which still owns the pipes.
    #[cfg(unix)]
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
    result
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
