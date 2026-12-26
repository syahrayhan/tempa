//! Usage providers: account limits read from a server the user added, either an
//! HTTP source that answers in T3 Code's format or a CLIProxyAPI hub
//! (`UsageLimitSources.ts` and `cliproxyApi.ts`, MIT).
//!
//! The token lives in the secret store, under the address it was given for, and
//! travels on `curl`'s stdin. No redirect is followed, so it goes nowhere else.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::{Host, Url};

use crate::secrets::VarKind;
use crate::text_generation::{quoted, run};
use crate::{Engine, EnvVar, Error, ProviderUsage, Result, UsageAmount, UsageWindow};

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const HUB_TIMEOUT: Duration = Duration::from_secs(15);
/// The most one answer may weigh, as in T3.
const ANSWER_BYTES: u64 = 1024 * 1024;
/// How many accounts and windows of one answer are read.
const MAX_ACCOUNTS: usize = 32;
const MAX_WINDOWS: usize = 16;
const SESSION_MINUTES: u64 = 5 * 60;
const WEEK_MINUTES: u64 = 7 * 24 * 60;
const MONTH_MINUTES: u64 = 30 * 24 * 60;
const CODEX_API: &str = "https://chatgpt.com/backend-api/wham";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LimitSourceKind {
    Http,
    Hub,
}

/// One server the user added, as the settings keep it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitSource {
    pub id: String,
    pub kind: LimitSourceKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub url: String,
    /// The bearer token or management key: its value is in the secret store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<EnvVar>,
}

impl LimitSource {
    /// The label, or the server's host.
    pub fn name(&self) -> String {
        let label = self.label.trim();
        if !label.is_empty() {
            return label.to_owned();
        }
        let url = Url::parse(&self.url).ok();
        url.and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "Usage source".to_owned())
    }

    /// Where the token is kept. It names the server, so an address changed
    /// behind the app's back finds no token.
    fn scope(&self) -> String {
        let origin = Url::parse(&self.url)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default();
        format!("limit-source/{}/{origin}", self.id)
    }
}

/// Banked resets of one account's limits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResetCredits {
    pub available: u64,
    /// When the next one lapses, in Unix seconds.
    pub expires_at: Option<i64>,
    /// The one a reset would spend.
    pub next: Option<String>,
    /// Claude's kinds of reset, each spent by its own id.
    pub options: Vec<ResetOption>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetOption {
    pub id: String,
    pub label: &'static str,
    pub description: &'static str,
    pub available: u64,
    pub expires_at: Option<i64>,
}

/// One account a source reported.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceAccount {
    pub id: String,
    pub label: String,
    /// The agent it belongs to, when the source says.
    pub provider: Option<String>,
    /// The agent's account it is tied to, as a provider scope.
    pub scope: Option<String>,
    pub usage: ProviderUsage,
    pub credits: Option<ResetCredits>,
}

/// What one source answered.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceReading {
    pub source: String,
    pub name: String,
    pub kind: LimitSourceKind,
    pub accounts: Vec<SourceAccount>,
    pub error: Option<String>,
    /// Kinds of hub accounts that Perihelion cannot read.
    pub unread: Vec<String>,
    /// Accounts past the number that is read.
    pub not_shown: usize,
}

#[derive(Default)]
struct Accounts {
    accounts: Vec<SourceAccount>,
    unread: Vec<String>,
    not_shown: usize,
}

fn link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_link_local(),
        IpAddr::V6(ip) => {
            ip.to_ipv4_mapped().is_some_and(|ip| ip.is_link_local())
                || ip.segments()[0] & 0xffc0 == 0xfe80
        }
    }
}

pub(crate) fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// An address a token may be sent to: `https`, or `http` to this computer, with
/// nothing in it that could be a secret and no link-local host.
pub(crate) fn source_url(text: &str) -> std::result::Result<Url, String> {
    let refused =
        || "Enter an address that starts with https://, or http:// for this computer.".to_owned();
    let url = Url::parse(text.trim()).map_err(|_| refused())?;
    let secure = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(refused()),
    };
    if url.host().is_none() || (!secure && !loopback(&url)) {
        return Err(refused());
    }
    let signed = !url.username().is_empty() || url.password().is_some();
    if signed || url.query().is_some() || url.fragment().is_some() {
        return Err(
            "Leave sign-ins, query text and # out of the address: put the token in its own field."
                .to_owned(),
        );
    }
    let link = match url.host() {
        Some(Host::Ipv4(ip)) => link_local(ip.into()),
        Some(Host::Ipv6(ip)) => link_local(ip.into()),
        _ => false,
    };
    if link {
        return Err("Perihelion does not call link-local addresses.".to_owned());
    }
    Ok(url)
}

/// One GET, or a POST of `body`, with `token` as the bearer: the status and the
/// answer's JSON (`Null` when it is none). An error is a sentence that holds
/// neither the address nor the token.
pub(crate) fn request(
    url: &Url,
    token: &str,
    headers: &[&str],
    body: Option<&Value>,
    timeout: Duration,
) -> std::result::Result<(u16, Value), String> {
    send("", url, token, headers, body, timeout)
}

/// [`request`] with another `method`; empty leaves curl to pick it.
pub(crate) fn send(
    method: &str,
    url: &Url,
    token: &str,
    headers: &[&str],
    body: Option<&Value>,
    timeout: Duration,
) -> std::result::Result<(u16, Value), String> {
    let unreached = || "Couldn't reach the server.".to_owned();
    // A name can point where the address itself may not.
    let found = url.socket_addrs(|| None).map_err(|_| unreached())?;
    if found.iter().any(|address| link_local(address.ip())) {
        return Err("Perihelion does not call link-local addresses.".to_owned());
    }
    if token.chars().any(char::is_control) {
        return Err("The token has characters that can't be sent.".to_owned());
    }
    let mut config = format!("url = {}\n", quoted(url.as_str()));
    let mut line = |name: &str, value: &str| {
        config.push_str(&format!("{name} = {}\n", quoted(value)));
    };
    line("header", "Accept: application/json");
    if !method.is_empty() {
        line("request", method);
    }
    for header in headers {
        line("header", header);
    }
    if !token.is_empty() {
        line("header", &format!("Authorization: Bearer {token}"));
    }
    if let Some(body) = body {
        line("header", "Content-Type: application/json");
        // Serialized JSON has no raw line break, so it stays one config line.
        line("data-raw", &body.to_string());
    }
    let curl = if Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let mut command = Command::new(curl);
    // `-q` first: no user curlrc. Redirects are not followed without `--location`.
    command.args(["-q", "--silent", "--globoff", "--config", "-"]);
    command.args(["--proto", &format!("={}", url.scheme())]);
    // This computer is never reached through a proxy, which would see the token.
    if loopback(url) {
        command.args(["--noproxy", "*"]);
    }
    command.args(["--max-time", &timeout.as_secs().max(1).to_string()]);
    command.args(["--max-filesize", &ANSWER_BYTES.to_string()]);
    command.args(["--write-out", "\n%{http_code}"]);
    let out = run(
        "The server",
        &mut command,
        Some(config.into_bytes()),
        timeout + Duration::from_secs(2),
        ANSWER_BYTES + 16,
    )?;
    if !out.status.success() {
        return Err(unreached());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", &text));
    let status = status.trim().parse().unwrap_or(0);
    Ok((status, serde_json::from_str(body).unwrap_or_default()))
}

/// The answer's JSON of a [`request`] that must succeed.
fn call(
    url: &Url,
    token: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> std::result::Result<Value, String> {
    match request(url, token, &[], body, timeout)? {
        (200..300, Value::Null) => Err("The server's answer could not be read.".to_owned()),
        (200..300, answer) => Ok(answer),
        (300..400, _) => {
            Err("The server answered with a redirect, which Perihelion does not follow.".to_owned())
        }
        (status, _) => Err(format!("The server answered with HTTP {status}.")),
    }
}

/// Whether `c` changes the order the text around it is shown in.
pub fn reorders_text(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Text of an answer that may be shown: short, one line, not blank.
fn text(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    let hidden = |c: char| c.is_control() || reorders_text(c);
    let plain = !text.is_empty() && !text.chars().any(hidden);
    plain.then(|| text.chars().take(120).collect())
}

fn seconds(value: &Value) -> Option<i64> {
    let time: jiff::Timestamp = value.as_str()?.parse().ok()?;
    Some(time.as_second()).filter(|s| *s > 0)
}

fn reported(source: &'static str, windows: Vec<UsageWindow>) -> ProviderUsage {
    if windows.is_empty() {
        ProviderUsage::Unavailable {
            reason: "No usage window reported.",
        }
    } else {
        ProviderUsage::Reported {
            source,
            windows,
            credits: None,
        }
    }
}

/// The accounts of an HTTP source's `{"version": 1, "accounts": [...]}`. The
/// provider id of `providerInstanceId` comes back as `provider`, the whole of it
/// as `scope`.
fn http_accounts(answer: &Value) -> Option<Vec<SourceAccount>> {
    if answer["version"] != 1 {
        return None;
    }
    let accounts = answer["accounts"].as_array()?;
    accounts
        .iter()
        .take(MAX_ACCOUNTS)
        .map(|account| {
            let windows = account["windows"]
                .as_array()?
                .iter()
                .take(MAX_WINDOWS)
                .map(|window| {
                    let used = window["usedPercent"].as_f64()?;
                    if !(0.0..=100.0).contains(&used) {
                        return None;
                    }
                    Some(UsageWindow {
                        label: text(&window["label"])?,
                        amount: UsageAmount::UsedPercent(used),
                        window_minutes: None,
                        resets_at: seconds(&window["resetsAt"]),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            let instance = text(&account["providerInstanceId"]);
            Some(SourceAccount {
                id: text(&account["id"])?,
                label: text(&account["label"])?,
                provider: instance
                    .as_ref()
                    .map(|id| id.split('@').next().unwrap_or(id).to_owned()),
                scope: instance,
                usage: reported("HTTP usage source", windows),
                credits: None,
            })
        })
        .collect()
}

/// A CLIProxyAPI hub, and the key that manages it.
pub(crate) struct Hub {
    base: Url,
    key: String,
}

impl Hub {
    pub(crate) fn new(url: &str, key: String) -> std::result::Result<Self, String> {
        let mut base = source_url(url)?;
        // Users often paste the hub's web panel address.
        let path = base.path().trim_end_matches('/');
        let path = path.strip_suffix("/management.html").unwrap_or(path);
        let path = format!("{}/", path.trim_end_matches('/'));
        base.set_path(&path);
        Ok(Self { base, key })
    }

    pub(crate) fn management(
        &self,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> std::result::Result<Value, String> {
        let url = self
            .base
            .join(&format!("v0/management/{path}"))
            .map_err(|_| "The hub's address is not valid.".to_owned())?;
        call(&url, &self.key, body, timeout)
    }

    pub(crate) fn auth_files(&self) -> std::result::Result<Vec<Value>, String> {
        let answer = self.management("auth-files", None, HUB_TIMEOUT)?;
        answer["files"]
            .as_array()
            .cloned()
            .ok_or_else(|| "The hub could not list accounts.".to_owned())
    }

    /// Sends one request to the provider with the account's own token, which the
    /// hub puts in place of `$TOKEN$`. Returns the provider's status and body.
    pub(crate) fn api_call(
        &self,
        account: &Value,
        url: &str,
        data: Option<&Value>,
    ) -> std::result::Result<(u64, Value), String> {
        let mut header = if account["provider"] == "claude" {
            json!({
                "Authorization": "Bearer $TOKEN$",
                "anthropic-beta": "oauth-2025-04-20",
                // The usage endpoint can refuse a request without it.
                "User-Agent": "claude-code/2.1.273",
            })
        } else {
            json!({
                "Authorization": "Bearer $TOKEN$",
                "Content-Type": "application/json",
                "OpenAI-Beta": "codex-1",
                "Originator": "Codex Desktop",
            })
        };
        if let Some(id) = account["id_token"]["chatgpt_account_id"].as_str() {
            header["Chatgpt-Account-Id"] = id.into();
        }
        let mut body = json!({
            "auth_index": account["auth_index"],
            "method": if data.is_some() { "POST" } else { "GET" },
            "url": url,
            "header": header,
        });
        if let Some(data) = data {
            body["data"] = data.to_string().into();
        }
        let answer = self.management("api-call", Some(&body), HUB_TIMEOUT)?;
        let status = answer["status_code"]
            .as_u64()
            .ok_or("The hub returned an unexpected answer.")?;
        let body = answer["body"].as_str().unwrap_or_default();
        Ok((status, serde_json::from_str(body).unwrap_or_default()))
    }

    fn get(&self, account: &Value, url: &str) -> std::result::Result<Value, &'static str> {
        match self.api_call(account, url, None) {
            Ok((200..300, body)) => Ok(body),
            Ok((429, _)) => Err("The provider is rate-limiting usage checks for this account."),
            Ok(_) => Err("The provider refused the hub's request."),
            Err(_) => Err("The hub could not read this account's usage."),
        }
    }

    fn read_account(&self, account: &Value, label: String) -> Option<SourceAccount> {
        let id = text(&account["id"])?;
        let codex = account["provider"] == "codex";
        let provider = if codex { "codex" } else { "claude-code" };
        let mut credits = None;
        let usage = if codex {
            match self.get(account, &format!("{CODEX_API}/usage")) {
                Ok(usage) => {
                    let now = jiff::Timestamp::now().as_second();
                    let claimed = &account["id_token"];
                    let plan = [
                        &usage["plan_type"],
                        &claimed["plan_type"],
                        &claimed["chatgpt_plan_type"],
                    ]
                    .into_iter()
                    .find_map(text);
                    credits = self.codex_credits(account, now);
                    reported("Usage hub", codex_windows(&usage, plan.as_deref(), now))
                }
                Err(reason) => ProviderUsage::Unavailable { reason },
            }
        } else {
            match self.get(account, "https://api.anthropic.com/api/oauth/usage") {
                Ok(usage) => claude_usage(&usage),
                Err(reason) => ProviderUsage::Unavailable { reason },
            }
        };
        Some(SourceAccount {
            id,
            label,
            provider: Some(provider.to_owned()),
            scope: None,
            usage,
            credits,
        })
    }

    /// The account's unused Codex reset credits, the first to lapse in front.
    fn codex_credits(&self, account: &Value, now: i64) -> Option<ResetCredits> {
        let list = self
            .get(account, &format!("{CODEX_API}/rate-limit-reset-credits"))
            .ok()?;
        let mut credits: Vec<(i64, String)> = list["credits"]
            .as_array()?
            .iter()
            .filter(|c| c["reset_type"] == "codex_rate_limits" && c["status"] == "available")
            .filter_map(|c| Some((seconds(&c["expires_at"])?, text(&c["id"])?)))
            .filter(|(expires, _)| *expires > now)
            .collect();
        credits.sort();
        Some(ResetCredits {
            available: credits.len() as u64,
            expires_at: credits.first().map(|c| c.0),
            next: credits.first().map(|c| c.1.clone()),
            options: Vec::new(),
        })
    }

    /// Every account the hub pools that Perihelion can read, and the kinds of
    /// the others.
    fn read(&self) -> std::result::Result<Accounts, String> {
        let files = self.auth_files()?;
        let enabled = files.iter().filter(|a| a["disabled"] != true);
        let (mut readable, other): (Vec<&Value>, Vec<&Value>) =
            enabled.partition(|a| a["provider"] == "codex" || a["provider"] == "claude");
        // Not in the hub's order, which may change: labels can end in a number.
        readable.sort_by_key(|a| text(&a["id"]));
        let mut unread: Vec<String> = other.iter().filter_map(|a| text(&a["provider"])).collect();
        unread.sort();
        unread.dedup();
        let not_shown = readable.len().saturating_sub(MAX_ACCOUNTS);
        let labels = labels(&readable[..readable.len() - not_shown]);
        let accounts = std::thread::scope(|scope| {
            let reads: Vec<_> = readable
                .into_iter()
                .zip(labels)
                .map(|(account, label)| scope.spawn(move || self.read_account(account, label)))
                .collect();
            reads
                .into_iter()
                .filter_map(|read| read.join().ok().flatten())
                .collect()
        });
        Ok(Accounts {
            accounts,
            unread,
            not_shown,
        })
    }
}

/// What each pooled account is called: its agent and its address with only the
/// host and the first letter left. Two that would look alike show as much more
/// of the name's start as tells them apart, or else of its end (`codex1` and
/// `codex2`), never all of a name, and then a number: a reset credit is spent by
/// what the row says.
fn labels(accounts: &[&Value]) -> Vec<String> {
    let parts: Vec<(&str, Option<String>)> = accounts
        .iter()
        .map(|account| {
            let codex = account["provider"] == "codex";
            let agent = if codex { "Codex" } else { "Claude Code" };
            (agent, text(&account["email"]))
        })
        .collect();
    // Cut so that what tells two rows apart stays within a row's title.
    let split = |email: &Option<String>| -> Option<(String, String)> {
        let (name, host) = email.as_deref()?.split_once('@')?;
        Some((name.to_owned(), host.chars().take(32).collect()))
    };
    let mut seen: HashMap<String, usize> = HashMap::new();
    parts
        .iter()
        .map(|(agent, email)| {
            let label = match (split(email), email) {
                (Some((name, host)), _) => {
                    let shown = |name: &str, (head, tail): (usize, usize)| {
                        let start: String = name.chars().take(head).collect();
                        let end = name.chars().count().saturating_sub(tail);
                        format!("{start}…{}", name.chars().skip(end).collect::<String>())
                    };
                    let alone = |cut: &(usize, usize)| {
                        !parts.iter().any(|(other, email)| {
                            other == agent
                                && split(email).is_some_and(|(n2, h2)| {
                                    h2 == host
                                        && n2 != name
                                        && shown(&n2, *cut) == shown(&name, *cut)
                                })
                        })
                    };
                    let most = name.chars().count().min(24);
                    let first = most.saturating_sub(1).min(1);
                    let cut = (first..most)
                        .map(|n| (n, 0))
                        .chain((2..most).map(|n| (1, n - 1)))
                        .find(alone)
                        .unwrap_or((first, 0));
                    format!("{agent} · {}@{host}", shown(&name, cut))
                }
                (None, Some(_)) => format!("{agent} · account"),
                (None, None) => (*agent).to_owned(),
            };
            let count = seen.entry(label.clone()).or_default();
            *count += 1;
            match *count {
                1 => label,
                n => format!("{label} ({n})"),
            }
        })
        .collect()
}

/// The windows of Codex's `wham/usage`.
fn codex_windows(usage: &Value, plan: Option<&str>, now: i64) -> Vec<UsageWindow> {
    let first = match plan {
        Some("free" | "go") => MONTH_MINUTES,
        _ => SESSION_MINUTES,
    };
    [
        ("primary_window", first),
        ("secondary_window", WEEK_MINUTES),
    ]
    .into_iter()
    .filter_map(|(key, fallback)| {
        let window = &usage["rate_limit"][key];
        let used = window["used_percent"].as_f64()?;
        let minutes = window["limit_window_seconds"]
            .as_u64()
            .map_or(fallback, |seconds| seconds / 60);
        let label = match minutes {
            MONTH_MINUTES.. => "Monthly",
            WEEK_MINUTES.. => "Weekly",
            _ => "Session",
        };
        let after = window["reset_after_seconds"].as_i64().filter(|s| *s > 0);
        Some(UsageWindow {
            label: label.to_owned(),
            amount: UsageAmount::UsedPercent(used.clamp(0., 100.)),
            window_minutes: Some(minutes),
            resets_at: window["reset_at"]
                .as_i64()
                .or_else(|| after.map(|s| now.saturating_add(s)))
                .filter(|at| *at > 0),
        })
    })
    .collect()
}

/// Anthropic's usage answer, read as Claude Code's own `get_usage`.
fn claude_usage(usage: &Value) -> ProviderUsage {
    let scoped: Vec<Value> = usage["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_WINDOWS)
        .filter(|limit| limit["kind"] == "weekly_scoped" && limit["percent"].is_number())
        .filter_map(|limit| {
            Some(json!({
                "display_name": text(&limit["scope"]["model"]["display_name"])?,
                "utilization": limit["percent"],
                "resets_at": limit["resets_at"],
            }))
        })
        .collect();
    crate::provider_usage::parse_claude(&json!({
        "rate_limits": {
            "five_hour": usage["five_hour"],
            "seven_day": usage["seven_day"],
            "model_scoped": scoped,
            "spend": usage["spend"],
            "extra_usage": usage["extra_usage"],
        }
    }))
}

impl Engine {
    /// Adds a source and keeps its token in the secret store. A hub needs one.
    pub fn add_limit_source(
        &self,
        kind: LimitSourceKind,
        label: &str,
        url: &str,
        token: &str,
    ) -> Result<()> {
        let url = source_url(url).map_err(Error::Invalid)?;
        let token = token.trim();
        if kind == LimitSourceKind::Hub && token.is_empty() {
            return Err(Error::Invalid("Enter the hub's management key.".into()));
        }
        let mut source = LimitSource {
            id: uuid::Uuid::now_v7().simple().to_string(),
            kind,
            label: label.trim().chars().take(80).collect(),
            url: url.into(),
            token: None,
        };
        let scope = source.scope();
        let _writing = self.secrets_write();
        if !token.is_empty() {
            let row = EnvVar {
                name: "Authorization".into(),
                value: token.into(),
                sensitive: true,
                ..EnvVar::default()
            };
            source.token = self
                .store_vars(&scope, VarKind::Header, &[], vec![row])?
                .pop();
        }
        let row = source.token.clone();
        let saved = self.update_usage_settings(|usage| usage.limit_sources.push(source));
        if saved.is_err() {
            self.drop_secrets(&scope, row.as_slice(), &[]);
        }
        saved
    }

    /// Removes a source and its token.
    pub fn remove_limit_source(&self, id: &str) -> Result<()> {
        let _writing = self.secrets_write();
        let sources = self.settings()?.usage.limit_sources;
        let Some(source) = sources.iter().find(|s| s.id == id) else {
            return Ok(());
        };
        self.delete_secrets(&source.scope(), source.token.as_slice())?;
        self.update_usage_settings(|usage| usage.limit_sources.retain(|s| s.id != id))
    }

    pub(crate) fn source_token(&self, source: &LimitSource) -> Result<String> {
        let values = self.load_vars(&source.scope(), source.token.as_slice())?;
        Ok(values.into_iter().next().map(|v| v.1).unwrap_or_default())
    }

    /// Asks every source for its accounts. Blocking: call it off the UI thread.
    pub fn read_limit_sources(&self) -> Vec<SourceReading> {
        let sources = self
            .settings()
            .map(|settings| settings.usage.limit_sources)
            .unwrap_or_default();
        std::thread::scope(|scope| {
            let reads: Vec<_> = sources
                .iter()
                .map(|source| scope.spawn(move || self.read_limit_source(source)))
                .collect();
            reads.into_iter().filter_map(|r| r.join().ok()).collect()
        })
    }

    pub(crate) fn read_limit_source(&self, source: &LimitSource) -> SourceReading {
        let began = crate::reset_credits::tick();
        let read = || -> std::result::Result<Accounts, String> {
            let token = self.source_token(source).map_err(|e| e.to_string())?;
            match source.kind {
                LimitSourceKind::Http => {
                    let url = source_url(&source.url)?;
                    let answer = call(&url, &token, None, HTTP_TIMEOUT)?;
                    let mut accounts = http_accounts(&answer)
                        .ok_or("The server's answer is not in the usage format.")?;
                    for account in &mut accounts {
                        account.scope =
                            account.scope.take().and_then(|id| self.instance_named(&id));
                    }
                    let total = answer["accounts"].as_array().map_or(0, Vec::len);
                    Ok(Accounts {
                        accounts,
                        unread: Vec::new(),
                        not_shown: total.saturating_sub(MAX_ACCOUNTS),
                    })
                }
                LimitSourceKind::Hub if token.is_empty() => {
                    Err("No management key is saved.".to_owned())
                }
                LimitSourceKind::Hub => Hub::new(&source.url, token)?.read(),
            }
        };
        let (read, error) = match read() {
            Ok(read) => (read, None),
            Err(error) => (Accounts::default(), Some(error)),
        };
        let Accounts {
            accounts,
            unread,
            not_shown,
        } = read;
        for account in &accounts {
            if source.kind == LimitSourceKind::Hub
                && matches!(account.usage, ProviderUsage::Reported { .. })
            {
                self.account_read(&format!("hub:{}:{}", source.id, account.id), began);
            }
        }
        SourceReading {
            source: source.id.clone(),
            name: source.name(),
            kind: source.kind,
            accounts,
            error,
            unread,
            not_shown,
        }
    }

    /// The provider scope `id` names: an agent's id for its terminal login, or
    /// `agent@account` with the account's name or id.
    fn instance_named(&self, id: &str) -> Option<String> {
        let Some((provider, account)) = id.split_once('@') else {
            return Some(id.to_owned());
        };
        let accounts = self.provider_accounts(provider).ok()?;
        let found = accounts
            .iter()
            .find(|a| a.id == account || a.label.eq_ignore_ascii_case(account))?;
        Some(perihelion_core::provider_scope(provider, Some(&found.id)))
    }
}

#[cfg(test)]
pub(crate) mod tests;
