//! What tokens would cost at API list prices. Ported from T3 Code's
//! `usagePricing.ts` (MIT).
//!
//! T3 downloads LiteLLM's price table at run time. Perihelion makes no such request:
//! `rates.json` is a copy of the model makers' entries of that table (MIT,
//! BerriAI/litellm), taken on 2026-12-21. A model it does not list is unpriced
//! until the user sets a price or a "Map to".

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde_json::{Map, Value};

use super::{Record, Speed, Tokens, UsageProvider, transcripts};

const BUILT_IN: &str = include_str!("rates.json");

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rates {
    input: f64,
    output: f64,
    /// `None` when unpublished: the estimate uses the input price and the
    /// cache saving stays unknown.
    cache_read: Option<f64>,
    cache_write: f64,
    cache_write_1h: f64,
}

#[derive(Clone, Debug)]
struct SpeedRates {
    standard: Rates,
    fast: Option<Rates>,
    ultrafast: Option<Rates>,
}

#[derive(Clone, Debug)]
struct ModelRate {
    base: SpeedRates,
    /// `(threshold, rates)`: a longer prompt bills every token at the tier.
    /// Highest threshold first.
    tiers: Vec<(u64, SpeedRates)>,
}

/// A price the user set, in US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

impl ModelPrice {
    pub fn is_valid(&self) -> bool {
        [
            Some(self.input),
            Some(self.output),
            self.cache_read,
            self.cache_write,
        ]
        .into_iter()
        .flatten()
        .all(|price| price.is_finite() && price >= 0.)
    }

    fn rate(&self) -> ModelRate {
        let per_token = |price: f64| price / 1e6;
        let cache_write = per_token(self.cache_write.unwrap_or(self.input));
        ModelRate {
            base: SpeedRates {
                standard: Rates {
                    input: per_token(self.input),
                    output: per_token(self.output),
                    cache_read: Some(per_token(self.cache_read.unwrap_or(self.input))),
                    cache_write,
                    cache_write_1h: cache_write,
                },
                fast: None,
                ultrafast: None,
            },
            tiers: Vec::new(),
        }
    }
}

fn number(entry: &Map<String, Value>, key: &str) -> Option<f64> {
    entry
        .get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
}

fn read_rates(
    entry: &Map<String, Value>,
    suffix: &str,
    standard: Option<&Rates>,
    output_fallback: Option<f64>,
) -> Option<Rates> {
    let input = number(entry, &format!("input_cost_per_token{suffix}"))?;
    let output = number(entry, &format!("output_cost_per_token{suffix}")).or(output_fallback)?;
    // A rate a tier leaves out keeps the standard rate's ratio to input.
    let scaled = |pick: fn(&Rates) -> Option<f64>| {
        let standard = standard.filter(|s| s.input > 0.)?;
        Some(pick(standard)? / standard.input * input)
    };
    let cache_read = number(entry, &format!("cache_read_input_token_cost{suffix}"))
        .or_else(|| scaled(|s| s.cache_read));
    let cache_write = number(entry, &format!("cache_creation_input_token_cost{suffix}"))
        .or_else(|| scaled(|s| Some(s.cache_write)))
        .unwrap_or(input);
    let cache_write_1h = number(
        entry,
        &format!("cache_creation_input_token_cost_above_1hr{suffix}"),
    )
    .or_else(|| scaled(|s| Some(s.cache_write_1h)))
    .unwrap_or(cache_write);
    Some(Rates {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h,
    })
}

fn scale(rates: Rates, by: f64) -> Rates {
    Rates {
        input: rates.input * by,
        output: rates.output * by,
        cache_read: rates.cache_read.map(|r| r * by),
        cache_write: rates.cache_write * by,
        cache_write_1h: rates.cache_write_1h * by,
    }
}

fn read_speeds(entry: &Map<String, Value>, standard: Rates, suffix: &str) -> SpeedRates {
    let multiple = entry
        .get("provider_specific_entry")
        .and_then(|v| v["fast"].as_f64())
        .filter(|n| *n > 0.);
    SpeedRates {
        standard,
        fast: match multiple {
            Some(multiple) => Some(scale(standard, multiple)),
            None => read_rates(entry, &format!("{suffix}_priority"), Some(&standard), None),
        },
        ultrafast: read_rates(entry, &format!("{suffix}_ultrafast"), Some(&standard), None),
    }
}

/// `200` from `input_cost_per_token_above_200k_tokens`.
fn tier_threshold(key: &str) -> Option<u64> {
    let rest = key.strip_prefix("input_cost_per_token_above_")?;
    let (digits, tail) = rest.split_once("k_tokens")?;
    matches!(tail, "" | "_priority" | "_ultrafast")
        .then(|| digits.parse().ok())
        .flatten()
}

#[derive(Debug, Default)]
pub struct RateTable(HashMap<String, ModelRate>);

impl RateTable {
    /// A LiteLLM price document. Entries without input and output prices are
    /// dropped, so a cost is never understated.
    fn parse(document: &str) -> Self {
        let entries: BTreeMap<String, Value> = serde_json::from_str(document).unwrap_or_default();
        let mut table = HashMap::new();
        let mut aliases = Vec::new();
        for (name, value) in &entries {
            let Some(entry) = value.as_object() else {
                continue;
            };
            let key = name.trim().to_lowercase();
            let Some(standard) = read_rates(entry, "", None, None) else {
                if let Some(target) = entry.get("alias_of").and_then(Value::as_str) {
                    aliases.push((key, target.trim().to_lowercase()));
                }
                continue;
            };
            let mut thresholds: Vec<u64> =
                entry.keys().filter_map(|key| tier_threshold(key)).collect();
            thresholds.sort_unstable_by(|a, b| b.cmp(a));
            thresholds.dedup();
            let tiers = thresholds
                .into_iter()
                .map(|threshold| {
                    let suffix = format!("_above_{threshold}k_tokens");
                    let tier = read_rates(entry, &suffix, Some(&standard), Some(standard.output))
                        .unwrap_or(standard);
                    (threshold * 1000, read_speeds(entry, tier, &suffix))
                })
                .collect();
            table.insert(
                key,
                ModelRate {
                    base: read_speeds(entry, standard, ""),
                    tiers,
                },
            );
        }
        // `maker/model` also answers for the bare `model`. The built-in copy
        // holds only the makers' own prefixes, so the first one wins.
        let prefixed: Vec<(String, ModelRate)> = table
            .iter()
            .filter(|(key, _)| !key.starts_with("opencode_go/"))
            .filter_map(|(key, rate)| Some((key.rsplit_once('/')?.1.to_owned(), rate.clone())))
            .collect();
        for (bare, rate) in prefixed {
            table.entry(bare).or_insert(rate);
        }
        for (key, target) in aliases {
            if let Some(rate) = table.get(&target).cloned() {
                table.entry(key).or_insert(rate);
            }
        }
        Self(table)
    }

    pub fn built_in() -> &'static Self {
        static TABLE: OnceLock<RateTable> = OnceLock::new();
        TABLE.get_or_init(|| Self::parse(BUILT_IN))
    }

    fn lookup(&self, model: &str) -> Option<&ModelRate> {
        let key = model.trim().to_lowercase();
        // Claude's `[1m]` variants bill at the base tier.
        let key = key.split('[').next().unwrap_or_default();
        let bare = key.rsplit('/').next().unwrap_or_default();
        // Placeholders are unbilled, and a bare family name names no price.
        const UNPRICEABLE: [&str; 7] = [
            "",
            "<synthetic>",
            "synthetic",
            "opus",
            "sonnet",
            "haiku",
            "fable",
        ];
        if UNPRICEABLE.contains(&bare) {
            return None;
        }
        self.0.get(key)
    }

    pub(super) fn knows(&self, model: &str) -> bool {
        self.lookup(model).is_some()
    }

    /// Model names the table prices, for the "Map to" list.
    pub fn models(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .0
            .keys()
            .filter(|key| !key.contains('/'))
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names
    }
}

/// Copilot writes `claude-sonnet-4.5` where the table has `claude-sonnet-4-5`.
fn dashed_claude(model: &str) -> Option<String> {
    let (family, version) = model.strip_prefix("claude-")?.split_once('-')?;
    let (major, rest) = version.split_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let minor = rest.split('-').next().unwrap_or_default();
    (!family.is_empty()
        && family.bytes().all(|b| b.is_ascii_lowercase())
        && digits(major)
        && digits(minor))
    .then(|| format!("claude-{family}-{major}-{rest}"))
}

/// The name the table prices a provider's own model id under, when the two
/// differ.
pub(super) fn rate_model(provider: UsageProvider, model: &str) -> Option<String> {
    match provider {
        UsageProvider::Antigravity => {}
        // `maker/model`; tool results and summaries name neither.
        UsageProvider::Pi => {
            return model
                .split_once('/')
                .filter(|_| model != transcripts::PI_UNATTRIBUTED)
                .map(|(_, model)| model.to_owned());
        }
        UsageProvider::Copilot => return dashed_claude(model),
        _ => return None,
    }
    // Effort and routing variants share the base model's price.
    const VARIANTS: [&str; 11] = [
        "-extra-low",
        "-low",
        "-medium",
        "-high",
        "-tiered",
        "-control",
        "-thinking",
        "-agent",
        "-orchestrator",
        "-trial",
        "-n",
    ];
    let base = if model.starts_with("gemini-") && (model.ends_with("-b") || model.ends_with("-h")) {
        &model[..model.len() - 2]
    } else {
        VARIANTS
            .iter()
            .chain([&"-r"])
            .find_map(|suffix| model.strip_suffix(suffix))
            .unwrap_or(model)
    };
    let priced = match model {
        "gemini-3-flash-a"
        | "gemini-3-flash-b"
        | "gemini-3-flash-agent"
        | "gemini-3-flash-agent-a"
        | "gemini-3-flash-agent-b" => "gemini-3.5-flash",
        "gemini-3.7-flash-safety-le" => "gemini-3.7-flash",
        "gemini-pro-orchestrator-neon" => "gemini-4-neon",
        "gemini-pro-orchestrator-argon" | "gemini-pro-orchestrator-g1-pro" => "gemini-4-argon",
        "gemini-pro-orchestrator" => "gemini-4-carbon",
        _ if base == "gemini-3-flash" => "gemini-3-flash-preview",
        _ => base,
    };
    (priced != model).then(|| priced.to_owned())
}

/// Dollars per kind of token. `unsplit` is a reported total with no breakdown.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CostByType {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}

impl CostByType {
    fn total(&self) -> f64 {
        self.input + self.cache_read + self.cache_write + self.output
    }

    fn times(&self, by: f64) -> Self {
        Self {
            input: self.input * by,
            cache_read: self.cache_read * by,
            cache_write: self.cache_write * by,
            output: self.output * by,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Priced {
    pub cost: f64,
    /// Neither a price nor a reported cost.
    pub unpriced: bool,
    pub by_type: Option<CostByType>,
    /// What fast or ultrafast added over the standard price.
    pub speed_premium: f64,
    /// `None` when the cache read price is unknown.
    pub cache_savings: Option<f64>,
}

fn by_type(tokens: &Tokens, hour_writes: u64, rates: &Rates) -> CostByType {
    let hour = hour_writes.min(tokens.cache_write);
    CostByType {
        input: tokens.input as f64 * rates.input,
        cache_read: tokens.cached as f64 * rates.cache_read.unwrap_or(rates.input),
        cache_write: (tokens.cache_write - hour) as f64 * rates.cache_write
            + hour as f64 * rates.cache_write_1h,
        output: tokens.output as f64 * rates.output,
    }
}

fn rates_at(rate: &ModelRate, speed: Speed, tokens: &Tokens) -> Rates {
    let prompt = tokens
        .input
        .saturating_add(tokens.cached)
        .saturating_add(tokens.cache_write);
    let tier = rate
        .tiers
        .iter()
        .find(|(threshold, _)| prompt > *threshold)
        .map(|(_, rates)| rates);
    let pick = |rates: &SpeedRates| match speed {
        Speed::Standard => Some(rates.standard),
        Speed::Fast => rates.fast,
        Speed::Ultrafast => rates.ultrafast,
    };
    tier.and_then(pick)
        .or_else(|| pick(&rate.base))
        .unwrap_or_else(|| tier.unwrap_or(&rate.base).standard)
}

/// Prices one record. `overrides` are the user's prices, keyed by model; one
/// beats both the table and the provider's reported cost. Reasoning tokens are
/// part of `output` and are not charged twice.
pub(super) fn price(
    table: &RateTable,
    overrides: &BTreeMap<String, ModelPrice>,
    record: &Record,
) -> Priced {
    let custom = overrides
        .get(record.model.trim())
        .filter(|price| price.is_valid())
        .map(ModelPrice::rate);
    let reported = record
        .cost
        .filter(|cost| custom.is_none() && cost.is_finite() && *cost >= 0.);
    let rate = custom.as_ref().or_else(|| {
        record
            .rate_model
            .as_deref()
            .and_then(|model| table.lookup(model))
            .or_else(|| table.lookup(&record.model))
    });
    let Some(rate) = rate else {
        return Priced {
            cost: reported.unwrap_or(0.),
            unpriced: reported.is_none(),
            ..Default::default()
        };
    };
    let rates = rates_at(rate, record.speed, &record.tokens);
    let cache_savings = rates
        .cache_read
        .map(|read| record.tokens.cached as f64 * (rates.input - read));
    let list = by_type(&record.tokens, record.hour_writes, &rates);
    let list_total = list.total();
    if let Some(reported) = reported.filter(|_| list_total <= 0.) {
        return Priced {
            cost: reported,
            cache_savings,
            ..Default::default()
        };
    }
    let premium = if record.speed == Speed::Standard {
        0.
    } else {
        let standard = rates_at(rate, Speed::Standard, &record.tokens);
        list_total - by_type(&record.tokens, record.hour_writes, &standard).total()
    };
    let share = reported.map_or(1., |reported| reported / list_total);
    Priced {
        cost: reported.unwrap_or(list_total),
        unpriced: false,
        by_type: Some(list.times(share)),
        speed_premium: premium * share,
        cache_savings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(model: &str, tokens: Tokens) -> Record {
        Record {
            model: model.into(),
            tokens,
            ..Record::empty(UsageProvider::Claude, 0)
        }
    }

    #[test]
    fn rates_price_every_token_kind_tiers_speeds_and_overrides() {
        let table = RateTable::parse(
            r#"{
              "maker/m": {"input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6,
                "cache_read_input_token_cost": 1e-7, "cache_creation_input_token_cost": 2e-6,
                "cache_creation_input_token_cost_above_1hr": 4e-6,
                "input_cost_per_token_above_200k_tokens": 3e-6,
                "provider_specific_entry": {"fast": 2}},
              "half": {"input_cost_per_token": 1e-6},
              "other": {"alias_of": "maker/m"}
            }"#,
        );
        let tokens = Tokens {
            input: 10,
            cached: 20,
            cache_write: 30,
            output: 40,
            reasoning: 40,
        };
        let none = BTreeMap::new();
        let mut one = record("m[1m]", tokens);
        one.hour_writes = 10;
        let priced = price(&table, &none, &one);
        // 10 input, 20 reads at a tenth, 20 five-minute and 10 one-hour writes, 40 output.
        assert!((priced.cost - (10. + 2. + 40. + 40. + 80.) * 1e-6).abs() < 1e-12);
        assert!((priced.cache_savings.unwrap() - 18e-6).abs() < 1e-12);

        one.speed = Speed::Fast;
        let fast = price(&table, &none, &one);
        assert!((fast.cost - priced.cost * 2.).abs() < 1e-12);
        assert!((fast.speed_premium - priced.cost).abs() < 1e-12);

        // A long prompt bills every token at the tier, ratios kept.
        let long = record(
            "other",
            Tokens {
                input: 300_000,
                ..Default::default()
            },
        );
        assert!((price(&table, &none, &long).cost - 0.9).abs() < 1e-9);

        assert!(price(&table, &none, &record("half", tokens)).unpriced);
        assert!(price(&table, &none, &record("sonnet", tokens)).unpriced);

        // A reported cost wins over the table; the user's price wins over both.
        let mut reported = record("m", tokens);
        reported.cost = Some(1.5);
        assert_eq!(price(&table, &none, &reported).cost, 1.5);
        let custom = BTreeMap::from([(
            "m".to_owned(),
            ModelPrice {
                input: 1_000_000.,
                output: 0.,
                cache_read: None,
                cache_write: Some(0.),
            },
        )]);
        assert_eq!(price(&table, &custom, &reported).cost, 30.);
    }

    #[test]
    fn built_in_table_prices_current_models() {
        let table = RateTable::built_in();
        assert!(table.models().len() > 150);
        for model in ["claude-opus-5", "gpt-6.3-astra", "claude-haiku-4-5"] {
            assert!(table.lookup(model).is_some(), "{model}");
        }
        assert_eq!(
            rate_model(UsageProvider::Antigravity, "gemini-3.7-flash-high").as_deref(),
            Some("gemini-3.7-flash")
        );
        assert_eq!(rate_model(UsageProvider::Claude, "claude-x-high"), None);
    }
}
