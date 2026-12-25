//! Just enough HTML reading for a published page: where its tags, text and
//! scripts are, so the checks look at what a browser would run or show.

use std::ops::Range;

pub(super) enum Part {
    /// Text between tags, as written.
    Text(Range<usize>),
    /// An opening or closing tag and where each attribute's value is.
    Tag {
        name: String,
        attrs: Vec<(String, Range<usize>)>,
        /// Just past the `>`.
        end: usize,
    },
    /// What `script`, `style`, `textarea` or `title` holds.
    Raw { element: String, body: Range<usize> },
}

const RAW: [&str; 4] = ["script", "style", "textarea", "title"];

pub(super) fn parts(html: &str) -> Vec<Part> {
    let bytes = html.as_bytes();
    let mut parts = Vec::new();
    let (mut at, mut text_from) = (0, 0);
    while at < bytes.len() {
        let next = bytes.get(at + 1).copied().unwrap_or(0);
        if bytes[at] != b'<' || !(next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
        {
            at += 1;
            continue;
        }
        if text_from < at {
            parts.push(Part::Text(text_from..at));
        }
        if html[at..].starts_with("<!--") {
            at = html[at + 4..]
                .find("-->")
                .map_or(bytes.len(), |end| at + 4 + end + 3);
        } else if matches!(next, b'!' | b'?') {
            at = html[at..].find('>').map_or(bytes.len(), |end| at + end + 1);
        } else {
            let closing = next == b'/';
            let (name, attrs, end) = tag(html, at + 1 + usize::from(closing));
            at = end;
            let raw = !closing && RAW.contains(&name.as_str());
            parts.push(Part::Tag {
                name: name.clone(),
                attrs,
                end,
            });
            if raw {
                let body_end = close_of(html, at, &name);
                parts.push(Part::Raw {
                    element: name,
                    body: at..body_end,
                });
                at = body_end;
            }
        }
        text_from = at;
    }
    if text_from < bytes.len() {
        parts.push(Part::Text(text_from..bytes.len()));
    }
    parts
}

/// Where `</name` starts at or after `from`, or the end.
fn close_of(html: &str, from: usize, name: &str) -> usize {
    let bytes = html.as_bytes();
    (from..bytes.len())
        .find(|&i| {
            bytes[i..].starts_with(b"</")
                && bytes
                    .get(i + 2..i + 2 + name.len())
                    .is_some_and(|tag| tag.eq_ignore_ascii_case(name.as_bytes()))
        })
        .unwrap_or(bytes.len())
}

/// The tag whose name starts at `at`: its name, attributes and end.
fn tag(html: &str, mut at: usize) -> (String, Vec<(String, Range<usize>)>, usize) {
    let bytes = html.as_bytes();
    let space = |b: u8| b.is_ascii_whitespace() || b == b'/';
    let word = |from: usize, stop: &[u8]| {
        (from..bytes.len())
            .find(|&i| space(bytes[i]) || stop.contains(&bytes[i]))
            .unwrap_or(bytes.len())
    };
    let end = word(at, b">");
    let name = html[at..end].to_ascii_lowercase();
    at = end;
    let mut attrs = Vec::new();
    loop {
        while at < bytes.len() && space(bytes[at]) {
            at += 1;
        }
        if at >= bytes.len() {
            return (name, attrs, at);
        }
        if bytes[at] == b'>' {
            return (name, attrs, at + 1);
        }
        let key_end = word(at + 1, b"=>");
        let key = html[at..key_end].to_ascii_lowercase();
        at = key_end;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if bytes.get(at) != Some(&b'=') {
            attrs.push((key, at..at));
            continue;
        }
        at += 1;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let value = match bytes.get(at) {
            Some(&quote @ (b'"' | b'\'')) => {
                let start = at + 1;
                let end = bytes[start..]
                    .iter()
                    .position(|&b| b == quote)
                    .map_or(bytes.len(), |i| start + i);
                at = (end + 1).min(bytes.len());
                start..end
            }
            _ => {
                let start = at;
                at = (at..bytes.len())
                    .find(|&i| bytes[i].is_ascii_whitespace() || bytes[i] == b'>')
                    .unwrap_or(bytes.len());
                start..at
            }
        };
        attrs.push((key, value));
    }
}

/// The character references pages commonly write, decoded.
pub(super) fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let named = rest[1..].find(';').filter(|&end| end <= 8).and_then(|end| {
            let name = &rest[1..1 + end];
            let decoded = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => name.strip_prefix('#').and_then(|number| {
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => number.parse().ok(),
                    };
                    code.and_then(char::from_u32)
                }),
            };
            decoded.map(|c| (c, end + 2))
        });
        match named {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Elements that start a new line of visible text.
const BLOCKS: [&str; 24] = [
    "address",
    "article",
    "br",
    "caption",
    "dd",
    "div",
    "dt",
    "figcaption",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "li",
    "nav",
    "p",
    "pre",
    "section",
    "table",
    "tr",
    "ul",
];

/// The text a reader sees in the page as written, at most `limit` characters.
/// What a script writes is not in it.
pub(super) fn visible_text(html: &str, limit: usize) -> String {
    let mut out = String::new();
    for part in parts(html) {
        match part {
            Part::Text(range) => out.push_str(&decode(&html[range])),
            Part::Tag { name, .. } if BLOCKS.contains(&name.as_str()) => out.push('\n'),
            // Cells and the like keep their words apart.
            Part::Tag { .. } => out.push(' '),
            Part::Raw { .. } => {}
        }
        if out.len() > limit * 4 {
            break;
        }
    }
    let lines: Vec<String> = out
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    lines.join("\n").chars().take(limit).collect()
}
