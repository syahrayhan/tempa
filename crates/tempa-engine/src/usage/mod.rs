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
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use pricing::{CostByType, ModelPrice, RateTable};
pub use report::{
    ModelTotals, Period, ProviderTotals, Savings, UsageRange, UsageReport, UsageTotals,
    format_percent, format_tokens, format_usd, usage_report,
};
pub use scan::{SourceState, UsageSource};

use crate::Engine;
use crate::error::Result;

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
}

impl UsageProvider {
    pub const ALL: [UsageProvider; 4] =
        [Self::Claude, Self::Codex, Self::OpenCode, Self::Antigravity];

    /// Tempa's provider id.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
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
        }
    }

    /// What allowing it reads, for the permission question.
    pub fn reads(self) -> &'static str {
        match self {
            Self::Claude => "Reads token counts from Claude Code's session files.",
            Self::Codex => "Reads token counts from Codex's session files.",
            Self::OpenCode => {
                "Reads token counts from OpenCode's database, and its Go key to show limits."
            }
            Self::Antigravity => {
                "Reads token counts from Antigravity's conversations, and uses its sign-in to show limits."
            }
        }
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
        }
    }
}

impl UsageSettings {
    pub fn allowed(&self, provider: UsageProvider) -> bool {
        self.access.get(provider.id()) == Some(&true)
    }

    /// Agents the user has not answered for yet.
    pub fn unasked(&self) -> Vec<UsageProvider> {
        UsageProvider::ALL
            .into_iter()
            .filter(|p| !self.access.contains_key(p.id()))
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
        let settings = self.settings()?.usage;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let env = |key: &str| std::env::var(key).ok();
        let sources: Vec<_> = UsageProvider::ALL
            .into_iter()
            .filter(|p| settings.allowed(*p))
            .map(|provider| {
                scan::sources(
                    provider,
                    &home,
                    &env,
                    &self.data_dir().join("accounts").join(provider.id()),
                )
            })
            .collect();
        let cutoff = match settings.retention_days {
            0 => i64::MIN,
            days => jiff::Timestamp::now().as_millisecond() - i64::from(days) * 86_400_000,
        };
        let (records, sources) = scan::scan(&self.data_dir().join(HISTORY_FILE), &sources, cutoff)?;
        Ok(UsageScan { records, sources })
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
        assert_eq!(settings.unasked(), UsageProvider::ALL);
        assert!(!settings.allowed(UsageProvider::Claude));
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
}
