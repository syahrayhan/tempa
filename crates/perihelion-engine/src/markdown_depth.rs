//! Keeps deeply nested Markdown away from the views.
//!
//! GPUI Kit converts, draws and drops a Markdown tree with one call per level,
//! on threads as small as 512 KB, so a few hundred levels abort the whole app.
//! The text comes from agents and other people.
//!
//! [`bound`] is a quick count that is never below the depth. Only a text over
//! the limit by it is built as the kit builds it and counted, by [`exact`], on
//! a thread that is waited for only so long. A view that is given a longer
//! text must not parse just its end: see [`parsed_whole`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher as _;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use html5ever::tendril::TendrilSink as _;
use html5ever::{ParseOpts, parse_document};
use markdown::ParseOptions;
use markdown::mdast::Node;
use markup5ever_rcdom::{NodeData, RcDom};

mod html5minify;

/// The deepest nesting a view is given: quotes, list items, footnotes,
/// emphasis, links, pairs of tags and HTML elements inside one another.
///
/// GitHub and T3 Code show 10 to 20 levels at most. In a release build a 512 KB
/// thread bears 110 levels of the costliest kinds (tables, emphasis) and the
/// main thread 280 and more. A debug build bears only about 20.
pub const MAX_DEPTH: usize = 48;

/// Over this bound a text is deep without a closer look, which would itself
/// take a parser, a minifier and HTML5's tree rules that deep.
const MAX_BOUND: usize = 1_000;
/// So is a longer text over the limit.
const MAX_PARSED: usize = 384 * 1024;
/// And one with a longer tag: the minifier writes its values once for each copy
/// of the element, gigabytes of them.
const MAX_TAG: usize = 4 * 1024;
/// The stack of the thread [`exact`] runs on: the parser's own calls get room.
const STACK: usize = 16 * 1024 * 1024;

/// What [`exact`] may hold the caller up for, and how many threads of it may
/// run at once. The tests are not to depend on how busy the machine is.
///
/// shortcut: a thread that ran over its time goes on until it is done, and only
/// these limits bound what it takes; a process of its own would, if a parser
/// that takes minutes is met in use.
static EXACT: InTime = if cfg!(test) {
    InTime::new(Duration::from_secs(10), 64)
} else {
    InTime::new(Duration::from_millis(100), 2)
};

/// `text` as it is, or, when it nests deeper than [`MAX_DEPTH`], all of it as
/// one code block, to be read and copied. Without the byte order marks it starts
/// with: the parser drops one, so a tab behind it would end somewhere else once
/// something is put before the text.
pub fn shallow(text: &str) -> Cow<'_, str> {
    let text = text.trim_start_matches('\u{feff}');
    if !is_deep(text) {
        return Cow::Borrowed(text);
    }
    let (mut run, mut longest) = (0, 2);
    for byte in text.bytes() {
        run = if byte == b'`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    Cow::Owned(format!("{fence}\n{text}\n{fence}"))
}

/// Whether `text` may nest deeper than [`MAX_DEPTH`].
pub(crate) fn is_deep(text: &str) -> bool {
    // The parser drops one byte order mark itself and reads a second one as a
    // letter, so only the count is given the text without.
    let (plain, copied) = counts(text.strip_prefix('\u{feff}').unwrap_or(text), false);
    plain + copied > MAX_DEPTH
        && (plain > MAX_BOUND
            || text.len() > MAX_PARSED
            || has_long_tag(text)
            || EXACT.is_deep(text, exact))
}

/// Whether a tag of `text` is longer than [`MAX_TAG`], quoted values and all.
fn has_long_tag(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        at += 1;
        if bytes[start] != b'<' || !bytes.get(at).is_some_and(u8::is_ascii_alphabetic) {
            continue;
        }
        let (mut quote, mut last) = (None, b'<');
        while let Some(&byte) = bytes.get(at) {
            if at - start > MAX_TAG {
                return true;
            }
            at += 1;
            match quote {
                Some(open) if byte == open => quote = None,
                Some(_) => {}
                None if byte == b'>' => break,
                None if last == b'=' && matches!(byte, b'"' | b'\'') => quote = Some(byte),
                None => {}
            }
            if !byte.is_ascii_whitespace() {
                last = byte;
            }
        }
    }
    false
}

/// `text`, which [`shallow`] let through, for a view that had another text
/// before. The kit appends a text that
/// extends the one it has, and parses only its end, which can nest far deeper
/// than the whole: a quote that is code behind four spaces, or emphasis that is
/// the title of a link definition. A text whose end could be over the limit is
/// given a first line that no other text has, which draws nothing, so the kit
/// parses all of it.
///
/// No end of a text is over the limit when [`counts`] of all its ends is not.
/// That count takes the markers of a line from wherever they stand and lets
/// emphasis go on behind a heading, which an end that starts inside it does not
/// see. It leaves out the lines of a code block only when every end has that
/// block too: the kit starts at one of the blocks, so never inside, and no
/// fence before it stands where an end could take it for another one. Its other
/// numbers cannot be larger for an end than for the whole: a paragraph, an HTML
/// block or a value that the end starts in the middle of has less before it, not
/// more. The cut may let one `_` count that stood inside a word, for which one
/// is added.
pub fn parsed_whole(text: Cow<'_, str>) -> Cow<'_, str> {
    static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    if tail_bound(&text) <= MAX_DEPTH {
        return text;
    }
    // A link definition: no one can guess the next one and start a text with it.
    Cow::Owned(format!("[{:016x}]: #\n\n{text}", KEY.hash_one(&*text)))
}

/// A count that no end of `text` is deeper than.
fn tail_bound(text: &str) -> usize {
    let (plain, copied) = counts(text, true);
    plain + copied + 1
}

/// Counts on a thread of its own and waits only so long: the parser takes
/// seconds over some texts, and the views ask on the main thread. What is not
/// counted in time counts as deep.
struct InTime {
    wait: Duration,
    at_once: usize,
    running: AtomicUsize,
    /// The last text that took too long. A streamed reply that starts with it
    /// would take as long again, piece after piece.
    given_up: Mutex<String>,
}

/// One of the threads that may run, given back when dropped.
struct Slot(&'static AtomicUsize);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl InTime {
    const fn new(wait: Duration, at_once: usize) -> Self {
        Self {
            wait,
            at_once,
            running: AtomicUsize::new(0),
            given_up: Mutex::new(String::new()),
        }
    }

    fn given_up(&self) -> std::sync::MutexGuard<'_, String> {
        (self.given_up.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    fn is_deep(
        &'static self,
        text: &str,
        count: impl FnOnce(&str) -> usize + Send + 'static,
    ) -> bool {
        let slow = self.given_up();
        if !slow.is_empty() && text.starts_with(slow.as_str()) {
            return true;
        }
        drop(slow);
        let running = self.running.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(&self.running);
        if running >= self.at_once {
            return true;
        }
        let (answer, waited) = mpsc::sync_channel(1);
        let owned = text.to_owned();
        let spawned = thread::Builder::new().stack_size(STACK).spawn(move || {
            let depth = count(&owned);
            drop(slot);
            // Nobody listens any more when it took too long.
            let _ = answer.send(depth);
        });
        match spawned.map(|_| waited.recv_timeout(self.wait)) {
            Ok(Ok(depth)) => depth > MAX_DEPTH,
            Ok(Err(RecvTimeoutError::Timeout)) => {
                text.clone_into(&mut self.given_up());
                true
            }
            _ => true,
        }
    }
}

/// A count that is never below the depth, in one pass: the most block markers
/// of a line, the most emphasis of a stretch and the most tags of a stretch.
/// The second number is what copies of attribute values can add to it. That
/// one only calls for [`exact`], as [`MAX_BOUND`] is about the first. With
/// `ends` it is for every end of the text too: see [`parsed_whole`].
///
/// - A container that goes on takes two columns of space or a `>` on the line,
///   and a new one takes a marker.
/// - Emphasis, strong and strikethrough take two of `*`, `_` and `~` each, of
///   those that can open or close, and none crosses the end of its paragraph.
/// - Links do not nest, but for an address in one and in a formula in one,
///   which is read again: three.
/// - An element or a pair of tags takes a `<`, written as it is or as a
///   character reference. Every one counts, whatever follows it: the minifier
///   can drop what stands between a `<` and a name, and the two make a tag.
///   An HTML block ends at a blank line at the latest, but for those that start
///   with `<!`, `<?` or a raw text tag.
/// - The tree rules copy a formatting element into each block that follows,
///   once for each `<` at most, and the minifier writes a value without spaces
///   or quotes as it reads it: every tag in it, once for each copy.
fn counts(text: &str, ends: bool) -> (usize, usize) {
    let (mut blocks, mut emphasis, mut tags, mut copied) = (0, 0, 0, 0);
    // Of the stretch: the tags that may stand in such a value.
    let (mut value, mut carried) = (Value::None, 0);
    // Of the stretch: emphasis characters, tags, open brackets, and whether a
    // line that starts like a fence may be HTML or a definition's title.
    let (mut marks, mut angles, mut brackets, mut unsure) = (0, 0, 0_isize, false);
    // Something that goes on over blank lines and may hold such a line.
    let (mut html, mut math) = (false, Math::None);
    let mut fence: Option<Raw> = None;
    // A code block could not be followed: none is left out from there on. An end
    // drops the byte order mark it starts with, which is a letter in the whole
    // text: what follows can be HTML in one and words in the other.
    let mut lost = ends && text.contains('\u{feff}');
    // A lone carriage return ends a line too.
    let lines =
        (text.split('\n')).flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
    for line in lines {
        let blank = line.trim_start_matches([' ', '\t']).is_empty();
        match fence.as_ref().map(|open| open.goes_on(line)) {
            Some(Some(true)) => continue,
            Some(Some(false)) => {
                fence = None;
                continue;
            }
            Some(None) => (fence, lost) = (None, true),
            None => {}
        }
        if blank {
            (marks, brackets, unsure) = (0, 0, false);
            if !html {
                (angles, value, carried) = (0, Value::None, 0);
            }
            continue;
        }
        // A footnote's label can hold anything, and containers follow it.
        let footnote = line.as_bytes().windows(2).any(|pair| pair == b"[^");
        let (level, content) = leading(line, footnote);
        blocks = blocks.max(level);
        if ends {
            blocks = blocks.max(longest_run(line));
        }
        let sure = !(lost || html || unsure || brackets != 0);
        let opened = opening(line);
        // Behind at most three spaces it is a block wherever the line belongs:
        // its lines count for nothing.
        if let Some(found) = &opened
            && found.mark != b'$'
            && sure
            && math == Math::None
        {
            (fence, marks, value) = (opened, 0, Value::None);
            continue;
        }
        let fenced = |text: &str| text.starts_with("```") || text.starts_with("~~~");
        lost |= fenced(content)
            || ((footnote || ends) && (line.contains("```") || line.contains("~~~")));
        let heading = is_heading(line);
        // An end can start behind the `#`, and a block behind a footnote's label.
        let anywhere = footnote || (heading && ends);
        // A view may read math or not, so its lines count.
        math = match math {
            Math::None if content.starts_with("$$") || (anywhere && line.contains("$$")) => {
                match opened {
                    Some(found) if sure && !anywhere => Math::Open(found),
                    // A formula in a line of words ends with its paragraph.
                    None if !anywhere && content.trim_start_matches('$').contains('$') => {
                        Math::None
                    }
                    _ => Math::Lost,
                }
            }
            Math::Open(open) => match open.goes_on(line) {
                Some(true) => Math::Open(open),
                // Both readings go on alike only when nothing is left open.
                Some(false) if sure => Math::None,
                _ => Math::Lost,
            },
            math => math,
        };
        if heading || starts_item(line) || is_empty_quote(line) {
            marks = 0;
        }
        let bytes = line.as_bytes();
        for (at, &byte) in bytes.iter().enumerate() {
            let space = |at| matches!(bytes.get(at), None | Some(b' ' | b'\t'));
            let less = match byte {
                b'<' => tag(&bytes[at + 1..]),
                b'&' if is_less_than(&bytes[at + 1..]) => 2,
                _ => 0,
            };
            value = value.after(byte);
            if value != Value::None {
                carried += less;
            }
            angles += less;
            match byte {
                // With space on both sides it neither opens nor closes.
                b'*' | b'_' | b'~' if (at == 0 || space(at - 1)) && space(at + 1) => {}
                b'*' | b'~' => marks += 1,
                // Inside a word it neither opens nor closes.
                b'_' if !(at > 0
                    && bytes[at - 1].is_ascii_alphanumeric()
                    && bytes.get(at + 1).is_some_and(u8::is_ascii_alphanumeric)) =>
                {
                    marks += 1;
                }
                b'[' => brackets += 1,
                b']' => {
                    brackets -= 1;
                    unsure |= bytes.get(at + 1) == Some(&b':');
                }
                b'<' => {
                    // Among words it is no block of HTML, and a fence ends them.
                    unsure |= anywhere || at == line.len() - content.len();
                    html |= keeps_blank_lines(&bytes[at + 1..]);
                }
                _ => {}
            }
        }
        emphasis = emphasis.max(marks / 2 + 3);
        // The end of a line is a space.
        value = value.after(b'\n');
        tags = tags.max(angles);
        copied = copied.max(angles * carried);
        // An end that starts inside the line does not see the heading.
        if heading && !ends {
            marks = 0;
        }
    }
    (blocks + emphasis + tags, copied)
}

/// Where a byte may stand in an attribute value that the minifier would write as
/// it is: after a `=`, up to a space or a quote, which make it quote the value.
/// Spaces at its ends are trimmed first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    None,
    /// Behind the `=`, with what may stand before the value: spaces and the
    /// quote markers of the next line.
    Ahead,
    /// The same, behind its opening quote.
    Opened,
    Bare,
    Quoted,
}

impl Value {
    fn after(self, byte: u8) -> Self {
        match (self, byte) {
            (_, b'=') => Self::Ahead,
            (Self::Ahead, b'"' | b'\'') => Self::Opened,
            // Empty, or with a quote inside, which gets it quoted.
            (_, b'"' | b'\'') => Self::None,
            (Self::Ahead | Self::Opened, b'>') => self,
            (Self::Ahead | Self::Opened, _) if byte.is_ascii_whitespace() => self,
            (Self::Bare | Self::Quoted, _) if byte.is_ascii_whitespace() => Self::None,
            (Self::Bare, b'>') => Self::None,
            (Self::Ahead, _) => Self::Bare,
            (Self::Opened, _) => Self::Quoted,
            _ => self,
        }
    }
}

/// [`counts`] as one number.
#[cfg(test)]
fn bound(text: &str) -> usize {
    let (plain, copied) = counts(text, false);
    plain + copied
}

/// The length of the list marker `bytes` start with.
fn marker(bytes: &[u8]) -> Option<usize> {
    let ends = |at: usize| matches!(bytes.get(at), None | Some(b' ' | b'\t'));
    match bytes.first()? {
        b'-' | b'*' | b'+' => ends(1).then_some(1),
        b'0'..=b'9' => {
            let digits = (bytes.iter().take(10))
                .take_while(|b| b.is_ascii_digit())
                .count();
            (digits <= 9 && matches!(bytes.get(digits), Some(b'.' | b')')) && ends(digits + 1))
                .then_some(digits + 1)
        }
        _ => None,
    }
}

/// How many containers a line can be in, and the line without the spaces,
/// quote and list markers it starts with.
fn leading(line: &str, footnote: bool) -> (usize, &str) {
    let bytes = line.as_bytes();
    let (mut at, mut columns, mut quotes, mut items) = (0, 0, 0, 0);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4,
            b'>' => quotes += 1,
            _ => {
                let Some(length) = marker(&bytes[at..]) else {
                    break;
                };
                (at, items) = (at + length, items + 1);
                continue;
            }
        }
        at += 1;
    }
    if footnote {
        (columns, quotes, items) = (0, 0, line.matches("[^").count());
        for (ix, &byte) in bytes.iter().enumerate() {
            match byte {
                b' ' => columns += 1,
                b'\t' => columns += 4,
                b'>' => quotes += 1,
                _ => items += usize::from(marker(&bytes[ix..]).is_some()),
            }
        }
    }
    (columns / 2 + quotes + items, &line[at..])
}

/// The most containers that the spaces and markers from any place in `line` on
/// can stand for.
fn longest_run(line: &str) -> usize {
    let bytes = line.as_bytes();
    let (mut at, mut columns, mut quotes, mut items, mut most) = (0, 0, 0, 0, 0);
    while let Some(&byte) = bytes.get(at) {
        let mut length = 1;
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4,
            b'>' => quotes += 1,
            _ => match marker(&bytes[at..]) {
                Some(marker) => (items, length) = (items + 1, marker),
                None => (columns, quotes, items) = (0, 0, 0),
            },
        }
        at += length;
        most = most.max(columns / 2 + quotes + items);
    }
    most
}

/// `line` without up to three spaces: more make it code or a continuation.
fn unindented(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    (line.len() - rest.len() <= 3 && !rest.starts_with('\t')).then_some(rest)
}

/// The fence that a block of code, or of math, opened with.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Raw {
    mark: u8,
    length: usize,
    indent: usize,
}

/// Whether the lines are in a block of math.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Math {
    None,
    Open(Raw),
    /// It could not be followed.
    Lost,
}

/// The fence `line` opens a block with, wherever it belongs: after more than
/// three spaces it may be code or go on a paragraph.
fn opening(line: &str) -> Option<Raw> {
    let rest = unindented(line)?;
    let mark = *rest.as_bytes().first()?;
    let length = rest.bytes().take_while(|&b| b == mark).count();
    let opens = match mark {
        b'`' => length >= 3 && !rest[length..].contains('`'),
        b'$' => length >= 2 && !rest[length..].contains('$'),
        b'~' => length >= 3,
        _ => false,
    };
    opens.then_some(Raw {
        mark,
        length,
        indent: line.len() - rest.len(),
    })
}

impl Raw {
    /// Whether the block goes on behind `line`, when that is sure. Behind spaces
    /// it can be in a list item that starts at any of them, and ends with it at
    /// a line that has less.
    fn goes_on(&self, line: &str) -> Option<bool> {
        let rest = line.trim_start_matches(' ');
        let bare = rest.trim_matches([' ', '\t']);
        let indent = line.len() - rest.len();
        if bare.is_empty() {
            return Some(true);
        }
        // A tab goes to the fourth column at least.
        if indent < self.indent && !rest.starts_with('\t') {
            return None;
        }
        let closing = bare.len() >= self.length && bare.bytes().all(|b| b == self.mark);
        match unindented(line) {
            _ if !closing => Some(true),
            Some(_) => Some(false),
            None if self.indent == 0 => Some(true),
            // In a list item it may still be close enough.
            None => None,
        }
    }
}

/// An ATX heading ends the paragraph before it.
fn is_heading(line: &str) -> bool {
    unindented(line).is_some_and(|rest| {
        let after = rest.trim_start_matches('#');
        (1..=6).contains(&(rest.len() - after.len()))
            && (after.is_empty() || after.starts_with([' ', '\t']))
    })
}

/// So does a list item with text, when it is a bullet or numbered 1.
fn starts_item(line: &str) -> bool {
    unindented(line).is_some_and(|rest| {
        let number = rest.starts_with("1.") || rest.starts_with("1)");
        let bullet = rest.starts_with(['-', '*', '+']);
        (number || bullet)
            && (marker(rest.as_bytes()))
                .is_some_and(|length| !rest[length..].trim_matches([' ', '\t']).is_empty())
    })
}

/// And a quote marker with nothing behind it.
fn is_empty_quote(line: &str) -> bool {
    unindented(line).is_some_and(|rest| {
        rest.starts_with('>')
            && rest
                .trim_end_matches([' ', '\t'])
                .split("> ")
                .all(|p| p.is_empty() || p.bytes().all(|b| b == b'>'))
    })
}

/// What the tag that `rest`, which follows a `<`, may start counts.
fn tag(rest: &[u8]) -> usize {
    match rest {
        // `<table><td>` makes four elements, and a name written as a reference
        // may be one of these.
        [b't' | b'T' | b'&', ..] => 2,
        _ => 1,
    }
}

/// Whether the HTML block that `rest`, which follows a `<`, may start goes on
/// over blank lines.
fn keeps_blank_lines(rest: &[u8]) -> bool {
    matches!(rest, [b'!' | b'?', ..])
        || ["pre", "script", "style", "textarea"].iter().any(|name| {
            (rest.get(..name.len()))
                .is_some_and(|start| start.eq_ignore_ascii_case(name.as_bytes()))
        })
}

/// Whether `rest`, which follows a `&`, may stand for `<`. The minifier writes
/// some attribute values as they are read, so a tag written so becomes one.
fn is_less_than(rest: &[u8]) -> bool {
    let Some(number) = rest.strip_prefix(b"#") else {
        return [&b"lt"[..], b"LT", b"nvlt"]
            .iter()
            .any(|name| rest.starts_with(name));
    };
    let (number, code): (_, &[u8]) = match number.strip_prefix(b"x") {
        Some(hex) => (hex, b"3c"),
        None => match number.strip_prefix(b"X") {
            Some(hex) => (hex, b"3c"),
            None => (number, b"60"),
        },
    };
    let zeros = number.iter().take_while(|&&b| b == b'0').count();
    (number[zeros..].get(..2)).is_some_and(|digits| digits.eq_ignore_ascii_case(code))
}

/// The kit's parse options; `math` is off where it parses a formula nobody
/// claims again, as prose.
fn parse(source: &str, math: bool) -> Option<Node> {
    let mut options = ParseOptions::gfm();
    options.constructs.math_text = math;
    options.constructs.math_flow = math;
    // The parser panics on some texts; the kit then shows them as plain text.
    catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(source, &options).ok()
    }))
    .ok()
    .flatten()
}

/// How deep the kit's calls go over what it builds of `text`. Nothing here
/// recurses deeper than [`MAX_DEPTH`].
fn exact(text: &str) -> usize {
    let Some(root) = parse(text, true) else {
        return 0;
    };
    let mut deepest = 0;
    // Each node, the depth around it and whether it is among blocks.
    let mut nodes = vec![(root, 0, false)];
    while let Some((mut node, mut depth, flow)) = nodes.pop() {
        match &node {
            Node::Blockquote(_)
            | Node::ListItem(_)
            | Node::FootnoteDefinition(_)
            | Node::Emphasis(_)
            | Node::Strong(_)
            | Node::Delete(_)
            | Node::Link(_)
            | Node::LinkReference(_) => depth += 1,
            Node::Html(html) => {
                let elements = html_depth(&html.value);
                // Between words it is a single tag, which its pair counts.
                depth += if flow {
                    elements
                } else {
                    elements.saturating_sub(1)
                };
            }
            _ => {}
        }
        deepest = deepest.max(depth);
        let flow = matches!(
            node,
            Node::Root(_) | Node::Blockquote(_) | Node::ListItem(_) | Node::FootnoteDefinition(_)
        );
        // Taken out, so dropping the node does not recurse.
        if let Some(children) = node.children_mut() {
            let children = spliced(std::mem::take(children), text);
            let around = depth + if flow { 0 } else { pairs(&children) };
            nodes.extend(children.into_iter().map(|child| (child, around, flow)));
        }
    }
    deepest
}

/// `siblings` with each formula that the kit reads again as prose, when nothing
/// claims it, replaced by that prose: its tags pair with those outside it.
fn spliced(siblings: Vec<Node>, text: &str) -> Vec<Node> {
    let mut spliced = Vec::with_capacity(siblings.len());
    for node in siblings {
        match prose(&node, text) {
            Some(prose) => spliced.extend(prose),
            None => spliced.push(node),
        }
    }
    spliced
}

/// What the kit's `reparse_as_prose` makes of a formula between words.
fn prose(node: &Node, text: &str) -> Option<Vec<Node>> {
    let Node::InlineMath(math) = node else {
        return None;
    };
    let at = math.position.as_ref()?;
    let source = text.get(at.start.offset..at.end.offset)?;
    let may_hold_markup = (source.bytes()).any(|byte| b"<*_[`~\\!&".contains(&byte))
        || source.contains("://")
        || source.contains("www.");
    if !may_hold_markup {
        return None;
    }
    let Some(Node::Root(mut root)) = parse(source, false) else {
        return None;
    };
    let [Node::Paragraph(paragraph)] = root.children.as_mut_slice() else {
        return None;
    };
    let only_text = (paragraph.children.iter()).all(|child| matches!(child, Node::Text(_)));
    (!only_text).then(|| std::mem::take(&mut paragraph.children))
}

/// How many of the inline tags among `siblings` the kit can put inside one
/// another: it pairs each name on its own.
fn pairs(siblings: &[Node]) -> usize {
    // For each name: how deep the pairs are inside each open tag, and at most.
    let mut names: HashMap<String, (Vec<usize>, usize)> = HashMap::new();
    for node in siblings {
        let Node::Html(html) = node else {
            continue;
        };
        let Some(inner) = (html.value.trim().strip_prefix('<'))
            .and_then(|rest| rest.strip_suffix('>'))
            .filter(|inner| !inner.ends_with('/'))
        else {
            continue;
        };
        let (closing, rest) = match inner.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, inner),
        };
        let name: String = (rest.chars())
            .take_while(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if name.is_empty() {
            continue;
        }
        let (open, most) = names.entry(name).or_default();
        if !closing {
            open.push(0);
        } else if let Some(inside) = open.pop() {
            *most = (*most).max(inside + 1);
            if let Some(outer) = open.last_mut() {
                *outer = (*outer).max(inside + 1);
            }
        }
    }
    names.values().map(|(_, most)| most).sum()
}

/// How deep the elements of an HTML block are, as the kit reads it: before and
/// after its minifier, which can make the tree deeper.
fn html_depth(source: &str) -> usize {
    let first = elements(source.as_bytes());
    // The minifier recurses over the first tree, so it must not be deep.
    if first > MAX_DEPTH {
        return first;
    }
    let mut cleaned = Cursor::new(Vec::new());
    let mut minifier = html5minify::Minifier::new(&mut cleaned);
    minifier.omit_doctype(true);
    let again = match minifier.minify(&mut Cursor::new(source)) {
        Ok(()) => elements(&cleaned.into_inner()),
        Err(_) => 0,
    };
    first.max(again)
}

/// The deepest element of the document, but for the three it always has.
fn elements(source: &[u8]) -> usize {
    let parsed = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(source));
    let Ok(dom) = parsed else {
        return 0;
    };
    let mut deepest = 0;
    let mut nodes = vec![(dom.document.clone(), 0)];
    while let Some((node, mut depth)) = nodes.pop() {
        if let NodeData::Element { name, .. } = &node.data
            && !matches!(&*name.local, "html" | "head" | "body")
        {
            depth += 1;
        }
        deepest = deepest.max(depth);
        nodes.extend(
            node.children
                .borrow()
                .iter()
                .map(|child| (child.clone(), depth)),
        );
    }
    deepest
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each kind of nesting, `levels` deep.
    fn deep(levels: usize) -> Vec<(&'static str, String)> {
        let many = |part: &str| part.repeat(levels);
        let third = |part: &str| part.repeat(levels / 3);
        // Tags that pair across the dollar signs of a formula.
        let across = |open: &str, close: &str| {
            format!("a {open}{}x $ {}y${close}", many("<b>"), many("</b>"))
        };
        // The minifier drops what splits a name from its `<`.
        let split = |within: &str, by: &str| {
            format!("<div>\n<{within}><style>{}x", many(&format!("<{by}div>")))
        };
        let quoted =
            |before: &str, levels: usize| format!("{before}> ~~~\n{}x", "> ".repeat(levels));
        vec![
            ("quotes", many("> ") + "x"),
            ("bullets", many("- ") + "x"),
            ("numbers", many("1. ") + "x"),
            ("stars", many("*a ") + &many("a* ")),
            ("strong", many("**a ") + &many("a** ")),
            ("underscores", many("_a ") + &many("a_ ")),
            ("tildes", many("~~a ") + &many("a~~ ")),
            ("divs", many("<div>") + "x" + &many("</div>")),
            ("list tags", many("<ul><li>") + "x"),
            (
                "bold tags",
                "a ".to_owned() + &many("<b>") + "x" + &many("</b>"),
            ),
            (
                "quote tags",
                "a ".to_owned() + &many("<q>") + "x" + &many("</q>"),
            ),
            ("footnotes", many("[^a]: ") + "x"),
            (
                "quoted lists and stars",
                third("> - ") + &third("*a ") + &third("a* "),
            ),
            (
                "quoted divs",
                "> ".repeat(levels / 2) + &"<div>".repeat(levels / 2),
            ),
            (
                "stars across tags",
                third("*a ") + &third("<b>b ") + &third("_c ") + &third("c_ b</b> a* "),
            ),
            ("fence in a list", quoted("- ", levels)),
            ("fence in a numbered list", quoted("10. ", levels)),
            ("fence in a footnote", quoted("[^a]: ", levels)),
            ("fence behind a tab", quoted("\t", levels)),
            ("names with a colon", "<div>".to_owned() + &many("<br:x>")),
            (
                "closers with a colon",
                "<div>".to_owned() + &many("<div>a</div:x>"),
            ),
            (
                "hidden closers",
                "<div>".to_owned() + &many("<div>a<?x </div>"),
            ),
            (
                "declared closers",
                "<div>".to_owned() + &many("<div>a<!x </div>"),
            ),
            (
                "bogus closers",
                "<div>".to_owned() + &many("<div>a</ </div>"),
            ),
            ("cells in svg", "<div><svg>".to_owned() + &many("<td>")),
            (
                "tags with a hyphen",
                "a ".to_owned() + &many("<b-x>") + "x" + &many("</b-x>"),
            ),
            ("escaped labels", many("[^a\\]b]: ") + "x"),
            ("closers in a formula", across("", "")),
            ("closers in a formula in emphasis", across("*", "*")),
            ("closers in a formula struck out", across("~~", "~~")),
            ("closers in a formula in a link", across("[", "](u)")),
            (
                "closers in a formula after code",
                across("\n~~~\n~~~\n", ""),
            ),
            (
                "openers in a formula",
                "a $ ".to_owned() + &many("<b>") + "x$ " + &many("</b>"),
            ),
            ("names split by a closer", split("svg", "</x>")),
            ("names split by a comment", split("svg", "<!---->")),
            ("names split by an instruction", split("svg", "<?x>")),
            ("names split by a section", split("svg", "<![CDATA[]]>")),
            ("names split in math", split("math", "</x>")),
            // The minifier writes the value without quotes.
            (
                "tags in an attribute",
                format!("<div x={}>a</div>", many("&lt;div&gt;")),
            ),
            (
                "tags in an inline attribute",
                format!("a <a href=\"{}\">b</a>", many("&#x3c;b&#62;")),
            ),
        ]
    }

    #[test]
    fn deep_texts_become_one_code_block_on_a_small_stack() {
        let worker = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                // The smaller size is counted exactly, the larger by the bound.
                for levels in [200, 10_000] {
                    for (kind, text) in deep(levels) {
                        // For what it is, and not for want of time.
                        assert!(
                            bound(&text) > MAX_BOUND || exact(&text) > MAX_DEPTH,
                            "{kind}"
                        );
                        let shown = shallow(&text);
                        let Cow::Owned(shown) = shown else {
                            panic!("{kind} passed at {levels}");
                        };
                        assert_eq!(shown, format!("```\n{text}\n```"), "{kind}");
                        assert!(matches!(
                            parse(&shown, true).unwrap().children().map(Vec::as_slice),
                            Some([Node::Code(code)]) if code.value == text
                        ));
                    }
                }
                // Lists nested by indentation.
                let lists: String = (0..200).map(|i| "  ".repeat(i) + "- x\n").collect();
                assert!(is_deep(&lists));
            });
        worker.unwrap().join().unwrap();
    }

    #[test]
    fn a_second_byte_order_mark_is_a_letter() {
        let stars = "*a ".repeat(400) + &"a* ".repeat(400);
        for before in ["<div> ", "```\n", "    "] {
            for marks in 1..=3 {
                let text = "\u{feff}".repeat(marks) + before + &stars;
                // With one it is a block of HTML or code.
                assert_eq!(is_deep(&text), marks > 1, "{marks} {before:?}");
            }
        }
    }

    #[test]
    fn the_marks_a_text_starts_with_do_not_move_its_tabs() {
        let quotes = "> ".repeat(400);
        for before in ["\t```\n", "\t<div>\n", "\t<pre>\n", "\t$$\n"] {
            for marks in 0..=3 {
                let text = "\u{feff}".repeat(marks) + before + &quotes + "x";
                // Behind the tab all of these are code, and the quotes are not.
                let shown = parsed_whole(shallow(&text));
                assert!(exact(&shown) <= MAX_DEPTH, "{marks} {before:?}");
                assert_eq!(shown, parsed_whole(shallow(&text[3 * marks..])));
            }
        }
    }

    #[test]
    fn links_in_a_formula_in_a_link_are_counted() {
        let text = "[$[www.]()$]()";
        assert_eq!((bound(text), exact(text)), (3, 3));
    }

    #[test]
    fn a_long_tag_over_the_limit_is_not_looked_at() {
        let text = |value: usize| {
            format!(
                "<a x=\"{}\">x</a>\n{}",
                "y".repeat(value),
                "<br>".repeat(60)
            )
        };
        assert!(!is_deep(&text(100)));
        assert!(is_deep(&text(5_000)));
    }

    #[test]
    fn a_text_whose_end_could_be_deep_is_parsed_whole() {
        let stars = "*a ".repeat(400) + &"a* ".repeat(400);
        for text in [
            format!("    {}x", "> ".repeat(400)),
            format!("[a]: u\n\"x {stars}\"\n"),
            // An end that starts behind the four spaces has the fences swapped.
            format!("    ```\na\n\n```\n{}x\n```", "> ".repeat(400)),
            format!("a{}x", "- ".repeat(400)),
            format!("\u{feff}    {}x", "> ".repeat(400)),
            // From the mark on, the fence is inside the HTML block.
            format!("a\n\n\u{feff}<div>\n```\n\n{}x", "> ".repeat(400)),
            // From inside the heading on, both halves are one paragraph.
            format!("# {}\n{}", "*a ".repeat(60), "a* ".repeat(60)),
        ] {
            assert!(!is_deep(&text), "{text}");
            let marked = parsed_whole(shallow(&text));
            let rest = text.trim_start_matches('\u{feff}');
            assert!(marked.starts_with('[') && marked.ends_with(rest));
            // The same for the same text, and nothing in another one's start.
            assert_eq!(marked, parsed_whole(shallow(&text)));
            let longer = text.clone() + "!";
            assert!(!parsed_whole(Cow::Borrowed(&longer)).starts_with(&*marked));
            assert!(!is_deep(&marked));
        }
        let row = "  <li><a href=\"/a\">A</a></li>\n".repeat(200);
        let generic = "let x: Vec<Option<U>>;\n".repeat(200);
        let page = "First words.\n\n```html\n".to_owned() + &"<p>a</p>\n".repeat(200);
        for ordinary in [
            "- **a** `b`\n\n```rust\n    let x = a < b;\n```\n".repeat(200),
            page.clone(),
            page + "```\n\n~~~rust\n" + &"let x: Vec<Option<U>>;\n".repeat(200) + "~~~\n",
            "1. Install:\n\n   ```sh\n   npm i\n   ```\n\n2. Then add:\n\n```html\n<ul>\n"
                .to_owned()
                + &row
                + "</ul>\n```\n",
            "- Then add:\n\n  ```html\n".to_owned() + &row + "  ```\n",
            "Use `Vec<T>` or Vec<T> and *b*.\n```rust\n".to_owned() + &generic + "```\n",
            "$$\nx < y\n$$\n\n```rust\n".to_owned() + &generic + "```\n",
            "So $$x < y$$ holds:\n\n```rust\n".to_owned() + &generic + "```\n",
        ] {
            assert!(
                matches!(parsed_whole(Cow::Borrowed(&ordinary)), Cow::Borrowed(_)),
                "{}",
                &ordinary[..60]
            );
        }
    }

    #[test]
    fn tags_in_a_value_that_is_copied_are_counted() {
        let tags = "<li><dd>".repeat(8);
        let written = "&lt;li&gt;&lt;dd&gt;".repeat(6);
        for value in [
            format!("\"{tags}\""),
            format!("'{tags}'"),
            format!("\" {tags} \""),
            format!("\"\n{tags}\n\""),
            format!("\n\"{tags}\""),
            written,
        ] {
            for text in [
                format!("<p><a x={value}>{}", "<p>x".repeat(14)),
                format!(
                    "> <p><a x={}>{}",
                    value.replace('\n', "\n> "),
                    "<p>x".repeat(14)
                ),
            ] {
                let (plain, _) = counts(&text, false);
                let (bound, exact) = (bound(&text), exact(&text));
                assert!(
                    plain <= MAX_DEPTH && exact > MAX_DEPTH,
                    "{plain} {exact}: {text}"
                );
                assert!(bound >= exact && is_deep(&text), "{bound} {exact}: {text}");
            }
        }
    }

    #[test]
    fn a_count_that_takes_too_long_is_deep() {
        static SLOW: InTime = InTime::new(Duration::from_millis(100), 2);
        let slow = |_: &str| {
            thread::sleep(Duration::from_secs(60));
            0
        };
        let started = std::time::Instant::now();
        assert!(SLOW.is_deep("a reply", slow));
        assert!(started.elapsed() < Duration::from_secs(1));
        // The next piece of it is not counted, which would say it is shallow.
        assert!(SLOW.is_deep("a reply, going on", |_| 0));
        assert!(!SLOW.is_deep("another", |_| 0));
        // Two threads at most: with both of them held, no third one is started.
        assert!(SLOW.is_deep("a second slow one", slow));
        assert!(SLOW.is_deep("short", |_| 0));
    }

    #[test]
    fn a_long_changelog_with_a_table_stays_as_it_is() {
        let entry = "## [1.2.3]\n\n- **fix:** `a_b` in [the docs](https://a.example/x_y)\n\n";
        let row = "| **name** | `value`<br> | [link](https://a.example) |\n";
        let text = "<!-- generated -->\n\n".to_owned()
            + &entry.repeat(84_000 / entry.len())
            + "| a | b | c |\n|---|---|---|\n"
            + &row.repeat(150);
        assert!(text.len() > 90_000);
        assert!((MAX_DEPTH..MAX_BOUND).contains(&bound(&text)));
        assert!(matches!(shallow(&text), Cow::Borrowed(_)));
    }

    #[test]
    fn the_fence_is_longer_than_any_run_inside() {
        let text = format!("a `````\n{}", "> ".repeat(100));
        assert_eq!(shallow(&text), format!("``````\n{text}\n``````"));
    }

    #[test]
    fn only_a_sure_code_block_is_left_out_of_the_bound() {
        let deep = "> ".repeat(100) + "x";
        for before in [
            "    ```",
            "text\n    ```",
            "<!--\n\n```\n-->",
            "<div>\n```\n",
            "$$\n```\n$$",
            "[a]: u \"\n```\n\"",
            "[a\n```\n]: u",
            "- a\n  ```\n",
            "> ```\n",
            " ```\n      ```\n```",
            "- a\n  ```\n     ```\n",
            "- ```\n",
            "1. a\n    ```\n",
            "a\n<div>\n```\n",
            "- <div>\n  ```\n",
            "$$\n[a\n$$\n```\n",
            "$$\n]\n$$\n[a\n```\n]: u",
            "- $$\n```\n$$",
            "  $$\nb\n  $$\n```\n$$",
            "$$$\n$$\n```\n$$$",
            "  ```\nb\n  ```",
            "```a`b",
        ] {
            let text = format!("{before}\n{deep}");
            assert!(bound(&text) > 100, "{before:?}");
        }
        assert!(bound(&format!("```\n{deep}\n```")) < MAX_DEPTH);
        // These are code too, which the exact count sees.
        for text in [
            format!("- a\n\n  ```sh\n  {deep}\n  ```"),
            format!("> ~~~\n> {deep}\n> ~~~"),
        ] {
            assert!(!is_deep(&text), "{text}");
        }
    }

    #[test]
    fn ordinary_texts_stay_as_they_are() {
        let readme = include_str!("../../../README.md");
        let changelog = include_str!("../../../CHANGELOG.md");
        let nested: String = (0..8).map(|i| "  ".repeat(i) + "- **a** _b_\n").collect();
        let pointers = "Take *ptr and _name, then 2 * 3 and Vec<T> or a_b_c. ".repeat(300);
        let table = "| a | **b** |\n|---|---|\n".to_owned()
            + &"| `x` | **y** [z](https://a.example/b_c) |\n".repeat(100);
        let details = "<details>\n<summary>A</summary>\n<details>\n<summary>B</summary>\n\
                       <ul>\n<li>a\n<li>b\n</ul>\n</details>\n</details>\n";
        let mut texts = vec![
            readme.to_owned(),
            changelog.to_owned(),
            nested,
            pointers,
            table,
            details.to_owned(),
        ];
        for line in [
            "- **see [the docs](https://a.example/x)** and **`use`** it\n",
            "- **a -> b** x\n",
            "- **see https://e.co/a** x\n",
            "- **costs $5** x\n",
            "- **`$HOME`** x\n",
            "- **1) a** x\n",
            "- **wrapped\n  bold** text\n",
            "- <a href=\"https://e.co\">x</a> y\n",
            "- a\n  - **b**\n    - **c**\n      - **d**\n",
            "- <kbd>a</kbd> + <kbd>b</kbd>\n",
        ] {
            texts.push(line.repeat(200));
        }
        texts.push((1..=200).map(|n| format!("{}. **a** b\n", n + 1)).collect());
        texts.push(
            "| a | b |\n|---|---|\n".to_owned()
                + &"| **c** | <a href=\"https://e.co\">d</a> |\n".repeat(200),
        );
        texts.push(format!(
            "<table>\n<tr>{}</tr>\n</table>",
            "<td><a href=\"u\"><img src=\"s\"></a></td>".repeat(60)
        ));
        texts.push(format!("<svg>\n{}</svg>", "<path d=\"M0\"/>\n".repeat(100)));
        for text in &texts {
            assert!(
                matches!(shallow(text), Cow::Borrowed(_)),
                "{}",
                &text[..text.len().min(200)]
            );
        }
    }

    #[test]
    fn the_bound_is_never_below_the_exact_depth() {
        #[rustfmt::skip]
        const PARTS: &[&str] = &[
            "> ", "- ", "1. ", "*a ", "a* ", "**a ", "a** ", "_a ", "a_ ", "~~a ", "a~~ ", "*", "_",
            "**", "~", "a", " ", " ", "\n", "  ", "`", "[", "]", "(u)", ".", "\\", "é", "\u{301}",
            "。", "<b>", "</b>", "\n\n", "```", "$", "(", ")", "@", "www.", "://", "|", "<a x=\"",
            "\">", "![", "~~~", "<div>", "</div>", "<br:x>", "<svg>", "<td>", "<?", "<!--", "-->",
            "$$", "[^a]: ", "# ", "\t", "\r", "&lt;", "&#62;", "<li>", "<dd>", "</p>", "<table>",
            "href=", "\"", "'", ">", "<", "</x>", "<style>", "<math>", "</b>", "$ ", " $", "=",
            "<p>", "<a x='", "&#32;", "\n```\n", "\n~~~\n", "\n    ", "\n\n    ", "\n  ```\n",
            "\n   ```\n", "\n1. a\n", "\n- a\n", "\n$$\n", "\n  $$\n", "\n      ```\n", "\n[a]: ",
            "\n<div>\n", "\n# ", "\u{feff}", "\n\n\u{feff}<div>\n", "\n\n\u{feff}$$",
        ];
        const PAIRS: &[(&str, &str)] = &[
            ("*a ", " a*"),
            ("**a ", " a**"),
            ("_a ", " a_"),
            ("~~a ", " a~~"),
            ("***a ", " a***"),
            ("*a [b](u) ", " [b](u) a*"),
            ("$*a ", " a*$"),
            ("<b>", "</b>"),
            ("<li><dd>", "</dd>"),
            ("[", "](u)"),
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let mut over = 0;
        for round in 0..2_000 {
            // A few of the parts at a time, so they pile up.
            let few: Vec<&str> = (0..2 + next(6)).map(|_| PARTS[next(PARTS.len())]).collect();
            let pairs: Vec<_> = (0..1 + next(3)).map(|_| PAIRS[next(PAIRS.len())]).collect();
            let noise = 2 + next(60);
            let mut text = String::new();
            let mut closers = Vec::new();
            for _ in 0..next(150) {
                // Every other text is mostly pairs inside one another.
                if round % 2 == 0 && next(noise) > 0 {
                    let (open, close) = pairs[next(pairs.len())];
                    text += open;
                    closers.push(close);
                } else {
                    text += few[next(few.len())];
                }
            }
            text += "a";
            for close in closers.iter().rev() {
                if next(noise * 2) == 0 {
                    text += few[next(few.len())];
                }
                text += close;
            }
            // [`shallow`] drops the marks a text starts with.
            text.drain(..text.len() - text.trim_start_matches('\u{feff}').len());
            let (bound, exact) = (bound(&text), exact(&text));
            assert!(bound >= exact, "{bound} < {exact}: {text:?}");
            // In pieces, as a reply comes in: the kit parses it from one of the
            // blocks it had, and that is never deeper than the count.
            let (mut start, mut end) = (0, 0);
            while end < text.len() {
                end = text.ceil_char_boundary((end + 1 + next(text.len())).min(text.len()));
                let (whole, tail) = (tail_bound(&text[..end]), &text[start..end]);
                let exact = super::exact(tail);
                assert!(
                    whole >= exact,
                    "{whole} < {exact}: {start} {:?}",
                    &text[..end]
                );
                let Some(Node::Root(root)) = parse(tail, true) else {
                    break;
                };
                if !root.children.is_empty() {
                    let block = &root.children[next(root.children.len())];
                    start += block.position().unwrap().start.offset;
                }
            }
            over += usize::from(exact > MAX_DEPTH);
        }
        assert!(over > 20, "only {over} texts were deep");
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "times the release build")]
    fn the_bound_of_a_megabyte_takes_under_ten_milliseconds() {
        let changelog = include_str!("../../../CHANGELOG.md");
        let text = changelog.repeat(1_000_000 / changelog.len() + 1);
        for text in [
            &text,
            &"*a ".repeat(350_000),
            &"- **a** `b` <c>\n".repeat(65_000),
            &"<".repeat(1_000_000),
            &"\n".repeat(1_000_000),
        ] {
            // The best of a few: a busy machine makes single runs slower.
            let took = (0..5)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let _ = std::hint::black_box(bound(std::hint::black_box(text)));
                    started.elapsed()
                })
                .min()
                .unwrap();
            println!("{} bytes in {took:?}", text.len());
            assert!(took < std::time::Duration::from_millis(10), "{took:?}");
        }
    }
}
