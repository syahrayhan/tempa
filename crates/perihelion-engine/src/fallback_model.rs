//! Which limit windows leave a model unusable, for T3's fallback model.

use crate::{ProviderUsage, UsageAmount, UsageWindow};

/// The window of `reading` that stops `model`, if one does: its reset time in
/// Unix seconds, or `None` when the provider gave none. A window that applies
/// only to some models never stops an unknown one.
pub fn used_up_window(
    provider: &str,
    reading: &ProviderUsage,
    model: Option<&str>,
    now: i64,
) -> Option<Option<i64>> {
    let ProviderUsage::Reported { windows, .. } = reading else {
        return None;
    };
    // Codex lists other products' buckets beside its own.
    let own = |window: &&UsageWindow| {
        window
            .label
            .split_once(" · ")
            .is_some_and(|(name, _)| name.eq_ignore_ascii_case("codex"))
    };
    let only_own = provider == "codex" && windows.iter().any(|w| own(&w));
    let plan_windows = windows
        .iter()
        .any(|w| matches!(w.label.as_str(), "Session" | "Weekly"));
    windows
        .iter()
        .filter(|window| !only_own || own(window))
        .filter(|window| stops(provider, &window.label, model, plan_windows))
        .find(|window| {
            let spent = match window.amount {
                UsageAmount::UsedPercent(used) => used >= 100.,
                UsageAmount::RemainingPercent(left) => left <= 0.,
                UsageAmount::RemainingCount(left) => left == 0,
            };
            spent && window.resets_at.is_none_or(|at| at > now)
        })
        .map(|window| window.resets_at)
}

fn stops(provider: &str, label: &str, model: Option<&str>, plan_windows: bool) -> bool {
    match provider {
        "claude-code" => match label {
            "Session" | "Weekly" => true,
            // A spend cap covers extra usage when the plan has its own windows.
            "Monthly spend" => !plan_windows,
            // A weekly allowance of one model.
            scoped => model.is_some_and(|model| token(model).contains(&token(scoped))),
        },
        "antigravity" => {
            let other = label.starts_with("Claude and GPT ");
            other == model.is_some_and(|m| m.contains("claude") || m.contains("gpt"))
        }
        // Go's allowance is for Go's models alone.
        "opencode" => model.is_some_and(|model| model.starts_with("opencode-go/")),
        _ => true,
    }
}

fn token(name: &str) -> String {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(windows: &[(&str, f64, Option<i64>)]) -> ProviderUsage {
        ProviderUsage::Reported {
            source: "test",
            windows: windows
                .iter()
                .map(|&(label, used, resets_at)| UsageWindow {
                    label: label.into(),
                    amount: UsageAmount::UsedPercent(used),
                    window_minutes: None,
                    resets_at,
                })
                .collect(),
            credits: None,
        }
    }

    #[test]
    fn only_a_full_window_that_covers_the_model_stops_it() {
        let claude = reading(&[
            ("Session", 99., None),
            ("Opus", 100., Some(200)),
            ("Monthly spend", 100., None),
        ]);
        let stops = |model| used_up_window("claude-code", &claude, model, 100);
        assert_eq!(stops(Some("claude-opus-4")), Some(Some(200)));
        assert_eq!(stops(Some("claude-sonnet-4")), None);
        assert_eq!(stops(None), None);
        // Past its reset, a window stops nothing.
        assert_eq!(
            used_up_window("claude-code", &claude, Some("opus"), 300),
            None
        );

        let codex = reading(&[
            ("codex · Primary", 10., None),
            ("Spark · Primary", 100., None),
        ]);
        assert_eq!(used_up_window("codex", &codex, None, 0), None);
        let codex = reading(&[("codex · Secondary", 100., None)]);
        assert_eq!(used_up_window("codex", &codex, None, 0), Some(None));

        let agy = reading(&[("Claude and GPT weekly", 100., None), ("Weekly", 1., None)]);
        assert_eq!(
            used_up_window("antigravity", &agy, Some("gemini-3"), 0),
            None
        );
        assert_eq!(
            used_up_window("antigravity", &agy, Some("claude-sonnet"), 0),
            Some(None)
        );
        assert_eq!(
            used_up_window("codex", &ProviderUsage::Unsupported, None, 0),
            None
        );
    }
}
