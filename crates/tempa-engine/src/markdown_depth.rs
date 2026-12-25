//! Keeps deeply nested Markdown away from the views.
//!
//! GPUI Kit converts, draws and drops a Markdown tree with one call per level,
//! on threads as small as 512 KB, so a few hundred levels abort the whole app.
//! The text comes from agents and other people.
//!
//! [`shallow`] bounds the depth without the parser, in one pass. Each doubt is
//! settled upwards: a text shown as code when it need not be is a nuisance, a
//! deep one let through is an abort.

use std::borrow::Cow;

/// The deepest nesting a view is given: quote and list markers, pairs of
/// emphasis or tags inside one another, and HTML elements, added up.
///
/// GitHub and T3 Code show 10 to 20 levels at most. In a release build a 512 KB
/// thread bears 110 levels of the costliest kinds (tables, emphasis) and the
/// main thread 280 and more. A debug build bears only about 20.
pub const MAX_DEPTH: usize = 48;

/// `text` as it is, or, when it nests deeper than [`MAX_DEPTH`], all of it as
/// one code block, to be read and copied.
pub fn shallow(text: &str) -> Cow<'_, str> {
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
    let mut scan = Scan::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // A lone carriage return ends a line too.
    (text.split('\n'))
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
        .any(|line| {
            scan.line(line);
            scan.blocks + scan.inline.deepest + scan.html.deepest > MAX_DEPTH
        })
}

#[derive(Default)]
struct Scan<'a> {
    /// The deepest quote and list markers so far.
    blocks: usize,
    /// The list markers that are open: quote depth and column after the quotes.
    lists: Vec<(usize, usize)>,
    fence: Option<Fence>,
    /// A fence could not be followed, so none is skipped from there on.
    lost: bool,
    /// The paragraph may be inside something that only looks to start a fence.
    no_fence: bool,
    /// The last line was blank, or there was none.
    after_blank: Option<bool>,
    html: Html<'a>,
    inline: Inline,
}

struct Fence {
    mark: u8,
    length: usize,
    column: usize,
    quotes: usize,
}

/// A line without its quote and list markers.
struct Line<'a> {
    content: &'a str,
    quotes: usize,
    /// Where the content starts, counted after the last quote marker.
    column: usize,
    marked: bool,
}

/// Reads the markers of a line. In a fence, only its quotes are taken off.
fn markers<'a>(line: &'a str, fence: Option<&Fence>, lists: &mut Vec<(usize, usize)>) -> Line<'a> {
    let bytes = line.as_bytes();
    let (mut at, mut column, mut base, mut quotes, mut marked) = (0, 0, 0, 0, false);
    loop {
        match bytes.get(at) {
            Some(b' ') => (at, column) = (at + 1, column + 1),
            Some(b'\t') => (at, column) = (at + 1, column + 4 - column % 4),
            Some(b'>') if fence.is_none_or(|f| quotes < f.quotes) => {
                (at, column, quotes) = (at + 1, column + 1, quotes + 1);
                base = column + usize::from(matches!(bytes.get(at), Some(b' ' | b'\t')));
            }
            Some(_) if fence.is_none() => {
                let Some(width) = list_marker(&bytes[at..]) else {
                    break;
                };
                let relative = column.saturating_sub(base);
                while lists
                    .last()
                    .is_some_and(|&(q, c)| q > quotes || (q == quotes && c >= relative))
                {
                    lists.pop();
                }
                lists.push((quotes, relative));
                (at, column, marked) = (at + width, column + width, true);
            }
            _ => break,
        }
    }
    Line {
        content: &line[at..],
        quotes,
        column: column.saturating_sub(base),
        marked,
    }
}

/// The length of the list or footnote marker `bytes` start with.
fn list_marker(bytes: &[u8]) -> Option<usize> {
    let ends = |at: usize| matches!(bytes.get(at), None | Some(b' ' | b'\t'));
    match bytes.first()? {
        b'-' | b'*' | b'+' => ends(1).then_some(1),
        b'0'..=b'9' => {
            let digits = bytes
                .iter()
                .take(10)
                .take_while(|b| b.is_ascii_digit())
                .count();
            (digits <= 9 && matches!(bytes.get(digits), Some(b'.' | b')')) && ends(digits + 1))
                .then_some(digits + 1)
        }
        b'[' if bytes.get(1) == Some(&b'^') => {
            // A label is at most 999 bytes.
            let close = bytes.iter().take(1_002).position(|&b| b == b']')?;
            (bytes.get(close + 1) == Some(&b':')).then_some(close + 2)
        }
        _ => None,
    }
}

impl<'a> Scan<'a> {
    fn line(&mut self, text: &'a str) {
        let after_blank = self.after_blank.unwrap_or(true);
        let line = markers(text, self.fence.as_ref(), &mut self.lists);
        let content = line.content.trim_end_matches([' ', '\t']);
        if let Some(fence) = &self.fence {
            let length = content.bytes().take_while(|&b| b == fence.mark).count();
            let dedented =
                !content.is_empty() && (line.quotes < fence.quotes || line.column < fence.column);
            if dedented || (content.is_empty() && line.quotes < fence.quotes) {
                // The quote or list that held it may have ended, or not.
                (self.fence, self.lost) = (None, true);
            } else {
                if length >= fence.length && length == content.len() {
                    if line.column == fence.column {
                        self.fence = None;
                    } else {
                        // It may close the fence or be a line of its code.
                        (self.fence, self.lost) = (None, true);
                    }
                }
                return;
            }
            // Read again, now with its markers.
            return self.line(text);
        }
        self.blocks = self.blocks.max(line.quotes + self.lists.len());
        self.after_blank = Some(content.is_empty() && !line.marked);
        if content.is_empty() {
            if !line.marked {
                self.html.blank();
                self.inline.paragraph();
                self.no_fence = false;
            }
            return;
        }
        if after_blank && !line.marked {
            while self
                .lists
                .last()
                .is_some_and(|&(q, c)| q > line.quotes || (q == line.quotes && c >= line.column))
            {
                self.lists.pop();
            }
        }
        let mark = content.as_bytes()[0];
        let length = content.bytes().take_while(|&b| b == mark).count();
        if matches!(mark, b'`' | b'~')
            && length >= 3
            && !(mark == b'`' && content[length..].contains('`'))
            && !(self.lost || self.no_fence || self.html.open())
        {
            // A fence under a list item ends the items that are indented more.
            while self
                .lists
                .last()
                .is_some_and(|&(q, c)| q > line.quotes || (q == line.quotes && c >= line.column))
            {
                self.lists.pop();
            }
            let item = (self.lists.last())
                .filter(|&&(q, _)| q == line.quotes)
                .map_or(0, |&(_, c)| c + 2);
            if line.column <= item + 3 {
                self.fence = Some(Fence {
                    mark,
                    length,
                    column: line.column,
                    quotes: line.quotes,
                });
                self.inline.paragraph();
                return;
            }
        }
        // Math blocks are not followed: a fence in one is not a fence.
        self.lost |= content.starts_with("$$");
        // A link definition's title may hold a line that looks like a fence.
        self.no_fence |= mark == b'[' && (content.contains("]:") || !content.contains(']'));
        self.html.line(content, &line, after_blank);
        self.inline.line(content, self.html.real());
    }
}

/// The HTML blocks, whose tags nest whether they are closed or not.
#[derive(Default)]
struct Html<'a> {
    block: Option<Block>,
    open: Vec<&'a str>,
    deepest: usize,
    /// Inside a comment or the quoted value of an attribute.
    skip: Skip,
}

struct Block {
    /// What ends it; a blank line when there is nothing.
    end: &'static str,
    /// It is surely HTML, so a closing tag in it really closes.
    real: bool,
    quotes: usize,
    column: usize,
}

#[derive(Clone, Copy, Default)]
enum Skip {
    #[default]
    No,
    Comment,
    Tag(Option<u8>),
}

/// Tags that start a block even in the middle of a paragraph.
const BLOCK_TAGS: &str = " address article aside base basefont blockquote body caption center col \
    colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame \
    frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav \
    noframes ol optgroup option p param pre script search section style summary table tbody td \
    textarea tfoot th thead title tr track ul ";
const VOID_TAGS: &str =
    " area base br col embed hr img input keygen link meta param source track wbr ";
/// The inline tags whose pairs the views nest.
const FORMAT_TAGS: [&str; 20] = [
    "a", "b", "code", "del", "em", "i", "ins", "kbd", "mark", "q", "s", "samp", "strike", "strong",
    "sub", "sup", "tt", "u", "var", "span",
];
/// Their content is text, closing tags included.
const RAW_TAGS: &str = " iframe noembed noframes plaintext script style textarea title xmp ";

fn in_list(list: &str, name: &str) -> bool {
    !name.is_empty() && list.split(' ').any(|tag| tag.eq_ignore_ascii_case(name))
}

/// The tag name `text` starts with.
fn tag_name(text: &str) -> &str {
    let end = text
        .bytes()
        .position(|b| !(b.is_ascii_alphanumeric() || b == b'-'))
        .unwrap_or(text.len());
    let name = &text[..end];
    if name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name
    } else {
        ""
    }
}

impl<'a> Html<'a> {
    fn open(&self) -> bool {
        self.block.is_some()
    }

    fn real(&self) -> bool {
        self.block.as_ref().is_some_and(|block| block.real)
    }

    fn end(&mut self) {
        self.block = None;
        self.skip = Skip::No;
        // A `<div>` is left open for the blocks after it.
        self.open.retain(|name| name.eq_ignore_ascii_case("div"));
    }

    fn blank(&mut self) {
        if self
            .block
            .as_ref()
            .is_some_and(|block| block.end.is_empty())
        {
            self.end();
        }
    }

    fn line(&mut self, content: &'a str, line: &Line<'_>, after_blank: bool) {
        if let Some(block) = &mut self.block {
            // Its quote or list may have ended, and it with it.
            block.real &= line.quotes >= block.quotes && line.column >= block.column;
        } else {
            let Some(rest) = content.strip_prefix('<') else {
                return;
            };
            let closing = rest.starts_with('/');
            let name = tag_name(&rest[usize::from(closing)..]);
            // `<div:x>` is no `div`.
            let ended = matches!(
                rest.as_bytes().get(usize::from(closing) + name.len()),
                None | Some(b' ' | b'\t' | b'>' | b'/')
            );
            let listed = ended && in_list(BLOCK_TAGS, name);
            let end = if rest.starts_with("!--") {
                "-->"
            } else if rest.starts_with("![CDATA[") {
                "]]>"
            } else if rest.starts_with('?') {
                "?>"
            } else if rest.starts_with('!')
                && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic())
            {
                ">"
            } else if ended && !closing && in_list(" pre script style textarea ", name) {
                "</"
            } else if listed || (!name.is_empty() && alone(content)) {
                ""
            } else {
                return;
            };
            // A tag that is not listed does not interrupt a paragraph.
            let surely = !end.is_empty() || listed || after_blank;
            self.block = Some(Block {
                end,
                real: surely && line.column <= 3,
                quotes: line.quotes,
                column: line.column,
            });
        }
        self.tags(content);
        let Some(block) = &self.block else { return };
        let ended = match block.end {
            "" => false,
            "</" => ["</pre>", "</script>", "</style>", "</textarea>"]
                .iter()
                .any(|end| contains_ignore_case(content, end)),
            end => content.contains(end),
        };
        if ended {
            self.end();
        }
    }

    fn tags(&mut self, content: &'a str) {
        let bytes = content.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            match self.skip {
                Skip::Comment => {
                    // `--!>` ends a comment too.
                    if bytes[at..].starts_with(b"-->") || bytes[at..].starts_with(b"--!>") {
                        self.skip = Skip::No;
                    }
                }
                Skip::Tag(Some(quote)) => {
                    if bytes[at] == quote {
                        self.skip = Skip::Tag(None);
                    }
                }
                Skip::Tag(None) => match bytes[at] {
                    b'>' => self.skip = Skip::No,
                    // Only a value is quoted.
                    quote @ (b'"' | b'\'') if content[..at].trim_end().ends_with('=') => {
                        self.skip = Skip::Tag(Some(quote));
                    }
                    _ => {}
                },
                Skip::No if bytes[at] == b'<' => at += self.tag(&content[at + 1..]),
                Skip::No => {}
            }
            at += 1;
        }
    }

    /// Reads the tag that `rest`, which follows a `<`, starts with. Returns how
    /// much of it was read.
    fn tag(&mut self, rest: &'a str) -> usize {
        // In doubt about the block, nothing is skipped or closed.
        let real = self.real();
        if rest.starts_with("!--") {
            if real {
                self.skip = Skip::Comment;
                // `<!-->` is a whole comment.
                return 1;
            }
            return 0;
        }
        let closing = rest.starts_with('/');
        let name = tag_name(&rest[usize::from(closing)..]);
        if name.is_empty() {
            return 0;
        }
        if closing {
            if real
                && self
                    .open
                    .last()
                    .is_some_and(|o| o.eq_ignore_ascii_case(name))
            {
                self.open.pop();
            }
        } else if !in_list(VOID_TAGS, name) {
            // These close the one before them.
            let sibling = real
                && in_list(" li p dt dd tr td th option ", name)
                && self
                    .open
                    .last()
                    .is_some_and(|o| o.eq_ignore_ascii_case(name));
            if !sibling {
                self.open.push(name);
                self.deepest = self.deepest.max(self.open.len());
            }
            if in_list(RAW_TAGS, name)
                && let Some(block) = &mut self.block
            {
                block.real = false;
            }
        }
        if real {
            self.skip = Skip::Tag(None);
        }
        usize::from(closing) + name.len()
    }
}

/// Whether `content` is one tag and nothing else.
fn alone(content: &str) -> bool {
    let mut quote = None;
    for (at, byte) in content.bytes().enumerate().skip(1) {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'<' => return false,
            None if byte == b'>' => return at + 1 == content.len(),
            None => {}
        }
    }
    false
}

fn contains_ignore_case(text: &str, part: &str) -> bool {
    text.as_bytes()
        .windows(part.len())
        .any(|window| window.eq_ignore_ascii_case(part.as_bytes()))
}

/// The pairs of one paragraph that can lie inside one another: emphasis,
/// strikethrough and formatting tags. Never closed openers do not count.
///
/// A closer is *sure* when the parser cannot but pair it with the opener on
/// top: both on one line, with nothing between them that the parser could read
/// another way. Sure pairs count by how deep they are inside one another.
/// Each other closer that has an opener counts one level more, as a pair
/// that may or may not be.
#[derive(Default)]
struct Inline {
    open: Vec<Opener>,
    /// The openers below this one cannot make a sure pair any more.
    floor: usize,
    /// Characters of open `*`, `_` and `~`.
    stars: usize,
    lines: usize,
    tildes: usize,
    tags: [usize; FORMAT_TAGS.len()],
    sure: usize,
    unsure: usize,
    deepest: usize,
    brackets: usize,
    /// Code spans and math, whose content is not read by the same rules.
    code: Spans,
    math: Spans,
    /// Something may have taken a backtick or dollar sign for its own.
    shifted: bool,
    /// Inside a word that may be an address, whose runs are its own.
    address: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Spans {
    /// The length of the run that is open, or 0.
    open: usize,
    runs: usize,
}

impl Spans {
    fn run(&mut self, length: usize) {
        self.runs += 1;
        if self.open == 0 {
            self.open = length;
        } else if self.open == length {
            self.open = 0;
        }
    }

    /// Whether two places are on the same side of every span.
    fn level(before: Self, now: Self, shifted: bool) -> bool {
        before.runs == now.runs || (!shifted && before.open == 0 && now.open == 0)
    }
}

struct Opener {
    /// `*`, `_`, `~`, or `<` for a tag.
    mark: u8,
    /// Which of [`FORMAT_TAGS`], for a tag.
    tag: usize,
    length: usize,
    /// The deepest pair inside it.
    inside: usize,
    brackets: usize,
    code: Spans,
    math: Spans,
    /// It cannot close, so the parser keeps it for a closer.
    opens_only: bool,
}

impl Inline {
    fn paragraph(&mut self) {
        let deepest = self.deepest;
        let mut open = std::mem::take(&mut self.open);
        open.clear();
        *self = Self {
            open,
            deepest,
            ..Self::default()
        };
    }

    fn dirty(&mut self) {
        self.floor = self.open.len();
    }

    fn line(&mut self, content: &str, html: bool) {
        self.dirty();
        (self.brackets, self.address) = (0, false);
        let bytes = content.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            let run = || bytes[at..].iter().take_while(|&&b| b == byte).count();
            let mut next = at + 1;
            match byte {
                b'\\' if bytes.get(next).is_some_and(u8::is_ascii_punctuation) => {
                    // Inside code a backslash escapes nothing.
                    if !(self.code.open > 0 && bytes[next] == b'`') {
                        next += 1;
                    }
                }
                b'`' => {
                    next = at + run();
                    self.code.run(next - at);
                }
                b'$' => {
                    next = at + run();
                    self.math.run(next - at);
                }
                b'(' | b'[' => self.brackets += 1,
                b')' | b']' => {
                    if self.brackets == 0 {
                        self.dirty();
                    } else {
                        self.brackets -= 1;
                        if self.open.last().is_some_and(|o| o.brackets > self.brackets) {
                            self.dirty();
                        }
                        if byte == b']'
                            && let Some(end) = destination(&bytes[next..])
                        {
                            next += end;
                        }
                    }
                }
                b'<' => next = at + 1 + self.tag(&content[at + 1..], html),
                b'>' | b'|' => {
                    self.shifted = true;
                    self.dirty();
                }
                b'@' if at > 0
                    && (bytes[at - 1].is_ascii_alphanumeric()
                        || b".+-_".contains(&bytes[at - 1])) =>
                {
                    self.enter_address();
                }
                b':' if bytes[next..].starts_with(b"//") => self.enter_address(),
                b'.' if at >= 3 && bytes[at - 3..at].eq_ignore_ascii_case(b"www") => {
                    self.enter_address();
                }
                b' ' | b'\t' => self.address = false,
                b'*' | b'_' | b'~' => {
                    next = at + run();
                    self.run(byte, content, at, next);
                }
                _ => {}
            }
            at = next;
        }
    }

    fn enter_address(&mut self) {
        self.dirty();
        self.address = true;
    }

    /// Reads the tag that `rest`, which follows a `<`, starts with.
    fn tag(&mut self, rest: &str, html: bool) -> usize {
        let closing = rest.starts_with('/');
        let name = tag_name(&rest[usize::from(closing)..]);
        let read = usize::from(closing) + name.len();
        // A tag with nothing but its name leaves no doubt about the text.
        let plain = !name.is_empty() && rest[read..].starts_with('>');
        if !plain {
            self.shifted = true;
            self.dirty();
        }
        let read_all = if plain { read + 1 } else { read };
        let formats = FORMAT_TAGS
            .iter()
            .position(|t| t.eq_ignore_ascii_case(name));
        // The tags of an HTML block are counted as elements.
        let Some(tag) = formats.filter(|_| !html) else {
            return read_all;
        };
        if !closing {
            self.push(b'<', tag, 1, true);
        } else if self.tags[tag] > 0 {
            if plain && self.sure_top(b'<', 1) && self.open.last().is_some_and(|o| o.tag == tag) {
                self.pair(1);
            } else {
                self.unsure(1);
            }
        }
        read_all
    }

    /// The delimiter run of `mark` from `at` to `end`.
    fn run(&mut self, mark: u8, content: &str, at: usize, end: usize) {
        let length = end - at;
        let before = content[..at].chars().next_back();
        let after = content[end..].chars().next();
        let (can_open, sure_open) = opens(mark, before, after);
        let (can_close, sure_close) = opens(mark, after, before);
        let available = match mark {
            b'*' => self.stars,
            b'_' => self.lines,
            _ => self.tildes,
        };
        if can_close && available > 0 {
            if sure_close && self.sure_top(mark, length) && (mark != b'~' || length <= 2) {
                self.pair(length.div_ceil(2));
                return;
            }
            self.unsure(length.min(available));
        }
        if can_open {
            self.push(mark, 0, length, sure_open && !can_close);
        }
    }

    fn sure_top(&self, mark: u8, length: usize) -> bool {
        self.open.len() > self.floor
            && self.open.last().is_some_and(|o| {
                o.mark == mark
                    && o.length == length
                    && o.opens_only
                    && o.brackets == self.brackets
                    && Spans::level(o.code, self.code, self.shifted)
                    && Spans::level(o.math, self.math, self.shifted)
            })
    }

    fn count(&mut self, mark: u8, tag: usize) -> &mut usize {
        match mark {
            b'*' => &mut self.stars,
            b'_' => &mut self.lines,
            b'~' => &mut self.tildes,
            _ => &mut self.tags[tag],
        }
    }

    fn push(&mut self, mark: u8, tag: usize, length: usize, opens_only: bool) {
        *self.count(mark, tag) += length;
        // shortcut: a paragraph with this many open runs has them forgotten,
        // so their closers count as unsure; it keeps a megabyte cheap.
        if self.open.len() == 1_024 {
            self.open.clear();
            self.floor = 0;
        }
        self.open.push(Opener {
            mark,
            tag,
            length,
            inside: 0,
            brackets: self.brackets,
            code: self.code,
            math: self.math,
            opens_only: opens_only && !self.address,
        });
    }

    /// Pairs the opener on top, which makes `levels` elements.
    fn pair(&mut self, levels: usize) {
        let Some(opener) = self.open.pop() else {
            return;
        };
        let count = self.count(opener.mark, opener.tag);
        *count = count.saturating_sub(opener.length);
        self.floor = self.floor.min(self.open.len());
        let depth = opener.inside + levels;
        if let Some(outer) = self.open.last_mut() {
            outer.inside = outer.inside.max(depth);
        }
        self.sure = self.sure.max(depth);
        self.deepest = self.deepest.max(self.sure + self.unsure);
    }

    fn unsure(&mut self, levels: usize) {
        // The parser may have taken an opener for it.
        self.dirty();
        self.unsure += levels;
        self.deepest = self.deepest.max(self.sure + self.unsure);
    }
}

/// Whether a run of `mark` between `before` and `after` can open, and whether
/// it surely can. With the two swapped, the same for closing.
///
/// This is the flanking rule of the parser. A character outside ASCII that is
/// not a letter or digit may be punctuation to it or not.
fn opens(mark: u8, before: Option<char>, after: Option<char>) -> (bool, bool) {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Space,
        Punctuation,
        Other,
    }
    let kinds = |c: Option<char>| -> &'static [Kind] {
        match c {
            None => &[Kind::Space],
            Some(c) if c.is_whitespace() => &[Kind::Space],
            Some(c) if c.is_ascii_punctuation() => &[Kind::Punctuation],
            Some(c) if c.is_alphanumeric() => &[Kind::Other],
            Some(_) => &[Kind::Punctuation, Kind::Other],
        }
    };
    // Other delimiters around a run let it open, as GFM has it.
    let beside = mark != b'~' && matches!(after, Some('*' | '_' | '~'));
    let flanks = |after: Kind, before: Kind| {
        after == Kind::Other || (after == Kind::Punctuation && before != Kind::Other) || beside
    };
    let (mut any, mut all) = (false, true);
    for &a in kinds(after) {
        for &b in kinds(before) {
            let mut can = flanks(a, b);
            // `_` does not work inside a word.
            can &= mark != b'_' || b != Kind::Other;
            any |= can;
            all &= can;
        }
    }
    (any, all)
}

/// The length of the link destination `rest` starts with, when nothing in it
/// could be part of a pair.
fn destination(rest: &[u8]) -> Option<usize> {
    if rest.first() != Some(&b'(') {
        return None;
    }
    for (at, &byte) in rest.iter().enumerate().skip(1) {
        match byte {
            b')' => return Some(at + 1),
            b'_' if rest[at - 1].is_ascii_alphanumeric()
                && rest.get(at + 1).is_some_and(u8::is_ascii_alphanumeric) => {}
            b' ' | b'\t' | b'(' | b'"' | b'\'' | b'`' | b'$' | b'<' | b'\\' | b'*' | b'_'
            | b'~' => return None,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use markdown::mdast::Node;

    /// Each kind of nesting, `levels` deep.
    fn deep(levels: usize) -> Vec<(&'static str, String)> {
        let many = |part: &str| part.repeat(levels);
        let third = |part: &str| part.repeat(levels / 3);
        vec![
            ("quotes", many("> ") + "x"),
            ("bullets", many("- ") + "x"),
            ("numbers", many("1. ") + "x"),
            ("stars", many("*a ") + &many("a* ")),
            ("strong", many("**a ") + &many("a** ")),
            ("underscores", many("_a ") + &many("a_ ")),
            ("tildes", many("~~a ") + &many("a~~ ")),
            ("divs", many("<div>") + "x" + &many("</div>")),
            ("open divs", many("<div>\n\n") + "x"),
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
        ]
    }

    #[test]
    fn deep_texts_become_one_code_block_on_a_small_stack() {
        let worker = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                for (kind, text) in deep(10_000) {
                    let shown = shallow(&text);
                    let Cow::Owned(shown) = shown else {
                        panic!("{kind} passed");
                    };
                    assert_eq!(shown, format!("```\n{text}\n```"), "{kind}");
                    let tree = markdown::to_mdast(&shown, &options()).unwrap();
                    assert!(matches!(
                        tree.children().map(Vec::as_slice),
                        Some([Node::Code(code)]) if code.value == text
                    ));
                }
                // Lists nested by indentation.
                let lists: String = (0..200).map(|i| "  ".repeat(i) + "- x\n").collect();
                assert!(is_deep(&lists));
            });
        worker.unwrap().join().unwrap();
    }

    #[test]
    fn the_fence_is_longer_than_any_run_inside() {
        let text = format!("a `````\n{}", "> ".repeat(100));
        assert_eq!(shallow(&text), format!("``````\n{text}\n``````"));
    }

    #[test]
    fn a_fence_that_only_looks_like_one_hides_nothing() {
        let deep = "> ".repeat(100) + "x";
        for before in [
            "    ```",
            "text\n    ```",
            "<!--\n\n```\n-->",
            "<div>\n```\n",
            "$$\n```\n$$",
            "[a]: u \"\n```\n\"",
            "- a\n  ```\n",
            "> ```\n",
            " ```\n      ```\n```",
            "  ```\nb\n  ```",
            "```a`b",
        ] {
            assert!(is_deep(&format!("{before}\n{deep}")), "{before:?}");
        }
        for text in [
            format!("```\n{deep}\n```"),
            format!("- a\n\n  ```sh\n  {deep}\n  ```"),
            format!("> ~~~\n> {deep}\n> ~~~"),
        ] {
            assert!(!is_deep(&text), "{text}");
        }
    }

    #[test]
    fn pairs_that_only_look_closed_do_not_hide_depth() {
        let (open, close) = ("*a ".repeat(100), "a* ".repeat(100));
        for between in [
            "*x www.a.b/c* ",
            "*x `y* ` ",
            "*x [y*](u) ",
            "*x <a t=\"y* \"> ",
            "*x **y* ",
            "_x *a_ b* ",
            "a .*a ",
        ] {
            let text = format!("{}{close}{close}", format!("*a {between}").repeat(100));
            assert!(is_deep(&text), "{between:?}");
        }
        assert!(is_deep(&format!("{open}`</b>` {close}")));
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
        let bold = "- **see [the docs](https://a.example/x)** and **`use`** it\n".repeat(200);
        for text in [
            readme, changelog, &nested, &pointers, &table, details, &bold,
        ] {
            assert!(
                matches!(shallow(text), Cow::Borrowed(_)),
                "{}",
                &text[..text.len().min(200)]
            );
        }
    }

    fn options() -> markdown::ParseOptions {
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_text = true;
        options.constructs.math_flow = true;
        options
    }

    /// How deep the parser's tree is, without recursion, and takes it apart so
    /// dropping it does not recurse either.
    fn true_depth(text: &str) -> usize {
        // The parser panics on some inputs; the views catch that too.
        let parsed = std::panic::catch_unwind(|| markdown::to_mdast(text, &options()));
        let Ok(Ok(tree)) = parsed else {
            return 0;
        };
        let mut deepest = 0;
        let mut nodes = vec![(tree, 0)];
        while let Some((mut node, depth)) = nodes.pop() {
            // What the pass counts: not lists' items, roots or paragraphs.
            let depth = depth
                + usize::from(matches!(
                    node,
                    Node::Blockquote(_)
                        | Node::ListItem(_)
                        | Node::FootnoteDefinition(_)
                        | Node::Emphasis(_)
                        | Node::Strong(_)
                        | Node::Delete(_)
                ));
            deepest = deepest.max(depth);
            if let Some(children) = node.children_mut() {
                nodes.extend(std::mem::take(children).into_iter().map(|n| (n, depth)));
            }
        }
        deepest
    }

    #[test]
    fn random_texts_are_never_counted_below_their_depth() {
        const PARTS: &[&str] = &[
            "> ", "- ", "1. ", "*a ", "a* ", "**a ", "a** ", "_a ", "a_ ", "~~a ", "a~~ ", "*",
            "_", "**", "~", "a", " ", " ", "\n", "  ", "`", "[", "]", "(u)", ".", "\\", "é",
            "\u{301}", "。", "<b>", "</b>", "\n\n", "```", "$", "(", ")", "@", "www.", "://", "|",
            "<a x=\"", "\">", "![",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        const PAIRS: &[(&str, &str)] = &[
            ("*a ", " a*"),
            ("**a ", " a**"),
            ("_a ", " a_"),
            ("~~a ", " a~~"),
            ("***a ", " a***"),
            ("*a [b](u) ", " [b](u) a*"),
            ("*`b` ", " `b`a*"),
            ("**é ", " é**"),
            ("*(", ")*"),
        ];
        let mut over = 0;
        for round in 0..200 {
            // A few of the parts at a time, so they pile up.
            let few: Vec<&str> = (0..2 + next(6)).map(|_| PARTS[next(PARTS.len())]).collect();
            let pairs: Vec<_> = (0..1 + next(3)).map(|_| PAIRS[next(PAIRS.len())]).collect();
            let noise = 2 + next(60);
            let mut text = String::new();
            let mut closers = Vec::new();
            for _ in 0..50 + next(300) {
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
            let truth = true_depth(&text);
            if truth > MAX_DEPTH {
                over += 1;
                assert!(is_deep(&text), "{truth} deep: {text:?}");
            }
        }
        assert!(over > 20, "only {over} texts were deep");
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "times the release build")]
    fn a_megabyte_takes_under_ten_milliseconds() {
        let text = include_str!("../../../CHANGELOG.md")
            .repeat(1_000_000 / include_str!("../../../CHANGELOG.md").len() + 1);
        for text in [
            &text,
            &"*a ".repeat(350_000),
            &"- **a** `b` <c>\n".repeat(65_000),
        ] {
            let started = std::time::Instant::now();
            let _ = std::hint::black_box(is_deep(std::hint::black_box(text)));
            let took = started.elapsed();
            println!("{} bytes in {took:?}", text.len());
            assert!(took < std::time::Duration::from_millis(10), "{took:?}");
        }
    }
}
