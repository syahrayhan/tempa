//! Totals, per-model rows and chart periods for one time range. Ported from T3
//! Code's `usageAggregation.ts` and `usageFormat.ts` (MIT).

use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::pricing::{self, CostByType, RateTable};
use super::{ModelSelector, Record, Speed, Tokens, UsageProvider, UsageSettings};

const HOUR_MS: i64 = 3_600_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsageRange {
    Day,
    Week,
    #[default]
    Month,
    Quarter,
}

impl UsageRange {
    pub const ALL: [UsageRange; 4] = [Self::Day, Self::Week, Self::Month, Self::Quarter];

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "Past 24h",
            Self::Week => "7 days",
            Self::Month => "30 days",
            Self::Quarter => "90 days",
        }
    }

    fn days(self) -> i32 {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 30,
            Self::Quarter => 90,
        }
    }
}

/// What the cache saved over paying the input price.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Savings {
    Complete(f64),
    /// Some records have no known cache price.
    Partial(f64),
    #[default]
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageTotals {
    pub cost: f64,
    pub tokens: Tokens,
    pub records: u64,
    pub unpriced_records: u64,
    pub sessions: usize,
    pub by_type: CostByType,
    /// Reported costs with no split by token type.
    pub unsplit: f64,
    /// Standard, fast and ultrafast.
    pub speed_cost: [f64; 3],
    /// What the faster speeds added over the standard price.
    pub speed_premium: f64,
    pub savings: Savings,
}

impl UsageTotals {
    /// The share of prompt tokens read from the cache.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let prompt = self
            .tokens
            .input
            .saturating_add(self.tokens.cached)
            .saturating_add(self.tokens.cache_write);
        (prompt > 0).then(|| self.tokens.cached as f64 / prompt as f64)
    }

    pub fn unpriced_share(&self) -> f64 {
        if self.records == 0 {
            0.
        } else {
            self.unpriced_records as f64 / self.records as f64
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderTotals {
    pub provider: UsageProvider,
    pub cost: f64,
    pub tokens: u64,
    pub sessions: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelTotals {
    pub provider: UsageProvider,
    pub model: String,
    pub cost: f64,
    pub tokens: u64,
    pub records: u64,
    pub unpriced_records: u64,
    /// Every name that counts in this row in any range, which "Map to" may
    /// make differ from [`Self::model`].
    pub sources: Vec<String>,
}

impl ModelTotals {
    /// Nothing of it has a price.
    pub fn unpriced(&self) -> bool {
        self.records > 0 && self.unpriced_records >= self.records
    }
}

/// One day, or one hour of the past 24.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Period {
    pub label: String,
    /// `(cost, tokens)` in the order of [`UsageReport::models`].
    pub models: Vec<(f64, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageReport {
    pub totals: UsageTotals,
    /// Agents with activity.
    pub providers: Vec<ProviderTotals>,
    /// Most expensive first.
    pub models: Vec<ModelTotals>,
    /// Oldest first.
    pub periods: Vec<Period>,
    /// "Dec 1 to Dec 24".
    pub window: String,
    /// Every model of the window before the filter, to choose from.
    pub seen_models: Vec<(UsageProvider, String)>,
}

/// The "Map to" target of `model` after following the chain, unless it cycles.
fn resolve<'a>(aliases: &'a BTreeMap<String, String>, model: &str) -> Option<&'a str> {
    let mut target = aliases.get(model)?;
    for _ in 0..aliases.len() {
        match aliases.get(target) {
            Some(next) => target = next,
            None => return Some(target),
        }
    }
    None
}

fn kept(settings: &UsageSettings, record: &Record) -> bool {
    let matches = |selector: &ModelSelector| {
        selector.model == record.model.trim()
            && selector
                .provider
                .as_deref()
                .is_none_or(|p| p == record.provider.id())
    };
    let filter = &settings.model_filter;
    filter
        .include
        .as_ref()
        .is_none_or(|list| list.iter().any(matches))
        && !filter.exclude.iter().any(matches)
}

/// The report for `range` ending at `now` (Unix milliseconds) in `zone`.
pub fn usage_report(
    records: &[Record],
    settings: &UsageSettings,
    table: &RateTable,
    range: UsageRange,
    now: i64,
    zone: &TimeZone,
) -> UsageReport {
    let zoned = |ms: i64| {
        zone.to_datetime(Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH))
    };
    let today = zoned(now).date();
    let first = (1..range.days()).fold(today, |day, _| day.yesterday().unwrap_or(day));
    let since = now - now.rem_euclid(60_000) - 24 * HOUR_MS;
    let day_label = |ms: i64| zoned(ms).strftime("%b %-d").to_string();

    let (mut periods, window): (Vec<Period>, String) = if range == UsageRange::Day {
        let periods = (0..24)
            .map(|hour| Period {
                label: {
                    let at = zoned(since + hour * HOUR_MS);
                    crate::clock::time_of_day(at.hour().into(), at.minute().into())
                },
                models: Vec::new(),
            })
            .collect();
        (
            periods,
            format!("{} to {}", day_label(since), day_label(now)),
        )
    } else {
        let mut day = first;
        let mut periods = Vec::new();
        while day <= today {
            periods.push(Period {
                label: day.strftime("%b %-d").to_string(),
                models: Vec::new(),
            });
            let Ok(next) = day.tomorrow() else { break };
            day = next;
        }
        let window = format!("{} to {}", first.strftime("%b %-d"), day_label(now));
        (periods, window)
    };

    let mut totals = UsageTotals::default();
    let mut sessions = HashSet::new();
    let mut providers: BTreeMap<UsageProvider, (f64, u64, HashSet<&str>)> = BTreeMap::new();
    let mut models: Vec<ModelTotals> = Vec::new();
    let mut model_index: BTreeMap<(UsageProvider, String), usize> = BTreeMap::new();
    let mut cells: Vec<BTreeMap<usize, (f64, u64)>> = vec![BTreeMap::new(); periods.len()];
    let mut seen = std::collections::BTreeSet::new();
    let (mut saved, mut known, mut unknown) = (0., false, false);

    for record in records {
        let period = if range == UsageRange::Day {
            if record.time < since || record.time > now {
                continue;
            }
            usize::try_from((record.time - since) / HOUR_MS)
                .unwrap_or(0)
                .min(23)
        } else {
            let date = zoned(record.time).date();
            if date < first || date > today {
                continue;
            }
            first
                .until(date)
                .ok()
                .and_then(|span| usize::try_from(span.get_days()).ok())
                .unwrap_or(0)
        };
        seen.insert((record.provider, record.model.trim().to_owned()));
        if !kept(settings, record) {
            continue;
        }
        let mapped = resolve(&settings.aliases, &record.model).map(|model| {
            let rate_model = (!table.knows(model))
                .then(|| pricing::rate_model(record.provider, model))
                .flatten();
            Record {
                model: model.to_owned(),
                rate_model,
                ..record.clone()
            }
        });
        let record_as = mapped.as_ref().unwrap_or(record);
        let priced = pricing::price(table, &settings.prices, record_as);
        let tokens = record.tokens.total();

        totals.cost += priced.cost;
        totals.tokens.add(&record.tokens);
        totals.records += 1;
        totals.unpriced_records += u64::from(priced.unpriced);
        match priced.by_type {
            Some(split) => {
                totals.by_type.input += split.input;
                totals.by_type.cache_read += split.cache_read;
                totals.by_type.cache_write += split.cache_write;
                totals.by_type.output += split.output;
            }
            None => totals.unsplit += priced.cost,
        }
        let speed = match record.speed {
            Speed::Standard => 0,
            Speed::Fast => 1,
            Speed::Ultrafast => 2,
        };
        totals.speed_cost[speed] += priced.cost;
        totals.speed_premium += priced.speed_premium;
        // Without cache reads there is nothing to save, known price or not.
        if record.tokens.cached > 0 {
            match priced.cache_savings {
                Some(savings) if !priced.unpriced => {
                    saved += savings;
                    known = true;
                }
                _ => unknown = true,
            }
        }
        let session = Some(record.session.as_str()).filter(|s| !s.is_empty());
        sessions.extend(session.map(|session| (record.provider, session)));

        let provider = providers.entry(record.provider).or_default();
        provider.0 += priced.cost;
        provider.1 = provider.1.saturating_add(tokens);
        provider.2.extend(session);

        let at = *model_index
            .entry((record.provider, record_as.model.clone()))
            .or_insert_with(|| {
                models.push(ModelTotals {
                    provider: record.provider,
                    model: record_as.model.clone(),
                    cost: 0.,
                    tokens: 0,
                    records: 0,
                    unpriced_records: 0,
                    sources: Vec::new(),
                });
                models.len() - 1
            });
        let model = &mut models[at];
        model.cost += priced.cost;
        model.tokens = model.tokens.saturating_add(tokens);
        model.records += 1;
        model.unpriced_records += u64::from(priced.unpriced);
        if let Some(cells) = cells.get_mut(period) {
            let cell = cells.entry(at).or_default();
            cell.0 += priced.cost;
            cell.1 = cell.1.saturating_add(tokens);
        }
    }

    totals.sessions = sessions.len();
    totals.savings = match (known, unknown) {
        (false, _) => Savings::Unavailable,
        (true, false) => Savings::Complete(saved),
        (true, true) => Savings::Partial(saved),
    };
    // "Hide" must cover a row's names in every range, not only this one's: all
    // kept records, and the aliases that lead to the row.
    let names = records
        .iter()
        .map(|r| (Some(r.provider), r.model.as_str()))
        .chain(settings.aliases.keys().map(|name| (None, name.as_str())));
    for (provider, name) in names {
        let target = resolve(&settings.aliases, name).unwrap_or(name);
        let name = name.trim();
        for model in &mut models {
            if model.model == target
                && provider.is_none_or(|p| p == model.provider)
                && !model.sources.iter().any(|held| held == name)
            {
                model.sources.push(name.to_owned());
            }
        }
    }
    let mut order: Vec<usize> = (0..models.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&models[a], &models[b]);
        b.cost
            .total_cmp(&a.cost)
            .then(b.tokens.cmp(&a.tokens))
            .then_with(|| a.model.cmp(&b.model))
    });
    for (period, cells) in periods.iter_mut().zip(cells) {
        period.models = order
            .iter()
            .map(|at| cells.get(at).copied().unwrap_or_default())
            .collect();
    }
    UsageReport {
        totals,
        providers: providers
            .into_iter()
            .map(|(provider, (cost, tokens, sessions))| ProviderTotals {
                provider,
                cost,
                tokens,
                sessions: sessions.len(),
            })
            .collect(),
        models: order.into_iter().map(|at| models[at].clone()).collect(),
        periods,
        window,
        seen_models: seen.into_iter().collect(),
    }
}

/// `$1,234.56`.
pub fn format_usd(value: f64) -> String {
    let fixed = format!("{:.2}", value.abs());
    let (whole, cents) = fixed.split_once('.').unwrap_or((&fixed, "00"));
    let mut grouped = String::new();
    for (ix, digit) in whole.chars().enumerate() {
        if ix > 0 && (whole.len() - ix) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if value < 0. { "-" } else { "" };
    format!("{sign}${grouped}.{cents}")
}

/// `950`, `1.5K`, `12.3M`.
pub fn format_tokens(value: u64) -> String {
    if value < 1000 {
        return value.to_string();
    }
    const SUFFIXES: [&str; 4] = ["K", "M", "B", "T"];
    let mut unit = 0;
    // Choose the unit after rounding, so 999,999 reads 1M rather than 1000K.
    while value as f64 / 1e3_f64.powi(unit as i32 + 1) >= 999.5 && unit < 3 {
        unit += 1;
    }
    let scaled = value as f64 / 1e3_f64.powi(unit as i32 + 1);
    let digits = if scaled >= 100. {
        0
    } else if scaled >= 10. {
        1
    } else {
        2
    };
    let mut text = format!("{scaled:.digits$}");
    if text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    format!("{text}{}", SUFFIXES[unit])
}

/// A share of 0 to 1. A nonzero one never reads 0%, a partial one never 100%.
pub fn format_percent(share: f64) -> String {
    let percent = share * 100.;
    let text = |percent: f64| {
        let text = format!("{percent:.1}");
        format!("{}%", text.strip_suffix(".0").unwrap_or(&text))
    };
    if percent > 0. && percent < 0.1 {
        "<0.1%".to_owned()
    } else if percent < 100. && percent > 99.9 {
        ">99.9%".to_owned()
    } else {
        text(percent)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ModelPrice;
    use super::*;

    const NOW: i64 = 1_767_323_045_000; // 2026-01-02T03:04:05Z

    fn record(model: &str, ago_hours: i64, input: u64, cached: u64) -> Record {
        Record {
            model: model.into(),
            session: model.into(),
            tokens: Tokens {
                input,
                cached,
                ..Tokens::default()
            },
            ..Record::empty(UsageProvider::Claude, NOW - ago_hours * HOUR_MS)
        }
    }

    fn report(records: &[Record], settings: &UsageSettings, range: UsageRange) -> UsageReport {
        let table = RateTable::default();
        usage_report(records, settings, &table, range, NOW, &TimeZone::UTC)
    }

    #[test]
    fn prices_aliases_filters_and_buckets_by_range() {
        let mut settings = UsageSettings::default();
        let price = ModelPrice {
            input: 10.,
            output: 0.,
            cache_read: Some(1.),
            cache_write: None,
        };
        settings.prices.insert("big".into(), price);
        settings.aliases.insert("old".into(), "big".into());
        settings.aliases.insert("loop".into(), "loop".into());
        settings.model_filter.exclude.push(ModelSelector {
            provider: None,
            model: "hidden".into(),
        });
        let records = [
            record("big", 1, 1_000_000, 1_000_000),
            record("old", 30, 1_000_000, 0),
            record("loop", 2, 5, 0),
            record("hidden", 1, 9, 0),
            record("big", 24 * 8, 7, 0),
        ];
        let week = report(&records, &settings, UsageRange::Week);
        assert_eq!(week.periods.len(), 7);
        assert_eq!(week.window, "Dec 27 to Jan 2");
        assert_eq!(week.totals.cost, 21.);
        assert_eq!((week.totals.records, week.totals.unpriced_records), (3, 1));
        assert_eq!(week.totals.savings, Savings::Complete(9.));
        assert_eq!(week.totals.sessions, 3);
        assert_eq!(week.models[0].model, "big");
        assert_eq!(week.models[0].records, 2);
        assert!(week.models[1].unpriced());
        assert_eq!(week.seen_models.len(), 4);
        // 30 hours ago is two days back in UTC.
        assert_eq!(week.periods[4].models[0], (10., 1_000_000));

        let day = report(&records, &settings, UsageRange::Day);
        assert_eq!(day.periods.len(), 24);
        assert_eq!(day.totals.cost, 11.);
        assert_eq!(day.totals.cache_hit_rate(), Some(1_000_000. / 2_000_005.));
    }

    #[test]
    fn an_empty_window_has_no_savings() {
        let empty = report(&[], &UsageSettings::default(), UsageRange::Month);
        assert_eq!(empty.totals.savings, Savings::Unavailable);
        assert_eq!(empty.periods.len(), 30);
        assert!(empty.models.is_empty() && empty.totals.cache_hit_rate().is_none());
    }

    #[test]
    fn formats_as_t3_does() {
        assert_eq!(format_usd(1_234_567.891), "$1,234,567.89");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1500), "1.5K");
        assert_eq!(format_tokens(999_999), "1M");
        assert_eq!(format_percent(0.0001), "<0.1%");
        assert_eq!(format_percent(0.99999), ">99.9%");
        assert_eq!(format_percent(0.5), "50%");
    }

    #[test]
    fn hiding_a_row_hides_every_model_mapped_into_it_once() {
        let mut settings = UsageSettings::default();
        settings.aliases.insert("old".into(), "new".into());
        let records = [record("old", 1, 1, 0), record("new", 1, 1, 0)];
        let row = report(&records, &settings, UsageRange::Week).models;
        assert_eq!(row.len(), 1);
        let filter = &mut settings.model_filter;
        filter.hide(row[0].provider, &row[0].sources);
        filter.hide(row[0].provider, &row[0].sources);
        assert_eq!(filter.exclude.len(), 2);
        assert!(
            report(&records, &settings, UsageRange::Week)
                .models
                .is_empty()
        );
    }

    #[test]
    fn savings_are_partial_only_for_cache_reads_and_blank_sessions_do_not_count() {
        let mut settings = UsageSettings::default();
        let price = ModelPrice {
            input: 10.,
            output: 0.,
            cache_read: Some(1.),
            cache_write: None,
        };
        settings.prices.insert("big".into(), price);
        let mut blank = record("big", 1, 0, 1_000_000);
        blank.session.clear();
        let priced = report(
            &[blank.clone(), record("unknown", 1, 5, 0)],
            &settings,
            UsageRange::Week,
        );
        assert_eq!(priced.totals.savings, Savings::Complete(9.));
        assert_eq!(priced.totals.sessions, 1);
        assert_eq!(priced.providers[0].sessions, 1);
        let partial = report(
            &[blank, record("unknown", 1, 5, 1)],
            &settings,
            UsageRange::Week,
        );
        assert_eq!(partial.totals.savings, Savings::Partial(9.));
    }

    #[test]
    fn hiding_a_mapped_row_keeps_it_hidden_in_a_longer_range() {
        let mut settings = UsageSettings::default();
        settings.aliases.insert("old".into(), "big".into());
        settings.aliases.insert("unused".into(), "old".into());
        let records = [record("big", 1, 1, 0), record("old", 24 * 40, 1, 0)];
        let week = report(&records, &settings, UsageRange::Week);
        let row = &week.models[0];
        assert!(row.sources.iter().any(|name| name == "unused"));
        settings.model_filter.hide(row.provider, &row.sources);
        let quarter = report(&records, &settings, UsageRange::Quarter);
        assert!(quarter.models.is_empty());
    }
}
