//! Banked resets of usage limits and the one request that spends one, as T3
//! Code's `resetCreditCoordinator.ts`, `claudeResetCredits.ts` and the hub's
//! `consume` (MIT).
//!
//! A credit is the user's: nothing here runs without their press, one reset per
//! account is out at a time, and one without an answer keeps its request id, so
//! the provider counts a later try as the same one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::limit_sources::{HUB_TIMEOUT, Hub, LimitSourceKind, request};
use crate::{Engine, ResetCredits, ResetOption};

const CODEX_CREDITS: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CLAUDE_API: &str = "https://api.anthropic.com";
const CLAUDE_HEADERS: [&str; 2] = [
    "anthropic-beta: oauth-2025-04-20",
    "User-Agent: claude-cli/2.1.273 (external, cli)",
];
const CLAUDE_READ_TIMEOUT: Duration = Duration::from_secs(10);
const CLAUDE_CLAIM_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetOutcome {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
}

impl ResetOutcome {
    /// What to tell the user.
    pub fn text(self) -> &'static str {
        match self {
            Self::Reset => "Reset applied. Your windows have cleared.",
            Self::NothingToReset => "Nothing to reset right now.",
            Self::NoCredit => "No reset credit left.",
            Self::AlreadyRedeemed => "That credit was already redeemed.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetDone {
    pub outcome: ResetOutcome,
    pub warning: Option<&'static str>,
}

/// Why a reset has no outcome.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResetFailure {
    /// The provider answered, or was never asked: nothing was spent.
    Settled(String),
    /// Asked without an answer: the credit may be spent.
    Unknown(String),
}

/// Whose credit a press of "Use reset" spends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResetTarget {
    /// An agent's own login. `credit` picks Claude's kind of reset.
    Agent {
        provider: String,
        account: Option<String>,
        credit: Option<String>,
    },
    /// A Codex account a hub pools.
    Hub {
        source: String,
        account: String,
        credit: String,
    },
}

impl ResetTarget {
    /// The account, whatever the credit.
    pub fn account_key(&self) -> String {
        match self {
            Self::Agent {
                provider, account, ..
            } => perihelion_core::provider_scope(provider, account.as_deref()),
            Self::Hub {
                source, account, ..
            } => format!("hub:{source}:{account}"),
        }
    }
}

#[derive(Default)]
struct Pending {
    /// The request id of each credit that has no settled answer.
    requests: HashMap<Option<String>, String>,
    sending: bool,
    /// When an answer was lost, while the account was not read since.
    lost: Option<u64>,
}

static PENDING: Mutex<Option<HashMap<(PathBuf, String), Pending>>> = Mutex::new(None);

fn pending() -> MutexGuard<'static, Option<HashMap<(PathBuf, String), Pending>>> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Orders reads against lost answers.
pub(crate) fn tick() -> u64 {
    static TICKS: AtomicU64 = AtomicU64::new(0);
    TICKS.fetch_add(1, Ordering::SeqCst)
}

/// Runs `send` with the request id of `credit`, unless a reset of the account
/// is out or unanswered. An unanswered one keeps its id for the next try.
fn redeem(
    key: (PathBuf, String),
    credit: Option<&str>,
    send: impl FnOnce(&str) -> Result<ResetDone, ResetFailure>,
) -> Result<ResetDone, String> {
    let credit = credit.map(str::to_owned);
    let request = {
        let mut held = pending();
        let out = held.get_or_insert_default().entry(key.clone()).or_default();
        if out.sending {
            return Err("A reset is already being sent.".into());
        }
        if out.lost.is_some() {
            return Err("The last reset got no answer. Refresh usage to check first.".into());
        }
        out.sending = true;
        let id = out.requests.entry(credit.clone());
        id.or_insert_with(|| uuid::Uuid::new_v4().to_string())
            .clone()
    };
    let sent = send(&request);
    let mut held = pending();
    let held = held.get_or_insert_default();
    let out = held.entry(key.clone()).or_default();
    out.sending = false;
    let result = match sent {
        Ok(done) => {
            out.requests.remove(&credit);
            Ok(done)
        }
        Err(ResetFailure::Settled(message)) => {
            out.requests.remove(&credit);
            Err(message)
        }
        Err(ResetFailure::Unknown(message)) => {
            out.lost = Some(tick());
            Err(message)
        }
    };
    if out.requests.is_empty() {
        held.remove(&key);
    }
    result
}

impl Engine {
    fn reset_key(&self, account: &str) -> (PathBuf, String) {
        (self.data_dir().to_path_buf(), account.to_owned())
    }

    /// Whether a reset of this account may not be asked for now.
    pub fn reset_held(&self, target: &ResetTarget) -> bool {
        let held = pending();
        let out = held
            .as_ref()
            .and_then(|held| held.get(&self.reset_key(&target.account_key())));
        out.is_some_and(|out| out.sending || out.lost.is_some())
    }

    /// The account was read by a request that began at `began`: one that
    /// began after a lost answer shows whether the credit is gone.
    pub(crate) fn account_read(&self, account_key: &str, began: u64) {
        if let Some(held) = pending().as_mut()
            && let Some(out) = held.get_mut(&self.reset_key(account_key))
            && out.lost.is_some_and(|lost| began > lost)
        {
            out.lost = None;
        }
    }

    /// Spends one reset credit: only for the user's press and yes. `cli` is the
    /// Codex command. Blocking: call it off the UI thread.
    pub fn use_reset(&self, target: &ResetTarget, cli: &Path) -> Result<ResetDone, String> {
        let key = self.reset_key(&target.account_key());
        match target {
            ResetTarget::Agent {
                provider,
                account,
                credit,
            } => redeem(key, credit.as_deref(), |request| {
                self.agent_reset(
                    provider,
                    account.as_deref(),
                    credit.as_deref(),
                    cli,
                    request,
                )
            }),
            ResetTarget::Hub {
                source,
                account,
                credit,
            } => redeem(key, Some(credit), |_| {
                self.hub_reset(source, account, credit)
            }),
        }
    }

    fn hub_reset(
        &self,
        source: &str,
        account: &str,
        credit: &str,
    ) -> Result<ResetDone, ResetFailure> {
        let settled = |message: &str| ResetFailure::Settled(message.to_owned());
        let sources = self
            .settings()
            .map_err(|_| settled("Could not read the hub's settings."))?
            .usage
            .limit_sources;
        let source = sources
            .iter()
            .find(|s| s.id == source && s.kind == LimitSourceKind::Hub)
            .ok_or_else(|| settled("The hub was removed."))?;
        let token = self
            .source_token(source)
            .map_err(|e| ResetFailure::Settled(e.to_string()))?;
        let hub = Hub::new(&source.url, token).map_err(ResetFailure::Settled)?;
        hub_consume(&hub, account, credit)
    }
}

/// The same id for one account and credit, so the provider counts a repeat,
/// even after a restart, as the request it already had.
fn hub_request_id(account: &str, credit: &str) -> String {
    let digest = crate::sha256::digest(format!("perihelion:{account}:{credit}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

fn outcome(code: &str) -> Option<ResetOutcome> {
    match code {
        "reset" => Some(ResetOutcome::Reset),
        "nothing_to_reset" | "not_limited" => Some(ResetOutcome::NothingToReset),
        "no_credit" | "ineligible" => Some(ResetOutcome::NoCredit),
        "already_redeemed" | "already_used" => Some(ResetOutcome::AlreadyRedeemed),
        _ => None,
    }
}

fn hub_consume(hub: &Hub, account: &str, credit: &str) -> Result<ResetDone, ResetFailure> {
    let files = hub.auth_files().map_err(ResetFailure::Settled)?;
    let account = files
        .iter()
        .find(|a| a["id"] == account && a["provider"] == "codex" && a["disabled"] != true)
        .ok_or_else(|| {
            ResetFailure::Settled("The Codex hub account is missing or disabled.".into())
        })?;
    let owner = account["id_token"]["chatgpt_account_id"]
        .as_str()
        .or_else(|| account["id"].as_str())
        .unwrap_or_default();
    let data = json!({
        "redeem_request_id": hub_request_id(owner, credit),
        "credit_id": credit,
    });
    let unknown = |message: &str| ResetFailure::Unknown(message.to_owned());
    let (status, body) = hub
        .api_call(account, &format!("{CODEX_CREDITS}/consume"), Some(&data))
        .map_err(ResetFailure::Unknown)?;
    if status == 429 {
        return Err(ResetFailure::Settled(
            "The provider is rate-limiting resets for this account. Try again later.".into(),
        ));
    }
    let outcome = Some(status)
        .filter(|status| (200..300).contains(status))
        .and_then(|_| outcome(body["code"].as_str()?))
        .ok_or_else(|| unknown("The hub returned an unexpected reset-credit answer."))?;
    let cleared = match outcome {
        ResetOutcome::Reset | ResetOutcome::AlreadyRedeemed => {
            let body = json!({ "auth_index": account["auth_index"] });
            hub.management("reset-quota", Some(&body), HUB_TIMEOUT)
                .is_ok()
        }
        _ => true,
    };
    let warning = (!cleared).then_some(
        "Credit redeemed, but the hub cooldown could not be cleared. Routing may resume after \
         its cooldown expires.",
    );
    Ok(ResetDone { outcome, warning })
}

/// Claude Code's sign-in token and organisation, read from its own files. Only
/// where it keeps the token in a file: on macOS it is in Claude's own Keychain
/// entry, which T3 leaves alone, and so does Perihelion.
pub(crate) struct ClaudeLogin {
    token: String,
    organization: Option<String>,
}

impl ClaudeLogin {
    pub(crate) fn of(folder: &Path, account_file: &Path) -> Option<Self> {
        // Nor in a test: it would be the sign-in of whoever runs it.
        if cfg!(any(target_os = "macos", test)) {
            return None;
        }
        Self::read_files(folder, account_file)
    }

    fn read_files(folder: &Path, account_file: &Path) -> Option<Self> {
        let json = |path: &Path| -> Option<Value> {
            let meta = std::fs::metadata(path).ok()?;
            // A pipe would block; a huge file is not a sign-in.
            if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
                return None;
            }
            serde_json::from_slice(&std::fs::read(path).ok()?).ok()
        };
        let credentials = json(&folder.join(".credentials.json"))?;
        let token = credentials["claudeAiOauth"]["accessToken"].as_str()?.trim();
        (!token.is_empty()).then(|| Self {
            token: token.to_owned(),
            organization: json(account_file).and_then(|config| {
                let id = config["oauthAccount"]["organizationUuid"].as_str()?.trim();
                (!id.is_empty()).then(|| id.to_owned())
            }),
        })
    }

    /// The banked resets, `None` when there are none to offer.
    pub(crate) fn credits(&self, api: Option<&str>) -> Option<ResetCredits> {
        let api = api.unwrap_or(CLAUDE_API);
        let url = Url::parse(&format!("{api}/api/oauth/usage?cedar_ember=1&skip_spend=1")).ok()?;
        let (status, body) = request(
            &url,
            &self.token,
            &CLAUDE_HEADERS,
            None,
            CLAUDE_READ_TIMEOUT,
        )
        .ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        claude_credits(&body["cedar_ember"], jiff::Timestamp::now().as_second())
    }

    pub(crate) fn claim(
        &self,
        api: Option<&str>,
        grant: &str,
        request_id: &str,
    ) -> Result<ResetDone, ResetFailure> {
        let settled = |message: &str| ResetFailure::Settled(message.to_owned());
        let unknown = || ResetFailure::Unknown("Claude could not redeem the reset.".into());
        if !is_grant(grant) {
            return Err(settled("Claude returned a malformed reset credit."));
        }
        let signed_out = || settled("Sign in to Claude again to redeem resets.");
        let organization = self.organization.as_deref().ok_or_else(signed_out)?;
        let api = api.unwrap_or(CLAUDE_API);
        let mut url = Url::parse(api).map_err(|_| unknown())?;
        url.path_segments_mut().map_err(|_| unknown())?.extend([
            "api",
            "organizations",
            organization,
            "reset_rate_limits",
        ]);
        let body = json!({
            "program": "cedar_ember",
            "grant_id": grant,
            "request_id": request_id,
        });
        let (status, body) = request(
            &url,
            &self.token,
            &CLAUDE_HEADERS,
            Some(&body),
            CLAUDE_CLAIM_TIMEOUT,
        )
        .map_err(|_| unknown())?;
        match status {
            429 => return Err(settled("Claude is rate limiting resets. Try again soon.")),
            401 | 403 => return Err(signed_out()),
            200..300 => {}
            _ => return Err(unknown()),
        }
        match body["result"].as_str() {
            Some("cooldown") => Err(settled("Claude resets are cooling down. Try again later.")),
            Some(code) => outcome(code)
                .map(|outcome| ResetDone {
                    outcome,
                    warning: None,
                })
                .ok_or_else(|| {
                    ResetFailure::Unknown(
                        "Claude could not confirm the reset. If you are still limited in a \
                         moment, try again."
                            .into(),
                    )
                }),
            None => Err(unknown()),
        }
    }
}

fn is_grant(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

/// The usable grants of Claude's `cedar_ember` block, by kind of reset.
fn claude_credits(block: &Value, now: i64) -> Option<ResetCredits> {
    if block["eligible"] != true {
        return None;
    }
    let ends = |grant: &Value| -> Option<i64> {
        let time: jiff::Timestamp = grant["ends_at"].as_str()?.parse().ok()?;
        Some(time.as_second())
    };
    let live: Vec<(&Value, &str, u64)> = block["grants"]
        .as_array()?
        .iter()
        .filter(|g| g["paused"] != true && g["usable_now"] == true)
        .filter(|g| g["ends_at"].is_null() || ends(g).is_some_and(|at| at > now))
        .filter_map(|g| {
            let id = g["id"].as_str().filter(|id| is_grant(id))?;
            Some((g, id, g["resets_left"].as_u64()?))
        })
        .collect();
    let kind = |grant: &Value| {
        if grant["gives_back_weekly"] == true {
            return 2;
        }
        match grant["type"].as_str() {
            Some("session") => 0,
            Some("weekly") => 1,
            Some("full") => 3,
            _ => {
                let clears = grant["clears"].as_array().map_or(&[][..], |c| c);
                let session = clears.iter().any(|c| c == "five_hour");
                let other = clears.iter().any(|c| c != "five_hour");
                match (session, other) {
                    (true, false) => 0,
                    (false, true) => 1,
                    _ => 3,
                }
            }
        }
    };
    let kinds = [
        ("5-hour reset", "Refills your 5-hour limit."),
        ("Weekly reset", "Refills your weekly limit."),
        (
            "Fable reset",
            "Refills your Fable allowance and gives back what Fable used on your weekly limit. \
             It doesn't reset your whole week.",
        ),
        ("Full reset", "Refills your 5-hour and weekly limits."),
    ];
    // Claude says which grant is next; without one there is nothing to use now.
    let next = block["next_grant_id"].as_str()?;
    let next = live.iter().find(|g| g.1 == next)?;
    let options = kinds
        .iter()
        .enumerate()
        .filter_map(|(ix, (label, description))| {
            let of_kind = || live.iter().filter(|g| g.2 > 0 && kind(g.0) == ix);
            let first = of_kind().next()?;
            Some(ResetOption {
                id: first.1.to_owned(),
                label,
                description,
                available: of_kind().map(|g| g.2).sum(),
                expires_at: ends(first.0),
            })
        })
        .collect();
    Some(ResetCredits {
        available: live.iter().map(|g| g.2).sum(),
        expires_at: ends(next.0),
        next: Some(next.1.to_owned()),
        options,
    })
}

#[cfg(test)]
mod tests;
