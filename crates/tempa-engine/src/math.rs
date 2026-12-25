//! Finds the LaTeX in Markdown and hides it from the Markdown parser.
//!
//! The delimiters and what stays text follow T3 Code (`remark-math` with its
//! patched tokenizer): `$…$`, `$$…$$`, `\(…\)`, `\[…\]` and fenced `math`
//! outside code. Each formula becomes a marked `$…$` of hex digits, which no
//! Markdown rule can take apart, and every other dollar sign is escaped.
//!
//! The text comes from an agent. Every loop moves forward and every search for
//! an end is paid for from one budget, so the work is linear in the text.

use std::borrow::Cow;
use std::ops::Range;

/// Longer formulas stay text.
pub const MAX_FORMULA: usize = 2_000;
/// Longer texts are left alone.
const MAX_SOURCE: usize = 256 * 1024;
/// How deep link labels are looked into.
const MAX_NESTING: u8 = 2;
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

/// `source` with its formulas hidden. Unchanged when it has none, or when it is
/// too long or too tangled to look through.
pub fn hide(source: &str) -> Cow<'_, str> {
    if source.len() > MAX_SOURCE || !may_contain_math(source) {
        return Cow::Borrowed(source);
    }
    let mut scan = Scan {
        text: source,
        bytes: source.as_bytes(),
        budget: 64 * 1024 + 32 * source.len(),
        definitions: definitions(source),
        edits: Vec::new(),
    };
    scan.blocks();
    if scan.budget == 0 || scan.edits.is_empty() {
        return Cow::Borrowed(source);
    }
    let mut out = String::with_capacity(source.len());
    let mut done = 0;
    for (range, with) in scan.edits {
        out.push_str(&source[done..range.start]);
        out.push_str(&with);
        done = range.end;
    }
    out.push_str(&source[done..]);
    Cow::Owned(out)
}

/// The link reference definitions, first one wins.
fn definitions(source: &str) -> Vec<(String, String)> {
    if !source.contains("]:") {
        return Vec::new();
    }
    let mut found: Vec<(String, String)> = Vec::new();
    for line in source.lines() {
        let rest = line.trim_start_matches([' ', '\t', '>']);
        let Some((label, url)) = rest
            .strip_prefix('[')
            .and_then(|rest| rest.split_once("]:"))
        else {
            continue;
        };
        let label = label.to_lowercase();
        if let Some(url) = url.split_whitespace().next()
            && found.len() < 256
            && !found.iter().any(|(known, _)| *known == label)
        {
            found.push((label, url.to_owned()));
        }
    }
    found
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
    let opens = matches!(mark, b'`' | b'~')
        && length >= 3
        && !(mark == b'`' && content[length..].contains('`'));
    opens.then_some((mark, length))
}

struct Scan<'a> {
    text: &'a str,
    bytes: &'a [u8],
    /// Bytes that searches may still look at.
    budget: usize,
    definitions: Vec<(String, String)>,
    /// In order, without overlap.
    edits: Vec<(Range<usize>, String)>,
}

impl Scan<'_> {
    fn pay(&mut self) -> bool {
        self.budget = self.budget.saturating_sub(1);
        self.budget > 0
    }

    fn line_end(&self, at: usize) -> usize {
        self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |n| at + n)
    }

    /// Splits the text into what stays as it is, display blocks, and runs of
    /// prose whose inline formulas may cross lines.
    fn blocks(&mut self) {
        let mut at = 0;
        // Where the prose that is not looked through yet starts.
        let mut prose: Option<usize> = None;
        let (mut blank, mut in_list, mut indented) = (true, false, false);
        while at < self.text.len() && self.budget > 0 {
            let end = self.line_end(at);
            let line = &self.text[at..end];
            let prefix = prefix_len(line);
            let content = line[prefix..].trim_end();
            let quoted = line.trim_start().starts_with('>');
            let item = line[..prefix].contains(['-', '*', '+', '.', ')']);
            // shortcut: indented code inside a list item, and the later lines of an
            // HTML block, are read as prose; agents fence their code.
            let code_indent =
                !quoted && !in_list && (line.starts_with("    ") || line.starts_with('\t'));
            indented = code_indent && (blank || indented);
            let mut next = end + 1;

            let definition = content.starts_with('[') && content.contains("]:");
            let html = content.strip_prefix('<').is_some_and(|rest| {
                rest.starts_with(['/', '!']) || rest.starts_with(|c: char| c.is_ascii_alphabetic())
            }) && !content.contains("://");
            if content.is_empty() || indented || definition || html {
                self.prose(prose.take(), at);
            } else if let Some((mark, length)) = fence(content) {
                self.prose(prose.take(), at);
                next = self.code_fence(at, prefix, mark, length);
            } else if let Some((after, range, source)) = self.display_block(at, prefix) {
                // First what comes before, so the edits stay in order.
                self.prose(prose.take(), at);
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
            blank = content.is_empty();
            if item {
                in_list = true;
            } else if !blank && !line.starts_with([' ', '\t']) {
                in_list = false;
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

    /// Skips the code block that starts at `at`, or hides it when it is math.
    /// Returns where the text goes on.
    fn code_fence(&mut self, at: usize, prefix: usize, mark: u8, length: usize) -> usize {
        let open_end = self.line_end(at);
        let opening = &self.text[at..open_end];
        let math = opening[prefix + length..]
            .split_whitespace()
            .next()
            .is_some_and(|lang| lang == "math");
        let head = &opening[..prefix];
        let mut body = opening[prefix..].trim_end().to_owned();
        let mut line = open_end + 1;
        while line < self.text.len() {
            let end = self.line_end(line);
            let Some(rest) = unprefixed(&self.text[line..end], head) else {
                // The quote ended, and the block with it.
                return line;
            };
            let rest = rest.trim_end();
            let closing = rest.trim_start_matches(' ');
            body.push('\n');
            body.push_str(rest);
            if closing.len() >= length
                && rest.len() - closing.len() <= 3
                && closing.bytes().all(|b| b == mark)
            {
                if math && body.len() <= MAX_FORMULA {
                    self.block(at + prefix..end, head, &body);
                }
                return end + 1;
            }
            line = end + 1;
        }
        self.text.len()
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
            let next = self.bytes.get(at + 1).copied();
            match self.bytes[at] {
                b'\\' if matches!(next, Some(b'(' | b'[')) => match self.tex_end(at, range.end) {
                    Some(end) => {
                        self.formula(at..end);
                        at = end;
                    }
                    None => at += 2,
                },
                b'\\' => at += 2,
                b'`' => at = self.code_span(at, range.end),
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
                b'$' => match self.dollar_end(at, range.end) {
                    Some(end) => {
                        self.formula(at..end);
                        at = end;
                    }
                    None => {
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

    fn escape_all(&mut self, range: Range<usize>) {
        let mut at = range.start;
        while at < range.end {
            match self.bytes[at] {
                b'\\' => at += 1,
                b'$' => self.edits.push((at..at, "\\".into())),
                _ => {}
            }
            at += 1;
        }
    }

    fn formula(&mut self, range: Range<usize>) {
        let line = self.text[..range.start].rfind('\n').map_or(0, |n| n + 1);
        let head = &self.text[line..range.start];
        // The lines of a quote lose their markers.
        let mut source = String::new();
        for (ix, part) in self.text[range.clone()].split('\n').enumerate() {
            if ix > 0 {
                source.push('\n');
            }
            let quoted = head.trim_start().starts_with('>');
            source.push_str(if ix > 0 && quoted {
                unprefixed(part, &head[..prefix_len(head)]).unwrap_or(part)
            } else {
                part
            });
        }
        let display = Formula::new(source.clone()).display;
        let alone = prefix_len(head) == head.len()
            && self.text[range.end..self.line_end(range.end)]
                .trim()
                .is_empty();
        if display && alone {
            let head = head.to_owned();
            self.block(range, &head, &source);
            return;
        }
        // Two formulas must not run into one `$$`.
        let touching = (self.edits.last())
            .is_some_and(|(last, with)| last.end == range.start && with.ends_with('$'));
        let apart = if touching { "\u{200b}" } else { "" };
        let with = format!("{apart}${}$", token(&source));
        self.edits.push((range, with));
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

    /// Past the code span at `at`, or past its backticks when it never ends.
    fn code_span(&mut self, at: usize, end: usize) -> usize {
        let size = self.run(at, b'`');
        let mut i = at + size;
        while i < end && self.pay() {
            if self.bytes[i] == b'`' {
                let run = self.run(i, b'`');
                if run == size {
                    return i + run;
                }
                i += run;
            } else {
                i += 1;
            }
        }
        at + size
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
        let mut depth = 0usize;
        let mut i = at;
        while i < end && self.pay() {
            match self.bytes[i] {
                b'\\' => i += 1,
                b'`' => {
                    i = self.code_span(i, end);
                    continue;
                }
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

    fn defined(&self, name: Range<usize>) -> Option<String> {
        if self.definitions.is_empty() || name.len() > 999 {
            return None;
        }
        let name = self.text[name].to_lowercase();
        (self.definitions.iter())
            .find(|(known, _)| *known == name)
            .map(|(_, url)| url.clone())
    }

    /// The URL from `at` to the `)` that ends it, and where the link ends.
    fn destination(&mut self, at: usize, end: usize) -> Option<(String, usize)> {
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
                        return Some((url.to_owned(), i + 1));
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
    fn literal_label(&self, link: &Link) -> bool {
        let label = &self.text[link.label.clone()];
        if !label.contains('$') || link.url.contains("://") {
            return false;
        }
        let url = percent_decoded(&link.url);
        // Without `:12` or `#L12`.
        let path = url.split('#').next().unwrap_or_default();
        let path = path.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':');
        let label = unescaped(label);
        path.ends_with(&label) || url.ends_with(&label)
    }
}

struct Link {
    label: Range<usize>,
    url: String,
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
            && let Some((number, after)) =
                rest.strip_prefix('#').and_then(|rest| rest.split_once(';'))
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
            // Only escapes were added, which Markdown shows as written.
            assert_eq!(hide(prose).replace("\\$", "$"), prose);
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
    fn hostile_text_ends_soon_and_stays_whole() {
        let started = std::time::Instant::now();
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
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        let long = format!("${}$", "x".repeat(MAX_FORMULA));
        is(&long, &[]);
        assert!(matches!(hide(&"$x$ ".repeat(MAX_SOURCE)), Cow::Borrowed(_)));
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
