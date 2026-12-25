//! Spotting a turn that stopped on a usage or rate limit, so Perihelion can
//! carry on by itself once the limit resets.

use perihelion_core::{ItemKind, ThreadId, TimestampMs};

use crate::{Engine, Result};

/// A turn that ended on a provider's usage or rate limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitHit {
    /// When the provider said the limit lifts, if it said.
    pub resets_at: Option<TimestampMs>,
    /// The words that showed the limit, for the notice.
    pub message: String,
}

/// Words in an error that mean "wait and try again".
const ERROR_SIGNS: &[&str] = &[
    "usage limit",
    "rate limit",
    "rate_limit",
    "limit reached",
    "hit your limit",
    "quota exceeded",
    "exceeded your current quota",
    "resource_exhausted",
    "resource exhausted",
    "too many requests",
    "429 too many",
    "status 429",
    "status: 429",
    "status code 429",
    "code 429",
    "code: 429",
    "http 429",
    "error 429",
    "error: 429",
    "(429)",
    "\"429\"",
    "overloaded_error",
    "is overloaded",
    "overloaded error",
    "overloaded, please",
    "error: overloaded",
];

/// Whole error texts that mean "wait", too short to carry a phrase above.
fn bare_limit_error(lower: &str) -> bool {
    let trimmed = lower.trim().trim_end_matches(['.', '!']);
    trimmed == "overloaded"
        || trimmed.starts_with("429 ")
        || trimmed.starts_with("429:")
        || trimmed == "429"
}

/// Stricter words for a short assistant message, which may otherwise just
/// be talking about rate limiting in the user's code.
const MESSAGE_SIGNS: &[&str] = &[
    "usage limit reached",
    "limit reached|",
    "-hour limit reached",
    "weekly limit reached",
    "hit your limit",
    "limit will reset",
    "limit resets",
];

/// Longest assistant message still read as a limit notice.
const NOTICE_MAX_CHARS: usize = 300;

/// The limit `text` reports, if it reports one. `is_error` loosens the test
/// for an agent's error, which can't be ordinary talk. `now` dates relative
/// waits such as "try again in 5 minutes".
pub fn limit_hit(text: &str, is_error: bool, now: TimestampMs) -> Option<LimitHit> {
    let lower = text.to_lowercase();
    let signs = if is_error { ERROR_SIGNS } else { MESSAGE_SIGNS };
    if !is_error && text.chars().count() > NOTICE_MAX_CHARS {
        return None;
    }
    if !signs.iter().any(|sign| lower.contains(sign)) && !(is_error && bare_limit_error(&lower)) {
        return None;
    }
    Some(LimitHit {
        resets_at: reset_time(&lower, now),
        message: text.trim().to_string(),
    })
}

/// When the limit lifts, from an epoch after `|` (Claude Code's form) or a
/// relative wait ("try again in 20 minutes", "retry after 30s").
fn reset_time(lower: &str, now: TimestampMs) -> Option<TimestampMs> {
    if let Some((_, rest)) = lower.rsplit_once('|') {
        let digits: String = rest
            .trim()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(value) = digits.parse::<i64>() {
            // Seconds or milliseconds since the epoch.
            let ms = if digits.len() >= 13 {
                value
            } else {
                value * 1000
            };
            if ms > now {
                return Some(ms);
            }
        }
    }
    for lead in [
        "try again in",
        "retry in",
        "retry after",
        "resets in",
        "reset in",
    ] {
        let Some(at) = lower.find(lead) else { continue };
        let rest = lower[at + lead.len()..].trim_start();
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(count) = digits.parse::<i64>() else {
            continue;
        };
        let unit = rest[digits.len()..].trim_start();
        let seconds = if unit.starts_with('h') {
            count * 3600
        } else if unit.starts_with("ms") {
            return Some(now + count);
        } else if unit.starts_with('m') {
            count * 60
        } else {
            count
        };
        return Some(now + seconds * 1000);
    }
    None
}

/// Waits before each new try when the provider gave no reset time, as T3 Code
/// does: after the last one it is left to the user.
const RETRY_MINUTES: [i64; 3] = [2, 5, 15];

/// Margin after a stated reset time, for clocks that disagree a little.
const RESET_MARGIN_MS: i64 = 60_000;

/// When to try again: just after `resets_at` when it is still ahead,
/// otherwise the wait number `retry` (from 0). `None` once the waits are
/// used up.
pub fn resume_at(
    resets_at: Option<TimestampMs>,
    now: TimestampMs,
    retry: usize,
) -> Option<TimestampMs> {
    match resets_at.filter(|at| *at > now) {
        Some(at) => Some(at + RESET_MARGIN_MS),
        None => RETRY_MINUTES
            .get(retry)
            .map(|minutes| now + minutes * 60_000),
    }
}

impl Engine {
    /// The limit `thread_id`'s latest turn stopped on, if it stopped on one:
    /// an error from the agent, or a short closing message that reads as a
    /// limit notice.
    pub fn usage_limit_hit(&self, thread_id: &ThreadId) -> Result<Option<LimitHit>> {
        let items = self.inner.store.list_items(thread_id)?;
        let Some(last) = items.iter().map(|item| item.run_ordinal).max() else {
            return Ok(None);
        };
        let now = perihelion_core::now_ms();
        let latest: Vec<_> = items
            .iter()
            .filter(|item| item.run_ordinal == last)
            .collect();
        let error = latest
            .iter()
            .filter(|item| item.kind == ItemKind::Error)
            .find_map(|item| limit_hit(&item.text, true, now));
        if error.is_some() {
            return Ok(error);
        }
        Ok(latest
            .iter()
            .rev()
            // A published page about limits is not the agent reporting one.
            .find(|item| {
                item.kind == ItemKind::AssistantMessage
                    && crate::html_render::html_render_of(item).is_none()
            })
            .and_then(|item| limit_hit(&item.text, false, now)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: TimestampMs = 1_700_000_000_000;

    #[test]
    fn a_resume_waits_for_the_reset_or_tries_after_2_5_and_15_minutes() {
        assert_eq!(resume_at(Some(NOW + 600_000), NOW, 0), Some(NOW + 660_000));
        assert_eq!(resume_at(None, NOW, 0), Some(NOW + 120_000));
        assert_eq!(resume_at(Some(NOW - 5), NOW, 1), Some(NOW + 300_000));
        assert_eq!(resume_at(None, NOW, 2), Some(NOW + 900_000));
        assert_eq!(resume_at(None, NOW, 3), None);
    }

    #[test]
    fn errors_that_mean_wait_are_limits() {
        for text in [
            "Claude AI usage limit reached|1700003600",
            "429 Too Many Requests",
            "API Error: Rate limit exceeded, try again in 20 minutes",
            "RESOURCE_EXHAUSTED: quota exceeded for model",
            "Overloaded",
        ] {
            assert!(limit_hit(text, true, NOW).is_some(), "{text}");
        }
        assert!(limit_hit("permission denied writing src/a.rs", true, NOW).is_none());
    }

    #[test]
    fn a_429_or_overloaded_elsewhere_in_an_error_is_not_a_limit() {
        for text in [
            "SyntaxError: unexpected token at line 429",
            "tool call 4291 failed: file not found",
            "cannot pick between overloaded methods",
        ] {
            assert!(limit_hit(text, true, NOW).is_none(), "{text}");
        }
        for text in [
            "API Error: 429 {\"type\":\"error\"}",
            "request failed with status code 429",
            "API Error: Overloaded.",
            "{\"type\":\"overloaded_error\"}",
        ] {
            assert!(limit_hit(text, true, NOW).is_some(), "{text}");
        }
    }

    #[test]
    fn talk_about_rate_limits_in_code_is_not_a_limit() {
        assert!(limit_hit("I added a rate limit to the login handler.", false, NOW).is_none());
        assert!(limit_hit("5-hour limit reached \u{2219} resets 3pm", false, NOW).is_some());
        let long = format!("usage limit reached {}", "x".repeat(400));
        assert!(limit_hit(&long, false, NOW).is_none());
    }

    #[test]
    fn reset_times_are_read_when_given() {
        let epoch = limit_hit("Claude AI usage limit reached|1700003600", true, NOW);
        assert_eq!(epoch.unwrap().resets_at, Some(1_700_003_600_000));
        let relative = limit_hit("rate limit hit, try again in 20 minutes", true, NOW);
        assert_eq!(relative.unwrap().resets_at, Some(NOW + 20 * 60_000));
        let seconds = limit_hit("429: retry after 30s", true, NOW);
        assert_eq!(seconds.unwrap().resets_at, Some(NOW + 30_000));
        let hours = limit_hit("usage limit reached, resets in 2 hours", true, NOW);
        assert_eq!(hours.unwrap().resets_at, Some(NOW + 2 * 3_600_000));
        // A time already past, or none, leaves it to the caller.
        let past = limit_hit("usage limit reached|1600000000", true, NOW);
        assert_eq!(past.unwrap().resets_at, None);
        assert_eq!(limit_hit("429", true, NOW).unwrap().resets_at, None);
    }
}
