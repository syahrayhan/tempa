//! Token usage and cost from the agents' own local histories, as T3 Code's
//! Usage page counts them.
//!
//! Nothing is read for an agent until the user allowed it
//! ([`UsageSettings::access`]). What is read and kept are counts, model names,
//! session ids and times, never message text.

mod databases;
mod pricing;
mod report;
mod scan;
mod transcripts;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use pricing::{CostByType, ModelPrice, RateTable};
pub use report::{
    ModelTotals, Period, ProviderTotals, Savings, UsageRange, UsageReport, UsageTotals,
    format_percent, format_tokens, format_usd, usage_report,
};
pub(crate) use scan::lines;
pub use scan::{SourceState, UsageSource};

use crate::error::Result;
use crate::{AgentChoice, AppSettings, Engine};

/// The agents whose histories can be read.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum UsageProvider {
    #[default]
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    Pi,
    Copilot,
    Muse,
    Cursor,
}

impl UsageProvider {
    pub const ALL: [UsageProvider; 8] = [
        Self::Claude,
        Self::Codex,
        Self::OpenCode,
        Self::Antigravity,
        Self::Pi,
        Self::Copilot,
        Self::Muse,
        Self::Cursor,
    ];

    /// Perihelion's provider id.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
            // Added from the ACP Registry: its Copilot entry.
            Self::Copilot => "registry-github-copilot-cli",
            Self::Muse => "muse",
            Self::Cursor => "cursor",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Antigravity => "Antigravity",
            Self::Pi => "Pi",
            Self::Copilot => "GitHub Copilot",
            Self::Muse => "Muse Code",
            Self::Cursor => "Cursor",
        }
    }

    /// What allowing it reads, for the permission question.
    pub fn reads(self) -> &'static str {
        match self {
            Self::Claude => {
                "Reads token counts from Claude Code's session files, and uses its sign-in to show limits."
            }
            Self::Codex => {
                "Reads token counts from Codex's session files, and uses its sign-in to show limits."
            }
            Self::OpenCode => {
                "Reads token counts from OpenCode's database, and its Go key to show limits."
            }
            Self::Antigravity => {
                "Reads token counts from Antigravity's conversations, and uses its sign-in to show limits."
            }
            Self::Pi => "Reads token counts from Pi's session files.",
            Self::Copilot => "Reads token counts from GitHub Copilot's session files.",
            Self::Muse => "Reads token counts from Muse Code's session files.",
            Self::Cursor => "Uses the CURSOR_API_KEY set for Cursor in Settings to show limits.",
        }
    }

    /// Whether it keeps a history here that can be read.
    pub fn has_history(self) -> bool {
        self != Self::Cursor
    }

    /// Whether its account limits can be read.
    pub fn has_limits(self) -> bool {
        !matches!(self, Self::Pi | Self::Copilot | Self::Muse)
    }

    /// Whether to ask about it. The first four are always asked about; the
    /// others only when they are among `agents`, switched on and installed.
    pub fn offered(self, agents: &[AgentChoice]) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::OpenCode | Self::Antigravity
        ) || agents
            .iter()
            .any(|agent| !agent.offline && agent.available && agent.provider == self.id())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Speed {
    #[default]
    Standard,
    Fast,
    Ultrafast,
}

/// `reasoning` is part of `output`; input is the three other counts together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tokens {
    #[serde(rename = "i")]
    pub input: u64,
    #[serde(rename = "r")]
    pub cached: u64,
    #[serde(rename = "w")]
    pub cache_write: u64,
    #[serde(rename = "o")]
    pub output: u64,
    #[serde(rename = "t")]
    pub reasoning: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        [self.input, self.cached, self.cache_write, self.output]
            .into_iter()
            .fold(0, u64::saturating_add)
    }

    pub fn add(&mut self, other: &Tokens) {
        self.input = self.input.saturating_add(other.input);
        self.cached = self.cached.saturating_add(other.cached);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.output = self.output.saturating_add(other.output);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
    }

    fn max(&mut self, other: &Tokens) {
        self.input = self.input.max(other.input);
        self.cached = self.cached.max(other.cached);
        self.cache_write = self.cache_write.max(other.cache_write);
        self.output = self.output.max(other.output);
        self.reasoning = self.reasoning.max(other.reasoning);
    }
}

/// One billed request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    #[serde(rename = "p")]
    pub provider: UsageProvider,
    /// Unix milliseconds.
    #[serde(rename = "a")]
    pub time: i64,
    #[serde(rename = "m")]
    pub model: String,
    /// The name the price table knows, when it differs.
    #[serde(rename = "n", skip_serializing_if = "Option::is_none")]
    pub rate_model: Option<String>,
    #[serde(rename = "s")]
    pub session: String,
    #[serde(rename = "u")]
    pub tokens: Tokens,
    /// The part of `cache_write` kept for an hour.
    #[serde(rename = "h")]
    pub hour_writes: u64,
    /// The cost the agent reported itself.
    #[serde(rename = "c", skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(rename = "v")]
    pub speed: Speed,
    /// Copies of one request share a key.
    #[serde(rename = "k", skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(rename = "q", skip_serializing_if = "Vec::is_empty")]
    pub alt_keys: Vec<String>,
}

impl Record {
    fn empty(provider: UsageProvider, time: i64) -> Self {
        Self {
            provider,
            time,
            ..Self::default()
        }
    }
}

/// A model to keep or drop, for one agent or any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelector {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelFilter {
    /// `None` keeps every model.
    pub include: Option<Vec<ModelSelector>>,
    pub exclude: Vec<ModelSelector>,
}

impl ModelFilter {
    /// Adds `model`, of one agent or of any, to the list of counted or left-out
    /// models. A blank or listed one changes nothing.
    pub fn add(&mut self, include: bool, provider: Option<UsageProvider>, model: &str) {
        let selector = ModelSelector {
            provider: provider.map(|p| p.id().into()),
            model: model.trim().into(),
        };
        if selector.model.is_empty() {
            return;
        }
        let list = if include {
            self.include.get_or_insert_default()
        } else {
            &mut self.exclude
        };
        if !list.contains(&selector) {
            list.push(selector);
        }
    }

    pub fn remove(&mut self, include: bool, selector: &ModelSelector) {
        if !include {
            self.exclude.retain(|held| held != selector);
        } else if let Some(list) = &mut self.include {
            list.retain(|held| held != selector);
            // An empty list of counted models would count nothing.
            if list.is_empty() {
                self.include = None;
            }
        }
    }

    /// Excludes every name of a model row.
    pub fn hide(&mut self, provider: UsageProvider, models: &[String]) {
        for model in models {
            let selector = ModelSelector {
                provider: Some(provider.id().into()),
                model: model.clone(),
            };
            if !self.exclude.contains(&selector) {
                self.exclude.push(selector);
            }
        }
    }
}

/// Days of scanned history kept by default, as T3 Code does. It outlives
/// Claude Code's own 30-day cleanup.
pub const DEFAULT_RETENTION_DAYS: u32 = 92;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageSettings {
    /// Provider id → whether its history may be read. Absent: not asked yet.
    pub access: BTreeMap<String, bool>,
    /// Days of scanned history kept; 0 keeps everything.
    pub retention_days: u32,
    /// Model → the price the user set.
    pub prices: BTreeMap<String, ModelPrice>,
    /// "Map to": model → the model its usage counts as.
    pub aliases: BTreeMap<String, String>,
    pub model_filter: ModelFilter,
    /// Usage providers the user added.
    pub limit_sources: Vec<crate::LimitSource>,
}

// Prices come from JSON or a validated form, neither of which holds a NaN.
impl Eq for UsageSettings {}

impl Default for UsageSettings {
    fn default() -> Self {
        Self {
            access: BTreeMap::new(),
            retention_days: DEFAULT_RETENTION_DAYS,
            prices: BTreeMap::new(),
            aliases: BTreeMap::new(),
            model_filter: ModelFilter::default(),
            limit_sources: Vec::new(),
        }
    }
}

impl UsageSettings {
    pub fn allowed(&self, provider: UsageProvider) -> bool {
        self.access.get(provider.id()) == Some(&true)
    }

    /// Agents offered among `agents` the user has not answered for yet.
    pub fn unasked(&self, agents: &[AgentChoice]) -> Vec<UsageProvider> {
        UsageProvider::ALL
            .into_iter()
            .filter(|p| !self.access.contains_key(p.id()) && p.offered(agents))
            .collect()
    }
}

/// What one scan read.
#[derive(Debug, Default)]
pub struct UsageScan {
    /// Every kept request of the allowed agents, copies counted once.
    pub records: Vec<Record>,
    pub sources: Vec<UsageSource>,
}

/// Everything the Usage page draws, from one scan.
#[derive(Debug, Default)]
pub struct UsageData {
    pub settings: UsageSettings,
    /// One per [`UsageRange::ALL`], in that order.
    pub reports: Vec<UsageReport>,
    pub sources: Vec<UsageSource>,
}

const HISTORY_FILE: &str = "usage-history.json";

impl Engine {
    /// Reads what changed in the histories of the allowed agents. Blocking:
    /// call it off the UI thread.
    pub fn scan_usage(&self) -> Result<UsageScan> {
        let AppSettings {
            usage: settings,
            provider_env,
            ..
        } = self.settings()?;
        // Asked again during the scan: the user may refuse an agent meanwhile.
        let allowed = || self.allowed_usage();
        let live = allowed()?;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let mut sources = Vec::new();
        for provider in UsageProvider::ALL {
            if !live.contains(&provider) || !provider.has_history() {
                continue;
            }
            // A folder set for the agent in Settings is where its chats write.
            let rows = provider_env.get(provider.id()).map_or(&[][..], |v| v);
            let env = |key: &str| {
                rows.iter()
                    .find(|row| row.name == key && !row.sensitive)
                    .map(|row| row.value.clone())
                    .or_else(|| std::env::var(key).ok())
            };
            let folders = scan::folder_vars(provider);
            // An agent's own variable wins over the general one.
            let set = |key| {
                env(key).is_some_and(|dirs| dirs.split(',').any(|dir| !dir.trim().is_empty()))
            };
            let absolute = |dir: &str| dir.starts_with("~/") || Path::new(dir).is_absolute();
            let overridden = match provider {
                UsageProvider::OpenCode if set("OPENCODE_DATA_DIR") => Some("XDG_DATA_HOME"),
                // `scan::sources` passes over a relative one.
                UsageProvider::Pi
                    if env("PI_CODING_AGENT_SESSION_DIR")
                        .is_some_and(|dir| absolute(dir.trim())) =>
                {
                    Some("PI_CODING_AGENT_DIR")
                }
                _ => None,
            };
            let hides = |row: &crate::EnvVar| {
                row.sensitive
                    && folders.contains(&row.name.as_str())
                    && overridden != Some(row.name.as_str())
            };
            sources.push(scan::Sources {
                hidden: rows.iter().any(hides),
                ..scan::sources(
                    provider,
                    &home,
                    &env,
                    &self.data_dir().join("accounts").join(provider.id()),
                )
            });
        }
        let cutoff = match settings.retention_days {
            0 => i64::MIN,
            days => jiff::Timestamp::now().as_millisecond() - i64::from(days) * 86_400_000,
        };
        let history = self.data_dir().join(HISTORY_FILE);
        let (records, sources) = scan::scan(&history, &sources, cutoff, &allowed)?;
        Ok(UsageScan { records, sources })
    }

    /// The agents whose histories may be read: allowed, and not switched off on
    /// every instance they have.
    fn allowed_usage(&self) -> Result<Vec<UsageProvider>> {
        let settings = self.settings()?;
        let mut allowed = Vec::new();
        for provider in UsageProvider::ALL {
            // Asked before every file: skip the lookups for a refused agent.
            if !settings.usage.allowed(provider) {
                continue;
            }
            let accounts = self.provider_accounts(provider.id())?;
            if crate::instances(provider.id(), &accounts).any(|account| {
                let account = account.map(|a| a.id.as_str());
                settings.reads_usage(&perihelion_core::provider_scope(provider.id(), account))
            }) {
                allowed.push(provider);
            }
        }
        Ok(allowed)
    }

    /// Removes the stored history of agents that are no longer allowed. It
    /// waits for a running scan, so call it off the UI thread.
    pub fn purge_usage(&self) -> Result<()> {
        scan::purge(&self.data_dir().join(HISTORY_FILE), &|| {
            self.allowed_usage()
        })
    }

    /// Scans, then totals every range. Blocking: call it off the UI thread.
    pub fn usage_data(&self) -> Result<UsageData> {
        let scan = self.scan_usage()?;
        let settings = self.settings()?.usage;
        let now = jiff::Timestamp::now().as_millisecond();
        let zone = jiff::tz::TimeZone::system();
        let reports = UsageRange::ALL
            .into_iter()
            .map(|range| {
                usage_report(
                    &scan.records,
                    &settings,
                    RateTable::built_in(),
                    range,
                    now,
                    &zone,
                )
            })
            .collect();
        Ok(UsageData {
            settings,
            reports,
            sources: scan.sources,
        })
    }

    /// Whether keeping `days` days (0: everything) would delete stored history.
    /// Blocking: call it off the UI thread.
    pub fn usage_history_past(&self, days: u32) -> Result<bool> {
        if days == 0 {
            return Ok(false);
        }
        let cutoff = jiff::Timestamp::now().as_millisecond() - i64::from(days) * 86_400_000;
        scan::holds_older(&self.data_dir().join(HISTORY_FILE), cutoff)
    }

    /// The only way the app changes usage settings; a settings page saving its
    /// older copy keeps what is stored.
    pub fn update_usage_settings(&self, change: impl FnOnce(&mut UsageSettings)) -> Result<()> {
        self.update_settings(|settings| change(&mut settings.usage))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_to_asking_and_ninety_two_days() {
        let settings: UsageSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.retention_days, 92);
        assert_eq!(settings.unasked(&[]), UsageProvider::ALL[..4]);
        assert!(!settings.allowed(UsageProvider::Claude));
    }

    #[test]
    fn a_model_is_counted_or_left_out_once_and_an_emptied_list_counts_all() {
        let mut filter = ModelFilter::default();
        filter.add(true, Some(UsageProvider::Codex), " gpt-5 ");
        filter.add(true, Some(UsageProvider::Codex), "gpt-5");
        filter.add(false, None, "   ");
        assert!(filter.exclude.is_empty());
        let counted = filter.include.clone().unwrap();
        assert_eq!(counted.len(), 1);
        assert_eq!(counted[0].provider.as_deref(), Some("codex"));
        filter.remove(true, &counted[0]);
        assert_eq!(filter.include, None);
    }

    #[test]
    fn nothing_is_read_until_access_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let account = engine.add_provider_account("codex", "Work").unwrap();
        let home = engine.provider_account_dir(&account).unwrap();
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        std::fs::write(home.join("sessions/a.jsonl"), "{}\n").unwrap();
        let mut settings = engine.settings().unwrap();
        for provider in UsageProvider::ALL {
            settings.usage.access.insert(provider.id().into(), false);
        }
        engine.save_settings(&settings).unwrap();
        let scan = engine.scan_usage().unwrap();
        assert!(scan.records.is_empty() && scan.sources.is_empty());
    }

    /// An engine whose stored history holds one Claude request, `kept-id`.
    fn engine_with_history(dir: &std::path::Path) -> Engine {
        let engine = Engine::open(dir).unwrap();
        let project = dir.join("claude/projects/p");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("a.jsonl"),
            r#"{"type":"assistant","timestamp":"2026-01-02T03:04:05Z","message":{"id":"kept-id","model":"m","usage":{"output_tokens":1}}}"#,
        )
        .unwrap();
        let sources = [scan::Sources {
            provider: UsageProvider::Claude,
            roots: vec![dir.join("claude")],
            accounts: dir.join("accounts"),
            hidden: false,
        }];
        scan::scan(
            &engine.data_dir().join(HISTORY_FILE),
            &sources,
            i64::MIN,
            &|| Ok(vec![UsageProvider::Claude]),
        )
        .unwrap();
        engine
    }

    fn keeps(engine: &Engine) -> bool {
        std::fs::read_to_string(engine.data_dir().join(HISTORY_FILE))
            .unwrap()
            .contains("kept-id")
    }

    #[test]
    fn only_a_retention_shorter_than_the_history_would_delete_it() {
        let dir = tempfile::tempdir().unwrap();
        // Its one request is from January 2026, long past any short retention.
        let engine = engine_with_history(dir.path());
        assert!(engine.usage_history_past(30).unwrap());
        assert!(!engine.usage_history_past(36_500).unwrap());
        assert!(!engine.usage_history_past(0).unwrap());
    }

    #[test]
    fn purging_after_a_refusal_removes_that_agents_history() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_with_history(dir.path());
        assert!(keeps(&engine));
        engine
            .update_usage_settings(|usage| {
                usage.access.insert("claude-code".into(), false);
            })
            .unwrap();
        engine.purge_usage().unwrap();
        assert!(!keeps(&engine));
    }

    #[test]
    fn the_folder_set_for_an_agent_in_settings_is_the_one_read() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_with_history(dir.path());
        std::fs::remove_file(engine.data_dir().join(HISTORY_FILE)).unwrap();
        let records = |folder: &str| {
            let row = crate::EnvVar {
                name: "CLAUDE_CONFIG_DIR".into(),
                value: dir.path().join(folder).display().to_string(),
                ..Default::default()
            };
            engine
                .update_settings(|settings| {
                    settings
                        .provider_env
                        .insert("claude-code".into(), vec![row]);
                    settings.usage.access.insert("claude-code".into(), true);
                    settings.usage.retention_days = 0;
                })
                .unwrap();
            engine.scan_usage().unwrap().records.len()
        };
        assert_eq!(records("claude"), 1);
        // Another login's folder: the first one's history is kept, not counted.
        assert_eq!(records("other"), 0);
        assert!(keeps(&engine));
        assert_eq!(records("claude"), 1);
        // What a deleted file held still counts, for its own login only.
        std::fs::remove_file(dir.path().join("claude/projects/p/a.jsonl")).unwrap();
        assert_eq!(records("claude"), 1);
        assert_eq!(records("other"), 0);
        // Nor is a login in a folder inside another's part of that one.
        assert_eq!(records(""), 0);
    }

    #[test]
    fn a_folder_in_a_sensitive_variable_is_neither_read_nor_kept() {
        let dir = tempfile::tempdir().unwrap();
        // Holds a file of the folder whose variable is sensitive from now on.
        let engine = engine_with_history(dir.path());
        assert!(keeps(&engine));
        let account = engine.add_provider_account("claude-code", "Work").unwrap();
        let project = engine
            .provider_account_dir(&account)
            .unwrap()
            .join("projects/p");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("b.jsonl"),
            r#"{"type":"assistant","timestamp":"2026-01-02T03:04:05Z","message":{"id":"account-id","model":"m","usage":{"output_tokens":1}}}"#,
        )
        .unwrap();
        // No such entry exists: reading the value would fail the scan.
        let row = crate::EnvVar {
            name: "CLAUDE_CONFIG_DIR".into(),
            sensitive: true,
            ..Default::default()
        };
        engine
            .update_settings(|settings| {
                settings
                    .provider_env
                    .insert("claude-code".into(), vec![row]);
                settings.usage.access.insert("claude-code".into(), true);
                settings.usage.retention_days = 0;
            })
            .unwrap();
        let scan = engine.scan_usage().unwrap();
        assert_eq!(scan.records.len(), 1, "the account's own");
        assert_eq!(scan.sources[0].state, SourceState::Hidden);
        let history = std::fs::read_to_string(engine.data_dir().join(HISTORY_FILE)).unwrap();
        assert!(history.contains("account-id"));
        let folder = dir.path().join("claude");
        assert!(!history.contains(folder.to_str().unwrap()));
    }

    #[test]
    fn a_sensitive_general_folder_does_not_hide_opencodes_own() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let own = dir.path().join("own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("opencode.db"), "").unwrap();
        let hidden = |own: &str| {
            let rows = vec![
                crate::EnvVar {
                    name: "XDG_DATA_HOME".into(),
                    sensitive: true,
                    ..Default::default()
                },
                crate::EnvVar {
                    name: "OPENCODE_DATA_DIR".into(),
                    value: own.into(),
                    ..Default::default()
                },
            ];
            engine
                .update_settings(|settings| {
                    settings.provider_env.insert("opencode".into(), rows);
                    settings.usage.access.insert("opencode".into(), true);
                })
                .unwrap();
            let sources = engine.scan_usage().unwrap().sources;
            sources.iter().any(|s| s.state == SourceState::Hidden)
        };
        assert!(!hidden(own.to_str().unwrap()));
        assert!(hidden(" , "));
    }

    #[test]
    fn a_relative_session_folder_does_not_unhide_pi() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let hidden = |own: &str| {
            let row = |name: &str, value: &str, sensitive| crate::EnvVar {
                name: name.into(),
                value: value.into(),
                sensitive,
                ..Default::default()
            };
            let rows = vec![
                row("PI_CODING_AGENT_DIR", "", true),
                row("PI_CODING_AGENT_SESSION_DIR", own, false),
            ];
            engine
                .update_settings(|settings| {
                    settings.provider_env.insert("pi".into(), rows);
                    settings.usage.access.insert("pi".into(), true);
                })
                .unwrap();
            let sources = engine.scan_usage().unwrap().sources;
            sources.iter().any(|s| s.state == SourceState::Hidden)
        };
        assert!(!hidden(dir.path().to_str().unwrap()));
        assert!(hidden("sessions"));
    }

    #[test]
    fn unreadable_settings_delete_no_history() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_with_history(dir.path());
        engine.store().set_setting("app_settings", "{").unwrap();
        assert!(engine.scan_usage().is_err());
        assert!(engine.purge_usage().is_err());
        assert!(keeps(&engine));
    }

    #[test]
    fn no_history_is_read_once_every_listed_instance_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let account = engine.add_provider_account("claude-code", "Work").unwrap();
        engine
            .update_usage_settings(|usage| {
                usage.access.insert("claude-code".into(), true);
            })
            .unwrap();
        assert!(
            engine
                .allowed_usage()
                .unwrap()
                .contains(&UsageProvider::Claude)
        );
        // The account is the only row Claude Code has.
        let scope = perihelion_core::provider_scope("claude-code", Some(&account.id));
        engine.set_instance_usage_access(&scope, false).unwrap();
        assert!(
            !engine
                .allowed_usage()
                .unwrap()
                .contains(&UsageProvider::Claude)
        );
        assert!(
            !engine
                .settings()
                .unwrap()
                .usage
                .allowed(UsageProvider::Claude)
        );
        // Nor once the one account still read is removed.
        let other = engine.add_provider_account("claude-code", "Other").unwrap();
        let other_scope = perihelion_core::provider_scope("claude-code", Some(&other.id));
        engine
            .set_instance_usage_access(&other_scope, true)
            .unwrap();
        assert!(
            engine
                .allowed_usage()
                .unwrap()
                .contains(&UsageProvider::Claude)
        );
        engine
            .remove_provider_account("claude-code", &other.id)
            .unwrap();
        assert!(
            !engine
                .allowed_usage()
                .unwrap()
                .contains(&UsageProvider::Claude)
        );
    }

    #[test]
    fn a_new_agent_is_asked_about_only_when_it_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let mut agent = engine.agents().remove(0);
        agent.provider = "pi".into();
        agent.offline = false;
        agent.available = true;
        let settings = UsageSettings::default();
        let asked = |agents: &[AgentChoice]| settings.unasked(agents)[4..].to_vec();
        assert_eq!(asked(std::slice::from_ref(&agent)), [UsageProvider::Pi]);
        // Switched off or not installed.
        agent.available = false;
        assert!(asked(std::slice::from_ref(&agent)).is_empty());
        // A live quota stays visible where no limits are read here.
        let settings = engine.settings().unwrap();
        assert!(settings.shows_limits("pi"));
        assert!(!settings.shows_limits("cursor") && !settings.shows_limits("codex"));
    }

    #[test]
    fn a_new_agent_is_read_once_allowed_and_forgotten_once_refused() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let copilot = dir.path().join("copilot");
        let muse = dir.path().join("xdg");
        let events = copilot.join("session-state/s/events.jsonl");
        let session = muse.join("muse/sessions/s/session.jsonl");
        for file in [&events, &session] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        std::fs::write(
            &events,
            r#"{"type":"session.usage_record","id":"copilot-id","timestamp":"2026-01-02T03:04:05Z","data":{"usage":{"accounting":{"sourceSessionId":"s"},"model":"m","outputTokens":1}}}"#,
        )
        .unwrap();
        std::fs::write(
            &session,
            r#"{"schema_version":1,"record_type":"event","payload_type":"runtime.session","payload_schema_version":1,"id":"muse-id","recorded_at":1767323045000000,"stream":{"kind":"session","id":"s"},"payload":{"event":{"kind":"model_completed","model":"m","usage":{"output_tokens":1}}}}"#,
        )
        .unwrap();
        let vars = |sensitive: bool| {
            let row = |name: &str, value: &std::path::Path| crate::EnvVar {
                name: name.into(),
                value: value.display().to_string(),
                sensitive,
                ..Default::default()
            };
            engine
                .update_settings(|settings| {
                    let env = &mut settings.provider_env;
                    env.insert(
                        UsageProvider::Copilot.id().into(),
                        vec![row("COPILOT_HOME", &copilot)],
                    );
                    env.insert("muse".into(), vec![row("XDG_DATA_HOME", &muse)]);
                    settings.usage.retention_days = 0;
                })
                .unwrap();
        };
        let access = |allow: bool| {
            engine
                .update_usage_settings(|usage| {
                    for provider in [UsageProvider::Copilot, UsageProvider::Muse] {
                        usage.access.insert(provider.id().into(), allow);
                    }
                })
                .unwrap();
        };
        let history =
            || std::fs::read_to_string(engine.data_dir().join(HISTORY_FILE)).unwrap_or_default();
        vars(false);
        assert!(engine.scan_usage().unwrap().records.is_empty());
        assert!(history().is_empty());
        access(true);
        assert_eq!(engine.scan_usage().unwrap().records.len(), 2);
        assert!(history().contains("copilot-id") && history().contains("muse-id"));
        access(false);
        engine.purge_usage().unwrap();
        assert!(!history().contains("copilot-id") && !history().contains("muse-id"));
        // A folder set by a sensitive variable is neither read nor kept.
        access(true);
        vars(true);
        let scan = engine.scan_usage().unwrap();
        assert!(scan.records.is_empty());
        assert!(scan.sources.iter().all(|s| s.state == SourceState::Hidden));
        assert!(!history().contains(dir.path().join("copilot").to_str().unwrap()));
    }
}
