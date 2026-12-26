//! Broadcast mode: e-mail addresses, IP addresses and API keys are painted
//! over while the screen is shared. It covers glyphs only: what is sent,
//! copied, stored and exported stays the real text. Terminals are left as they
//! are, as in T3 Code. macOS only: the painting lives in `vendor/gpui-pre-macos`.

use std::ops::Range;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{App, Font};
use syntect::parsing::{Regex, Region};

/// T3 Code's patterns: e-mail, IPv4, IPv6, key prefixes, named secrets, money.
/// Its `\w` and `\d` are ASCII, so the classes are written out.
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"[A-Za-z0-9_.+%-]{1,64}@[A-Za-z0-9_.-]+\.[a-z]{2,}",
        r"\b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b",
        r"(?:[0-9a-f]{0,4}:){3,7}[0-9a-f]{0,4}|[0-9a-f]{0,4}::[0-9a-f]{1,4}\b",
        r"\b(?:sk[-_]|gh[pousr]_|github_pat_|glpat-|xox[baprs]-|AIza|AKIA|npm_|hf_)[A-Za-z0-9_-]{8,}",
        r#"\b(?:bearer\s+|[A-Za-z0-9_-]{0,64}(?:api[_-]?key|token|password|secret)\b["']?\s*[:=]\s*["']?)[A-Za-z0-9_.+/%=~-]{6,}"#,
        r"(?:US\$|[$€£])\s?[0-9][0-9,.\x{a0}\x{202f}]*|\b[0-9][0-9,.\x{a0}\x{202f}]{0,32}\s?(?:US\$|\$US\b|[$€£]|USD\b)",
    ];
    Regex::new(format!("(?i){}", patterns.join("|")))
});

/// The byte ranges of `line` to paint over.
fn covered(line: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut region = Region::new();
    let mut at = 0;
    while at < line.len() && SENSITIVE.search(line, at, line.len(), Some(&mut region)) {
        let Some((start, end)) = region.pos(0).filter(|(start, end)| end > start) else {
            break;
        };
        found.push(start..end);
        at = end;
    }
    found
}

static ON: AtomicBool = AtomicBool::new(false);

/// Covers or uncovers every window, at once.
pub fn apply(on: bool, cx: &mut App) {
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    #[cfg(target_os = "macos")]
    gpui_macos::set_text_cover(on.then_some(covered));
    // Adding no fonts is how GPUI is told to lay every line out again.
    if let Err(error) = cx.text_system().add_fonts(Vec::new()) {
        log::warn!("could not redraw text for broadcast mode: {error}");
    }
    cx.refresh_windows();
}

/// `font`, marked so it is never covered.
pub(crate) fn uncovered(font: Font) -> Font {
    #[cfg(target_os = "macos")]
    let font = Font {
        features: gpui_kit::FontFeatures(std::sync::Arc::new(vec![(
            gpui_macos::UNCOVERED_FEATURE.into(),
            1,
        )])),
        ..font
    };
    font
}

#[cfg(test)]
mod tests {
    use super::covered;

    fn hidden(line: &str) -> Vec<&str> {
        covered(line)
            .into_iter()
            .map(|range| &line[range])
            .collect()
    }

    #[test]
    fn addresses_and_keys_are_found_where_they_stand() {
        assert_eq!(
            hidden("mail ana.b+x@example.co.uk, then ssh 10.0.0.12 or fe80::1a2b"),
            ["ana.b+x@example.co.uk", "10.0.0.12", "fe80::1a2b"]
        );
        for secret in [
            "sk-ant-REDACTED",
            "ghp_abcdefgh12345678",
            "AKIAIOSFODNN7EXAMPLE",
            "Bearer eyJhbGciOiJIUzI1NiJ9.x.y",
            "STRIPE_API_KEY=\"abc123def456",
            "password: hunter2hunter2",
            "2001:0db8:85a3:0000:0000:8a2e:0370:7334",
            "US$ 1,200.50",
            "99 USD",
        ] {
            assert_eq!(hidden(&format!("é {secret}")), [secret], "{secret}");
        }
    }

    #[test]
    fn ordinary_text_stays() {
        for line in [
            "Run cargo test at 10:30 for version 1.2.3",
            "the token is missing",
            "git@localhost and @someone",
            "std::fs::read",
            "",
        ] {
            assert_eq!(hidden(line), Vec::<&str>::new(), "{line}");
        }
    }
}
