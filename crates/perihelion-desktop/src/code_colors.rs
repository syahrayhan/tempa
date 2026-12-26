//! Colours code by its language, in the file editor and in the code blocks of
//! replies. Diffs use GPUI Kit's own highlighter, which works in the background.
//!
//! For the rest that one parses the whole text again on every keystroke and on
//! every piece of a streamed reply, on the UI thread: a third of a second for a
//! thousand lines of TSX. This one keeps what it knows of each line, parses from
//! the first changed line to where the old result holds again, and leaves what
//! takes longer than a few milliseconds a frame to the background.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures_lite::future::yield_now;
use gpui_kit::base::TextViewDefaults;
use gpui_kit::base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, AppContext as _, Context, Global, HighlightStyle, SharedString, Task, Window};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet, parse_until};
use syntect::util::LinesWithEndings;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// How long the UI thread may parse in each `FRAME`, for all code together.
const BUDGET: Duration = Duration::from_millis(4);
const FRAME: Duration = Duration::from_millis(16);
/// How long the background parses before it looks whether it still should.
const SLICE: Duration = Duration::from_millis(20);
/// Longer lines stay plain, as in T3 Code: a minified file is one line.
const MAX_LINE: usize = 1_000;
/// How many lines of code blocks are kept before the unused ones go. A block
/// counts as some more.
const MAX_LINES: usize = 10_000;
/// How long the views may take to ask for everything they show again.
const REDRAW: Duration = Duration::from_secs(1);
/// How often the views show what the background finished.
const SHOW_EVERY: Duration = Duration::from_millis(100);

type Styles = Vec<(Range<usize>, HighlightStyle)>;

struct Line {
    /// With its line break.
    text: Arc<str>,
    /// Where the parser stood after this line; `None` until it got here, or
    /// once that was forgotten.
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
        // Until a line is parsed again, what did not change of it stays coloured.
        let mut before = old[head..old_end].iter();
        let fresh: Vec<_> = new[head..new_end]
            .iter()
            .map(|text| {
                let spans = before.next().map(|old| spans_of_same_start(old, text));
                Arc::new(Line {
                    text: (*text).into(),
                    after: None,
                    spans: spans.unwrap_or_default(),
                })
            })
            .collect();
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

    /// Parses what is stale until the time is up; whether nothing is left. The
    /// UI thread also stops inside a line, and at one with a pattern of the
    /// syntax that is not compiled yet.
    fn parse(&mut self, until: Instant, on_ui: bool) -> bool {
        let Some((mut from, to)) = self.stale else {
            return true;
        };
        while from > 0 && self.lines[from - 1].after.is_none() {
            from -= 1;
        }
        let (mut parser, mut scopes) = from
            .checked_sub(1)
            .and_then(|above| self.lines[above].after.clone())
            .unwrap_or_else(|| (ParseState::new(self.syntax), ScopeStack::new()));
        let mut names = HashMap::new();
        for at in from..self.lines.len() {
            let line = &self.lines[at];
            let mut spans = || parse_line(&line.text, &mut parser, &mut scopes, &mut names);
            let spans = match on_ui {
                _ if Instant::now() >= until => None,
                true => parse_until(until, spans),
                false => Some(spans()),
            };
            let Some(spans) = spans else {
                self.stale = Some((at, to.max(at)));
                return false;
            };
            let after = Some((parser.clone(), scopes.clone()));
            let settled = at >= to && line.after == after;
            self.lines[at] = Arc::new(Line {
                text: line.text.clone(),
                after,
                spans,
            });
            if settled {
                break;
            }
        }
        self.stale = None;
        true
    }

    /// Parses what this frame has time for, on the UI thread; whether nothing
    /// is left.
    fn parse_now(&mut self) -> bool {
        thread_local! {
            static SPENT: Cell<Option<(Instant, Duration)>> = const { Cell::new(None) };
        }
        if self.stale.is_none() {
            return true;
        }
        let start = Instant::now();
        let (since, spent) = SPENT
            .get()
            .filter(|(since, _)| start - *since < FRAME)
            .unwrap_or((start, Duration::ZERO));
        let done = self.parse(start + BUDGET.saturating_sub(spent), true);
        SPENT.set(Some((since, spent + start.elapsed())));
        done
    }

    /// Parses all that is left, for the background. Dropping it ends the work.
    async fn finish(mut self) -> Self {
        while !self.parse(Instant::now() + SLICE, false) {
            yield_now().await;
        }
        self
    }

    /// Drops where the parser stood in a finished text that can only grow at its
    /// end. That is most of what a line takes.
    fn forget(&mut self) {
        let keep = self.lines.len().saturating_sub(2);
        for line in self.lines[..keep].iter_mut().rev() {
            if line.after.is_none() {
                break;
            }
            *line = Arc::new(Line {
                text: line.text.clone(),
                after: None,
                spans: line.spans.clone(),
            });
        }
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
}

/// The parts of `old` within the beginning it has in common with `text`.
fn spans_of_same_start(old: &Line, text: &str) -> Vec<(Range<usize>, &'static str)> {
    if old.spans.is_empty() {
        return Vec::new();
    }
    let mut same = old.text.char_indices().zip(text.chars());
    let end = same
        .find(|((_, old), new)| old != new)
        .map_or(old.text.len().min(text.len()), |((at, _), _)| at);
    let within = |(span, name): &(Range<usize>, &'static str)| {
        (span.start < end).then(|| (span.start..span.end.min(end), *name))
    };
    old.spans.iter().map_while(within).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    /// The part of the last edit that took too long; a new edit ends it.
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
        if code.parse_now() {
            return;
        }
        let (rest, code) = (code.clone(), self.code.clone());
        self.rest = Some(cx.spawn_in(window, async move |editor, cx| {
            let done = cx.background_spawn(rest.finish()).await;
            *code.borrow_mut() = done;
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

#[derive(Clone)]
struct Block {
    language: SharedString,
    text: SharedString,
    code: Code,
    /// The round it was last asked for in.
    round: usize,
}

/// The code blocks of every reply.
///
/// A view keeps its colours until it gets a new highlighter, and then asks for
/// all it shows: a round. So what is on screen has to be here, however much it
/// is, or the next round would find it unfinished again and start another one.
#[derive(Default)]
struct Blocks {
    /// The one asked for last at the end.
    recent: Vec<Block>,
    round: usize,
    /// When this round began.
    since: Option<Instant>,
    /// How many lines may be kept, when more than `MAX_LINES` are in use.
    limit: usize,
    /// Whether `finish_blocks` runs.
    busy: bool,
    /// The views have to ask again although no block may be left to finish.
    owed: bool,
}

impl Blocks {
    fn begin_round(&mut self) {
        self.round += 1;
        self.since = Some(Instant::now());
    }

    /// The styles known for a block.
    fn styles(
        &mut self,
        language: SharedString,
        text: SharedString,
        resolver: &dyn HighlightStyleResolver,
    ) -> Styles {
        let known = self.find(&language, |known| *known == text).or_else(|| {
            // A reply grows piece by piece: go on from what the block was.
            let at = self.find(&language, |known| text.starts_with(&**known))?;
            // It may be another block, whose colours are now not finished.
            self.owed |= self.recent[at].code.stale.is_some();
            Some(at)
        });
        let mut code = match (known, find_syntax(&language)) {
            (Some(at), _) => self.recent.remove(at).code,
            (None, Some(syntax)) => Code::new(syntax),
            (None, None) => return Styles::new(),
        };
        let unfinished = code.stale.is_some();
        code.set_text(&text);
        if code.parse_now() {
            code.forget();
            // A view that shows it unfinished has to ask again.
            self.owed |= unfinished;
        }
        let styles = code.styles(&(0..text.len()), resolver);
        self.recent.push(Block {
            language,
            text,
            code,
            round: self.round,
        });
        self.drop_unused();
        styles
    }

    fn drop_unused(&mut self) {
        let lines = |blocks: &[Block]| -> usize {
            blocks.iter().map(|block| block.code.lines.len() + 20).sum()
        };
        if lines(&self.recent) <= self.limit.max(MAX_LINES) {
            return;
        }
        if self.since.is_some_and(|since| since.elapsed() > REDRAW) {
            self.recent.retain(|block| block.round == self.round);
        }
        // The next round tells what is in use of all that is left now.
        self.limit = 2 * lines(&self.recent);
        self.owed = true;
    }

    fn find(&self, language: &SharedString, is: impl Fn(&SharedString) -> bool) -> Option<usize> {
        self.recent
            .iter()
            .rposition(|block| block.language == *language && is(&block.text))
    }

    /// Whether `finish_blocks` has to be started now.
    fn starts_work(&mut self) -> bool {
        let unfinished = (self.recent.last()).is_some_and(|block| block.code.stale.is_some());
        let starts = (unfinished || self.owed) && !self.busy;
        self.busy |= starts;
        starts
    }

    /// The block that is finished soonest. When none is left the work is over,
    /// and the error is whether the views have to ask again.
    fn next(&mut self) -> Result<Block, bool> {
        let left = |block: &&Block| {
            let from = block.code.stale.map(|(from, _)| from);
            from.map(|from| block.code.lines.len() - from)
        };
        let next = (self.recent.iter())
            .filter(|block| left(block).is_some())
            .min_by_key(left)
            .cloned();
        next.ok_or_else(|| {
            self.busy = false;
            std::mem::take(&mut self.owed)
        })
    }

    /// Keeps what was finished; whether the views do not show it yet.
    fn keep(&mut self, mut done: Block) -> bool {
        // The block may have grown meanwhile. What was finished is its beginning.
        let Some(at) = self
            .find(&done.language, |text| *text == done.text)
            .or_else(|| self.find(&done.language, |text| text.starts_with(&*done.text)))
            .filter(|at| self.recent[*at].code.stale.is_some())
        else {
            return false;
        };
        let kept = &mut self.recent[at];
        done.code.set_text(&kept.text);
        if done.code.stale.is_none() {
            done.code.forget();
        }
        kept.code = done.code;
        true
    }
}

/// Finishes the blocks the UI thread had no time for, one after the other.
async fn finish_blocks(blocks: Arc<Mutex<Blocks>>, tell: async_channel::Sender<()>) {
    let mut told = Instant::now();
    let mut news = false;
    loop {
        let next = lock(&blocks).next();
        let mut block = match next {
            Ok(block) => block,
            Err(owed) => {
                news |= owed;
                break;
            }
        };
        block.code = block.code.finish().await;
        news |= lock(&blocks).keep(block);
        if news && told.elapsed() >= SHOW_EVERY {
            let _ = tell.try_send(());
            (told, news) = (Instant::now(), false);
        }
    }
    if news {
        let _ = tell.try_send(());
    }
}

struct BlockColors {
    blocks: Arc<Mutex<Blocks>>,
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
    lock(&blocks).begin_round();
    let theme = cx.theme().highlight_theme.clone();
    let executor = cx.background_executor().clone();
    TextViewDefaults::global(cx)
        .with_code_block_highlighter(move |block| {
            let Some(language) = block.lang() else {
                return Styles::new();
            };
            let mut known = lock(&blocks);
            let styles = known.styles(language, block.code(), theme.as_ref());
            if known.starts_work() {
                let work = finish_blocks(blocks.clone(), finished.clone());
                executor.spawn(work).detach();
            }
            styles
        })
        .install(cx);
}

#[cfg(test)]
mod tests {
    use futures_lite::future::block_on;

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
        block_on(code.finish())
    }

    struct Plain;
    impl HighlightStyleResolver for Plain {
        fn style(&self, _: &str) -> Option<HighlightStyle> {
            None
        }
    }

    /// Asks for `texts` as the views do, again whenever they are told to, and
    /// returns how often that was.
    fn show(blocks: &Arc<Mutex<Blocks>>, language: &str, texts: &[String]) -> usize {
        let (tell, told) = async_channel::unbounded();
        for round in 0..20 {
            lock(blocks).begin_round();
            let mut starts = false;
            for text in texts {
                let mut blocks = lock(blocks);
                blocks.styles(language.to_owned().into(), text.clone().into(), &Plain);
                starts |= blocks.starts_work();
            }
            if starts {
                block_on(finish_blocks(blocks.clone(), tell.clone()));
            }
            if told.try_recv().is_err() {
                return round;
            }
            while told.try_recv().is_ok() {}
        }
        panic!("the views are told to redraw again and again");
    }

    #[gpui_kit::test]
    fn the_colours_stay_when_only_the_font_size_changes(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::set_mode(gpui_kit::component::ThemeMode::Dark, None, cx);
            // One is held by the highlighter the text views use.
            let held = |cx: &App| Arc::strong_count(&cx.global::<BlockColors>().blocks);
            assert_eq!(held(cx), 2);
            crate::theme::nudge_font_size(cx);
            assert_eq!(held(cx), 2);
        });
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
    fn a_line_the_parser_would_not_leave_ends() {
        // syntect 5.3.0 never returns from the first line; see vendor/syntect.
        for language in ["js", "html", "php", "vue", "svelte", "md"] {
            let code = parsed(language, "a /* c */\n```js\na /* c */\nlet b = 1;\n```\n");
            assert!(code.stale.is_none(), "{language}");
        }
        let js = named(&parsed("js", "a /* c */\nlet b = 1;\n"));
        for part in [("/* c */", "comment"), ("let", "type"), ("1", "number")] {
            assert!(js.contains(&(part.0.to_owned(), part.1)), "{js:?}");
        }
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
        const A_LITTLE: Duration = Duration::from_micros(100);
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
                while !code.parse(Instant::now() + A_LITTLE, false) {}
                assert_eq!(named(&code), named(&parsed("rust", &text)), "step {step}");
            } else {
                code.parse(Instant::now() + A_LITTLE, false);
            }
        }
    }

    #[test]
    fn an_edit_parses_only_the_lines_it_changes() {
        let text = RUST.repeat(50);
        let mut code = parsed("rust", &text);
        let before = code.lines.clone();
        code.set_text(&text.replacen("42", "43", 1));
        let code = block_on(code.finish());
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
        let blocks = Arc::<Mutex<Blocks>>::default();
        for end in 1..=RUST.len() {
            show(&blocks, "rust", &[RUST[..end].to_owned()]);
        }
        show(&blocks, "rust", &["fn other() {}".to_owned()]);
        let recent = &lock(&blocks).recent;
        assert_eq!(recent.len(), 2);
        assert_eq!(named(&recent[0].code), named(&parsed("rust", RUST)));
    }

    #[test]
    fn a_block_that_grew_while_its_beginning_was_finished_keeps_that() {
        let mut blocks = Blocks::default();
        let (rust, all) = (SharedString::from("rust"), RUST.repeat(300));
        let begin = &all[..all.len() / 2];
        blocks.styles(rust.clone(), begin.to_owned().into(), &Plain);
        let mut done = blocks.next().expect("too much for the UI thread");
        blocks.styles(rust.clone(), all.clone().into(), &Plain);
        done.code = block_on(done.code.finish());
        assert!(blocks.keep(done));
        let next = blocks.next().expect("the rest is still to do");
        assert!(next.code.stale.unwrap().0 + 1 >= begin.lines().count());
        assert_eq!(
            named(&block_on(next.code.finish())),
            named(&parsed("rust", &all))
        );
    }

    #[test]
    fn views_are_told_to_redraw_only_until_every_block_has_its_colours() {
        let finished = |blocks: &Arc<Mutex<Blocks>>, language: &str, texts: &[String]| {
            let recent = &lock(blocks).recent;
            let kept = |text: &&String| recent.iter().any(|block| block.text == ***text);
            assert!(recent.iter().all(|block| block.code.stale.is_none()));
            assert_eq!(texts.iter().filter(kept).count(), texts.len(), "{language}");
        };
        // One block is the beginning of the other.
        let long = RUST.repeat(200);
        let texts = [long.clone(), format!("{long}fn more() {{}}\n")];
        let blocks = Arc::<Mutex<Blocks>>::default();
        show(&blocks, "rust", &texts);
        finished(&blocks, "rust", &texts);
        // Many blocks, all of which fit.
        let texts: Vec<_> = (0..400).map(|n| format!("let a = {n}; // {n}\n")).collect();
        let blocks = Arc::<Mutex<Blocks>>::default();
        show(&blocks, "js", &texts);
        finished(&blocks, "js", &texts);
        // More than is kept when it is not in use.
        let texts: Vec<_> = (0..4)
            .map(|n| format!("let a{n} = {n};\n").repeat(MAX_LINES / 3))
            .collect();
        let blocks = Arc::<Mutex<Blocks>>::default();
        show(&blocks, "json", &texts);
        finished(&blocks, "json", &texts);
        // They go when the views no longer ask for them.
        show(&blocks, "json", &texts[..1]);
        let mut blocks = lock(&blocks);
        blocks.since = Instant::now().checked_sub(2 * REDRAW);
        let other = "1\n".repeat(4 * MAX_LINES);
        blocks.styles("json".into(), other.into(), &Plain);
        assert_eq!(blocks.recent.len(), 2);
    }

    #[test]
    fn a_block_whose_beginning_became_another_one_is_asked_for_again() {
        parsed("rust", RUST);
        let blocks = Arc::<Mutex<Blocks>>::default();
        let rust = SharedString::from("rust");
        let long = RUST.repeat(200);
        let mut known = lock(&blocks);
        known.styles(rust.clone(), long.clone().into(), &Plain);
        assert!(known.starts_work());
        // The longer one takes the entry and is finished before the work starts.
        known.styles(rust, format!("{long}\n").into(), &Plain);
        let code = known.recent[0].code.clone();
        known.recent[0].code = block_on(code.finish());
        drop(known);
        let (tell, told) = async_channel::unbounded();
        block_on(finish_blocks(blocks, tell));
        assert!(told.try_recv().is_ok());
    }

    #[test]
    fn the_ui_thread_stops_when_its_time_is_up() {
        parsed("rust", RUST);
        let mut code = Code::new(find_syntax("rust").unwrap());
        code.set_text(&RUST.repeat(2_000));
        assert!(!code.parse_now());
        let from = code.stale.unwrap().0;
        // The same frame has nothing left; at worst a new one began meanwhile.
        let start = Instant::now();
        assert!(!code.parse_now());
        assert!(code.stale.unwrap().0 == from || start.elapsed() > Duration::from_millis(1));
    }

    #[test]
    fn the_ui_thread_stops_inside_a_line_too() {
        let text = "See [the *guide*](https://example.com/a_b), `code` and __more__. ".repeat(14);
        let done = named(&parsed("md", &text));
        let mut code = Code::new(find_syntax("md").unwrap());
        code.set_text(&text);
        // It has begun with the line by then, which takes some milliseconds.
        assert!(!code.parse(Instant::now() + Duration::from_micros(50), true));
        assert_eq!(code.stale, Some((0, 1)));
        assert!(code.parse(Instant::now() + Duration::from_secs(60), true));
        assert_eq!(named(&code), done);
    }

    #[test]
    fn patterns_no_text_needed_yet_are_left_to_the_background() {
        let code = |text: &str| {
            let mut code = Code::new(find_syntax("kt").unwrap());
            code.set_text(text);
            code
        };
        let (first, second) = ("x\n", "x\nclass A { fun b() = \"c\" }\n");
        let mut new = code(first);
        assert!(!new.parse_now() && new.stale == Some((0, 1)));
        block_on(new.finish());
        assert!(code(first).parse_now());
        // The language is known, what the second line needs is not.
        let mut new = code(second);
        assert!(!new.parse_now() && new.stale == Some((1, 2)));
        let done = named(&block_on(new.finish()));
        let mut again = code(second);
        while !again.parse_now() {}
        assert_eq!(named(&again), done);
    }

    #[test]
    fn a_fence_in_markdown_takes_the_ui_thread_little_time() {
        let line = "x = [f\"{a}\", 1, None, (2, 'b')] if y else {'c': [3, 4.5, True]}\n";
        let text = format!("```python\n{}```\n", line.repeat(20));
        let mut code = parsed("md", &text);
        // The end of the fence is looked for at every word, with a pattern that
        // was compiled above: with one made for each search this takes seconds.
        code.lines.clear();
        code.set_text(&text);
        let start = Instant::now();
        assert!(code.parse(start + Duration::from_secs(60), true));
        assert!(start.elapsed() < Duration::from_secs(1));

        // An end that was never seen is left to the background.
        let mut new = Code::new(code.syntax);
        new.set_text(&text.replace("```", "~~~~~~~"));
        assert!(!new.parse(start + Duration::from_secs(60), true));
        assert!(block_on(new.finish()).stale.is_none());
    }

    #[test]
    fn a_line_that_waits_keeps_the_colours_of_its_beginning() {
        let mut code = parsed("json", "[1, \"é\"]\n");
        let before = named(&code);
        code.set_text("[1, \"é");
        assert!(code.stale.is_some());
        let mut kept = named(&code);
        assert_eq!(kept.pop().unwrap().0, "\"é");
        assert_eq!(kept, before[..kept.len()]);
        // Another character of as many bytes, and one that ends elsewhere.
        for text in ["[1, \"è\"]", "[1, \"€\"]", "", "x"] {
            code.set_text(text);
            named(&code);
        }
        assert_eq!(named(&block_on(code.finish())), named(&parsed("json", "x")));
    }

    #[test]
    fn a_block_another_view_shows_unfinished_is_asked_for_again() {
        let text = SharedString::from("[1]\n");
        let mut blocks = Blocks::default();
        let mut code = Code::new(find_syntax("json").unwrap());
        code.set_text(&text);
        let (language, round) = (SharedString::from("json"), 0);
        blocks.recent.push(Block {
            language: language.clone(),
            text: text.clone(),
            code,
            round,
        });
        parsed("json", &text);
        while blocks.recent[0].code.stale.is_some() {
            blocks.styles(language.clone(), text.clone(), &Plain);
        }
        assert!(blocks.starts_work());
        assert_eq!(blocks.next().err(), Some(true));
        // Growing alone redraws nothing else.
        blocks.styles(language, format!("{text}[1]\n").into(), &Plain);
        assert!(blocks.recent[0].code.stale.is_some() || !blocks.starts_work());
    }

    #[test]
    fn a_very_long_line_stays_plain() {
        let code = parsed("json", &format!("[{}]\n[1]\n", "1,".repeat(MAX_LINE)));
        assert!(code.lines[0].spans.is_empty());
        assert!(!code.lines[1].spans.is_empty());
    }
}
