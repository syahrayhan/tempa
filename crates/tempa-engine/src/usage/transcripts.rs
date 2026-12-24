//! One line of a Claude Code or Codex history, ported from T3 Code's
//! `claudeUsage.ts` and `codexUsage.ts` (MIT). Only counts, names and times are
//! read out: serde skips message text without building it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Record, Speed, Tokens, UsageProvider};

pub(super) fn count(value: &Value) -> u64 {
    value
        .as_f64()
        .filter(|n| n.is_finite() && *n > 0.)
        .map_or(0, |n| n as u64)
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

pub(super) fn time_ms(value: &str) -> Option<i64> {
    value
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|at| at.as_millisecond())
}

// Claude Code ------------------------------------------------------------

#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(rename = "type", default)]
    kind: Value,
    #[serde(default)]
    timestamp: Value,
    #[serde(rename = "requestId", default)]
    request: Value,
    #[serde(rename = "sessionId", default)]
    session: Value,
    #[serde(rename = "costUSD", default)]
    cost: Value,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    model: Value,
    #[serde(default)]
    usage: Value,
}

const SYNTHETIC: &str = "<synthetic>";

fn claude_tokens(usage: &Value) -> Tokens {
    let output = count(&usage["output_tokens"]);
    Tokens {
        input: count(&usage["input_tokens"]),
        cached: count(&usage["cache_read_input_tokens"]),
        cache_write: count(&usage["cache_creation_input_tokens"]),
        output,
        reasoning: count(&usage["output_tokens_details"]["thinking_tokens"]).min(output),
    }
}

fn hour_writes(usage: &Value) -> u64 {
    count(&usage["cache_creation"]["ephemeral_1h_input_tokens"])
}

/// Claude Code repeats a message under one key for every content block, so
/// callers count each key once, at its largest.
pub(super) fn parse_claude(line: &str, out: &mut Vec<Record>) {
    if !line.contains("\"usage\"") {
        return;
    }
    let Ok(line) = serde_json::from_str::<ClaudeLine>(line) else {
        return;
    };
    if line.kind.as_str() != Some("assistant") {
        return;
    }
    let Some(message) = line.message.filter(|m| m.usage.is_object()) else {
        return;
    };
    let Some(time) = line.timestamp.as_str().and_then(time_ms) else {
        return;
    };
    let Some(model) = text(&message.model).filter(|m| *m != SYNTHETIC) else {
        return;
    };
    let key = match (message.id.as_str(), line.request.as_str()) {
        (None, None) => None,
        (id, request) => Some(format!(
            "{}:{}",
            id.unwrap_or_default(),
            request.unwrap_or_default()
        )),
    };
    let usage = &message.usage;
    let record = Record {
        model: model.to_owned(),
        session: line.session.as_str().unwrap_or_default().to_owned(),
        tokens: claude_tokens(usage),
        hour_writes: hour_writes(usage),
        cost: line.cost.as_f64().filter(|c| c.is_finite()),
        speed: if usage["speed"].as_str() == Some("fast") {
            Speed::Fast
        } else {
            Speed::Standard
        },
        key,
        ..Record::empty(UsageProvider::Claude, time)
    };
    // Advisor calls run on another model and appear only in `iterations`.
    let advisors: Vec<Record> = usage["iterations"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, it)| it["type"].as_str() == Some("advisor_message"))
        .filter_map(|(ix, it)| {
            let model = text(&it["model"]).filter(|m| *m != SYNTHETIC)?;
            Some(Record {
                model: model.to_owned(),
                tokens: claude_tokens(it),
                hour_writes: hour_writes(it),
                cost: None,
                key: record.key.as_ref().map(|key| format!("{key}:advisor:{ix}")),
                ..record.clone()
            })
        })
        .collect();
    out.push(record);
    out.extend(advisors);
}

// Codex ------------------------------------------------------------------

/// `input`, `cached`, `cache write`, `output`, `reasoning`, `total`.
type Usage = [i64; 6];
const INPUT: usize = 0;
const CACHED: usize = 1;
const WRITE: usize = 2;
const OUTPUT: usize = 3;
const REASONING: usize = 4;
const TOTAL: usize = 5;

fn valid(usage: Usage) -> Option<Usage> {
    (usage.iter().all(|n| *n >= 0)
        && usage[CACHED].saturating_add(usage[WRITE]) <= usage[INPUT]
        && usage[REASONING] <= usage[OUTPUT]
        && usage[TOTAL] >= usage[INPUT].saturating_add(usage[OUTPUT]))
    .then_some(usage)
}

fn codex_usage(value: &Value) -> Option<Usage> {
    let optional = |key: &str| match &value[key] {
        Value::Null => Some(0),
        other => other.as_i64(),
    };
    let input = value["input_tokens"].as_i64()?;
    let output = value["output_tokens"].as_i64()?;
    valid([
        input,
        optional("cached_input_tokens")?,
        optional("cache_write_input_tokens")?,
        output,
        optional("reasoning_output_tokens")?,
        match &value["total_tokens"] {
            Value::Null => input.checked_add(output)?,
            other => other.as_i64()?,
        },
    ])
}

fn zip(a: Usage, b: Usage, op: fn(i64, i64) -> i64) -> Usage {
    std::array::from_fn(|i| op(a[i], b[i]))
}

/// A request read before the snapshot that should report it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    time: i64,
    model: String,
    speed: Speed,
    usage: Usage,
}

/// Codex counters carry no model or service tier, so both are carried forward
/// from earlier lines. Saved with the scan so a grown file resumes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct CodexState {
    model: String,
    speed: Speed,
    session: String,
    last_signature: Option<Usage>,
    cumulative: Option<Usage>,
    sequence_start: Option<(i64, Usage)>,
    cumulative_at: Option<i64>,
    pending: Option<Vec<Pending>>,
    ledger: bool,
    pub(super) malformed: Vec<i64>,
    saw_meta: bool,
    suppressing_fork_copies: bool,
    fork_anchor: i64,
}

/// Forks restamp the parent's history in one burst; a real turn comes later.
const FORK_COPY_MAX_GAP_MS: i64 = 1000;

impl CodexState {
    fn rebase(&mut self, cumulative: Usage, time: i64) {
        self.cumulative = Some(cumulative);
        self.date_baseline(time);
        self.pending = None;
        if cumulative[INPUT].saturating_add(cumulative[OUTPUT]) == 0 {
            self.sequence_start = None;
        }
    }

    fn date_baseline(&mut self, time: i64) {
        self.cumulative_at = Some(self.cumulative_at.map_or(time, |at| at.max(time)));
    }

    fn advance(&self, last: Usage) -> Option<Usage> {
        valid(zip(self.cumulative.unwrap_or_default(), last, |a, b| {
            a.saturating_add(b)
        }))
    }

    fn is_fork_copy(&mut self, time: i64) -> bool {
        if !self.suppressing_fork_copies {
            return false;
        }
        if time - self.fork_anchor < FORK_COPY_MAX_GAP_MS {
            self.fork_anchor = time;
            return true;
        }
        self.suppressing_fork_copies = false;
        self.last_signature = None;
        false
    }

    fn record(&self, usage: Usage, at: &Pending) -> Record {
        let [input, cached, write, output, reasoning, _] = usage.map(|n| n.max(0) as u64);
        Record {
            model: at.model.clone(),
            session: self.session.clone(),
            // Codex's input count includes the cached part.
            tokens: Tokens {
                input: input.saturating_sub(cached + write),
                cached,
                cache_write: write,
                output,
                reasoning,
            },
            speed: at.speed,
            ..Record::empty(UsageProvider::Codex, at.time)
        }
    }

    fn here(&self, time: i64, usage: Usage) -> Pending {
        Pending {
            time,
            model: self.model.clone(),
            speed: self.speed,
            usage,
        }
    }
}

/// Requests an interrupted turn never reported: billed only when they explain
/// the whole gap between two snapshots.
fn unreported(
    previous: Option<Usage>,
    cumulative: Usage,
    last: Usage,
    pending: &[Pending],
) -> Option<Vec<Pending>> {
    let previous = previous?;
    let (final_one, rest) = pending.split_last()?;
    let sum = pending.iter().fold([0; 6], |sum, p| {
        zip(sum, p.usage, |a, b| a.saturating_add(b))
    });
    if zip(cumulative, previous, |a, b| a - b) != sum {
        return None;
    }
    let remainder = valid(zip(final_one.usage, last, |a, b| a - b))?;
    Some(
        rest.iter()
            .cloned()
            .chain([Pending {
                usage: remainder,
                ..final_one.clone()
            }])
            .filter(|p| p.usage[INPUT].saturating_add(p.usage[OUTPUT]) > 0)
            .collect(),
    )
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type", default)]
    kind: Value,
    #[serde(default)]
    timestamp: Value,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type", default)]
    kind: Value,
    #[serde(default)]
    id: Value,
    #[serde(default)]
    session_id: Value,
    #[serde(default)]
    response_id: Value,
    #[serde(default)]
    model: Value,
    #[serde(default)]
    thread_settings: Value,
    #[serde(default)]
    forked_from_id: Value,
    #[serde(default)]
    source: Value,
    #[serde(default)]
    info: Value,
    #[serde(default)]
    usage: Value,
}

const CODEX_MARKERS: [&str; 5] = [
    "\"token_count\"",
    "\"token_usage_record\"",
    "\"turn_context\"",
    "\"thread_settings_applied\"",
    "\"session_meta\"",
];

pub(super) fn parse_codex(line: &str, state: &mut CodexState, out: &mut Vec<Record>) {
    if !CODEX_MARKERS.iter().any(|marker| line.contains(marker)) {
        return;
    }
    let Ok(CodexLine {
        kind,
        timestamp,
        payload: Some(payload),
    }) = serde_json::from_str::<CodexLine>(line)
    else {
        return;
    };
    let kind = kind.as_str().unwrap_or_default();
    let time = timestamp.as_str().and_then(time_ms);

    match kind {
        "session_meta" => {
            // Only the first meta identifies this session.
            if std::mem::replace(&mut state.saw_meta, true) {
                return;
            }
            let id = payload.id.as_str().or(payload.session_id.as_str());
            if let Some(id) = id {
                state.session = id.to_owned();
            }
            let forked = payload.forked_from_id.is_string()
                || payload.source["subagent"]["thread_spawn"]["parent_thread_id"].is_string();
            if let Some(time) = time.filter(|_| forked) {
                state.suppressing_fork_copies = true;
                state.fork_anchor = time;
            }
            return;
        }
        "turn_context" => {
            state.ledger = false;
            if let Some(model) = payload.model.as_str() {
                state.model = model.to_owned();
            }
            return;
        }
        // Request ledgers include spending that context snapshots leave out.
        "token_usage_record" => {
            let (Some(time), Some(usage)) = (time, codex_usage(&payload.usage)) else {
                return;
            };
            // Copied history is already billed in the parent.
            if state.model.is_empty() || state.is_fork_copy(time) {
                return;
            }
            let Some(response) = text(&payload.response_id) else {
                state.ledger = false;
                let pending = state.here(time, usage);
                state.pending.get_or_insert_default().push(pending);
                return;
            };
            state.ledger = true;
            let pending = state.pending.take().unwrap_or_default();
            for request in &pending {
                state.cumulative = state.advance(request.usage);
            }
            state.cumulative = state.advance(usage);
            state.date_baseline(time);
            out.extend(pending.iter().map(|p| state.record(p.usage, p)));
            let mut record = state.record(usage, &state.here(time, usage));
            record.key = Some(format!("codex:{}:{response}", state.session));
            out.push(record);
            return;
        }
        _ => {}
    }

    let payload_kind = payload.kind.as_str().unwrap_or_default();
    if payload_kind == "thread_settings_applied" {
        if payload.thread_settings.is_object() {
            state.speed = match payload.thread_settings["service_tier"].as_str() {
                Some("priority" | "fast") => Speed::Fast,
                Some("ultrafast") => Speed::Ultrafast,
                _ => Speed::Standard,
            };
        }
        return;
    }
    if payload_kind != "token_count" || !payload.info.is_object() {
        return;
    }
    let Some(time) = time.filter(|_| !state.model.is_empty()) else {
        return;
    };
    let last = codex_usage(&payload.info["last_token_usage"]);
    let raw = &payload.info["total_token_usage"];
    let has_cumulative = !raw.is_null();
    let cumulative = codex_usage(raw).filter(|_| has_cumulative);

    if state.is_fork_copy(time) {
        // Copied history is billed in the parent but sets the child's baseline.
        if let Some(cumulative) = cumulative {
            state.rebase(cumulative, time);
        } else if let Some(last) = last
            && !has_cumulative
            && Some(last) != state.last_signature
        {
            state.cumulative = state.advance(last);
            state.date_baseline(time);
        }
        state.last_signature = last;
        return;
    }
    // Identified requests are authoritative over context snapshots.
    if state.ledger {
        if let Some(cumulative) = cumulative {
            state.rebase(cumulative, time);
        }
        return;
    }

    let previous = state.cumulative;
    let previous_at = state.cumulative_at;
    let pending = state.pending.clone();
    // A valid snapshot is the next baseline even when its request is broken.
    if let Some(cumulative) = cumulative {
        state.rebase(cumulative, time);
    }
    let Some(last) = last.filter(|_| !has_cumulative || cumulative.is_some()) else {
        state.malformed.push(time);
        return;
    };
    // Zero counters report context size, not a request.
    if last[INPUT].saturating_add(last[OUTPUT]) == 0 {
        state.last_signature = None;
        return;
    }
    if cumulative.is_some() && cumulative == previous {
        return;
    }
    if last[TOTAL] != last[INPUT].saturating_add(last[OUTPUT]) {
        state.malformed.push(time);
        return;
    }

    let mut bridged = Vec::new();
    if let Some(cumulative) = cumulative {
        // A resumed process restarts its counters at this request.
        let restarted = cumulative == last;
        // Only the same event is a replay; a later one may restart identically.
        if restarted && state.sequence_start == Some((time, last)) {
            state.cumulative = previous;
            if previous_at.is_none() {
                state.cumulative_at = None;
            }
            return;
        }
        let lowered = previous.is_some_and(|p| (0..6).any(|i| cumulative[i] < p[i]));
        let rewound = lowered && previous_at.is_some_and(|at| time > at);
        let reconciled = match previous {
            Some(previous) if !rewound => zip(cumulative, previous, |a, b| a - b) == last,
            _ => valid(zip(cumulative, last, |a, b| a - b)).is_some(),
        };
        if !restarted && !reconciled {
            let Some(found) = unreported(
                previous,
                cumulative,
                last,
                pending.as_deref().unwrap_or_default(),
            ) else {
                // A rejected snapshot older than the baseline is a replay, not
                // the next baseline.
                let replayed = previous_at.is_some_and(|at| {
                    time < at
                        || (time == at
                            && lowered
                            && cumulative[INPUT].saturating_add(cumulative[OUTPUT]) > 0)
                });
                if replayed {
                    state.cumulative = previous;
                    if pending.is_some() {
                        state.pending = pending;
                    }
                }
                state.malformed.push(time);
                return;
            };
            bridged = found;
        } else if !restarted && rewound {
            // Earlier anonymous requests can no longer be billed or ruled out.
            if let Some(pending) = &pending
                && let Some(final_one) = pending.last()
            {
                let lost = pending.len() - usize::from(final_one.usage == last);
                state.malformed.extend(std::iter::repeat_n(time, lost));
            }
        }
        if restarted {
            state.sequence_start = Some((time, last));
        }
    } else {
        if state.last_signature == Some(last) {
            return;
        }
        // Advance the expected totals so a later cumulative repeat reads stale.
        let Some(advanced) = state.advance(last) else {
            state.malformed.push(time);
            return;
        };
        state.cumulative = Some(advanced);
        state.date_baseline(time);
    }
    state.last_signature = Some(last);
    out.extend(bridged.iter().map(|p| state.record(p.usage, p)));
    out.push(state.record(last, &state.here(time, last)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude(line: &str) -> Vec<Record> {
        let mut out = Vec::new();
        parse_claude(line, &mut out);
        out
    }

    #[test]
    fn claude_lines_give_counts_advisors_and_no_text() {
        let line = r#"{"type":"assistant","timestamp":"2026-01-02T03:04:05Z","requestId":"r1",
          "sessionId":"s","message":{"id":"m1","model":"claude-a","content":"SECRET TEXT",
          "usage":{"input_tokens":1,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,
          "output_tokens":4,"output_tokens_details":{"thinking_tokens":9},"speed":"fast",
          "cache_creation":{"ephemeral_1h_input_tokens":3},
          "iterations":[{"type":"advisor_message","model":"claude-b","output_tokens":5}]}}}"#
            .replace('\n', "");
        let records = claude(&line);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].tokens.reasoning, 4);
        assert_eq!(records[0].hour_writes, 3);
        assert_eq!(records[0].speed, Speed::Fast);
        assert_eq!(records[0].key.as_deref(), Some("m1:r1"));
        assert_eq!(records[1].model, "claude-b");
        assert_eq!(records[1].key.as_deref(), Some("m1:r1:advisor:0"));
        assert!(!format!("{records:?}").contains("SECRET"));

        assert!(claude("{\"usage\"").is_empty());
        assert!(claude(&line.replace("claude-a", SYNTHETIC)).is_empty());
        assert!(claude(&line.replace("2026-01-02T03:04:05Z", "soon")).is_empty());
    }

    fn line(kind: &str, at: u32, payload: &str) -> String {
        format!(
            r#"{{"type":"{kind}","timestamp":"2026-01-02T03:00:{at:02}Z","payload":{payload}}}"#
        )
    }

    fn count_line(at: u32, last: (u32, u32), total: (u32, u32)) -> String {
        let usage = |(i, o): (u32, u32)| format!(r#"{{"input_tokens":{i},"output_tokens":{o}}}"#);
        line(
            "event_msg",
            at,
            &format!(
                r#"{{"type":"token_count","info":{{"last_token_usage":{},"total_token_usage":{}}}}}"#,
                usage(last),
                usage(total)
            ),
        )
    }

    fn codex(lines: &[String]) -> (Vec<Record>, CodexState) {
        let mut state = CodexState::default();
        let mut out = Vec::new();
        for line in lines {
            parse_codex(line, &mut state, &mut out);
        }
        (out, state)
    }

    #[test]
    fn codex_carries_model_and_speed_and_counts_each_request_once() {
        let meta = line("session_meta", 0, r#"{"id":"s1"}"#);
        let turn = line("turn_context", 1, r#"{"model":"gpt-x","turn_id":"t"}"#);
        let fast = line(
            "event_msg",
            1,
            r#"{"type":"thread_settings_applied","thread_settings":{"service_tier":"priority"}}"#,
        );
        let (records, state) = codex(&[
            meta.clone(),
            turn.clone(),
            fast,
            count_line(2, (100, 10), (100, 10)),
            // Re-emitted with the same totals.
            count_line(3, (100, 10), (100, 10)),
            count_line(4, (50, 5), (150, 15)),
            // Totals that do not add up are skipped and noted.
            count_line(5, (7, 7), (900, 900)),
        ]);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].model, "gpt-x");
        assert_eq!(records[0].session, "s1");
        assert_eq!(records[0].speed, Speed::Fast);
        assert_eq!(records[1].tokens.output, 5);
        assert_eq!(state.malformed.len(), 1);

        // A ledger entry with a response id is keyed, and mutes later counters.
        let ledger = line(
            "token_usage_record",
            2,
            r#"{"response_id":"a","usage":{"input_tokens":8,"cached_input_tokens":3,"output_tokens":2}}"#,
        );
        let (records, _) = codex(&[meta, turn, ledger, count_line(3, (8, 2), (8, 2))]);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].key.as_deref(), Some("codex:s1:a"));
        assert_eq!(records[0].tokens.input, 5);
    }

    #[test]
    fn codex_fork_copies_of_the_parent_are_not_billed_again() {
        let meta = line("session_meta", 0, r#"{"id":"s2","forked_from_id":"s1"}"#);
        let turn = line("turn_context", 0, r#"{"model":"gpt-x"}"#);
        let (records, _) = codex(&[
            meta,
            turn,
            count_line(0, (100, 10), (100, 10)),
            count_line(30, (20, 2), (120, 12)),
        ]);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].tokens.input, 20);
    }
}
