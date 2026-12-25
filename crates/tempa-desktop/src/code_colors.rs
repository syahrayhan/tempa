//! Colours code by its language, in the file editor and in the code blocks of
//! replies. Diffs use GPUI Kit's own highlighter, which works in the background.
//!
//! For the rest that one parses the whole text again on every keystroke and on
//! every piece of a streamed reply, on the UI thread: a third of a second for a
//! thousand lines of TSX. This one keeps what it knows of each line, parses from
//! the first changed line to where the old result holds again, and leaves what
//! takes longer than a few milliseconds to the background.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::base::TextViewDefaults;
use gpui_kit::base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, AppContext as _, Context, Global, HighlightStyle, SharedString, Task, Window};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// How long the UI thread may parse at a time.
const BUDGET: Duration = Duration::from_millis(4);
/// Longer lines stay plain, as in T3 Code: a minified file is one line.
const MAX_LINE: usize = 1_000;
/// Code blocks whose lines are kept.
const MAX_BLOCKS: usize = 128;

type Styles = Vec<(Range<usize>, HighlightStyle)>;

struct Line {
    /// With its line break.
    text: Arc<str>,
    /// Where the parser stood after this line; `None` until it got here.
    after: Option<(ParseState, ScopeStack)>,
    /// The highlight name of each part that has one.
    spans: Vec<(Range<usize>, &'static str)>,
}

/// A text and the colours known so far.
#[derive(Clone)]
struct Code {
    syntax: &'static SyntaxReference,
    lines: Vec<Arc<Line>>,
    /// The offset of each line.
    starts: Vec<usize>,
    /// Parse from the first of these; from the second on, a line that ends as it
    /// did before ends the work, because the ones below it still hold.
    stale: Option<(usize, usize)>,
}

impl Code {
    fn new(syntax: &'static SyntaxReference) -> Self {
        Self {
            syntax,
            lines: Vec::new(),
            starts: Vec::new(),
            stale: None,
        }
    }

    fn set_text(&mut self, text: &str) {
        let new: Vec<&str> = LinesWithEndings::from(text).collect();
        let old = &self.lines;
        let same = |(old, new): &(&Arc<Line>, &&str)| *old.text == ***new;
        let head = old.iter().zip(&new).take_while(same).count();
        let room = old.len().min(new.len()) - head;
        let tail = (old.iter().rev().zip(new.iter().rev()))
            .take(room)
            .take_while(same)
            .count();
        let (old_end, new_end) = (old.len() - tail, new.len() - tail);
        if (old_end, new_end) == (head, head) {
            return;
        }
        let fresh = new[head..new_end].iter().map(|text| {
            Arc::new(Line {
                text: (*text).into(),
                after: None,
                spans: Vec::new(),
            })
        });
        self.lines.splice(head..old_end, fresh);
        self.stale = Some(match self.stale {
            // The end of earlier unfinished work moves with its line.
            Some((from, to)) if to > old_end => (from.min(head), to - old_end + new_end),
            Some((from, _)) => (from.min(head), new_end),
            None => (head, new_end),
        });
        let mut end = 0;
        self.starts.clear();
        self.starts.extend(self.lines.iter().map(|line| {
            let start = end;
            end += line.text.len();
            start
        }));
    }

    /// Parses what is stale, at least one line; whether nothing is left.
    fn parse(&mut self, budget: Option<Duration>) -> bool {
        let Some((from, to)) = self.stale.take() else {
            return true;
        };
        let until = budget.map(|budget| Instant::now() + budget);
        let (mut parser, mut scopes) = from
            .checked_sub(1)
            .and_then(|above| self.lines[above].after.clone())
            .unwrap_or_else(|| (ParseState::new(self.syntax), ScopeStack::new()));
        let mut names = HashMap::new();
        for at in from..self.lines.len() {
            let line = &self.lines[at];
            let spans = parse_line(&line.text, &mut parser, &mut scopes, &mut names);
            let after = Some((parser.clone(), scopes.clone()));
            let settled = at >= to && line.after == after;
            self.lines[at] = Arc::new(Line {
                text: line.text.clone(),
                after,
                spans,
            });
            if settled {
                return true;
            }
            let next = at + 1;
            if next < self.lines.len() && until.is_some_and(|until| Instant::now() >= until) {
                self.stale = Some((next, to.max(next)));
                return false;
            }
        }
        true
    }

    /// The styles of `range`, in order and without gaps.
    fn styles(&self, range: &Range<usize>, resolver: &dyn HighlightStyleResolver) -> Styles {
        let first = self.starts.partition_point(|start| *start <= range.start);
        let first = first.saturating_sub(1);
        let mut styles = Styles::new();
        let mut end = range.start;
        for (line, start) in self.lines.iter().zip(&self.starts).skip(first) {
            if *start >= range.end {
                break;
            }
            for (span, name) in &line.spans {
                let span = (start + span.start).max(end)..(start + span.end).min(range.end);
                if span.is_empty() {
                    continue;
                }
                if end < span.start {
                    styles.push((end..span.start, HighlightStyle::default()));
                }
                end = span.end;
                styles.push((span, resolver.style(name).unwrap_or_default()));
            }
        }
        if end < range.end {
            styles.push((end..range.end, HighlightStyle::default()));
        }
        styles
    }

    /// Whether `text` is this text, or this text and more.
    fn begins(&self, text: &str) -> bool {
        !self.lines.is_empty()
            && (self.lines.iter().zip(&self.starts)).all(|(line, start)| {
                text.as_bytes().get(*start..start + line.text.len()) == Some(line.text.as_bytes())
            })
    }
}

/// The named parts of one line; `parser` and `scopes` move on to the next.
fn parse_line(
    text: &str,
    parser: &mut ParseState,
    scopes: &mut ScopeStack,
    names: &mut HashMap<Scope, Option<&'static str>>,
) -> Vec<(Range<usize>, &'static str)> {
    let mut spans: Vec<(Range<usize>, &'static str)> = Vec::new();
    if text.len() > MAX_LINE {
        return spans;
    }
    let Ok(operations) = parser.parse_line(text, &SYNTAXES) else {
        return spans;
    };
    let mut push = |range: Range<usize>, scopes: &ScopeStack| {
        // The innermost scope with a name wins, so the quotes of a string are
        // coloured as the string.
        let name = (scopes.scopes.iter().rev()).find_map(|scope| {
            *names
                .entry(*scope)
                .or_insert_with(|| highlight_name(*scope))
        });
        let Some(name) = name.filter(|_| !range.is_empty()) else {
            return;
        };
        match spans.last_mut() {
            Some((last, last_name)) if last.end == range.start && *last_name == name => {
                last.end = range.end;
            }
            _ => spans.push((range, name)),
        }
    };
    let mut from = 0;
    for (at, operation) in operations {
        push(from..at, scopes);
        // An operation that does not fit leaves the scopes as they were.
        let _ = scopes.apply(&operation);
        from = at;
    }
    push(from..text.len(), scopes);
    spans
}

/// The syntax for a code fence's language, a file extension or a file name.
fn find_syntax(language: &str) -> Option<&'static SyntaxReference> {
    let language = language.to_lowercase();
    let token = match language.as_str() {
        "console" | "shell" | "shell-session" => "sh",
        "csharp" => "cs",
        "golang" => "go",
        "jsonc" => "json",
        "mdx" => "md",
        "protobuf" => "proto",
        other => other,
    };
    SYNTAXES
        .find_syntax_by_token(token)
        .filter(|syntax| syntax.name != SYNTAXES.find_syntax_plain_text().name)
}

/// The theme's name for a TextMate scope, or `None` to let the scope around it
/// decide. The mapping is GPUI Kit's.
fn highlight_name(scope: Scope) -> Option<&'static str> {
    // The first scope that `scope` equals or lies in.
    const NAMES: &[(&str, Option<&str>)] = &[
        ("punctuation.definition.string", None),
        ("punctuation.definition.comment", None),
        ("comment.block.documentation", Some("comment.doc")),
        ("comment.line.documentation", Some("comment.doc")),
        ("comment", Some("comment")),
        ("constant.character.escape", Some("string.escape")),
        ("string.regexp", Some("string.regex")),
        ("string", Some("string")),
        ("constant.numeric", Some("number")),
        ("constant.language.boolean", Some("boolean")),
        ("constant", Some("constant")),
        ("support.constant", Some("constant")),
        ("entity.name.constant", Some("constant")),
        ("keyword.operator", Some("operator")),
        ("keyword.control.import", Some("preproc")),
        ("keyword", Some("keyword")),
        ("storage.modifier", Some("keyword")),
        ("storage.type", Some("type")),
        ("entity.name.function", Some("function")),
        ("support.function", Some("function")),
        ("variable.function", Some("function")),
        ("entity.name.type", Some("type")),
        ("entity.name.class", Some("type")),
        ("entity.name.struct", Some("type")),
        ("entity.name.enum", Some("type")),
        ("entity.name.trait", Some("type")),
        ("entity.name.interface", Some("type")),
        ("entity.other.inherited-class", Some("type")),
        ("support.type", Some("type")),
        ("support.class", Some("type")),
        ("entity.name.tag", Some("tag")),
        ("entity.other.attribute-name", Some("attribute")),
        ("entity.name.label", Some("label")),
        ("entity.name.section", Some("title")),
        ("markup.heading", Some("title")),
        ("variable.language", Some("variable.special")),
        ("variable.other.member", Some("property")),
        ("variable.other.property", Some("property")),
        ("support.variable.property", Some("property")),
        ("variable", Some("variable")),
        ("markup.bold", Some("emphasis.strong")),
        ("markup.italic", Some("emphasis")),
        ("markup.underline.link", Some("link_uri")),
        ("markup.raw", Some("text.literal")),
        ("markup.list", Some("punctuation.list_marker")),
        ("punctuation", Some("punctuation")),
    ];
    // `fn`, `class` and `let` declare something, `int` and `bool` are types.
    const DECLARES: [&str; 13] = [
        "class",
        "enum",
        "function",
        "impl",
        "interface",
        "module",
        "namespace",
        "struct",
        "trait",
        "type",
        "let",
        "var",
        "const",
    ];
    let scope = scope.build_string();
    if let Some(kind) = scope.strip_prefix("storage.type.")
        && kind.split('.').any(|part| DECLARES.contains(&part))
    {
        return Some("keyword");
    }
    let within = |outer: &str| {
        (scope.strip_prefix(outer)).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    NAMES.iter().find(|(outer, _)| within(outer))?.1
}

/// The colours of one file editor.
struct EditorColors {
    language: SharedString,
    code: Rc<RefCell<Code>>,
    /// The part of the last edit that took too long; a new edit drops it.
    rest: Option<Task<()>>,
}

/// For `EditorState::set_highlighter_factory`.
pub(crate) fn editor_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        Some(Box::new(EditorColors {
            language: SharedString::from(language.to_owned()),
            code: Rc::new(RefCell::new(Code::new(find_syntax(language)?))),
            rest: None,
        }))
    })
}

impl InputHighlighter for EditorColors {
    fn language(&self) -> SharedString {
        self.language.clone()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        self.rest = None;
        let mut code = self.code.borrow_mut();
        code.set_text(&text.to_string());
        if code.parse(Some(BUDGET)) {
            return;
        }
        let (mut rest, code) = (code.clone(), self.code.clone());
        self.rest = Some(cx.spawn_in(window, async move |editor, cx| {
            let done = cx.background_spawn(async move {
                rest.parse(None);
                rest
            });
            *code.borrow_mut() = done.await;
            let _ = editor.update(cx, |_, cx| cx.notify());
        }));
    }

    fn update_batch(
        &mut self,
        edits: &[(InputEdit, Rope)],
        folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some((edit, text)) = edits.last() {
            self.update(Some(*edit), text, folding, window, cx);
        }
    }

    fn styles(&self, range: &Range<usize>, resolver: &dyn HighlightStyleResolver) -> Styles {
        self.code.borrow().styles(range, resolver)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// The code blocks of every reply, the newest last.
#[derive(Default)]
struct Blocks {
    recent: Mutex<Vec<(SharedString, Code)>>,
    /// One block at a time is finished in the background.
    busy: AtomicBool,
}

impl Blocks {
    /// The styles known for a block, and the block when there are more to find.
    fn styles(
        &self,
        language: &SharedString,
        text: &str,
        resolver: &dyn HighlightStyleResolver,
    ) -> (Styles, Option<Code>) {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        // A reply grows piece by piece: go on from what the block was.
        let known = recent
            .iter()
            .rposition(|(known, code)| known == language && code.begins(text));
        let mut code = match (known, find_syntax(language)) {
            (Some(at), _) => recent.remove(at).1,
            (None, Some(syntax)) => Code::new(syntax),
            (None, None) => return (Styles::new(), None),
        };
        code.set_text(text);
        let rest = (!code.parse(Some(BUDGET))).then(|| code.clone());
        let styles = code.styles(&(0..text.len()), resolver);
        recent.push((language.clone(), code));
        let extra = recent.len().saturating_sub(MAX_BLOCKS);
        recent.drain(..extra);
        (styles, rest)
    }

    /// Parses the rest of a block and keeps it if the block did not change.
    fn finish(&self, language: &SharedString, mut code: Code) {
        code.parse(None);
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        let same = |(known, old): &&mut (SharedString, Code)| {
            known == language
                && old.lines.len() == code.lines.len()
                && (old.lines.iter().zip(&code.lines)).all(|(old, new)| old.text == new.text)
        };
        if let Some((_, old)) = recent.iter_mut().find(same) {
            *old = code;
        }
    }
}

struct BlockColors {
    blocks: Arc<Blocks>,
    finished: async_channel::Sender<()>,
    _show: Task<()>,
}

impl Global for BlockColors {}

/// Colours the code blocks of every text view with the theme's code colours.
/// The component library sets its own whenever the theme changes, so this runs
/// after each change.
pub(crate) fn install(cx: &mut App) {
    if !cx.has_global::<BlockColors>() {
        let (finished, wake) = async_channel::unbounded();
        let show = cx.spawn(async move |cx| {
            while wake.recv().await.is_ok() {
                cx.update(|cx| {
                    // A new highlighter makes the views ask for their colours again.
                    install(cx);
                    cx.refresh_windows();
                });
            }
        });
        cx.set_global(BlockColors {
            blocks: Arc::default(),
            finished,
            _show: show,
        });
    }
    let colors = cx.global::<BlockColors>();
    let (blocks, finished) = (colors.blocks.clone(), colors.finished.clone());
    let theme = cx.theme().highlight_theme.clone();
    let executor = cx.background_executor().clone();
    TextViewDefaults::global(cx)
        .with_code_block_highlighter(move |block| {
            let Some(language) = block.lang() else {
                return Styles::new();
            };
            let (styles, rest) = blocks.styles(&language, &block.code(), theme.as_ref());
            if let Some(rest) = rest
                && !blocks.busy.swap(true, Ordering::AcqRel)
            {
                let (blocks, finished) = (blocks.clone(), finished.clone());
                executor
                    .spawn(async move {
                        blocks.finish(&language, rest);
                        blocks.busy.store(false, Ordering::Release);
                        let _ = finished.try_send(());
                    })
                    .detach();
            }
            styles
        })
        .install(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: &str = "/// Adds.\nfn add(a: u32) -> u32 {\n    /* one\n    two */\n    let s = \"x\\n\";\n    a + 42\n}\n";

    fn named(code: &Code) -> Vec<(String, &'static str)> {
        let mut all = Vec::new();
        for line in &code.lines {
            for (range, name) in &line.spans {
                all.push((line.text[range.clone()].to_owned(), *name));
            }
        }
        all
    }

    fn parsed(language: &str, text: &str) -> Code {
        let mut code = Code::new(find_syntax(language).unwrap());
        code.set_text(text);
        assert!(code.parse(None));
        code
    }

    #[test]
    fn parts_of_code_get_the_names_a_theme_colours() {
        let rust = named(&parsed("rust", RUST));
        for part in [("fn", "keyword"), ("add", "function"), ("42", "number")] {
            assert!(rust.contains(&(part.0.to_owned(), part.1)), "{rust:?}");
        }
        let c = named(&parsed("c", "int main() { return 0; }\n"));
        assert!(c.contains(&("int".to_owned(), "type")), "{c:?}");
        for language in ["ts", "typescript", "tsx", "shell", "Makefile", "Dockerfile"] {
            assert!(find_syntax(language).is_some(), "{language}");
        }
        assert!(find_syntax("text").is_none() && find_syntax("no-such-language").is_none());
    }

    #[test]
    fn an_edit_gives_what_parsing_the_whole_text_would() {
        // A comment or a string that opens, closes or goes away changes the lines below.
        let pieces = [
            "/*",
            "*/",
            "\"",
            "\n",
            "}",
            "fn x() {\n",
            "// a",
            "    let b = 1;\n",
        ];
        let mut text = RUST.repeat(3);
        let mut code = parsed("rust", &text);
        let mut random = 7_usize;
        let mut next = |below: usize| {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fff_ffff;
            (random >> 8) % below
        };
        for step in 0..300 {
            let from = next(text.len() + 1);
            let to = (from + next(30)).min(text.len());
            let to = if step % 3 == 0 { from } else { to };
            text.replace_range(from..to, pieces[next(pieces.len())]);
            code.set_text(&text);
            // Some edits arrive before the work of the last one is done.
            if step % 4 != 0 {
                while !code.parse(Some(Duration::ZERO)) {}
                assert_eq!(named(&code), named(&parsed("rust", &text)), "step {step}");
            } else {
                code.parse(Some(Duration::ZERO));
            }
        }
    }

    #[test]
    fn an_edit_parses_only_the_lines_it_changes() {
        let text = RUST.repeat(50);
        let mut code = parsed("rust", &text);
        let before = code.lines.clone();
        code.set_text(&text.replacen("42", "43", 1));
        assert!(code.parse(None));
        let kept = (before.iter().zip(&code.lines)).filter(|(old, new)| Arc::ptr_eq(old, new));
        // The changed line, and the one below that shows the rest still holds.
        assert_eq!(kept.count(), before.len() - 2);
    }

    #[test]
    fn styles_cover_a_range_without_gaps() {
        struct Named;
        impl HighlightStyleResolver for Named {
            fn style(&self, _: &str) -> Option<HighlightStyle> {
                Some(HighlightStyle::default())
            }
        }
        let code = parsed("rust", RUST);
        for range in [0..RUST.len(), 12..40, 25..26] {
            let styles = code.styles(&range, &Named);
            let mut at = range.start;
            for (part, _) in &styles {
                assert_eq!(part.start, at);
                at = part.end;
            }
            assert_eq!(at, range.end);
        }
    }

    #[test]
    fn a_block_that_grows_goes_on_from_what_it_was() {
        struct Plain;
        impl HighlightStyleResolver for Plain {
            fn style(&self, _: &str) -> Option<HighlightStyle> {
                None
            }
        }
        let (blocks, rust) = (Blocks::default(), SharedString::from("rust"));
        for end in (0..=RUST.len()).filter(|end| *end > 0) {
            blocks.styles(&rust, &RUST[..end], &Plain);
        }
        blocks.styles(&rust, "fn other() {}", &Plain);
        let recent = blocks.recent.lock().unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(named(&recent[0].1), named(&parsed("rust", RUST)));
    }

    #[test]
    fn a_long_block_is_finished_in_the_background() {
        struct Plain;
        impl HighlightStyleResolver for Plain {
            fn style(&self, _: &str) -> Option<HighlightStyle> {
                None
            }
        }
        let text = RUST.repeat(400);
        let (blocks, rust) = (Blocks::default(), SharedString::from("rust"));
        let (_, rest) = blocks.styles(&rust, &text, &Plain);
        blocks.finish(&rust, rest.expect("more than the UI thread may parse"));
        assert!(blocks.styles(&rust, &text, &Plain).1.is_none());
        assert_eq!(
            named(&blocks.recent.lock().unwrap()[0].1),
            named(&parsed("rust", &text))
        );
    }

    #[test]
    fn a_very_long_line_stays_plain() {
        let code = parsed("json", &format!("[{}]\n[1]\n", "1,".repeat(MAX_LINE)));
        assert!(code.lines[0].spans.is_empty());
        assert!(!code.lines[1].spans.is_empty());
    }
}
