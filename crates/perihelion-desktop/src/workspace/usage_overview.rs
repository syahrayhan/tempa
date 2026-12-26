//! The Limits view of the Usage page and `/usage-limits`. An explicit Refresh
//! reads verified Codex logins, profile-bound live ACP connections, and the
//! agents the user gave usage access.
use super::*;
use crate::settings_view::{AccountStatus, VerifiedCodex, extract_email};
use gpui_kit::base::TestSupportExt as _;
use perihelion_acp::{AccountQuotaSnapshot, AuthStatus};
use perihelion_engine::{EnvVar, ProviderUsage, UsageAmount, UsageProvider, limits_cli};
use time::OffsetDateTime;

const STALE_AFTER: i64 = 300;
const MAX_METERS: usize = 16;
const WORKERS: usize = 3;

#[path = "usage_reset.rs"]
mod reset;
#[path = "usage_sources.rs"]
mod sources;

#[derive(Default)]
pub(super) struct UsageOverview {
    pub(super) page: super::usage_page::Page,
    codex: HashMap<Option<String>, CodexReading>,
    checking: HashSet<Option<String>>,
    /// Codex accounts to read once their probe has verified them again.
    wanted: HashSet<Option<String>>,
    /// Direct readings by provider and account.
    pub(super) readings: HashMap<LimitsKey, (OffsetDateTime, ProviderUsage)>,
    reading: HashSet<LimitsKey>,
    /// Bumped per agent (`None`: all) when a sign-in changes, so a read
    /// started before it is dropped and done again.
    epochs: HashMap<Option<String>, u64>,
    /// What each sign-in's last probe found, to tell a real change.
    sign_ins: HashMap<String, AuthStatus>,
    /// The agents' variables that what is shown was read with.
    env: std::collections::BTreeMap<String, Vec<EnvVar>>,
    /// What the usage providers last answered, and when.
    sources: Option<(OffsetDateTime, Vec<perihelion_engine::SourceReading>)>,
    sources_reading: bool,
    /// The read under way began too early: read once more after it.
    sources_again: bool,
    /// Logins with a reset on its way, and what the last one came to.
    resetting: HashSet<String>,
    reset_status: HashMap<String, String>,
    #[cfg(test)]
    reads: usize,
}

impl UsageOverview {
    pub(super) fn new(settings: &AppSettings) -> Self {
        Self {
            env: settings.provider_env.clone(),
            ..Self::default()
        }
    }

    fn epoch(&self, provider: &str) -> u64 {
        [None, Some(provider.to_owned())]
            .iter()
            .filter_map(|key| self.epochs.get(key))
            .sum()
    }
}

type LimitsKey = (String, Option<String>);

struct CodexReading {
    origin: VerifiedCodex,
    at: OffsetDateTime,
    reading: ProviderUsage,
}

/// This presentation never carries a CLI path, profile id or account details.
struct UsageRow {
    scope: String,
    title: String,
    status: &'static str,
    blocks: Vec<UsageBlock>,
    reset: Option<reset::ResetSection>,
}

struct UsageBlock {
    provenance: String,
    lines: Vec<String>,
    /// The used share behind each line, for its bar.
    used: Vec<Option<f32>>,
}

fn stamp(at: OffsetDateTime) -> String {
    let time = perihelion_engine::time_of_day(at.hour().into(), at.minute().into());
    format!("{} {time} UTC", at.date())
}

fn freshness(at: Option<OffsetDateTime>, now: OffsetDateTime, expired: bool) -> String {
    match at {
        Some(at) => format!(
            "{} · {}",
            if expired || (now - at).whole_seconds() >= STALE_AFTER {
                "Stale"
            } else {
                "Checked"
            },
            stamp(at)
        ),
        None => "Last checked time unavailable".into(),
    }
}

fn public_label(label: &str, fallback: &str) -> String {
    let label = label.trim();
    if label.is_empty()
        || label.starts_with(['/', '\\', '~'])
        || label.contains("://")
        || label
            .chars()
            .any(|c| c.is_control() || perihelion_engine::reorders_text(c))
    {
        fallback.to_owned()
    } else {
        label.chars().take(80).collect()
    }
}

fn percent(value: f64) -> Option<String> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(if value > 0.0 && value < 0.1 {
        "<0.1%".into()
    } else if value > 99.9 && value < 100.0 {
        ">99.9%".into()
    } else {
        format!("{}%", (value * 10.0).round() / 10.0)
    })
}

/// A share of a limit, given as how much is used: what is left of it, or what is
/// used with "Show usage consumed" on. `None` for a reading that is no share.
pub(super) fn share_text(used: f64, consumed: bool) -> Option<String> {
    let text = percent(used)?;
    match consumed {
        true => Some(format!("{text} used")),
        false => Some(format!("{} left", percent((100. - used).max(0.))?)),
    }
}

fn banked(reading: &ProviderUsage) -> Option<&perihelion_engine::ResetCredits> {
    match reading {
        ProviderUsage::Reported { credits, .. } => credits.as_ref(),
        _ => None,
    }
}

/// `A, B and C`.
fn names(providers: &[UsageProvider]) -> String {
    let labels: Vec<&str> = providers.iter().map(|p| p.label()).collect();
    match labels.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => labels.concat(),
    }
}

fn codex_scope(account: &Option<String>) -> String {
    perihelion_core::provider_scope("codex", account.as_deref())
}

fn codex_block(
    reading: &ProviderUsage,
    at: OffsetDateTime,
    now: OffsetDateTime,
    consumed: bool,
) -> UsageBlock {
    block(
        "Codex official account rate limits",
        reading,
        at,
        now,
        consumed,
    )
}

fn block(
    source: &str,
    reading: &ProviderUsage,
    at: OffsetDateTime,
    now: OffsetDateTime,
    consumed: bool,
) -> UsageBlock {
    let mut expired = false;
    let mut used = Vec::new();
    let lines = match reading {
        ProviderUsage::Reported { windows, .. } if !windows.is_empty() => {
            let mut lines = Vec::new();
            for window in windows.iter().take(MAX_METERS) {
                let mut segments = vec![
                    match window.amount {
                        UsageAmount::UsedPercent(value) => share_text(value, consumed),
                        // A negative share left is no reading either.
                        UsageAmount::RemainingPercent(value) => {
                            percent(value).and_then(|_| share_text(100. - value, consumed))
                        }
                        UsageAmount::RemainingCount(count) => Some(format!("{count} remaining")),
                    }
                    .unwrap_or_else(|| "Value not reported".into()),
                ];
                if let Some(minutes) = window.window_minutes.filter(|m| *m > 0) {
                    segments.push(format!("{minutes} min window"));
                }
                if let Some(reset) = window
                    .resets_at
                    .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
                {
                    expired |= reset <= now;
                    segments.push(format!("resets {}", stamp(reset)));
                }
                let share = match window.amount {
                    UsageAmount::UsedPercent(value) => Some(value as f32 / 100.),
                    UsageAmount::RemainingPercent(value) => Some(1. - value as f32 / 100.),
                    UsageAmount::RemainingCount(_) => None,
                };
                // The bar fills with what is used, or drains with what is left.
                used.push(share.map(|share| if consumed { share } else { 1. - share }));
                lines.push(format!(
                    "{}: {}",
                    public_label(&window.label, "Account window"),
                    segments.join(" · ")
                ));
            }
            if windows.len() > MAX_METERS {
                lines.push("Additional windows were reported.".into());
            }
            lines
        }
        ProviderUsage::Unsupported => vec!["This version does not report account quota.".into()],
        ProviderUsage::Unavailable { reason } => vec![format!("Usage unavailable: {reason}")],
        _ => vec!["No usage window reported.".into()],
    };
    UsageBlock {
        provenance: format!("{source} · {}", freshness(Some(at), now, expired)),
        lines,
        used,
    }
}

fn acp_lines(
    snapshot: &AccountQuotaSnapshot,
    consumed: bool,
) -> (Vec<String>, Vec<OffsetDateTime>) {
    let mut lines = Vec::new();
    let mut resets = Vec::new();
    for (pool_index, pool) in snapshot.pools.iter().enumerate() {
        let label = pool
            .label
            .as_deref()
            .map(|label| public_label(label, "Account allowance"))
            .unwrap_or_else(|| format!("Allowance {}", pool_index + 1));
        if pool.meters.is_empty() {
            lines.push(format!("{label}: no reading reported"));
        }
        for (index, meter) in pool.meters.iter().enumerate() {
            if lines.len() >= MAX_METERS {
                break;
            }
            let window = meter
                .label
                .as_deref()
                .map(|label| public_label(label, "Usage window"))
                .unwrap_or_else(|| format!("Window {}", index + 1));
            let unit = meter
                .unit
                .as_deref()
                .filter(|s| {
                    s.len() <= 24
                        && s.chars()
                            .all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '%')
                })
                .map_or(String::new(), |unit| format!(" {unit}"));
            let mut values = Vec::new();
            if let Some(share) = meter
                .used_percent
                .and_then(|used| share_text(used, consumed))
            {
                values.push(share);
            }
            if let Some(used) = meter.used.filter(|v| v.is_finite()) {
                match meter.limit.filter(|v| v.is_finite()) {
                    // What is left is only said once.
                    Some(limit) if !consumed => {
                        if meter.remaining.is_none() {
                            values.push(format!("{}{unit} left", (limit - used).max(0.)));
                        }
                    }
                    _ => values.push(format!("{used}{unit} used")),
                }
            }
            if let Some(left) = meter.remaining.filter(|v| v.is_finite()) {
                values.push(format!("{left}{unit} remaining"));
            }
            if let Some(limit) = meter.limit.filter(|v| v.is_finite()) {
                values.push(format!("limit {limit}{unit}"));
            }
            if let Some(period) = meter.window.as_deref().filter(|value| {
                value.len() <= 24
                    && value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-'))
            }) {
                values.push(period.to_owned());
            }
            if let Some(reset) = meter.resets_at.as_deref().and_then(|value| {
                OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
            }) {
                let reset = reset.to_offset(time::UtcOffset::UTC);
                values.push(format!("resets {}", stamp(reset)));
                resets.push(reset);
            }
            if values.is_empty() {
                values.push("No reading reported".into());
            }
            lines.push(format!("{label} · {window}: {}", values.join(" · ")));
        }
        if lines.len() >= MAX_METERS {
            break;
        }
    }
    if lines.is_empty() {
        lines.push("No account quota reported.".into());
    }
    (lines, resets)
}

impl Workspace {
    fn verified_codex(&self, cx: &App) -> Vec<VerifiedCodex> {
        self.settings_view
            .as_ref()
            .map_or_else(Vec::new, |(view, _)| {
                view.read(cx)
                    .overview_codex()
                    .into_iter()
                    .filter(|source| {
                        self.agents.iter().any(|choice| {
                            choice.provider == "codex"
                                && choice.account_id() == source.account_id.as_deref()
                                && !choice.offline
                        })
                    })
                    .collect()
            })
    }

    fn bound_quota<'a>(&'a self, choice: &AgentChoice) -> Option<(&'a str, &'a Live)> {
        self.live
            .iter()
            .filter(|(_, live)| {
                live.native.is_some()
                    && live
                        .quota
                        .as_ref()
                        .is_some_and(|binding| binding.current(choice))
            })
            .max_by_key(|(_, live)| (live.connection.can_read_account_quota(), live.generation))
            .map(|(key, live)| (key.as_str(), live))
    }

    fn usage_rows(&self, codex: &[VerifiedCodex], now: OffsetDateTime) -> Vec<UsageRow> {
        self.agents
            .iter()
            .filter(|choice| {
                !choice.offline
                    && choice.enabled
                    && self.has_sign_in(choice)
                    && (choice.available || choice.account.is_some())
            })
            .map(|choice| {
                let verified = codex.iter().find(|source| {
                    choice.provider == "codex"
                        && source.account_id.as_deref() == choice.account_id()
                });
                let mut credits = None;
                let allowed = self.quota_allowed(&choice.provider_scope());
                let live = self
                    .bound_quota(choice)
                    .map(|(_, live)| live)
                    .filter(|_| allowed);
                let mut blocks = Vec::new();
                if let Some(origin) = verified.filter(|_| allowed) {
                    if let Some(snapshot) = self
                        .usage_overview
                        .codex
                        .get(&origin.account_id)
                        // A probe that found the same login again keeps it.
                        .filter(|reading| reading.origin.cli == origin.cli)
                    {
                        blocks.push(codex_block(
                            &snapshot.reading,
                            snapshot.at,
                            now,
                            self.settings.show_usage_consumed,
                        ));
                        credits = banked(&snapshot.reading);
                    }
                    if self.usage_overview.checking.contains(&origin.account_id) {
                        blocks.push(UsageBlock {
                            provenance: "Codex official account rate limits".into(),
                            lines: vec!["Refreshing verified login…".into()],
                            used: Vec::new(),
                        });
                    }
                }
                let key = (
                    choice.provider.clone(),
                    choice.account_id().map(str::to_owned),
                );
                if let Some((at, reading)) =
                    self.usage_overview.readings.get(&key).filter(|_| allowed)
                {
                    let source = match reading {
                        ProviderUsage::Reported { source, .. } => (*source).to_owned(),
                        _ => format!("{} limits", choice.provider),
                    };
                    let consumed = self.settings.show_usage_consumed;
                    blocks.push(block(&source, reading, *at, now, consumed));
                    credits = banked(reading).or(credits);
                }
                if self.usage_overview.reading.contains(&key) {
                    blocks.push(UsageBlock {
                        provenance: "Account limits".into(),
                        lines: vec!["Refreshing…".into()],
                        used: Vec::new(),
                    });
                }
                if let Some(live) = live
                    && let Some(binding) = live.quota.as_ref()
                    && live.connection.can_read_account_quota()
                {
                    let (lines, resets) = if binding.loading {
                        (vec!["Refreshing connected account…".into()], Vec::new())
                    } else if let Some(error) = binding.error {
                        (vec![format!("Usage unavailable: {error}")], Vec::new())
                    } else if let Some(snapshot) = live.connection.cached_account_quota() {
                        acp_lines(&snapshot, self.settings.show_usage_consumed)
                    } else {
                        (
                            vec!["Not checked yet. Use Refresh usage.".into()],
                            Vec::new(),
                        )
                    };
                    blocks.push(UsageBlock {
                        used: Vec::new(),
                        provenance: format!(
                            "Connected ACP agent · {}",
                            freshness(
                                binding.checked_at,
                                now,
                                resets.iter().any(|reset| *reset <= now)
                            )
                        ),
                        lines,
                    });
                }
                let status = if !blocks.is_empty() {
                    "Provider-reported data"
                } else if !choice.available && live.is_none() {
                    "Provider CLI unavailable"
                } else if !allowed {
                    "Allow usage access in Settings → Providers to see limits."
                } else if verified.is_some() {
                    "Verified login · Not checked yet"
                } else if live.is_some() {
                    "Connected · Account quota not supported by this agent"
                } else if choice.provider == "codex" {
                    "Usage unavailable · No verified login in this window"
                } else {
                    "Usage unavailable · No eligible account-quota connection"
                };
                let title = if let Some(account) = &choice.account {
                    let provider = choice
                        .label
                        .strip_suffix(&format!(" ({})", account.label))
                        .unwrap_or(choice.label.as_str());
                    format!("{provider} · {}", account.label)
                } else if perihelion_engine::supports_accounts(&choice.provider) {
                    format!("{} · Terminal login", choice.label)
                } else {
                    choice.label.clone()
                };
                let scope = choice.provider_scope();
                let reset = allowed
                    .then(|| {
                        let target = |credit| {
                            Some(perihelion_engine::ResetTarget::Agent {
                                provider: choice.provider.clone(),
                                account: choice.account_id().map(str::to_owned),
                                credit,
                            })
                        };
                        self.reset_section(&scope, credits, target, now)
                    })
                    .flatten();
                UsageRow {
                    scope,
                    title,
                    status,
                    blocks,
                    reset,
                }
            })
            .collect()
    }

    fn refresh_usage_overview(&mut self, cx: &mut Context<Self>) {
        let mut seen = HashSet::new();
        let live_keys: Vec<_> = self
            .agents
            .iter()
            .filter_map(|choice| {
                let (key, live) = self.bound_quota(choice)?;
                (live.connection.can_read_account_quota() && seen.insert(choice.provider_scope()))
                    .then(|| key.to_owned())
            })
            .collect();
        for key in live_keys {
            self.refresh_bound_quota(key, false, cx);
        }
        for key in self.limits_keys() {
            self.read_limits(key, cx);
        }
        self.read_limit_sources(cx);
        self.refresh_codex(self.verified_codex(cx), cx);
    }

    /// The sign-in changed under this read: starts it again, at once or when
    /// its running probe has verified the login.
    fn check_codex_again(&mut self, origin: &VerifiedCodex, cx: &mut Context<Self>) {
        self.usage_overview.checking.remove(&origin.account_id);
        self.usage_overview.wanted.insert(origin.account_id.clone());
        self.read_wanted_codex(cx);
        cx.notify();
        cx.refresh_windows();
    }

    fn read_wanted_codex(&mut self, cx: &mut Context<Self>) {
        let mut sources = self.verified_codex(cx);
        sources.retain(|source| self.usage_overview.wanted.contains(&source.account_id));
        self.refresh_codex(sources, cx);
    }

    /// Codex is read only through a login Settings has verified.
    fn refresh_codex(&mut self, sources: Vec<VerifiedCodex>, cx: &mut Context<Self>) {
        let mut queues: [Vec<VerifiedCodex>; WORKERS] = std::array::from_fn(|_| Vec::new());
        let allowed = sources
            .into_iter()
            .filter(|source| self.quota_allowed(&codex_scope(&source.account_id)))
            .collect::<Vec<_>>();
        for (index, verified) in allowed.into_iter().enumerate() {
            self.usage_overview.wanted.remove(&verified.account_id);
            if self
                .usage_overview
                .checking
                .insert(verified.account_id.clone())
            {
                queues[index % WORKERS].push(verified);
            }
        }
        for queue in queues.into_iter().filter(|queue| !queue.is_empty()) {
            let engine = self.engine.clone();
            let epoch = self.usage_overview.epoch("codex");
            cx.spawn(async move |this, cx| {
                for origin in queue {
                    if !this
                        .update(cx, |this, _| this.usage_overview.epoch("codex") == epoch)
                        .unwrap_or(false)
                    {
                        let _ = this.update(cx, |this, cx| this.check_codex_again(&origin, cx));
                        continue;
                    }
                    let lookup = origin.clone();
                    let engine = engine.clone();
                    let reading = cx
                        .background_spawn(async move {
                            engine.provider_usage(
                                "codex",
                                lookup.account_id.as_deref(),
                                &lookup.cli,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.usage_overview.epoch("codex") != epoch {
                            this.check_codex_again(&origin, cx);
                            return;
                        }
                        this.usage_overview.checking.remove(&origin.account_id);
                        if this.quota_allowed(&codex_scope(&origin.account_id)) {
                            this.usage_overview.codex.insert(
                                origin.account_id.clone(),
                                CodexReading {
                                    origin,
                                    at: OffsetDateTime::now_utc(),
                                    reading,
                                },
                            );
                            this.settle_model_fallback(cx);
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Whether the user lets this agent's sign-in be used to read limits. An
    /// agent without a usage access question is not held back.
    pub(super) fn quota_allowed(&self, scope: &str) -> bool {
        self.settings.shows_limits(scope)
    }

    /// Whether there is a sign-in to read limits of. Claude Code's terminal
    /// sign-in has them, though its chats need a Perihelion account.
    fn has_sign_in(&self, choice: &AgentChoice) -> bool {
        !choice.needs_account
            || choice.provider == "claude-code" && self.quota_allowed("claude-code")
    }

    /// Drops the limits of agents that are no longer allowed.
    pub(super) fn forget_refused_limits(&mut self) {
        let settings = &self.settings;
        self.usage_overview
            .readings
            .retain(|(provider, account), _| {
                settings.reads_usage(&perihelion_core::provider_scope(
                    provider,
                    account.as_deref(),
                ))
            });
        self.usage_overview
            .codex
            .retain(|account, _| settings.reads_usage(&codex_scope(account)));
        for live in self.live.values_mut() {
            let scope = live.quota.as_ref().map(|q| q.scope());
            if scope.is_some_and(|scope| !settings.shows_limits(&scope)) {
                live.connection.forget_account_quota();
            }
        }
    }

    /// A sign-in changed: a reading may belong to the earlier one. Reads on
    /// their way stay marked, and start again when they return.
    pub(super) fn forget_limits(&mut self, only: Option<&str>) {
        let kept = |provider: &str| only.is_some_and(|only| only != provider);
        let overview = &mut self.usage_overview;
        *overview.epochs.entry(only.map(str::to_owned)).or_default() += 1;
        overview.reset_status.clear();
        overview.readings.retain(|(provider, _), _| kept(provider));
        if !kept("codex") {
            overview.codex.clear();
        }
    }

    /// From Settings or onboarding. A probe clears the agent's limits, and
    /// reads them again, when it found something else than the last one, or
    /// when the user asked for it and it names no account to compare.
    pub(super) fn account_status_changed(
        &mut self,
        status: &AccountStatus,
        cx: &mut Context<Self>,
    ) {
        match status {
            AccountStatus::Acted(provider) => self.forget_limits(provider.as_deref()),
            AccountStatus::Probed {
                provider,
                key,
                status,
                asked,
            } => {
                let changed = !matches!(status, AuthStatus::Unknown { .. })
                    && self
                        .usage_overview
                        .sign_ins
                        .insert(key.clone(), status.clone())
                        .is_some_and(|before| before != *status);
                if changed || *asked && extract_email(status).is_none() {
                    self.replace_limits(provider, cx);
                }
                if provider == "codex" {
                    self.read_wanted_codex(cx);
                }
            }
        }
        self.composer_scopes = composer_scopes(&self.engine, &self.agents);
        cx.notify();
        cx.refresh_windows();
    }

    /// Drops the limits of `provider` and reads those that were shown again.
    fn replace_limits(&mut self, provider: &str, cx: &mut Context<Self>) {
        let shown: Vec<LimitsKey> = self
            .usage_overview
            .readings
            .keys()
            .filter(|(shown, _)| shown == provider)
            .cloned()
            .collect();
        if provider == "codex" {
            let held = self.usage_overview.codex.keys().cloned();
            self.usage_overview.wanted.extend(held);
        }
        self.forget_limits(Some(provider));
        for key in shown {
            self.read_again(key, cx);
        }
    }

    /// The variables set for an agent can name another sign-in: the limits and
    /// totals shown may not be of the one its chats use now. Compares with what
    /// was used, as other changes can bring new settings in unnoticed.
    pub(super) fn provider_env_changed(&mut self, cx: &mut Context<Self>) {
        let now = self.settings.provider_env.clone();
        let before = std::mem::replace(&mut self.usage_overview.env, now);
        let changed: Vec<&str> = UsageProvider::ALL
            .map(UsageProvider::id)
            .into_iter()
            .filter(|id| before.get(*id) != self.settings.provider_env.get(*id))
            .collect();
        if changed.is_empty() {
            return;
        }
        for provider in changed {
            self.replace_limits(provider, cx);
            if provider == "codex" {
                self.read_wanted_codex(cx);
            }
        }
        // Also discards a scan still running.
        self.usage_overview.page.forget();
        if self.panel == Panel::Usage {
            self.load_usage(cx);
        }
    }

    /// Reads a dropped login's limits again, if it is still there and allowed.
    fn read_again(&mut self, key: LimitsKey, cx: &mut Context<Self>) {
        let there = self.agents.iter().any(|choice| {
            !choice.offline && choice.provider == key.0 && choice.account_id() == key.1.as_deref()
        });
        if there && self.quota_allowed(&perihelion_core::provider_scope(&key.0, key.1.as_deref())) {
            self.read_limits(key, cx);
        }
    }

    /// The limits last read for `agent`'s sign-in, with when.
    pub(super) fn limits_reading_at(
        &self,
        agent: &AgentChoice,
    ) -> Option<(OffsetDateTime, &ProviderUsage)> {
        let account = agent.account_id().map(str::to_owned);
        if agent.provider == "codex" {
            let found = self.usage_overview.codex.get(&account);
            return found.map(|r| (r.at, &r.reading));
        }
        let key = (agent.provider.clone(), account);
        let found = self.usage_overview.readings.get(&key);
        found.map(|(at, r)| (*at, r))
    }

    /// Reads `agent`'s limits when they are older than a few minutes.
    pub(super) fn refresh_limits_of(&mut self, agent: &AgentChoice, cx: &mut Context<Self>) {
        let account = agent.account_id().map(str::to_owned);
        let at = if agent.provider == "codex" {
            self.usage_overview.codex.get(&account).map(|r| r.at)
        } else {
            let key = (agent.provider.clone(), account.clone());
            self.usage_overview.readings.get(&key).map(|r| r.0)
        };
        if at.is_some_and(|at| (OffsetDateTime::now_utc() - at).whole_seconds() < STALE_AFTER) {
            return;
        }
        // shortcut: Codex is read once Settings has checked the login, as on the
        // usage page; until then only a stopped turn marks it out of usage.
        if agent.provider == "codex" {
            let mut verified = self.verified_codex(cx);
            verified.retain(|source| source.account_id == account);
            self.refresh_codex(verified, cx);
            return;
        }
        let key = (agent.provider.clone(), account);
        if self.limits_keys().contains(&key) {
            self.read_limits(key, cx);
        }
    }

    /// Whether the last check of `agent`'s sign-in found nobody signed in.
    pub(super) fn signed_out(&self, agent: &AgentChoice) -> bool {
        let key = match agent.account_id() {
            Some(account) => format!("{}/{account}", agent.provider),
            None => agent.provider.clone(),
        };
        self.usage_overview.sign_ins.get(&key) == Some(&AuthStatus::SignedOut)
    }

    /// Accounts whose limits are read directly: those of the agents the user
    /// gave usage access. Codex has its own verified-login route.
    fn limits_keys(&self) -> Vec<LimitsKey> {
        // Kept live in memory; this runs while drawing.
        let settings = &self.settings;
        let mut keys: Vec<LimitsKey> = self
            .agents
            .iter()
            .filter(|choice| !choice.offline && self.has_sign_in(choice))
            .filter(|choice| {
                UsageProvider::from_id(&choice.provider).is_some_and(|provider| {
                    provider != UsageProvider::Codex
                        && provider.has_limits()
                        && settings.usage.allowed(provider)
                        && settings.reads_usage(&choice.provider_scope())
                })
            })
            .map(|choice| {
                (
                    choice.provider.clone(),
                    choice.account_id().map(str::to_owned),
                )
            })
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    fn read_limits(&mut self, key: LimitsKey, cx: &mut Context<Self>) {
        if !self.usage_overview.reading.insert(key.clone()) {
            return;
        }
        let engine = self.engine.clone();
        let (provider, account) = key.clone();
        let epoch = self.usage_overview.epoch(&key.0);
        #[cfg(test)]
        {
            self.usage_overview.reads += 1;
        }
        cx.spawn(async move |this, cx| {
            let reading = cx
                .background_spawn(async move {
                    let scope = perihelion_core::provider_scope(&provider, account.as_deref());
                    let allowed = engine.settings().is_ok_and(|s| s.reads_usage(&scope));
                    match limits_cli(&provider) {
                        _ if !allowed => ProviderUsage::Unavailable {
                            reason: "Allow usage access in Settings → Providers to see limits.",
                        },
                        Some(cli) => engine.provider_usage(&provider, account.as_deref(), &cli),
                        None => ProviderUsage::Unavailable {
                            reason: "The agent's command is not installed.",
                        },
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.usage_overview.reading.remove(&key);
                if this.usage_overview.epoch(&key.0) != epoch {
                    this.read_again(key, cx);
                // Refused meanwhile: keep only that there is nothing to show.
                } else if this
                    .quota_allowed(&perihelion_core::provider_scope(&key.0, key.1.as_deref()))
                {
                    this.usage_overview
                        .readings
                        .insert(key, (OffsetDateTime::now_utc(), reading));
                    this.settle_model_fallback(cx);
                }
                cx.notify();
                // A dialog over the page does not observe the workspace.
                cx.refresh_windows();
            });
        })
        .detach();
        cx.notify();
    }

    fn limits_can_refresh(&self, verified: &[VerifiedCodex]) -> bool {
        verified
            .iter()
            .any(|source| self.quota_allowed(&codex_scope(&source.account_id)))
            || !self.limits_keys().is_empty()
            || !self.settings.usage.limit_sources.is_empty()
            || self.agents.iter().any(|choice| {
                self.quota_allowed(&choice.provider_scope())
                    && self
                        .bound_quota(choice)
                        .is_some_and(|(_, live)| live.connection.can_read_account_quota())
            })
    }

    fn limits_busy(&self) -> bool {
        !self.usage_overview.checking.is_empty()
            || !self.usage_overview.reading.is_empty()
            || self.usage_overview.sources_reading
            || self
                .live
                .values()
                .any(|live| live.quota.as_ref().is_some_and(|binding| binding.loading))
    }

    pub(super) fn render_usage_limits(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.read_stale_limit_sources(cx);
        let verified = self.verified_codex(cx);
        let now = OffsetDateTime::now_utc();
        let mut rows = self.usage_rows(&verified, now);
        rows.extend(self.source_rows(None, now));
        let busy = self.limits_busy();
        let can_refresh = self.limits_can_refresh(&verified);
        let limited: Vec<UsageProvider> = UsageProvider::ALL
            .into_iter()
            .filter(|p| p.has_limits() && p.offered(&self.agents))
            .collect();
        let denied = limited.iter().any(|p| !self.settings.usage.allowed(*p));
        let needs_access = format!(
            "Limits for {} need usage access in Settings → Providers.",
            names(&limited)
        );
        let muted = cx.theme().muted_foreground;
        let owner = cx.entity().downgrade();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_color(muted).child(
                        "Provider-reported usage by login. Windows and units are never combined.",
                    ))
                    .child(
                        Button::new("refresh-usage-overview")
                            .outline()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label(if busy {
                                "Refreshing…"
                            } else {
                                "Refresh usage"
                            })
                            .disabled(!can_refresh || busy)
                            .tooltip(
                                "Read verified logins and connected agents only; no sign-in or \
                                 model requests",
                            )
                            .on_click(
                                cx.listener(|this, _, _, cx| this.refresh_usage_overview(cx)),
                            ),
                    ),
            )
            .when(denied, |view| {
                view.child(div().text_xs().text_color(muted).child(needs_access))
            })
            .when(rows.is_empty(), |view| {
                view.child(div().id("usage-overview-empty").test_support().child(
                    "No providers or accounts are available yet. Manage sign-ins in \
                             Settings → Providers.",
                ))
            })
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(index, row)| limits_row(index, row, &self.engine, &owner, cx)),
            )
            .into_any_element()
    }

    /// `/usage-limits`: the current model's limits, without running the agent.
    pub(super) fn show_usage_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.agents.get(self.agent_ix).cloned() else {
            return;
        };
        let scope = choice.provider_scope();
        if let Some((key, live)) = self.bound_quota(&choice)
            && live.connection.can_read_account_quota()
        {
            let key = key.to_owned();
            self.refresh_bound_quota(key, false, cx);
        }
        self.read_limit_sources(cx);
        // Asking for one login's limits by name is enough to read them.
        if choice.provider == "codex" {
            let mut verified = self.verified_codex(cx);
            verified.retain(|source| source.account_id.as_deref() == choice.account_id());
            self.refresh_codex(verified, cx);
        } else if UsageProvider::from_id(&choice.provider).is_some_and(UsageProvider::has_limits) {
            self.read_limits(
                (
                    choice.provider.clone(),
                    choice.account_id().map(str::to_owned),
                ),
                cx,
            );
        }
        let owner = cx.entity().downgrade();
        let title = format!("Usage limits · {}", choice.label);
        let agent = (choice.provider.clone(), scope.clone());
        crate::dialogs::form(window, cx, move |form, window, cx| {
            let Some(workspace) = owner.upgrade() else {
                return form.title(title.clone());
            };
            let workspace = workspace.read(cx);
            let verified = workspace.verified_codex(cx);
            let now = OffsetDateTime::now_utc();
            let row = workspace
                .usage_rows(&verified, now)
                .into_iter()
                .find(|row| row.scope == scope);
            let pooled = workspace.source_rows(Some((&agent.0, &agent.1)), now);
            let max = window.viewport_size();
            let engine = workspace.engine.clone();
            let owner = owner.clone();
            form.title(title.clone()).child(
                v_flex()
                    .id("usage-limits-body")
                    .max_h((max.height - px(160.)).max(px(120.)))
                    .overflow_y_scroll()
                    .gap_2()
                    .when(row.is_none() && pooled.is_empty(), |body| {
                        body.text_sm().child("This agent reports no usage limits.")
                    })
                    .children(
                        row.into_iter()
                            .chain(pooled)
                            .enumerate()
                            .map(|(index, row)| limits_row(index, row, &engine, &owner, cx)),
                    ),
            )
        });
    }
}

fn limits_row(
    index: usize,
    row: UsageRow,
    engine: &Engine,
    owner: &WeakEntity<Workspace>,
    cx: &App,
) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let (bar, track) = (cx.theme().chart_1, cx.theme().muted);
    let reset = row.reset.map(|section| {
        let held = |target: &_| engine.reset_held(target);
        reset::reset_lines(index, &row.title, section, held, owner, cx)
    });
    v_flex()
        .id(SharedString::from(format!("usage-overview-row-{index}")))
        .test_support()
        .p_2()
        .gap_1()
        .text_sm()
        .border_1()
        .rounded_md()
        .border_color(cx.theme().border)
        .child(div().font_semibold().child(row.title))
        .child(div().text_xs().text_color(muted).child(row.status))
        .children(row.blocks.into_iter().map(move |block| {
            let mut used = block.used.into_iter();
            v_flex()
                .text_xs()
                .gap_1()
                .py_1()
                .child(div().text_color(muted).child(block.provenance))
                .children(block.lines.into_iter().map(move |line| {
                    v_flex()
                        .gap_1()
                        .child(line)
                        .children(used.next().flatten().map(|share| {
                            div().h(px(4.)).w_full().bg(track).child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(share.clamp(0., 1.)))
                                    .bg(bar),
                            )
                        }))
                }))
        }))
        .children(reset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::WindowExt as _;
    use perihelion_engine::UsageWindow;

    #[test]
    fn separate_units_sources_missing_and_stale_never_become_totals() {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let old = now - time::Duration::minutes(6);
        let reported = ProviderUsage::Reported {
            credits: None,
            source: "Codex",
            windows: vec![
                UsageWindow {
                    label: "Primary".into(),
                    amount: UsageAmount::UsedPercent(5.),
                    window_minutes: Some(300),
                    resets_at: Some(now.unix_timestamp() - 1),
                },
                UsageWindow {
                    label: "/private/identifier".into(),
                    amount: UsageAmount::RemainingCount(2),
                    window_minutes: None,
                    resets_at: None,
                },
            ],
        };
        let left = codex_block(&reported, old, now, false);
        assert!(
            left.lines[0].contains("Primary: 95% left"),
            "{:?}",
            left.lines
        );
        assert_eq!(left.used[0], Some(0.95));
        let block = codex_block(&reported, old, now, true);
        assert_eq!(block.used[0], Some(0.05));
        assert!(
            block
                .provenance
                .contains("Codex official account rate limits · Stale")
        );
        assert!(block.lines[0].contains("Primary: 5% used · 300 min window"));
        assert_eq!(block.lines[1], "Account window: 2 remaining");
        assert!(
            codex_block(&ProviderUsage::Unsupported, now, now, false).lines[0]
                .contains("does not report")
        );
        assert!(
            codex_block(
                &ProviderUsage::Unavailable {
                    reason: "Fixture timeout."
                },
                now,
                now,
                false
            )
            .lines[0]
                .contains("unavailable")
        );
        let acp: AccountQuotaSnapshot = serde_json::from_value(serde_json::json!({
            "pools":[{"poolId":"hidden-pool-id","label":"Daily","meters":[
                {"meterId":"hidden-id","label":"Daily credits","remaining":12.5,"unit":"credits","window":"24h"},
                {"meterId":"another-hidden-id","label":"Burst","usedPercent":0.0},
                {"meterId":"private id"}
            ]}]
        })).unwrap();
        let (lines, _) = acp_lines(&acp, true);
        assert_eq!(
            lines,
            [
                "Daily · Daily credits: 12.5 credits remaining · 24h",
                "Daily · Burst: 0% used",
                "Daily · Window 3: No reading reported",
            ]
        );
    }

    // The demo agent has no limits, so nothing is read and no CLI is started.
    #[gpui_kit::test]
    fn the_usage_limits_command_opens_a_dialog_without_running_the_agent(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size};
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Offline fixture", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(720.), px(580.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        assert_eq!(
            slash_parse("/usage-limits"),
            Some((SlashCommand::UsageLimits, String::new()))
        );
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                this.agent_ix = this.agents.iter().position(|a| a.offline).unwrap();
                this.run_slash(SlashCommand::UsageLimits, "", w, cx);
                assert!(this.usage_overview.reading.is_empty());
                assert!(this.live.is_empty());
            });
            assert!(w.has_active_dialog(app));
            assert!(engine.store().list_runs(&thread.id).unwrap().is_empty());
        })
        .unwrap();
    }

    // Nothing is allowed in the stored settings, so no agent is ever started.
    #[gpui_kit::test]
    fn claude_terminal_limits_show_with_access_and_an_earlier_sign_ins_reading_is_dropped(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size};
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(720.), px(580.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let key: LimitsKey = ("claude-code".into(), None);
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                this.agents = engine.workspace_agents();
                this.agents
                    .retain(|c| ["claude-code", "antigravity"].contains(&c.provider.as_str()));
                for choice in &mut this.agents {
                    assert!(choice.needs_account);
                    choice.available = true;
                }
                let now = OffsetDateTime::now_utc();
                assert!(this.usage_rows(&[], now).is_empty());
                assert!(this.limits_keys().is_empty());

                for provider in ["claude-code", "antigravity"] {
                    this.settings.usage.access.insert(provider.into(), true);
                }
                assert_eq!(this.limits_keys(), std::slice::from_ref(&key));
                this.agent_ix = this
                    .agents
                    .iter()
                    .position(|c| c.provider == "claude-code")
                    .unwrap();
                this.run_slash(SlashCommand::UsageLimits, "", w, cx);
                assert!(this.usage_overview.reading.contains(&key));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                assert!(this.usage_overview.readings.contains_key(&key));
                let reading = ProviderUsage::Reported {
                    credits: None,
                    source: "Claude account usage",
                    windows: vec![UsageWindow {
                        label: "Session".into(),
                        amount: UsageAmount::UsedPercent(25.),
                        window_minutes: Some(300),
                        resets_at: None,
                    }],
                };
                let now = OffsetDateTime::now_utc();
                this.usage_overview
                    .readings
                    .insert(key.clone(), (now, reading));
                let rows = this.usage_rows(&[], now);
                assert_eq!(rows.len(), 1);
                assert!(rows[0].title.ends_with("Terminal login"));
                assert!(rows[0].blocks[0].lines[0].contains("Session: 75% left"));

                // A sign-in changes while a read is on its way: what it
                // read is dropped and the read starts again.
                this.usage_overview.reads = 0;
                this.forget_limits(None);
                this.read_limits(key.clone(), cx);
                this.forget_limits(None);
                assert!(this.usage_overview.readings.is_empty());
            });
        })
        .unwrap();
        cx.run_until_parked();
        let other: LimitsKey = ("antigravity".into(), None);
        // What Settings sends: the terminal sign-in's status is never read,
        // and a Perihelion account's names it.
        let terminal = |asked| AccountStatus::Probed {
            provider: "claude-code".into(),
            key: "claude-code".into(),
            status: AuthStatus::Unknown {
                reason: "the terminal account is not used".into(),
            },
            asked,
        };
        let account = |email: &str, asked| AccountStatus::Probed {
            provider: "claude-code".into(),
            key: "claude-code/work".into(),
            status: AuthStatus::SignedIn {
                detail: Some(email.into()),
            },
            asked,
        };
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                assert_eq!(this.usage_overview.reads, 2);
                assert!(this.usage_overview.readings.contains_key(&key));
                this.usage_overview.readings.insert(
                    other.clone(),
                    (OffsetDateTime::now_utc(), ProviderUsage::Unsupported),
                );
                // Probes Settings made itself, and ones naming the same
                // account, keep what is shown and a read on its way.
                this.account_status_changed(&account("a@x.dev", false), cx);
                this.read_limits(key.clone(), cx);
                this.account_status_changed(&account("a@x.dev", false), cx);
                this.account_status_changed(&account("a@x.dev", true), cx);
                this.account_status_changed(&terminal(false), cx);
                assert_eq!(this.usage_overview.readings.len(), 2);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                assert_eq!(this.usage_overview.reads, 3);
                assert_eq!(this.usage_overview.readings.len(), 2);
                // The user's check cannot tell whose terminal sign-in it is.
                this.account_status_changed(&terminal(true), cx);
                assert!(!this.usage_overview.readings.contains_key(&key));
                assert!(this.usage_overview.readings.contains_key(&other));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                assert_eq!(this.usage_overview.reads, 4);
                assert!(this.usage_overview.readings.contains_key(&key));
                // Another login: only that agent's limits go and are read again.
                this.account_status_changed(&account("b@x.dev", false), cx);
                assert!(!this.usage_overview.readings.contains_key(&key));
                assert!(this.usage_overview.readings.contains_key(&other));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                assert_eq!(this.usage_overview.reads, 5);
                assert!(this.usage_overview.readings.contains_key(&key));
                // Another folder for the agent is another sign-in; other
                // settings are not.
                let mut settings = this.settings.clone();
                settings.word_wrap = !settings.word_wrap;
                this.apply_settings(settings.clone(), cx);
                assert!(this.usage_overview.readings.contains_key(&key));
                let folder = perihelion_engine::EnvVar {
                    name: "CLAUDE_CONFIG_DIR".into(),
                    value: "/work".into(),
                    ..Default::default()
                };
                settings
                    .provider_env
                    .insert("claude-code".into(), vec![folder]);
                // Another change can bring the new variables in first.
                this.settings = settings.clone();
                this.usage_overview.page.data = Some(Err("old totals".into()));
                this.apply_settings(settings, cx);
                assert!(this.usage_overview.page.data.is_none());
                assert!(!this.usage_overview.readings.contains_key(&key));
                assert!(this.usage_overview.readings.contains_key(&other));
            });
        })
        .unwrap();
        cx.run_until_parked();
        // A sign-in from onboarding reaches the limits too.
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                assert_eq!(this.usage_overview.reads, 6);
                assert!(this.usage_overview.readings.contains_key(&key));
                this.open_onboarding(w, cx);
                let onboarding = this.onboarding.as_ref().unwrap().0.clone();
                onboarding.update(cx, |view, cx| {
                    let acted = AccountStatus::Acted(Some("antigravity".into()));
                    view.on_sign_in_event(&SettingsEvent::AccountStatusChanged(acted), cx);
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let readings = &workspace.read(app).usage_overview.readings;
            assert!(!readings.contains_key(&other));
            assert!(readings.contains_key(&key));
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn one_sidebar_refresh_reads_verified_profiles_with_no_setup_or_model_turn(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            base::Root,
            size,
            test::{TestQueryExt as _, TestWindowExt as _},
        };
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Offline fixture", Isolation::ProjectRoot)
            .unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        let personal = engine.add_provider_account("codex", "Personal").unwrap();
        let claude = engine
            .add_provider_account("claude-code", "Second provider")
            .unwrap();
        let accounts = vec![work.clone(), personal.clone()];
        for (profile, amount) in [(&work, 11), (&personal, 77)] {
            let home = engine.provider_account_dir(profile).unwrap();
            std::fs::write(home.join("fixture-percent"), format!("{amount}\n")).unwrap();
        }
        let cli = data.path().join("offline-codex");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
set -eu
test "$1" = app-server
IFS= read -r pct < "$CODEX_HOME/fixture-percent"
IFS= read -r initialize
printf '{"id":1,"result":{}}\n'
IFS= read -r initialized
IFS= read -r quota
printf '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":%s}}}}\n' "$pct"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let choices = engine.workspace_agents();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for choice in &choices {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", choice.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        cx.update(crate::workspace::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(720.), px(580.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                this.agents.clear();
                cx.notify();
            });
            assert!(w.find_by_label("Usage").visible());
            w.click("open-usage-overview", app);
            w.render_frame(app);
            assert!(workspace.read(app).panel == Panel::Usage);
            // Nothing is read before the access question is answered.
            w.click("usage-deny", app);
            w.press("l", app);
            w.render_frame(app);
            assert!(w.find("usage-overview-empty").visible());
            assert!(workspace.read(app).settings_view.is_none());
            assert!(workspace.read(app).live.is_empty());
            w.press("escape", app);
            assert!(workspace.read(app).panel == Panel::Chat);
            workspace.update(app, |this, cx| {
                this.agents = choices
                    .into_iter()
                    .filter(|choice| choice.account.is_some())
                    .collect();
                for choice in &mut this.agents {
                    choice.available = choice.account_id() != Some(claude.id.as_str());
                }
                let view = cx.new(|cx| {
                    SettingsView::usage_fixture(engine.clone(), cli.clone(), &accounts, w, cx)
                });
                let sub = cx.subscribe(&view, |_, _, _: &SettingsEvent, _| {});
                this.settings_view = Some((view, sub));
                cx.notify();
            });
            w.click("open-usage-overview", app);
            w.render_frame(app);
            assert!(w.find("usage-overview-row-0").visible());
            // Denied: neither the button nor the command starts Codex.
            workspace.update(app, |this, cx| {
                this.refresh_usage_overview(cx);
                assert!(this.usage_overview.checking.is_empty());
                assert!(!this.limits_can_refresh(&this.verified_codex(cx)));
            });
            assert!(
                workspace.read(app).usage_overview.codex.is_empty(),
                "opening is cached/read only"
            );
        })
        .unwrap();
        // The page's scan has read the settings, so allowing Codex now starts
        // no scan of this machine's own history.
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            engine
                .update_usage_settings(|usage| {
                    usage.access.insert("codex".into(), true);
                })
                .unwrap();
            workspace.update(app, |this, cx| this.sync_usage_access(cx).unwrap());
            w.render_frame(app);
            w.click("refresh-usage-overview", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let ws = workspace.read(app);
            let rows = ws.usage_rows(&ws.verified_codex(app), OffsetDateTime::now_utc());
            let row = |label: &str| rows.iter().find(|row| row.title.contains(label)).unwrap();
            assert!(
                row("Work").blocks[0]
                    .lines
                    .iter()
                    .any(|line| line.contains("89% left"))
            );
            assert!(
                row("Personal").blocks[0]
                    .lines
                    .iter()
                    .any(|line| line.contains("23% left"))
            );
            assert_eq!(row("Second provider").status, "Provider CLI unavailable");
            let rendered = rows
                .iter()
                .flat_map(|row| row.blocks.iter())
                .flat_map(|block| &block.lines)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(!rendered.contains(work.id.as_str()));
            assert!(!rendered.contains("do not relay this identity"));
            assert!(ws.live.is_empty());
            assert!(engine.store().list_runs(&thread.id).unwrap().is_empty());
            // Settings opened again while a read is on its way, and it finds
            // the same logins: what was shown stays and the read counts.
            workspace.update(app, |this, cx| {
                this.refresh_usage_overview(cx);
                let view = cx.new(|cx| {
                    SettingsView::usage_fixture(engine.clone(), cli.clone(), &accounts, w, cx)
                });
                let sub = cx.subscribe(&view, |_, _, _: &SettingsEvent, _| {});
                this.settings_view = Some((view, sub));
                let rows = this.usage_rows(&this.verified_codex(cx), OffsetDateTime::now_utc());
                let row = rows.iter().find(|row| row.title.contains("Work")).unwrap();
                assert!(row.blocks[0].lines.iter().any(|l| l.contains("89% left")));
            });
            w.press("escape", app);
            assert!(workspace.read(app).panel == Panel::Chat);
            // Refusing Codex drops what was shown, and a sign-in change too.
            workspace.update(app, |this, cx| {
                assert!(!this.usage_overview.codex.is_empty());
                engine
                    .update_usage_settings(|usage| {
                        usage.access.insert("codex".into(), false);
                    })
                    .unwrap();
                this.sync_usage_access(cx).unwrap();
                assert!(this.usage_overview.codex.is_empty());
                assert!(this.usage_overview.page.data.is_none());
                let key = ("claude-code".to_owned(), None);
                let at = OffsetDateTime::now_utc();
                this.usage_overview
                    .readings
                    .insert(key, (at, ProviderUsage::Unsupported));
                this.reload_agents();
                assert!(this.usage_overview.readings.is_empty());
            });
        })
        .unwrap();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_codex_read_dropped_during_a_probe_starts_again_when_the_probe_ends(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size};
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        engine
            .update_usage_settings(|usage| {
                usage.access.insert("codex".into(), true);
            })
            .unwrap();
        let cli = data.path().join("offline-codex");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
IFS= read -r initialize
printf '{"id":1,"result":{}}\n'
IFS= read -r initialized
IFS= read -r quota
printf '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":11}}}}\n'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(720.), px(580.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let account = Some(work.id.clone());
        let view = cx
            .update_window(window.into(), |_, w, app| {
                workspace.update(app, |this, cx| {
                    this.agents = engine.workspace_agents();
                    this.agents.retain(|choice| choice.account.is_some());
                    this.agents[0].available = true;
                    let accounts = std::slice::from_ref(&work);
                    let view = cx.new(|cx| {
                        SettingsView::usage_fixture(engine.clone(), cli.clone(), accounts, w, cx)
                    });
                    let sub = cx.subscribe(&view, |_, _, _: &SettingsEvent, _| {});
                    this.settings_view = Some((view.clone(), sub));
                    this.sync_usage_access(cx).unwrap();
                    // A sign-in in the terminal ends while a read is on its
                    // way: it is reported, then the account is probed.
                    this.refresh_usage_overview(cx);
                    assert!(this.usage_overview.checking.contains(&account));
                    this.account_status_changed(&AccountStatus::Acted(Some("codex".into())), cx);
                    view.update(cx, |view, _| view.fixture_probing(&work.id, true));
                    view
                })
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                assert!(this.usage_overview.checking.is_empty());
                assert!(this.usage_overview.codex.is_empty());
                view.update(cx, |view, _| view.fixture_probing(&work.id, false));
                let probed = AccountStatus::Probed {
                    provider: "codex".into(),
                    key: format!("codex/{}", work.id),
                    status: AuthStatus::SignedIn { detail: None },
                    asked: false,
                };
                this.account_status_changed(&probed, cx);
                assert!(this.usage_overview.checking.contains(&account));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let overview = &workspace.read(app).usage_overview;
            assert!(overview.codex.contains_key(&account));
            assert!(overview.wanted.is_empty() && overview.checking.is_empty());
        });
    }

    #[gpui_kit::test]
    fn an_instance_switched_off_for_usage_shows_no_limits(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, size};
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(720.), px(580.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let key: LimitsKey = ("codex".into(), Some(work.id.clone()));
        cx.update_window(window.into(), |_, _, app| {
            workspace.update(app, |this, cx| {
                this.agents = engine.workspace_agents();
                this.agents
                    .retain(|c| c.account_id() == Some(work.id.as_str()));
                this.agents[0].available = true;
                engine
                    .update_usage_settings(|usage| {
                        usage.access.insert("codex".into(), true);
                    })
                    .unwrap();
                this.settings = engine.settings().unwrap();
                let now = OffsetDateTime::now_utc();
                let reading = ProviderUsage::Reported {
                    credits: None,
                    source: "Codex account usage",
                    windows: vec![UsageWindow {
                        label: "Session".into(),
                        amount: UsageAmount::UsedPercent(25.),
                        window_minutes: Some(300),
                        resets_at: None,
                    }],
                };
                this.usage_overview
                    .readings
                    .insert(key.clone(), (now, reading));
                let shown = |this: &Workspace| {
                    this.usage_rows(&[], now).iter().any(|row| {
                        row.blocks
                            .iter()
                            .any(|b| b.lines.iter().any(|l| l.contains("75% left")))
                    })
                };
                assert!(shown(this));
                // Settings hands its instances over before the sync.
                let scope = perihelion_core::provider_scope("codex", Some(&work.id));
                engine.set_instance_usage_access(&scope, false).unwrap();
                this.settings.instances = engine.settings().unwrap().instances;
                assert!(!shown(this), "not drawn");
                this.sync_usage_access(cx).unwrap();
                assert!(
                    !this.usage_overview.readings.contains_key(&key),
                    "forgotten"
                );
            });
        })
        .unwrap();
    }
}
