//! Broadcast mode: e-mail addresses, IP addresses and API keys are painted
//! over while the screen is shared. It covers glyphs only: what is sent,
//! copied, stored and exported stays the real text. Terminals are left as they
//! are, as in T3 Code. macOS only: the painting lives in `vendor/gpui-pre-macos`.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gpui_kit::component::input::{EditorState, InputState, TextareaState};
use gpui_kit::{App, Context, EntityId, Font, Global, SharedString, Task};
use memchr::memmem::Finder;
use regex::Regex;

/// An API key or token by its prefix, and a value named as one.
const TOKEN_PATTERNS: [&str; 2] = [
    r"(?-u:\b)(?:sk[-_]|gh[pousr]_|github_pat_|glpat-|xox[baprs]-|AIza|AKIA|npm_|hf_)[A-Za-z0-9_-]{8,}",
    r#"(?-u:\b)(?:bearer\s+|[A-Za-z0-9_-]{0,64}(?:api[_-]?key|token|password|secret)(?-u:\b)["']?\s*[:=]\s*["']?)[A-Za-z0-9_.+/%=~-]{6,}"#,
];

/// `text` with what looks like a key, a token or a password hidden.
pub(crate) fn mask_tokens(text: &str) -> String {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        let [prefixed, named] = TOKEN_PATTERNS;
        // And a JSON Web Token.
        let jwt = r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*";
        Regex::new(&format!("(?i){prefixed}|{named}|{jwt}")).expect("the patterns are valid")
    });
    TOKENS.replace_all(text, "[hidden]").into_owned()
}

/// T3 Code's patterns: e-mail, IPv4, IPv6, key prefixes, named secrets, money.
/// Its `\w`, `\d` and `\b` are ASCII, so they are written out. `regex` takes
/// linear time and never gives up on a long line.
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"[A-Za-z0-9_.+%-]{1,64}@[A-Za-z0-9_.-]+\.[a-z]{2,}",
        r"(?-u:\b)(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?-u:\b)",
        r"(?:[0-9a-f]{0,4}:){3,7}[0-9a-f]{0,4}|[0-9a-f]{0,4}::[0-9a-f]{1,4}(?-u:\b)",
        TOKEN_PATTERNS[0],
        TOKEN_PATTERNS[1],
        r"(?:US\$|[$€£])\s?[0-9][0-9,.\x{a0}\x{202f}]*|(?-u:\b)[0-9][0-9,.\x{a0}\x{202f}]{0,32}\s?(?:US\$|\$US(?-u:\b)|[$€£]|USD(?-u:\b))",
    ];
    Regex::new(&format!("(?i){}", patterns.join("|"))).expect("the patterns are valid")
});

/// The shortest piece of a wrapped match to look for.
const PIECE_FROM: usize = 4;
/// A row that holds nothing but a piece of a match, and is shorter than this,
/// may as well be a label with the same word.
// shortcut: such a row stays readable unless it ends a match with a digit in
// it, so a key in a column narrower than this shows. No input is that narrow.
const ALONE_FROM: usize = 12;

/// A text that was searched whole. It is kept only when it holds matches.
struct Source {
    hash: u64,
    text: Box<str>,
    found: Vec<Range<usize>>,
}

impl Source {
    fn new(text: &str) -> Self {
        let found: Vec<_> = SENSITIVE.find_iter(text).map(|m| m.range()).collect();
        Self {
            hash: hash(text),
            text: if found.is_empty() { "" } else { text }.into(),
            found,
        }
    }

    fn matches(&self) -> HashSet<&str> {
        let found = self.found.iter();
        found.map(|range| &self.text[range.clone()]).collect()
    }

    /// Whether this holds a match that `before`, an earlier state, did not.
    fn adds_to(&self, before: Option<&Source>) -> bool {
        let before = before.map(Source::matches).unwrap_or_default();
        !self.matches().is_subset(&before)
    }

    /// The parts of matches that `row` shows, when it is a row of this text.
    /// `shift` is where the searched part of the row starts in it.
    fn pieces(&self, row: &Finder, shift: usize, found: &mut Vec<Range<usize>>) {
        if self.found.is_empty() {
            return;
        }
        let length = row.needle().len();
        for at in row.find_iter(self.text.as_bytes()) {
            let end = at + length;
            let first = self.found.partition_point(|whole| whole.end <= at);
            for whole in self.found[first..].iter().take_while(|m| m.start < end) {
                let part = whole.start.max(at)..whole.end.min(end);
                let beside = [&self.text[at..part.start], &self.text[part.end..end]];
                let alone = !beside.concat().contains(char::is_alphanumeric);
                let ends_a_key = part.end == whole.end
                    && self.text[whole.clone()].contains(|c: char| c.is_ascii_digit());
                if !alone || part.len() >= ALONE_FROM || ends_a_key {
                    found.push(part.start - at + shift..part.end - at + shift);
                }
            }
        }
    }
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// What a drawn text is kept under.
#[derive(PartialEq, Eq, Hash)]
enum Drawn {
    /// A message by its id: each draw notes it again.
    Message(String),
    /// A line laid out whole by its hash: the rows of a reply are cut from it.
    Line(u64),
}

/// The texts found while broadcasting, in memory only. An input wraps its text
/// before shaping it, so the painter sees rows: one that holds only a piece of
/// a match is known by the text it is a row of.
#[derive(Default)]
struct Seen {
    inputs: HashMap<EntityId, Source>,
    /// With the round each was last drawn in.
    drawn: HashMap<Drawn, (Source, u64)>,
    round: u64,
    /// How much may be kept before the next round.
    limit: usize,
}

impl Seen {
    /// Searches what an input holds. `true` when rows of it that are laid out
    /// already have to be laid out again.
    fn note_input(&mut self, id: EntityId, text: &str) -> bool {
        let before = self.inputs.get(&id);
        if before.is_some_and(|source| source.hash == hash(text)) {
            return false;
        }
        let source = Source::new(text);
        let new = source.adds_to(before);
        self.inputs.insert(id, source);
        new
    }

    /// The same for a message, which each draw notes again.
    fn note_message(&mut self, id: &str, text: &str) -> bool {
        let key = Drawn::Message(id.to_owned());
        let before = self.drawn.get_mut(&key);
        if let Some((source, last)) = before
            && source.hash == hash(text)
        {
            *last = self.round;
            return false;
        }
        let source = Source::new(text);
        let new = source.adds_to(self.drawn.get(&key).map(|(source, _)| source));
        self.drawn.insert(key, (source, self.round));
        new
    }

    /// Starts a new round when a lot is kept, and drops what the last one did
    /// not draw. `true` when all has to be laid out again for that: GPUI does
    /// not ask for a line it still holds, so only then is a line that was not
    /// asked for again one that nothing shows.
    fn sweep(&mut self) -> bool {
        // One for each text and for each 4 KB of it.
        let weight = |drawn: &HashMap<Drawn, (Source, u64)>| -> usize {
            let sources = drawn.values();
            sources
                .map(|(source, _)| 1 + source.text.len() / 4096)
                .sum()
        };
        if weight(&self.drawn) <= self.limit.max(1024) {
            return false;
        }
        self.drawn.retain(|_, (_, last)| *last == self.round);
        // What is on screen may be more than that; it must not start a round
        // each time.
        self.limit = 2 * weight(&self.drawn);
        self.round += 1;
        true
    }

    /// The byte ranges of `line` to paint over, sorted and apart.
    fn covered(&mut self, line: &str) -> Vec<Range<usize>> {
        let source = Source::new(line);
        let mut found = source.found.clone();
        let row = line.trim();
        if row.len() >= PIECE_FROM {
            let shift = line.len() - line.trim_start().len();
            let row = Finder::new(row);
            let drawn = self.drawn.values().map(|(source, _)| source);
            for source in self.inputs.values().chain(drawn) {
                source.pieces(&row, shift, &mut found);
            }
        }
        if !source.found.is_empty() {
            self.drawn
                .insert(Drawn::Line(source.hash), (source, self.round));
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

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the painter asks for each line it lays out.
fn covered(line: &str) -> Vec<Range<usize>> {
    seen().covered(line)
}

const SWEEP_EVERY: Duration = Duration::from_secs(1);

static ON: AtomicBool = AtomicBool::new(false);

/// Set on each change, which the inputs watch. Holds what sweeps while on.
#[derive(Default)]
struct Switched {
    _sweeps: Option<Task<()>>,
}
impl Global for Switched {}

/// Watches every input, so that what is typed or opened is searched whole.
pub fn install(cx: &mut App) {
    cx.set_global(Switched::default());
    watch::<InputState>(cx, |input| input.value());
    watch::<TextareaState>(cx, |input| input.value());
    watch::<EditorState>(cx, |input| input.value());
}

fn watch<T: 'static>(cx: &mut App, value: fn(&T) -> SharedString) {
    let search = move |input: &mut T, cx: &mut Context<T>| {
        if ON.load(Ordering::Relaxed) && seen().note_input(cx.entity_id(), &value(input)) {
            cx.defer(relayout);
        }
    };
    cx.observe_new(move |_: &mut T, _, cx| {
        cx.observe_self(search).detach();
        cx.observe_global::<Switched>(search).detach();
        let id = cx.entity_id();
        cx.on_release(move |_, _| drop(seen().inputs.remove(&id)))
            .detach();
    })
    .detach();
}

/// Searches a whole message before its rows are drawn.
pub(crate) fn note(id: &str, text: &str, cx: &mut App) {
    if ON.load(Ordering::Relaxed) && seen().note_message(id, text) {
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
        let sweeps = on.then(|| {
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(SWEEP_EVERY).await;
                    if seen().sweep() {
                        cx.update(relayout_whole);
                    }
                }
            })
        });
        cx.set_global(Switched { _sweeps: sweeps });
    }
    relayout_whole(cx);
}

/// Lays the rows out again, each known by a text that was found.
fn relayout(cx: &mut App) {
    // Adding no fonts is how GPUI is told to lay every line out again.
    if let Err(error) = cx.text_system().add_fonts(Vec::new()) {
        log::warn!("could not redraw text for broadcast mode: {error}");
    }
    cx.refresh_windows();
}

/// The same when no text on screen is known: whole lines are laid out again.
/// The kit keeps the rows of a paragraph with inline code until the font size
/// changes, and rows alone would show the parts of a split key.
fn relayout_whole(cx: &mut App) {
    crate::theme::nudge_font_size(cx);
    relayout(cx);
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

    use std::sync::{Mutex, PoisonError};

    use gpui_kit::component::input::TextareaState;
    use gpui_kit::{AppContext as _, EntityId, TestAppContext};

    use super::{Seen, apply, install, seen};

    /// Held by the tests that switch the mode, which is one for the process.
    static SWITCH: Mutex<()> = Mutex::new(());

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
        let text = "sk-ant-REDACTED and password: hunter2hunter2\n\
            mail test1@example.com, admin2@example.com\n\
            type T = { password: string; secret: undefined; apiKey: config.apiKey }";
        assert!(seen.note_message("1", text));
        for line in [
            "Run cargo test at 10:30 for version 1.2.3",
            "the token is missing",
            "git@localhost and @someone",
            "std::fs::read",
            // Words that are pieces of the matches above.
            "cargo test1",
            "the latest1",
            "Log in as admin2",
            "Forgot password",
            "password:",
            "string literals are fine",
            "undefined",
            "undefined is not a function",
            "apiKey is optional",
            "",
        ] {
            assert_eq!(hidden(&mut seen, line), Vec::<&str>::new(), "{line}");
        }
    }

    #[test]
    fn a_key_split_over_rows_of_an_input_stays_covered() {
        let mut seen = Seen::default();
        let key = ["hf", "abcdefghij0123456789KLMNOPqrst"].join("_");
        assert!(seen.note_message("1", &format!("use {key} now")));
        assert_eq!(hidden(&mut seen, "use hf_abcd"), ["hf_abcd"]);
        assert_eq!(hidden(&mut seen, "efghij0123456789 "), ["efghij0123456789"]);
        assert_eq!(hidden(&mut seen, "KLMNOPqrst now"), ["KLMNOPqrst"]);
    }

    #[test]
    fn a_split_key_stays_covered_whatever_else_is_found() {
        let mut seen = Seen::default();
        let input = EntityId::from(1);
        let key = ["hf", "abcdefghij0123456789KLMNOPqrst"].join("_");
        assert!(seen.note_input(input, &format!("use {key} now")));
        // A reply that stays on screen: its line is laid out once in a round.
        let reply = "Set KEY to ghp_abcdefgh12345678 before you start.";
        seen.covered(reply);
        // A log that scrolls by, and messages that were drawn once.
        let mut rounds = 0;
        for n in 0..6_000 {
            seen.covered(&format!("GET / from user{n}@example.com"));
            seen.note_message(&n.to_string(), &format!("ask user{n}@example.com"));
            if n % 100 == 0 && seen.sweep() {
                rounds += 1;
                seen.covered(reply);
            }
        }
        assert!((3..20).contains(&rounds), "{rounds}");
        assert!(seen.drawn.len() < 8_000, "{}", seen.drawn.len());
        assert_eq!(hidden(&mut seen, "Set KEY to ghp_abcd"), ["ghp_abcd"]);
        assert_eq!(
            hidden(&mut seen, "efgh12345678 before you start."),
            ["efgh12345678"]
        );
        assert!(!seen.note_input(input, &format!("use {key} now")));
        assert_eq!(hidden(&mut seen, "use hf_abcd"), ["hf_abcd"]);
        assert_eq!(hidden(&mut seen, "efghij0123456789 "), ["efghij0123456789"]);
        assert_eq!(hidden(&mut seen, "KLMNOPqrst now"), ["KLMNOPqrst"]);
        assert_eq!(hidden(&mut seen, "KLMNOPqrst"), ["KLMNOPqrst"]);
        // Deleted: only its own row is a row of it.
        assert!(!seen.note_input(input, "use it now"));
        assert_eq!(hidden(&mut seen, "use hf_abcd"), Vec::<&str>::new());
        // Typed again in a text whose first row did not change.
        assert!(seen.note_input(input, &format!("use {key}")));
    }

    #[test]
    fn texts_on_screen_are_searched_once_even_when_they_are_huge() {
        let mut seen = Seen::default();
        let huge = |n: usize| format!("a{n}@example.com {}", "word ".repeat(100_000));
        let screen: Vec<_> = (0..80).map(huge).collect();
        let mut draw = || {
            let texts = screen.iter().enumerate();
            let new = texts.filter(|(n, text)| seen.note_message(&n.to_string(), text));
            (new.count(), seen.sweep())
        };
        assert_eq!(draw(), (80, true));
        assert_eq!((draw(), draw()), ((0, false), (0, false)));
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
        assert!(seen.note_message("1", "the password:\nhunter2hunter2\nthanks"));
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
        let _alone = SWITCH.lock().unwrap_or_else(PoisonError::into_inner);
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
        let knows = |found: &str| {
            let seen = seen();
            seen.inputs
                .values()
                .any(|input| input.matches().contains(found))
        };

        // Typed before the switch, found by it.
        typed(window, "mail early@example.com");
        window.update(|_, cx| apply(true, cx));
        window.run_until_parked();
        assert!(knows("early@example.com"));
        typed(window, "mail later@example.com");
        assert!(knows("later@example.com"));
        assert!(!knows("early@example.com"));
        // What is no longer drawn goes while the mode is on.
        for n in 0..3_000 {
            super::covered(&format!("from user{n}@example.com"));
        }
        window.executor().advance_clock(super::SWEEP_EVERY * 2);
        window.run_until_parked();
        assert!(seen().round > 0);
        window.update(|_, cx| apply(false, cx));
        assert!(seen().inputs.is_empty());
    }

    /// Each line the painter asks for, with what it then covers.
    #[cfg(target_os = "macos")]
    static ASKED: Mutex<Vec<(String, Vec<std::ops::Range<usize>>)>> = Mutex::new(Vec::new());

    #[cfg(target_os = "macos")]
    #[test]
    fn a_split_key_beside_inline_code_stays_covered() {
        use gpui_kit::component::{Root, text::TextViewState};
        use gpui_kit::{
            Context, Entity, IntoElement, NoopTextSystem, ParentElement as _, Render, Styled as _,
            TestDispatcher, Window, div, px,
        };

        struct Reply(Entity<TextViewState>);
        impl Render for Reply {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let text = crate::workspace::assistant_markdown(&self.0, cx);
                div().w(px(420.)).child(text)
            }
        }
        fn asked(line: &str) -> Vec<std::ops::Range<usize>> {
            let found = super::covered(line);
            let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
            asked.push((line.to_owned(), found.clone()));
            found
        }

        let _alone = SWITCH.lock().unwrap_or_else(PoisonError::into_inner);
        let key = ["ghp", "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ1234"].join("_");
        let text = format!("Set the key to {key} and then run `cargo` now.");
        // GPUI's text system for tests, where a letter is 0.6 em wide.
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            std::sync::Arc::new(gpui_macos::Covering::new(std::sync::Arc::new(
                NoopTextSystem::new(),
            ))),
        );
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
        });
        let state = cx.update(|cx| cx.new(|cx| TextViewState::markdown(&text, cx)));
        let (_, window) =
            cx.add_window_view(|window, cx| Root::new(cx.new(|_| Reply(state)), window, cx));
        let draw = |window: &mut gpui_kit::VisualTestContext| {
            window.run_until_parked();
            window.update(gpui_kit::test::TestWindowExt::render_frame);
        };
        // The theme of the app, whose colours do not change later.
        let mode = gpui_kit::component::ThemeMode::Light;
        window.update(|_, cx| crate::theme::set_mode(mode, None, cx));
        draw(window);

        let covers_every_row = |when: &str| {
            let asked = std::mem::take(&mut *ASKED.lock().unwrap_or_else(PoisonError::into_inner));
            let line = text.split('`').next().unwrap();
            let from = line.find(&key).unwrap();
            let mut rows = 0;
            for (row, found) in asked {
                let Some(at) = line.find(&row).filter(|_| row.len() > 1) else {
                    continue;
                };
                let part = from.max(at)..(from + key.len()).min(at + row.len());
                if part.is_empty() {
                    continue;
                }
                rows += usize::from(row.len() < line.trim_end().len());
                let part = part.start - at..part.end - at;
                assert_eq!(found, vec![part], "{when}: {row:?}");
            }
            assert!(rows >= 2, "{when}: the key is split over {rows} rows");
        };
        // Switched on with the text already on screen.
        window.update(|_, cx| {
            apply(true, cx);
            gpui_macos::set_text_cover(Some(asked));
        });
        draw(window);
        covers_every_row("switched on");
        // Each round forgets the lines of the last one.
        for round in 1..=3 {
            for n in 0..1_100 {
                super::covered(&format!("{round} from user{n}@example.com"));
            }
            seen().limit = 0;
            window.executor().advance_clock(super::SWEEP_EVERY * 2);
            draw(window);
            assert_eq!(seen().round, round);
            covers_every_row(&format!("round {round}"));
        }
        // Twice before a frame, with the theme set again in between.
        window.update(|_, cx| {
            seen().drawn.clear();
            super::relayout_whole(cx);
            crate::theme::set_mode(mode, None, cx);
            super::relayout_whole(cx);
        });
        draw(window);
        covers_every_row("twice");
        window.update(|_, cx| apply(false, cx));
        cx.quit();
    }
}
