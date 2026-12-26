//! Broadcast mode: e-mail addresses, IP addresses and API keys are painted
//! over while the screen is shared. It covers glyphs only: what is sent,
//! copied, stored and exported stays the real text. Terminals are left as they
//! are, as in T3 Code. macOS only: the painting lives in `vendor/gpui-pre-macos`.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use gpui_kit::component::input::{EditorState, InputState, TextareaState};
use gpui_kit::{App, BorrowAppContext as _, Context, Font, Global, SharedString};
use regex::Regex;

/// T3 Code's patterns: e-mail, IPv4, IPv6, key prefixes, named secrets, money.
/// Its `\w`, `\d` and `\b` are ASCII, so they are written out. `regex` takes
/// linear time and never gives up on a long line.
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"[A-Za-z0-9_.+%-]{1,64}@[A-Za-z0-9_.-]+\.[a-z]{2,}",
        r"(?-u:\b)(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?-u:\b)",
        r"(?:[0-9a-f]{0,4}:){3,7}[0-9a-f]{0,4}|[0-9a-f]{0,4}::[0-9a-f]{1,4}(?-u:\b)",
        r"(?-u:\b)(?:sk[-_]|gh[pousr]_|github_pat_|glpat-|xox[baprs]-|AIza|AKIA|npm_|hf_)[A-Za-z0-9_-]{8,}",
        r#"(?-u:\b)(?:bearer\s+|[A-Za-z0-9_-]{0,64}(?:api[_-]?key|token|password|secret)(?-u:\b)["']?\s*[:=]\s*["']?)[A-Za-z0-9_.+/%=~-]{6,}"#,
        r"(?:US\$|[$€£])\s?[0-9][0-9,.\x{a0}\x{202f}]*|(?-u:\b)[0-9][0-9,.\x{a0}\x{202f}]{0,32}\s?(?:US\$|\$US(?-u:\b)|[$€£]|USD(?-u:\b))",
    ];
    Regex::new(&format!("(?i){}", patterns.join("|"))).expect("the patterns are valid")
});

/// A shorter match fits on a row too rarely to be worth remembering.
const REMEMBER_FROM: usize = 8;
/// The shortest end of a split match to cover, and the shortest middle of one.
const PIECE_FROM: usize = 4;
const MIDDLE_FROM: usize = 12;
const REMEMBERED: usize = 1024;

/// What was found while broadcasting, in memory only. An input wraps its text
/// before shaping it, so the painter sees rows: one that holds only a piece of
/// a match is known by it.
#[derive(Default)]
struct Seen {
    matches: VecDeque<Box<str>>,
    /// Hashes of the whole texts already searched.
    texts: HashSet<u64>,
}

impl Seen {
    /// The matches of `text`, remembered. `true` when one of them is new.
    fn remember(&mut self, text: &str) -> (Vec<Range<usize>>, bool) {
        let mut new = false;
        let found: Vec<_> = SENSITIVE.find_iter(text).map(|m| m.range()).collect();
        for range in &found {
            let found = &text[range.clone()];
            if found.len() >= REMEMBER_FROM && !self.matches.iter().any(|m| **m == *found) {
                if self.matches.len() == REMEMBERED {
                    self.matches.pop_front();
                }
                self.matches.push_back(found.into());
                new = true;
            }
        }
        (found, new)
    }

    /// Searches a text that may be drawn in pieces. `true` when rows of it
    /// that are laid out already have to be laid out again.
    fn note(&mut self, text: &str) -> bool {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        if self.texts.len() == REMEMBERED * 4 {
            self.texts.clear();
        }
        self.texts.insert(hasher.finish()) && self.remember(text).1
    }

    /// The byte ranges of `line` to paint over, sorted and apart.
    fn covered(&mut self, line: &str) -> Vec<Range<usize>> {
        let (mut found, _) = self.remember(line);
        for whole in &self.matches {
            pieces(line, whole, &mut found);
        }
        found.sort_by_key(|range| range.start);
        found.dedup_by(|next, kept| {
            let joined = next.start <= kept.end;
            if joined {
                kept.end = kept.end.max(next.end);
            }
            joined
        });
        found
    }
}

/// Where `row` holds a part of `whole`, which wrapping split: its end at the
/// start of the match, its start at the end of it, or all of it in the middle.
fn pieces(row: &str, whole: &str, found: &mut Vec<Range<usize>>) {
    let text = row.trim_end();
    if text.len() >= MIDDLE_FROM && whole.contains(text) {
        found.push(0..text.len());
        return;
    }
    let longest = (whole.len() - 1).min(text.len());
    if let Some(length) = (PIECE_FROM..=longest)
        .rev()
        .find(|&length| whole.is_char_boundary(length) && text.ends_with(&whole[..length]))
    {
        found.push(text.len() - length..text.len());
    }
    if let Some(length) = (PIECE_FROM..whole.len()).rev().find(|&length| {
        let from = whole.len() - length;
        whole.is_char_boundary(from) && row.starts_with(&whole[from..])
    }) {
        found.push(0..length);
    }
}

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the painter asks for each line it lays out.
fn covered(line: &str) -> Vec<Range<usize>> {
    seen().covered(line)
}

static ON: AtomicBool = AtomicBool::new(false);

/// Set on each change, which the inputs watch.
struct Switched;
impl Global for Switched {}

/// Watches every input, so that what is typed or opened is searched whole.
pub fn install(cx: &mut App) {
    cx.set_global(Switched);
    watch::<InputState>(cx, |input| input.value());
    watch::<TextareaState>(cx, |input| input.value());
    watch::<EditorState>(cx, |input| input.value());
}

fn watch<T: 'static>(cx: &mut App, value: fn(&T) -> SharedString) {
    let search = move |input: &mut T, cx: &mut Context<T>| {
        if ON.load(Ordering::Relaxed) {
            note(&value(input), cx);
        }
    };
    cx.observe_new(move |_: &mut T, _, cx| {
        cx.observe_self(search).detach();
        cx.observe_global::<Switched>(search).detach();
    })
    .detach();
}

/// Searches a whole text before its rows are drawn.
pub(crate) fn note(text: &str, cx: &mut App) {
    if ON.load(Ordering::Relaxed) && seen().note(text) {
        cx.defer(relayout);
    }
}

/// Covers or uncovers every window, at once.
pub fn apply(on: bool, cx: &mut App) {
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    if !on {
        *seen() = Seen::default();
    }
    #[cfg(target_os = "macos")]
    gpui_macos::set_text_cover(on.then_some(covered));
    if cx.has_global::<Switched>() {
        cx.update_global::<Switched, _>(|_, _| {});
    }
    relayout(cx);
}

fn relayout(cx: &mut App) {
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
    use std::time::{Duration, Instant};

    use gpui_kit::component::input::TextareaState;
    use gpui_kit::{AppContext as _, TestAppContext};

    use super::{Seen, apply, install, seen};

    fn hidden<'a>(seen: &mut Seen, line: &'a str) -> Vec<&'a str> {
        seen.covered(line)
            .into_iter()
            .map(|range| &line[range])
            .collect()
    }

    #[test]
    fn addresses_and_keys_are_found_where_they_stand() {
        assert_eq!(
            hidden(
                &mut Seen::default(),
                "mail ana.b+x@example.co.uk, then ssh 10.0.0.12 or fe80::1a2b"
            ),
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
            let line = format!("é {secret}");
            assert_eq!(hidden(&mut Seen::default(), &line), [secret], "{secret}");
        }
    }

    #[test]
    fn ordinary_text_stays() {
        let mut seen = Seen::default();
        seen.note("sk-ant-REDACTED and password: hunter2hunter2");
        for line in [
            "Run cargo test at 10:30 for version 1.2.3",
            "the token is missing",
            "git@localhost and @someone",
            "std::fs::read",
            "",
        ] {
            assert_eq!(hidden(&mut seen, line), Vec::<&str>::new(), "{line}");
        }
    }

    #[test]
    fn a_key_split_over_rows_of_an_input_stays_covered() {
        let mut seen = Seen::default();
        let key = ["hf", "abcdefghij0123456789KLMNOPqrst"].join("_");
        assert!(seen.note(&format!("use {key} now")));
        assert_eq!(hidden(&mut seen, "use hf_abcd"), ["hf_abcd"]);
        assert_eq!(hidden(&mut seen, "efghij0123456789 "), ["efghij0123456789"]);
        assert_eq!(hidden(&mut seen, "KLMNOPqrst now"), ["KLMNOPqrst"]);
    }

    #[test]
    fn a_key_split_over_rows_of_a_reply_stays_covered() {
        // A reply's line is laid out whole, to measure it, before its rows.
        let mut seen = Seen::default();
        seen.covered("The key is ghp_abcdefgh12345678 as before.");
        assert_eq!(hidden(&mut seen, "The key is ghp_abcd"), ["ghp_abcd"]);
        assert_eq!(
            hidden(&mut seen, "efgh12345678 as before."),
            ["efgh12345678"]
        );
    }

    #[test]
    fn a_value_after_a_line_break_is_covered() {
        let mut seen = Seen::default();
        assert!(seen.note("the password:\nhunter2hunter2\nthanks"));
        assert_eq!(hidden(&mut seen, "the password:"), ["password:"]);
        assert_eq!(hidden(&mut seen, "hunter2hunter2"), ["hunter2hunter2"]);
        assert_eq!(hidden(&mut seen, "thanks"), Vec::<&str>::new());
    }

    #[test]
    fn an_address_at_the_end_of_a_very_long_line_is_found_quickly() {
        let line = "ab:cd word=1 $ ".repeat(14_000) + "mail ana@example.com";
        assert!(line.len() > 200_000);
        let mut seen = Seen::default();
        seen.covered("warm up");
        let started = Instant::now();
        assert_eq!(hidden(&mut seen, &line).last(), Some(&"ana@example.com"));
        let line = "a".repeat(200_000) + "@example.com";
        assert!(!hidden(&mut seen, &line).is_empty());
        let spent = started.elapsed();
        assert!(spent < Duration::from_secs(1), "{spent:?}");
    }

    #[gpui_kit::test]
    fn what_is_typed_is_searched_whole(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
        });
        let window = cx.add_empty_window();
        let input = window.update(|window, cx| cx.new(|cx| TextareaState::new(window, cx)));
        let typed = |window: &mut gpui_kit::VisualTestContext, text: &str| {
            let text = text.to_owned();
            window.update(|window, cx| {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            });
            window.run_until_parked();
        };
        let knows = |found: &str| seen().matches.iter().any(|m| **m == *found);

        // Typed before the switch, found by it.
        typed(window, "mail early@example.com");
        window.update(|_, cx| apply(true, cx));
        window.run_until_parked();
        assert!(knows("early@example.com"));
        typed(window, "mail later@example.com");
        assert!(knows("later@example.com"));
        window.update(|_, cx| apply(false, cx));
        assert!(seen().matches.is_empty());
    }
}
