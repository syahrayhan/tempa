//! Finds the LaTeX in Markdown and hides it from the Markdown parser.
//!
//! The delimiters and what stays text follow T3 Code (`remark-math` with its
//! patched tokenizer): `$…$`, `$$…$$`, `\(…\)`, `\[…\]` and fenced `math`
//! outside code. Each formula becomes a marked `$…$` of hex digits, which no
//! Markdown rule can take apart, and every other dollar sign is written as an
//! entity.
//!
//! What is code, HTML or an image is not guessed: the parser the Markdown views
//! use says it, and those bytes are left alone.
//!
//! The text comes from an agent. Every loop moves forward and every search for
//! an end is paid for from one budget, so the work here is linear in the text.
//! The parser's is not, so text that would make it slow is left alone too.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use markdown::mdast::Node;

/// Longer formulas stay text.
pub const MAX_FORMULA: usize = 2_000;
/// Longer texts are left alone.
const MAX_SOURCE: usize = 256 * 1024;
/// How deep link labels are looked into.
const MAX_NESTING: u8 = 2;
/// The most lines and punctuation, and the most quote and list markers, that
/// the parser is given; and the deepest nesting of those on a line.
// shortcut: a very long document keeps its formulas as TeX; raise these, or
// find them off the UI thread, if someone needs math in one.
const MAX_MARKS: usize = 12_000;
const MAX_CONTAINERS: usize = 4_000;
const MAX_DEPTH: usize = 16;
/// A dollar sign that is text. Not `\\$`: inside a span the views take for
/// math, which has no escapes, that still closes it.
const DOLLAR: &str = "&#36;";
/// Longer link targets are not compared with their labels.
const MAX_TARGET: usize = 2_048;
/// Starts the text of a hidden formula. A private-use character.
const MARK: char = '\u{e000}';

/// A formula as it was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formula {
    /// With its delimiters; this is what copying gives.
    pub source: String,
    pub tex: String,
    /// Set in display style.
    pub display: bool,
}

impl Formula {
    fn new(source: String) -> Self {
        let fence = source.starts_with("```") || source.starts_with("~~~");
        let (tex, display) = if fence {
            let body = source.split_once('\n').map_or("", |(_, rest)| rest);
            (body.rsplit_once('\n').map_or("", |(body, _)| body), true)
        } else {
            let width = if source.starts_with("$$") || source.starts_with('\\') {
                2
            } else {
                1
            };
            let end = source.len().saturating_sub(width).max(width);
            (source.get(width..end).unwrap_or_default(), {
                source.starts_with("$$") || source.starts_with("\\[")
            })
        };
        Self {
            tex: tex.trim().to_owned(),
            display,
            source,
        }
    }
}

/// The formula behind the content of a math node that [`hide`] wrote.
pub fn formula(value: &str) -> Option<Formula> {
    let hex = value.trim().strip_prefix(MARK)?.as_bytes();
    if hex.len() % 2 != 0 || hex.len() > 4 * MAX_FORMULA {
        return None;
    }
    let digit = |b: u8| (b as char).to_digit(16);
    let bytes = hex
        .chunks(2)
        .map(|pair| Some((digit(pair[0])? * 16 + digit(pair[1])?) as u8))
        .collect::<Option<Vec<_>>>()?;
    let found = String::from_utf8(bytes).ok().map(Formula::new)?;
    (!found.tex.is_empty()).then_some(found)
}

fn token(source: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(MARK);
    for byte in source.bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Whether the text can have a formula at all.
fn may_contain_math(text: &str) -> bool {
    // Back from the word, so a long run of backticks is not read over and over.
    let math_fence = || {
        text.match_indices("math").any(|(at, _)| {
            let before = text[..at].trim_end_matches([' ', '\t']);
            before.ends_with("```") || before.ends_with("~~~")
        })
    };
    text.contains('$') || text.contains("\\(") || text.contains("\\[") || math_fence()
}

/// `source` with its formulas hidden. Unchanged when it has none, when it is
/// too long or too tangled to look through, or when it would nest too deeply
/// without them.
pub fn hide(source: &str) -> Cow<'_, str> {
    // The tree of a deep text takes one call per level to drop.
    if may_contain_math(source) && crate::markdown_depth::is_deep(source) {
        return Cow::Borrowed(source);
    }
    hide_shallow(source)
}

/// [`hide`] for a text that [`shallow`](crate::markdown_depth::shallow) has
/// just let through, which is not to be counted a second time.
pub fn hide_shallow(source: &str) -> Cow<'_, str> {
    let Some(edits) = edits(source) else {
        return Cow::Borrowed(source);
    };
    let mut out = String::with_capacity(source.len());
    let mut done = 0;
    for (range, with) in edits {
        out.push_str(&source[done..range.start]);
        out.push_str(&with);
        done = range.end;
    }
    out.push_str(&source[done..]);
    // Without a formula and the fence in it, what was code may nest.
    if crate::markdown_depth::is_deep(&out) {
        return Cow::Borrowed(source);
    }
    Cow::Owned(out)
}

/// What [`hide`] replaces, in order.
fn edits(source: &str) -> Option<Vec<(Range<usize>, String)>> {
    if source.len() > MAX_SOURCE || !may_contain_math(source) || tangled(source) {
        return None;
    }
    let newlines: Vec<usize> = source.match_indices('\n').map(|(at, _)| at).collect();
    // The parser is asked about a copy without dollar signs, which change how
    // it reads some lines; the views see none of those left.
    let mut masked = source.replace('$', "x").into_bytes();
    let mut scan = Scan::new(source, str::from_utf8(&masked).ok()?, &newlines)?;
    scan.blocks();
    // To the views a display block is a block of its own: it ends what is
    // before it, and code or HTML that seems to start inside it does not. Ask
    // again with that in the copy, which can show a further block.
    for _ in 0..2 {
        if scan.displayed.is_empty() {
            break;
        }
        for range in &scan.displayed {
            close_block(&mut masked, source, range.clone());
        }
        let found = scan.displayed.len();
        scan = Scan::new(source, str::from_utf8(&masked).ok()?, &newlines)?;
        scan.blocks();
        if scan.displayed.len() == found {
            break;
        }
    }
    (scan.budget > 0 && !scan.edits.is_empty()).then_some(scan.edits)
}

/// Turns each line of the display block at `range` into an empty heading, after
/// the quotes and indentation it shares with the first one.
fn close_block(copy: &mut [u8], source: &str, range: Range<usize>) {
    let column = range.start - source[..range.start].rfind('\n').map_or(0, |n| n + 1);
    let (mut kept, mut heading) = (0, true);
    for byte in &mut copy[range] {
        match *byte {
            b'\n' | b'\r' => (kept, heading) = (column, true),
            b' ' | b'\t' | b'>' if kept > 0 => kept -= 1,
            _ => {
                kept = 0;
                *byte = if std::mem::take(&mut heading) {
                    b'#'
                } else {
                    b' '
                };
            }
        }
    }
}

/// Whether the parser could take long over the text: it is slower than linear
/// in the number of blocks and markers, and much slower in their nesting.
fn tangled(source: &str) -> bool {
    let (mut marks, mut containers) = (0usize, 0usize);
    for line in source.split('\n') {
        let prefix = prefix_len(line);
        let depth = line.as_bytes()[..prefix]
            .iter()
            .filter(|b| matches!(b, b'>' | b'-' | b'*' | b'+' | b'.' | b')'))
            .count();
        if depth > MAX_DEPTH || (depth > 0 && prefix > 4 * MAX_DEPTH) {
            return true;
        }
        containers += depth;
        marks += 1
            + (line.bytes())
                .filter(|b| b"[]*_<`|~!&#\\".contains(b))
                .count();
    }
    marks > MAX_MARKS || containers > MAX_CONTAINERS
}

/// What the parser says is not prose.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Code or a link definition: no formula reaches into it.
    Literal,
    /// An image. Its alternative text is left alone but for its dollar signs.
    Image,
    /// A fenced block of math.
    MathFence,
    /// A formula may hold what looks like a tag.
    Html,
}

struct Protected {
    range: Range<usize>,
    kind: Kind,
}

type Definitions = HashMap<String, Rc<str>>;

/// The parts of `source` that are not prose, in order, and its link reference
/// definitions. Nothing when the parser fails, which it does by panicking too.
fn parse(source: &str) -> Option<(Vec<Protected>, Definitions)> {
    let mut options = markdown::ParseOptions::gfm();
    // The views read math, but what is math is found here.
    options.constructs.math_text = false;
    options.constructs.math_flow = false;
    let body = source.strip_prefix('\u{feff}').unwrap_or(source);
    let shift = source.len() - body.len();
    let tree = catch_unwind(AssertUnwindSafe(|| markdown::to_mdast(body, &options).ok()))
        .ok()
        .flatten()?;
    let mut protected = Vec::new();
    let mut definitions = Definitions::new();
    let mut nodes = vec![&tree];
    while let Some(node) = nodes.pop() {
        let kind = match node {
            Node::Code(code) if code.lang.as_deref() == Some("math") => Kind::MathFence,
            Node::Code(_) | Node::InlineCode(_) => Kind::Literal,
            Node::Image(_) | Node::ImageReference(_) => Kind::Image,
            Node::Definition(definition) => {
                definitions
                    .entry(definition.identifier.clone())
                    .or_insert_with(|| definition.url.as_str().into());
                Kind::Literal
            }
            Node::Html(_) => Kind::Html,
            _ => {
                // Backwards, so the first definition of a name is met first.
                nodes.extend(node.children().into_iter().flatten().rev());
                continue;
            }
        };
        if let Some(position) = node.position() {
            let range = position.start.offset + shift..position.end.offset + shift;
            protected.push(Protected { range, kind });
        }
    }
    protected.sort_by_key(|p| p.range.start);
    Some((protected, definitions))
}

/// Where the block markers of a line end: quotes, list bullets and indentation.
fn prefix_len(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut at = 0;
    loop {
        match bytes.get(at) {
            Some(b' ' | b'\t' | b'>') => at += 1,
            Some(b'-' | b'*' | b'+') if bytes.get(at + 1) == Some(&b' ') => at += 2,
            Some(b'0'..=b'9') => {
                let digits = bytes[at..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                match (bytes.get(at + digits), bytes.get(at + digits + 1)) {
                    (Some(b'.' | b')'), Some(b' ')) if digits <= 9 => at += digits + 2,
                    _ => return at,
                }
            }
            _ => return at,
        }
    }
}

/// The prefix of the lines that follow one starting with `prefix`: the same
/// quotes, with spaces for the list bullet.
fn continuation(prefix: &str) -> String {
    (prefix.chars())
        .map(|c| if matches!(c, '>' | '\t') { c } else { ' ' })
        .collect()
}

/// `line` without the markers of the block it continues.
fn unprefixed<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = line;
    for _ in prefix.matches('>') {
        rest = rest.trim_start_matches([' ', '\t']).strip_prefix('>')?;
        rest = rest.strip_prefix(' ').unwrap_or(rest);
    }
    let indent = prefix.len() - prefix.rfind('>').map_or(0, |at| at + 1);
    let spaces = rest.len() - rest.trim_start_matches(' ').len();
    Some(&rest[spaces.min(indent)..])
}

/// The fence that `content` opens: its character and length.
fn fence(content: &str) -> Option<(u8, usize)> {
    let mark = *content.as_bytes().first()?;
    let length = content.bytes().take_while(|&b| b == mark).count();
    let opens = matches!(mark, b'`' | b'~') && length >= 3;
    opens.then_some((mark, length))
}

struct Scan<'a> {
    text: &'a str,
    bytes: &'a [u8],
    /// Where the lines end.
    newlines: &'a [usize],
    /// Bytes that searches may still look at.
    budget: usize,
    protected: Vec<Protected>,
    definitions: Definitions,
    /// The line last asked about: where it starts, its markers and whether it
    /// is quoted.
    head: (usize, usize, bool),
    /// Where the display blocks are that are not fenced.
    displayed: Vec<Range<usize>>,
    /// In order, without overlap.
    edits: Vec<(Range<usize>, String)>,
}

impl<'a> Scan<'a> {
    /// `parsed` is what the parser is asked about: `text`, or a masked copy.
    fn new(text: &'a str, parsed: &str, newlines: &'a [usize]) -> Option<Self> {
        let (protected, definitions) = parse(parsed)?;
        Some(Self {
            text,
            bytes: text.as_bytes(),
            newlines,
            budget: 64 * 1024 + 32 * text.len(),
            protected,
            definitions,
            head: (usize::MAX, 0, false),
            displayed: Vec::new(),
            edits: Vec::new(),
        })
    }

    fn pay(&mut self) -> bool {
        self.budget = self.budget.saturating_sub(1);
        self.budget > 0
    }

    fn line_end(&self, at: usize) -> usize {
        let next = self.newlines.partition_point(|&n| n < at);
        self.newlines.get(next).copied().unwrap_or(self.text.len())
    }

    fn line_start(&self, at: usize) -> usize {
        let next = self.newlines.partition_point(|&n| n < at);
        next.checked_sub(1).map_or(0, |ix| self.newlines[ix] + 1)
    }

    /// The first protected part that ends after `at`.
    fn after(&self, at: usize) -> usize {
        self.protected.partition_point(|p| p.range.end <= at)
    }

    /// The protected part that `at` is in.
    fn protected_at(&self, at: usize) -> Option<&Protected> {
        let found = self.protected.get(self.after(at));
        found.filter(|p| p.range.start <= at)
    }

    /// Whether a formula at `range` would take over code, an image or a part
    /// of some HTML.
    fn blocked(&self, range: &Range<usize>) -> bool {
        // Without its backtick, a line of three would open a code block.
        let line = self.line_start(range.start);
        let fence_like = self.bytes[line..range.start]
            .iter()
            .find(|b| !b" \t>".contains(b))
            .is_some_and(|&b| b == b'`')
            && self.text[range.clone()].contains('`');
        fence_like
            || (self.protected[self.after(range.start)..].iter())
                .take_while(|p| p.range.start < range.end)
                .any(|p| {
                    p.kind != Kind::Html || p.range.start < range.start || p.range.end > range.end
                })
    }

    /// Writes the dollar sign at `at` as text.
    fn escape(&mut self, at: usize) {
        // On a line that starts with `$$` inside code, the other dollar signs
        // are what keeps the views from reading a math block there.
        let line = self.line_start(at);
        let start = line + prefix_len(&self.text[line..at]);
        if self.bytes[start..].starts_with(b"$$") && self.protected_at(start).is_some() {
            self.edits.push((at..at, "\\".into()));
        } else {
            self.edits.push((at..at + 1, DOLLAR.into()));
        }
    }

    /// Splits the text into what stays as it is, display blocks, and runs of
    /// prose whose inline formulas may cross lines.
    fn blocks(&mut self) {
        let mut at = 0;
        // Where the prose that is not looked through yet starts.
        let mut prose: Option<usize> = None;
        while at < self.text.len() && self.budget > 0 {
            let end = self.line_end(at);
            let line = &self.text[at..end];
            let prefix = prefix_len(line);
            let content = line[prefix..].trim_end();
            let item = line[..prefix].contains(['-', '*', '+', '.', ')']);
            let mut next = end + 1;

            let protected = self
                .protected_at(at + prefix)
                .map(|p| (p.kind, p.range.clone()));
            let math_fence = matches!(&protected, Some((Kind::MathFence, range))
                if range.start <= at + prefix && range.start >= at);
            if content.is_empty() {
                self.prose(prose.take(), at);
            } else if math_fence && let Some((_, range)) = protected.clone() {
                self.prose(prose.take(), at);
                next = self.math_fence(at, prefix, range.end) + 1;
            } else if protected
                .as_ref()
                .is_some_and(|(_, range)| range.end >= at + prefix + content.len())
            {
                // A line of code, HTML or a definition.
                self.prose(prose.take(), at);
            } else if protected.is_none()
                && let Some((after, range, source)) = self.display_block(at, prefix)
            {
                // First what comes before, so the edits stay in order.
                self.prose(prose.take(), at);
                self.displayed.push(range.clone());
                self.block(range, &line[..prefix], &source);
                next = after;
            } else {
                let heading = content.starts_with('#');
                let row = content.starts_with('|');
                if item || heading || row {
                    self.prose(prose.take(), at);
                }
                prose.get_or_insert(at);
                if heading || row {
                    self.prose(prose.take(), end);
                }
            }
            at = next;
        }
        self.prose(prose, self.text.len());
    }

    fn prose(&mut self, from: Option<usize>, to: usize) {
        if let Some(from) = from
            && from < to
        {
            self.inline(from..to, 0);
        }
    }

    /// Hides the math fence that starts at `at` and ends at `end`, when it is
    /// closed. Returns the end of its last line.
    fn math_fence(&mut self, at: usize, prefix: usize, end: usize) -> usize {
        let last = self.line_end(end.saturating_sub(1).max(at));
        let mut lines = self.text[at..last].split('\n');
        let opening = lines.next().unwrap_or_default();
        let head = &opening[..prefix];
        let mut body = opening[prefix..].trim_end().to_owned();
        let Some((mark, length)) = fence(&body) else {
            return last;
        };
        let mut closed = false;
        for line in lines {
            let Some(rest) = unprefixed(line, head) else {
                return last;
            };
            let rest = rest.trim_end();
            let closing = rest.trim_start_matches(' ');
            body.push('\n');
            body.push_str(rest);
            closed = closing.len() >= length
                && rest.len() - closing.len() <= 3
                && closing.bytes().all(|b| b == mark);
        }
        if closed && body.len() <= MAX_FORMULA && !Formula::new(body.clone()).tex.is_empty() {
            self.block(at + prefix..last, head, &body);
        }
        last
    }

    /// The display formula on lines of its own that starts at `at`: where the
    /// text goes on, what to replace and the formula.
    fn display_block(&mut self, at: usize, prefix: usize) -> Option<(usize, Range<usize>, String)> {
        let open_end = self.line_end(at);
        let first = &self.text[at + prefix..open_end];
        let (close, alone) = if first.starts_with("$$") {
            ("$$", false)
        } else if first.trim_end() == "\\[" {
            ("\\]", true)
        } else {
            return None;
        };
        let head = &self.text[at..at + prefix];
        let mut body = String::new();
        let mut line = at;
        while line < self.text.len() && body.len() <= MAX_FORMULA {
            let end = self.line_end(line);
            let rest = if line == at {
                first
            } else {
                unprefixed(&self.text[line..end], head)?
            };
            let rest = rest.trim_end();
            let from = if line == at { 2 } else { 0 };
            if line > at {
                body.push('\n');
            }
            body.push_str(rest);
            let closes = if alone {
                line > at && rest.trim_start() == close
            } else if let Some(found) = find_dollars(rest, from) {
                // Text after the second `$$`: not a block.
                if found + 2 != rest.len() {
                    return None;
                }
                true
            } else {
                false
            };
            if closes {
                if body.len() > MAX_FORMULA || Formula::new(body.clone()).tex.is_empty() {
                    return None;
                }
                return Some((end + 1, at + prefix..end, body));
            }
            self.budget = self.budget.saturating_sub(end - line);
            if self.budget == 0 {
                return None;
            }
            line = end + 1;
        }
        None
    }

    /// Replaces `range` with a math block of its own.
    fn block(&mut self, range: Range<usize>, head: &str, source: &str) {
        let next = continuation(head);
        let with = format!("$$\n{next}{}\n{next}$$", token(source));
        self.edits.push((range, with));
    }

    /// Looks for formulas in prose.
    fn inline(&mut self, range: Range<usize>, nesting: u8) {
        let mut at = range.start;
        while at < range.end && self.pay() {
            if let Some(protected) = self.protected_at(at) {
                let (kind, part) = (protected.kind, protected.range.clone());
                if kind == Kind::Image && part.start == at {
                    self.escape_alt(part.clone());
                }
                at = part.end;
                continue;
            }
            let next = self.bytes.get(at + 1).copied();
            match self.bytes[at] {
                b'\\' if matches!(next, Some(b'(' | b'[')) => match self
                    .tex_end(at, range.end)
                    .filter(|&end| !self.blocked(&(at..end)))
                {
                    Some(end) if self.formula(at..end) => at = end,
                    _ => at += 2,
                },
                b'\\' => at += 2,
                // A code span was jumped over; these backticks are text.
                b'`' => at += self.run(at, b'`'),
                b'<' => at = self.angle(at, range.end),
                b'h' | b'w' if self.is_url(at) => {
                    at += self.text[at..range.end]
                        .find(|c: char| c.is_whitespace() || c == '<')
                        .unwrap_or(range.end - at);
                }
                b'[' if nesting < MAX_NESTING => match self.link(at, range.end) {
                    Some(link) => {
                        if self.literal_label(&link) {
                            self.escape_all(link.label.clone());
                        } else {
                            self.inline(link.label.clone(), nesting + 1);
                        }
                        at = link.end;
                    }
                    None => at += 1,
                },
                b'$' => match self
                    .dollar_end(at, range.end)
                    .filter(|&end| !self.blocked(&(at..end)))
                {
                    Some(end) if self.formula(at..end) => at = end,
                    _ => {
                        let run = self.run(at, b'$');
                        self.escape_all(at..at + run);
                        at += run;
                    }
                },
                _ => at += 1,
            }
        }
    }

    fn run(&self, at: usize, byte: u8) -> usize {
        self.bytes[at..].iter().take_while(|&&b| b == byte).count()
    }

    /// The views pair a dollar sign in alternative text with one after the
    /// image, which would take the image apart.
    fn escape_alt(&mut self, image: Range<usize>) {
        let (mut depth, mut code, mut at) = (0usize, false, image.start + 1);
        while at < image.end && self.pay() {
            match self.bytes[at] {
                b'\\' => at += 1,
                b'`' => code = !code,
                b'[' => depth += 1,
                b']' if depth <= 1 => return,
                b']' => depth -= 1,
                b'$' if !code => self.escape(at),
                _ => {}
            }
            at += 1;
        }
    }

    fn escape_all(&mut self, range: Range<usize>) {
        let mut at = range.start;
        while at < range.end {
            if let Some(protected) = self.protected_at(at) {
                at = protected.range.end;
                continue;
            }
            match self.bytes[at] {
                b'\\' => at += 1,
                b'$' => self.escape(at),
                _ => {}
            }
            at += 1;
        }
    }

    /// Hides the formula at `range`. Not when it is empty: that is text.
    fn formula(&mut self, range: Range<usize>) -> bool {
        let line = self.line_start(range.start);
        if self.head.0 != line {
            let head = &self.text[line..self.line_end(line)];
            let quoted = head.trim_start().starts_with('>');
            self.head = (line, prefix_len(head), quoted);
        }
        let (_, prefix, quoted) = self.head;
        let head = &self.text[line..range.start];
        // The lines of a quote lose their markers.
        let mut source = String::new();
        for (ix, part) in self.text[range.clone()].split('\n').enumerate() {
            if ix > 0 {
                source.push('\n');
            }
            source.push_str(if ix > 0 && quoted {
                unprefixed(part, &head[..prefix.min(head.len())]).unwrap_or(part)
            } else {
                part
            });
        }
        let Formula { tex, display, .. } = Formula::new(source.clone());
        if tex.is_empty() {
            return false;
        }
        // Markdown takes no other white space after a block's closing `$$`.
        let alone = head.len() <= prefix
            && self.text[range.end..self.line_end(range.end)]
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\r'));
        if display && alone {
            let head = head.to_owned();
            self.displayed.push(range.clone());
            self.block(range, &head, &source);
            return true;
        }
        // Two formulas must not run into one `$$`. An empty comment keeps
        // them apart and puts nothing into the text.
        let touching = (self.edits.last())
            .is_some_and(|(last, with)| last.end == range.start && with.ends_with('$'));
        let apart = if touching { "<!---->" } else { "" };
        let with = format!("{apart}${}$", token(&source));
        self.edits.push((range, with));
        true
    }

    /// The end of the `\(…\)` or `\[…\]` at `at`.
    fn tex_end(&mut self, at: usize, end: usize) -> Option<usize> {
        let square = self.bytes[at + 1] == b'[';
        let close = if square { b']' } else { b')' };
        // `\[1\]` is a citation, not a formula.
        let mut substantive = !square;
        let mut i = at + 2;
        let limit = end.min(at + MAX_FORMULA);
        while i < limit && self.pay() {
            match self.bytes[i] {
                b'`' => return None,
                b'\\' if self.bytes.get(i + 1) == Some(&close) => {
                    return substantive.then_some(i + 2);
                }
                b'\\' => i += 1,
                b' ' | b',' | b'\n' | b'\r' | b'0'..=b'9' => {}
                _ => substantive = true,
            }
            i += 1;
        }
        None
    }

    /// The end of the `$…$` or `$$…$$` that opens at `at`.
    fn dollar_end(&mut self, at: usize, end: usize) -> Option<usize> {
        let size = self.run(at, b'$');
        let limit = end.min(at + MAX_FORMULA);
        let first = *self.bytes.get(at + size).filter(|_| at + size < end)?;
        let open_space = matches!(first, b' ' | b'\t' | b',');
        if size > 2 || matches!(first, b'\n' | b'\r') || (size == 1 && open_space) {
            return None;
        }
        let mut i = at + size;
        while i < limit && self.pay() {
            match self.bytes[i] {
                b'`' => return None,
                b'\n' | b'\r' if size == 1 => return None,
                b'\\' => i += 2,
                // A URL.
                b'/' if self.bytes[i - 1] == b':' && self.bytes.get(i + 1) == Some(&b'/') => {
                    return None;
                }
                b'$' => {
                    let run = self.run(i, b'$');
                    if run != size {
                        i += run;
                        continue;
                    }
                    let before = self.bytes[i - 1];
                    let after = self.bytes.get(i + size).copied();
                    let comma_close = before == b','
                        && !open_space
                        && after
                            .is_some_and(|b| !b.is_ascii_whitespace() && !b".,;:)]}".contains(&b));
                    let close_space =
                        matches!(before, b' ' | b'\t') || (before == b',' && open_space);
                    let rejected = matches!(before, b'\n' | b'\r')
                        || after.is_some_and(|b| b.is_ascii_digit())
                        || comma_close
                        || open_space != close_space
                        || i + size > limit;
                    // A link that starts inside and ends outside owns the dollar.
                    return (!rejected && !self.crosses_link(at + size..i, end))
                        .then_some(i + size);
                }
                _ => i += 1,
            }
        }
        None
    }

    fn crosses_link(&mut self, content: Range<usize>, end: usize) -> bool {
        let mut at = content.start;
        while let Some(open) = self.text[at..content.end].find('[') {
            at += open;
            if self
                .link(at, end)
                .is_some_and(|link| link.end > content.end)
            {
                return true;
            }
            at += 1;
        }
        false
    }

    /// Past the HTML tag or `<autolink>` at `at`.
    fn angle(&mut self, at: usize, end: usize) -> usize {
        let opens = (self.bytes.get(at + 1))
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!'));
        let mut i = at + 1;
        while opens && i < end && self.pay() {
            match self.bytes[i] {
                b'>' => return i + 1,
                b'\n' | b'<' => break,
                _ => i += 1,
            }
        }
        at + 1
    }

    fn is_url(&self, at: usize) -> bool {
        let rest = &self.bytes[at..];
        [&b"https://"[..], b"http://", b"www."]
            .iter()
            .any(|start| rest.starts_with(start))
    }

    /// The end of the bracket that opens at `at`. Code and formulas inside bind
    /// tighter than the brackets.
    fn bracket_end(&mut self, at: usize, end: usize) -> Option<usize> {
        // A bracket inside code opens nothing.
        if self.protected_at(at).is_some() {
            return None;
        }
        let mut depth = 0usize;
        let mut i = at;
        while i < end && self.pay() {
            // Code binds tighter than brackets.
            if let Some(protected) = self.protected_at(i) {
                i = protected.range.end;
                continue;
            }
            match self.bytes[i] {
                b'\\' => i += 1,
                b'$' => {
                    // `$[0,1)$`; the check for links would start over.
                    if let Some(after) = self.plain_dollar_end(i, end) {
                        i = after;
                        continue;
                    }
                }
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// The next dollar of the same line, if it could close the one at `at`
    /// around brackets.
    fn plain_dollar_end(&mut self, at: usize, end: usize) -> Option<usize> {
        let mut i = at + 1;
        while i < end.min(at + MAX_FORMULA) && self.pay() {
            match self.bytes[i] {
                b'\n' => return None,
                // `](` is a link's, whatever the dollars around it say.
                b']' if self.bytes.get(i + 1) == Some(&b'(') => return None,
                b'$' => {
                    let spaced = matches!(self.bytes[i - 1], b' ' | b'\t')
                        || matches!(self.bytes[at + 1], b' ' | b'\t');
                    return (!spaced && i > at + 1).then_some(i + 1);
                }
                _ => i += 1,
            }
        }
        None
    }

    /// The link at `at`: inline, or by a reference that is defined.
    fn link(&mut self, at: usize, end: usize) -> Option<Link> {
        let close = self.bracket_end(at, end)?;
        let label = at + 1..close;
        match self.bytes.get(close + 1) {
            Some(b'(') => {
                let (url, end) = self.destination(close + 2, end)?;
                return Some(Link { label, url, end });
            }
            Some(b'[') => {
                let other = self.bracket_end(close + 1, end)?;
                let name = if other == close + 2 {
                    label.clone()
                } else {
                    close + 2..other
                };
                let url = self.defined(name)?;
                return Some(Link {
                    label,
                    url,
                    end: other + 1,
                });
            }
            _ => {}
        }
        let url = self.defined(label.clone())?;
        Some(Link {
            label,
            url,
            end: close + 1,
        })
    }

    fn defined(&self, name: Range<usize>) -> Option<Rc<str>> {
        if self.definitions.is_empty() || name.len() > 999 {
            return None;
        }
        // As the parser read it: without dollar signs.
        let words: Vec<&str> = self.text[name].split_whitespace().collect();
        let name = words.join(" ").replace('$', "x").to_lowercase();
        self.definitions.get(&name).cloned()
    }

    /// The URL from `at` to the `)` that ends it, and where the link ends.
    fn destination(&mut self, at: usize, end: usize) -> Option<(Rc<str>, usize)> {
        let angled = self.bytes.get(at) == Some(&b'<');
        let (mut depth, mut i, mut url_end) = (0usize, at, None);
        while i < end && self.pay() {
            match self.bytes[i] {
                b'\\' => i += 1,
                b'\n' => return None,
                b'>' if angled && url_end.is_none() => url_end = Some(i),
                b'(' if !angled || url_end.is_some() => depth += 1,
                b')' if !angled || url_end.is_some() => {
                    if depth == 0 {
                        let url = match url_end {
                            Some(close) => self.text.get(at + 1..close)?,
                            None => self.text.get(at..i)?.split(' ').next()?,
                        };
                        return Some((url.into(), i + 1));
                    }
                    depth -= 1;
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// A label that spells the file it links to: `[routes/$id.ts](…)`.
    fn literal_label(&mut self, link: &Link) -> bool {
        let label = &self.text[link.label.clone()];
        if !label.contains('$') || link.url.len() > MAX_TARGET || link.url.contains("://") {
            return false;
        }
        self.budget = self.budget.saturating_sub(link.url.len());
        // A definition's address was read without dollar signs.
        let url = percent_decoded(&link.url).replace('$', "x");
        // Without `:12` or `#L12`.
        let path = url.split('#').next().unwrap_or_default();
        let path = path.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':');
        let label = unescaped(label).replace('$', "x");
        path.ends_with(&label) || url.ends_with(&label)
    }
}

struct Link {
    label: Range<usize>,
    url: Rc<str>,
    end: usize,
}

/// The next `$$` of `line` at or after `from` that no backslash takes away.
fn find_dollars(line: &str, from: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut at = from;
    while at + 1 < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'$' if bytes[at + 1] == b'$' => return Some(at),
            _ => at += 1,
        }
    }
    None
}

fn percent_decoded(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| url.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A label as it reads: without backslash escapes and numeric entities.
fn unescaped(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut rest = label;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c == '\\' && rest.starts_with(|c: char| c.is_ascii_punctuation()) {
            continue;
        }
        if c == '&'
            && let Some((number, after)) = rest.strip_prefix('#').and_then(|rest| {
                // A number has few digits; do not look further for its end.
                let end = rest.bytes().take(8).position(|b| b == b';')?;
                Some((&rest[..end], &rest[end + 1..]))
            })
            && let Some(decoded) = number.parse().ok().and_then(char::from_u32)
        {
            out.push(decoded);
            rest = after;
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The formulas of `markdown` as `(display, tex)`, in document order.
    fn formulas(markdown: &str) -> Vec<(bool, String)> {
        let hidden = hide(markdown);
        hidden
            .match_indices(MARK)
            .map(|(at, mark)| {
                let after = &hidden[at + mark.len()..];
                let length = after
                    .find(|c: char| !c.is_ascii_hexdigit())
                    .unwrap_or(after.len());
                let found = formula(&hidden[at..at + mark.len() + length]).unwrap();
                (found.display, found.tex)
            })
            .collect()
    }

    fn is(markdown: &str, expected: &[(bool, &str)]) {
        let expected: Vec<(bool, String)> =
            expected.iter().map(|(d, t)| (*d, t.to_string())).collect();
        assert_eq!(formulas(markdown), expected, "{markdown:?}");
    }

    const INLINE: bool = false;
    const DISPLAY: bool = true;

    // The cases are those of T3 Code's `markdownMath.test.ts`.
    #[test]
    fn reads_the_four_delimiters_models_emit() {
        is(
            "Inline $x^2$ and \\(y_1\\), display $$a+b$$ and \\[c\\].",
            &[
                (INLINE, "x^2"),
                (INLINE, "y_1"),
                (DISPLAY, "a+b"),
                (DISPLAY, "c"),
            ],
        );
    }

    #[test]
    fn reads_display_blocks_on_their_own_lines() {
        is("$$\n\\frac{a}{b}\n$$", &[(DISPLAY, "\\frac{a}{b}")]);
        is(
            "Where\n\\[\n\\begin{aligned} a &= b \\\\ c &= d \\end{aligned}\n\\]\nholds.",
            &[(
                DISPLAY,
                "\\begin{aligned} a &= b \\\\ c &= d \\end{aligned}",
            )],
        );
        is("\\[\nx\n  \\]", &[(DISPLAY, "x")]);
        is("\\[\nx\n- y\n# z\n\\]\nafter", &[(DISPLAY, "x\n- y\n# z")]);
        is("> $$\n> x\n> $$", &[(DISPLAY, "x")]);
        is("$$x^2\n+y^2$$", &[(DISPLAY, "x^2\n+y^2")]);
        is("```math\na+b\n```", &[(DISPLAY, "a+b")]);
        is("> ~~~ math\n> a\n> ~~~\nafter", &[(DISPLAY, "a")]);
        for unclosed in ["\\[\n  ", "\\[\n1]", "$$E=mc^2", "$$\nx^2", "```math\na+b"] {
            is(unclosed, &[]);
        }
        assert_eq!(
            hide("- $$\n  x\n  $$\n\ntext"),
            format!("- $$\n  {}\n  $$\n\ntext", token("$$\nx\n$$"))
        );
    }

    #[test]
    fn keeps_prices_shell_variables_and_skill_tokens_as_prose() {
        for prose in [
            "It costs $5 and $10.",
            "Budget $5-$10 per seat, or $20,000-$30,000 a year.",
            "Plans are $5/$10 monthly.",
            "Pay $5,$10 now.",
            "Run $browser then $deploy on it.",
            "Set $HOME before running.",
            "Set $HOME,$PATH before running.",
            "Set $HOME, $PATH before running.",
            "Set $HOME,$_PATH before running.",
            "Set $home,$path before running.",
            "Set $HOME,${PATH} before running.",
            "Set $HOME,$? before running.",
            "Set $HOME,$@ before running.",
            "Set $HOME,$(pwd) before running.",
            "Pay $1,000,$2,000 now.",
            "Pay $5\n$10, or $5\r\n$10.",
        ] {
            is(prose, &[]);
            // Only entities were added, which Markdown shows as written.
            assert_eq!(hide(prose).replace(DOLLAR, "$"), prose);
        }
        is("Line\nthen $5 and $x$.", &[(INLINE, "x")]);
    }

    #[test]
    fn leaves_code_escapes_links_and_citations_alone() {
        for markdown in [
            "Use `$x$` in code.",
            "Export $PATH, then `$HOME`.",
            "\\(a `\\)` b",
            "Set $TOKEN, then open [users](https://graph.microsoft.com/v1.0/users?$select=id).",
            "Set $TOKEN, then open <https://graph.microsoft.com/v1.0/users?$select=id>.",
            "See https://example.com/?a=$b$c.",
            "```\n$x$ \\(y\\)\n```",
            "Text\n\n    $x$\n",
            "Escaped \\$x\\$ stays.",
            "Escaped \\\\(x\\\\) stays.",
            "See [docs](https://example.com/\\(a\\)) here.",
            "As shown in \\[1\\] and \\[2, 3\\].",
            "Edit [routes/$id.tsx](/repo/routes/$id.tsx) and [a/$b.ts](/repo/a/$b.ts).",
            "Pay $10 to edit [\\_app.$id.tsx](/repo/_app.$id.tsx) and \
             [&#91;$slug&#93;.tsx](/repo/%5B$slug%5D.tsx).",
            "Pay $10 to edit [page.tsx](/repo/routes/$id/page.tsx) and \
             [the loader](/repo/routes/$id/loader.ts).",
            "Edit [$verify-pr](/skills/verify-pr/SKILL.md:6) and \
             [$fixup-external](/skills/fixup-external/SKILL.md:6).",
        ] {
            is(markdown, &[]);
        }
        let code = "Use `$x$` and:\n\n```sh\necho $A$\n```\n\nthen $y$.";
        assert!(hide(code).starts_with("Use `$x$` and:\n\n```sh\necho $A$\n```\n\nthen $"));
        is(code, &[(INLINE, "y")]);
    }

    #[test]
    fn keeps_formulas_in_link_labels_apart_from_paths_and_prices() {
        for (label, url) in [
            ("$org-$repo.ts", "/r/$org-$repo.ts"),
            ("\\_app.$org.$repo.tsx", "/r/_app.%24org.%24repo.tsx:6"),
            ("$org/$repo.ts", "/r/$org/$repo.ts"),
            ("routes/$id/[slug].tsx", "/r/routes/$id/[slug].tsx"),
        ] {
            is(
                &format!("Pay $5 for [{label}]({url}) then $y$."),
                &[(INLINE, "y")],
            );
        }
        for source in [
            "Edit [$a/$b.ts][r] then $y$.\n\n[r]: /r/$a/$b.ts",
            "Edit [$a/$b.ts] then $y$.\n\n[$a/$b.ts]: /r/$a/$b.ts",
            "Edit [$a/$b.ts][r] then $y$.\n\n[r]: /r/$a/$b.ts\n[r]: /r/other.ts",
            "Edit [$a/$b.ts][r] then $y$.\n\n> [r]: /r/$a/$b.ts",
        ] {
            is(source, &[(INLINE, "y")]);
        }
        is("Edit [$x^2$][r]\n\n[r]: /r/$id.ts", &[(INLINE, "x^2")]);
        is(
            "Edit [$a/$b.ts][r]\n\n[r]: /r/other.ts\n[r]: /r/$a/$b.ts",
            &[(INLINE, "a/")],
        );
        is(
            "Pay $5 for [$x^2$](/r/$id.ts) and $[0,1)$.",
            &[(INLINE, "x^2"), (INLINE, "[0,1)")],
        );
        is(
            "Pay $5 for [$[0,1)$](https://example.com)",
            &[(INLINE, "[0,1)")],
        );
        is("$[a,b](x)$", &[(INLINE, "[a,b](x)")]);
        is(
            "Edit [$id.ts](/r/$id.ts). [f$$x$$](https://example.com)",
            &[(DISPLAY, "x")],
        );
        is(
            "Edit [$id.ts](/r/$id.ts). [\\(a$b\\)](https://example.com)",
            &[(INLINE, "a$b")],
        );
        for name in ["draft(v2", "draft)v2"] {
            let path = format!("src/$org/[{name}].md");
            is(&format!("$5 for [{path}](<{path}>)"), &[]);
        }
    }

    #[test]
    fn keeps_tex_escapes_and_table_pipes_inside_formulas() {
        is(
            "Cost $a\\$b$ and \\(\\left(x\\right)\\).",
            &[(INLINE, "a\\$b"), (INLINE, "\\left(x\\right)")],
        );
        let formula_source = "\\(\\frac{1}{|x|}\\)";
        let table = format!("| Name | Value |\n| --- | --- |\n| x | {formula_source} |");
        is(&table, &[(INLINE, "\\frac{1}{|x|}")]);
        assert!(hide(&table).ends_with(&format!("| x | ${}$ |", token(formula_source))));
        // Neighbours stay two.
        let two = hide("\\(a\\)\\(b\\)");
        assert!(!two.contains("$$"), "{two}");
    }

    #[test]
    fn a_streamed_reply_shows_unfinished_formulas_as_text() {
        let message = "Energy \\(E = mc^2\\) and $$\\sum_i x_i$$ done.";
        for reply in [message, "Where\n\\[\n  x + y\n  \\]\ndone. é$é$"] {
            for end in (0..=reply.len()).filter(|end| reply.is_char_boundary(*end)) {
                hide(&reply[..end]);
            }
        }
        is("Energy \\(E = mc", &[]);
        is(message, &[(INLINE, "E = mc^2"), (DISPLAY, "\\sum_i x_i")]);
    }

    #[test]
    fn code_html_and_images_keep_their_bytes() {
        for markdown in [
            "- item\n\n      echo $HOME $x$\n",
            "1. a\n\n       cost=$x$\n",
            "> - a\n>\n>       $x$ \\(y\\)\n",
            "<pre>\n$x$\necho $HOME\n</pre>",
            "<details>\n<summary>s</summary>\n$x$ and $PATH\n</details>",
            "![$x$](a.png)",
            "![a $HOME][r]\n\n[r]: a.png",
            "text <span title=\"$x$\">t</span>",
            "`$x$` `` \\(y\\) ``",
            "``` text\n$x$\n```",
            "- ```sh\n  echo $A$\n  ```",
            "> ```\n> $x$\n> ```",
        ] {
            assert_eq!(hide(markdown), markdown, "{markdown:?}");
        }
        // Around them, formulas still are.
        is("<pre>\n$a$\n</pre>\n\n$x$", &[(INLINE, "x")]);
        is("<span>$x$</span>", &[(INLINE, "x")]);
        is("![$a$](a.png) $x$", &[(INLINE, "x")]);
    }

    /// The parser reads blank lines, indentation and tags in a display block
    /// as Markdown; the block is math all the same.
    #[test]
    fn a_display_block_is_math_whatever_the_parser_sees_in_it() {
        for (body, tex) in [
            ("a\n\nb", "a\n\nb"),
            ("a\n\n    b", "a\n\n    b"),
            ("a <b> c", "a <b> c"),
            ("<div>", "<div>"),
            ("`a", "`a"),
            ("```", "```"),
        ] {
            for (open, close) in [("$$", "$$"), ("\\[", "\\]")] {
                let text = format!("{open}\n{body}\n{close}\nthen $y$\n\n`$z$`");
                is(&text, &[(DISPLAY, tex), (INLINE, "y")]);
                assert!(hide(&text).ends_with("\n\n`$z$`"), "{text:?}");
            }
        }
    }

    #[test]
    fn touching_formulas_put_nothing_between_them() {
        let hidden = hide("\\(x\\)\\(y\\)");
        assert!(
            !hidden.contains('\u{200b}') && hidden.contains("$<!---->$"),
            "{hidden}"
        );
    }

    #[test]
    fn an_empty_formula_is_text() {
        for text in [
            "a \\(\\) b",
            "\\( \\)",
            "\\[ \\]",
            "\\[\n\\]",
            "a $$ $$ b",
            "$$ \n $$",
            "$$\n\n$$",
            "> $$\n>\n> $$",
            "> a \\(\n> \\) b",
            "```math\n```",
            "```math\n\n```",
            "- ~~~math\n  ~~~",
        ] {
            assert!(!hide(text).contains(MARK), "{text:?}");
            keeps_nodes(text);
        }
        is("\\( \\) and \\(x\\)", &[(INLINE, "x")]);
    }

    /// The bytes of each code, HTML and image node, in order.
    fn nodes(text: &str, math: bool) -> Vec<String> {
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_text = math;
        options.constructs.math_flow = math;
        let tree = markdown::to_mdast(text, &options).unwrap();
        let mut found = Vec::new();
        let mut stack = vec![&tree];
        while let Some(node) = stack.pop() {
            let kind = match node {
                Node::Code(n) if n.lang.as_deref() != Some("math") => "code",
                Node::InlineCode(_) => "inline code",
                Node::Html(n) if n.value != "<!---->" => "html",
                Node::Image(_) | Node::ImageReference(_) => "image",
                _ => "",
            };
            if let (false, Some(position)) = (kind.is_empty(), node.position()) {
                let range = position.start.offset..position.end.offset;
                // An unclosed block may or may not count its last line break.
                found.push(format!("{kind}: {}", text[range].trim_end_matches('\n')));
            }
            stack.extend(node.children().into_iter().flatten().rev());
        }
        found
    }

    /// Compares the text the views get with the text as written, in which what
    /// a formula replaces is plain letters: whatever is in a formula is math.
    fn keeps_nodes(text: &str) {
        // The parser panics on a few texts, which then show as plain text.
        let parsed =
            |text: &str| [false, true].map(|math| catch_unwind(|| drop(nodes(text, math))).is_ok());
        if parsed(text) != [true, true] || parsed(&hide(text)) != [true, true] {
            return;
        }
        let mut written = text.to_owned();
        for (range, with) in edits(text).unwrap_or_default().into_iter().rev() {
            if with.starts_with("$$\n") {
                // A display block is a closed block to the views.
                let mut bytes = std::mem::take(&mut written).into_bytes();
                close_block(&mut bytes, text, range);
                written = String::from_utf8(bytes).unwrap();
            } else if with == DOLLAR || with == "\\" {
                written.replace_range(range, &with);
            } else {
                // A formula is plain letters, on the lines it was on.
                let plain: String = (text[range.clone()].chars())
                    .map(|c| {
                        if matches!(c, '\n' | '\r' | '>') {
                            c
                        } else {
                            'x'
                        }
                    })
                    .collect();
                written.replace_range(range, &plain);
            }
        }
        let hidden = hide(text);
        let what = format!("{text:?} became {hidden:?}");
        // A formula binds tighter than brackets, so what is around it can
        // become an image only once it is read as a formula.
        if nodes(&hidden, true)
            .iter()
            .any(|node| node.starts_with("image") && node.contains('\u{e000}'))
        {
            return;
        }
        // Unchanged text shows as it does with the setting off.
        if hidden == text {
            return;
        }
        // No token shows: all that has one is a formula to the views.
        let options = markdown::ParseOptions {
            constructs: markdown::Constructs {
                math_text: true,
                math_flow: true,
                ..markdown::Constructs::gfm()
            },
            ..markdown::ParseOptions::gfm()
        };
        let tree = markdown::to_mdast(&hidden, &options).unwrap();
        let mut stack = vec![&tree];
        while let Some(node) = stack.pop() {
            let shown = match node {
                Node::InlineMath(n) => !n.value.contains(MARK) || formula(&n.value).is_some(),
                Node::Math(n) => !n.value.contains(MARK) || formula(&n.value).is_some(),
                Node::Text(n) => !n.value.contains(MARK),
                _ => true,
            };
            assert!(shown, "{what}: {node:?}");
            stack.extend(node.children().into_iter().flatten());
        }
        // What the views read, against CommonMark's reading of the text.
        let letters = |nodes: Vec<String>| {
            (nodes.into_iter())
                .map(|node| {
                    node.replace(DOLLAR, "x")
                        .replace('$', "x")
                        .replace('\\', "")
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            letters(nodes(&hidden, true)),
            letters(nodes(&written.replace('$', "x"), false)),
            "{what}"
        );
        // No code, tag or image got an entity or a formula put into it.
        for node in nodes(&hidden, true) {
            let (kind, slice) = node.split_once(": ").unwrap();
            let slice = match kind {
                "image" => slice.replace(DOLLAR, "$"),
                _ => slice.to_owned(),
            };
            // Display blocks are written anew, with their quotes' markers.
            if !hidden.contains('\u{e000}') {
                assert!(text.contains(&slice), "{what}: {node}");
            }
        }
    }

    #[test]
    fn the_hidden_text_has_the_code_html_and_images_of_the_written_one() {
        for text in [
            "![$    #](u) text $$ more",
            "![$a](u) $x$",
            "$a `$` b$ `$x$`",
            "$x$ ![$y$](u) `$z$`",
            "a $<b>$ <i>$c$</i>",
            "$$\n<pre>\n$$\n\n<pre>\n$x$\n</pre>",
            "$$x^2\n+y^2$$\n\n`$a$`\n\n    $b$",
            "- $$\n  x\n  $$\n\n      $y$",
            "> ```math\n> a\n> ```\n> `$b$`",
            "[$a$](<u `x`>) `$b$`",
            "\u{feff}`$a$` $b$",
            "\t$a$\r\n\r\n\t$b$\r\n$c$ `$d$`",
            "\\[a\\]\u{a0}\n\n$5 `b`\n\n- `c`",
            "> \\[a\\]\u{3000}\n\n`b`",
            "$$\na\n$$\u{a0}\n\n`b`",
            "```math\na\n```\u{a0}\n\n`b`",
        ] {
            keeps_nodes(text);
        }
        let pieces = [
            "$", "$$", "\\(", "\\)", "\\[", "\\]", "`", "```", "~~~", "math", "    ", "  ", "- ",
            "1. ", "> ", "<pre>", "</pre>", "<b>", "![", "[", "](", ")", "\n", "\n\n", "x", " ",
            "\\", "|", "#", "é",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..30_000 {
            let text: String = (0..1 + random(24))
                .map(|_| pieces[random(pieces.len())])
                .collect();
            keeps_nodes(&text);
        }
    }

    /// How long this thread has worked. A busy machine stretches the time on
    /// the wall far more than this.
    #[cfg(unix)]
    fn worked() -> std::time::Duration {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
    }

    #[cfg(not(unix))]
    fn worked() -> std::time::Duration {
        std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap()
    }

    #[test]
    fn hostile_text_ends_soon_and_stays_whole() {
        let started = worked();
        for piece in [
            "$",
            "$$",
            "\\(",
            "\\[",
            "[",
            "]",
            "(",
            "`",
            "<a",
            "$[",
            "[$",
            "$a [",
            "](",
            "$$\n",
            "> $$\n",
            "```math\n",
            "$ x$",
            "\\",
            "é$",
            "[a][",
        ] {
            let text = piece.repeat(MAX_SOURCE / piece.len());
            let hidden = hide(&text);
            assert!(hidden.len() <= 8 * text.len(), "{piece:?}");
        }
        // What once made the work quadratic: at full size, and small enough
        // for the parser to be asked.
        let size = 250_000;
        let labels = |n: usize| format!("[{}](u) $a$", "&#".repeat(n));
        let links = |n: usize| format!("{}\n\n[a]: /{}", "[a] $ ".repeat(n), "u$".repeat(90_000));
        for text in [
            "$x$ ".repeat(size / 4),
            "$$x$$ ".repeat(size / 6),
            " ".repeat(size / 2) + &"$$a$$ ".repeat(size / 12),
            "$x$".repeat(100) + &" ".repeat(size),
            labels(size / 2),
            labels(5_000),
            links(size / 8),
            links(3_000),
            "- ".repeat(size / 2) + "$x$",
            "> ".repeat(size / 2) + "$x$",
            "[$".repeat(5_000),
        ] {
            let hidden = hide(&text);
            assert!(hidden.len() <= 8 * text.len(), "{text:.40}");
        }
        assert!(worked() - started < std::time::Duration::from_secs(20));
        // Ten times over one long line of formulas: each formula used to search
        // back and ahead for the ends of its line, which took 12 s here.
        let line = "$x$ ".repeat(size / 4);
        let started = worked();
        for _ in 0..10 {
            hide(&line);
        }
        assert!(worked() - started < std::time::Duration::from_secs(8));
        // Far past what `hide` takes, so that looking ahead for a `;` from each
        // `&#` would not end.
        let entities = "&#".repeat(2_000_000);
        let started = worked();
        assert_eq!(unescaped(&entities).len(), entities.len());
        assert!(worked() - started < std::time::Duration::from_secs(8));
        let long = format!("${}$", "x".repeat(MAX_FORMULA));
        is(&long, &[]);
        assert!(matches!(hide(&"$x$ ".repeat(MAX_SOURCE)), Cow::Borrowed(_)));
        // Code, until the formula and the fence in it are gone.
        let text = "\\[\nx\n```\n\\]\n".to_owned() + &"> ".repeat(100) + "x";
        assert!(!crate::markdown_depth::is_deep(&text));
        assert!(matches!(hide(&text), Cow::Borrowed(_)));
        for junk in [
            "\u{e000}",
            "\u{e000}0",
            "\u{e000}zz",
            "\u{e000}ff",
            "tm",
            "",
        ] {
            assert_eq!(formula(junk), None, "{junk:?}");
        }
        for short in ["\u{e000}24", "\u{e000}2424", "\u{e000}606060"] {
            formula(short);
        }
    }
}
