//! What a page may not hold, and the local images that are copied into it.

use std::collections::HashMap;
use std::io::Read as _;
use std::ops::Range;
use std::path::Path;

use super::markup::{Part, decode, parts};
use super::{MAX_IMAGE_BYTES, MAX_PAGE_BYTES, too_large};

/// The first `vh`, `vb` or `vmax` length of the page: the frame grows to fit,
/// so a size that follows the frame makes it grow again and again.
pub(super) fn viewport_height_unit(html: &str) -> Option<String> {
    for part in parts(html) {
        let found = match part {
            Part::Raw { element, body } if element == "style" => unit_in_css(&html[body]),
            Part::Raw { element, body } if element == "script" => unit_in_script(&html[body]),
            Part::Tag { attrs, .. } => attrs
                .iter()
                .filter(|(name, _)| name == "style")
                .find_map(|(_, value)| unit_in_css(&decode(&html[value.clone()]))),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Style a script writes, as markup inside its strings.
fn unit_in_script(script: &str) -> Option<String> {
    let lower = script.to_ascii_lowercase();
    let styles = lower.match_indices("style").filter_map(|(at, _)| {
        let tag = lower[..at].ends_with('<');
        let rest = &script[at + "style".len()..];
        if tag {
            rest.split_once('>')
                .map(|(_, body)| body.split("</").next().unwrap_or(body))
        } else {
            let value = rest.trim_start().strip_prefix('=')?.trim_start();
            let quote = value
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\'' | '`'))?;
            value[1..].split(quote).next()
        }
    });
    styles.into_iter().find_map(unit_in_css)
}

/// Looks past comments, strings and unquoted `url()` bodies, such as base64.
fn unit_in_css(css: &str) -> Option<String> {
    let bytes = css.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let joins = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'\\');
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => {
                at += 2;
                while bytes.get(at).is_some_and(|&b| word(b)) {
                    at += 1;
                }
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = css
                    .get(at + 2..)
                    .and_then(|rest| rest.find("*/"))
                    .map_or(bytes.len(), |end| at + 2 + end + 2);
                continue;
            }
            quote @ (b'"' | b'\'') => {
                at += 1;
                while at < bytes.len() && bytes[at] != quote && bytes[at] != b'\n' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
                continue;
            }
            b'u' | b'U'
                if bytes
                    .get(at..at + 4)
                    .is_some_and(|head| head.eq_ignore_ascii_case(b"url(")) =>
            {
                let body = at + 4;
                if !css[body..].trim_start().starts_with(['"', '\'']) {
                    at = css[body..].find(')').map_or(bytes.len(), |end| body + end);
                    continue;
                }
                at = body;
                continue;
            }
            b'0'..=b'9' | b'.' => {}
            _ => {
                at += 1;
                continue;
            }
        }
        // A number: not the tail of a name, a sign aside.
        let before = match at.checked_sub(1).map(|i| bytes[i]) {
            Some(b'+' | b'-') => at.checked_sub(2).map(|i| bytes[i]),
            other => other,
        };
        let start = at;
        while bytes
            .get(at)
            .is_some_and(|&b| b.is_ascii_digit() || b == b'.')
        {
            at += 1;
        }
        let digits = |from: usize| {
            bytes[from..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count()
        };
        if matches!(bytes.get(at), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(bytes.get(at + 1), Some(b'+' | b'-')));
            let exponent = digits((at + 1 + sign).min(bytes.len()));
            if exponent > 0 {
                at += 1 + sign + exponent;
            }
        }
        if before.is_some_and(joins) || !bytes[start..at].iter().any(u8::is_ascii_digit) {
            continue;
        }
        let unit: String = css[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .to_ascii_lowercase();
        let relative = unit.strip_prefix(['s', 'l', 'd']).unwrap_or(&unit);
        let end = at + unit.len();
        if matches!(relative, "vh" | "vb" | "vmax") && !bytes.get(end).is_some_and(|&b| word(b)) {
            return Some(css[start..end].to_owned());
        }
        at = end.max(at);
    }
    None
}

const IMAGE_TYPES: [(&str, &str); 9] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("svg", "image/svg+xml"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
];

fn image_type(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    IMAGE_TYPES
        .iter()
        .find(|(name, _)| *name == extension)
        .map(|(_, mime)| *mime)
}

/// One place the page names a local image: the span to replace and the path.
struct Reference {
    span: Range<usize>,
    path: String,
}

/// An absolute path or `file:` URL naming an image, without its fragment.
/// `//host/x.png` is a web address, not a path.
fn local_image(value: &str) -> Option<(usize, String)> {
    let value = value.split('#').next().unwrap_or(value);
    let path = value.strip_prefix("file://").unwrap_or(value);
    let local = path.starts_with('/') && !path.starts_with("//") && !path.contains(['\n', '\r']);
    (local && path.len() <= 2048 && image_type(path).is_some())
        .then(|| (value.len(), path.to_owned()))
}

/// The local images that quoted strings and `url()` of `code` name.
fn in_code(code: &str, offset: usize, found: &mut Vec<Reference>) {
    let mut push = |start: usize, value: &str| {
        if let Some((_, path)) = local_image(value) {
            found.push(Reference {
                span: offset + start..offset + start + value.len(),
                path,
            });
        }
    };
    for quote in ['"', '\'', '`'] {
        let marks: Vec<usize> = code.match_indices(quote).map(|(at, _)| at).collect();
        // Each mark may open a string: an apostrophe in prose must not shift the rest.
        for pair in marks.windows(2) {
            push(pair[0] + 1, &code[pair[0] + 1..pair[1]]);
        }
    }
    for (at, _) in code.match_indices("url(") {
        let rest = &code[at + 4..];
        let Some(end) = rest.find(')') else { continue };
        let value = rest[..end].trim();
        if !value.starts_with(['"', '\'']) {
            push(
                at + 4 + (rest[..end].len() - rest[..end].trim_start().len()),
                value,
            );
        }
    }
}

/// Text attributes are words to read, never image references.
fn plain_text_attr(name: &str) -> bool {
    matches!(name, "title" | "alt" | "placeholder") || name.starts_with("aria-")
}

fn references(html: &str) -> Vec<Reference> {
    let mut found = Vec::new();
    for part in parts(html) {
        match part {
            Part::Tag { attrs, .. } => {
                for (name, value) in attrs {
                    if plain_text_attr(&name) {
                        continue;
                    }
                    let text = &html[value.clone()];
                    match local_image(text) {
                        Some((_, path)) => found.push(Reference {
                            span: value,
                            path: decode(&path),
                        }),
                        None => in_code(text, value.start, &mut found),
                    }
                }
            }
            Part::Raw { element, body } if element == "script" || element == "style" => {
                in_code(&html[body.clone()], body.start, &mut found);
            }
            _ => {}
        }
    }
    found.sort_by_key(|reference| (reference.span.start, reference.span.end));
    // Quotes can be read two ways; the first of overlapping spans stands.
    let mut end = 0;
    found.retain(|reference| {
        let keep = reference.span.start >= end;
        if keep {
            end = reference.span.end;
        }
        keep
    });
    found
}

/// Whether the bytes are those of an image, so a renamed secret is never copied.
fn is_image(bytes: &[u8]) -> bool {
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    let at = |from: usize, magic: &[u8]| bytes.get(from..from + magic.len()) == Some(magic);
    if starts(b"\x89PNG")
        || starts(b"\xff\xd8\xff")
        || starts(b"GIF8")
        || starts(b"\0\0\x01\0")
        || (starts(b"BM") && at(6, b"\0\0\0\0"))
        || (starts(b"RIFF") && at(8, b"WEBP"))
        || at(4, b"ftypavif")
        || at(4, b"ftypavis")
        || at(4, b"ftypmif1")
    {
        return true;
    }
    // An SVG: its first element, after the prologue, is `<svg`.
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
    let mut rest = head.trim_start_matches('\u{feff}').trim_start();
    loop {
        let closed_by = if rest.starts_with("<?") {
            "?>"
        } else if rest.starts_with("<!--") {
            "-->"
        } else if rest.starts_with("<!DOCTYPE") || rest.starts_with("<!doctype") {
            ">"
        } else {
            return rest
                .strip_prefix("<svg")
                .is_some_and(|after| after.starts_with([' ', '\t', '\r', '\n', '/', '>']));
        };
        let Some((_, after)) = rest.split_once(closed_by) else {
            return false;
        };
        rest = after.trim_start();
    }
}

fn read_image(path: &str) -> Result<Option<Vec<u8>>, String> {
    let file = Path::new(path);
    // Asked before opening, so a pipe never blocks.
    if !std::fs::metadata(file).is_ok_and(|info| info.is_file()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(file).and_then(|file| {
        file.take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
    });
    if read.is_err() || !is_image(&bytes) {
        return Ok(None);
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "{path} is over 10 MiB; each local image must be at most 10 MiB."
        ));
    }
    Ok(Some(bytes))
}

/// The page with its local images as `data:` URIs. Only a full-access chat may
/// name one.
pub(super) fn inline_local_images(html: String, full_access: bool) -> Result<String, String> {
    let found = references(&html);
    if found.is_empty() {
        return Ok(html);
    }
    let listed = |paths: &[&str]| paths.join(", ");
    if !full_access {
        let mut paths: Vec<&str> = found.iter().map(|r| r.path.as_str()).collect();
        paths.dedup();
        return Err(format!(
            "Embed these images as data: URIs instead of local paths: {}. Only full-access \
             chats may pass a local image path.",
            listed(&paths)
        ));
    }
    let mut uris: HashMap<&str, Option<String>> = HashMap::new();
    let mut total = html.len();
    for reference in &found {
        if !uris.contains_key(reference.path.as_str()) {
            let uri = read_image(&reference.path)?.map(|bytes| {
                let mime = image_type(&reference.path).unwrap_or("application/octet-stream");
                format!("data:{mime};base64,{}", base64(&bytes))
            });
            uris.insert(&reference.path, uri);
        }
        if let Some(Some(uri)) = uris.get(reference.path.as_str()) {
            total += uri.len();
            if total > MAX_PAGE_BYTES {
                return Err(too_large());
            }
        }
    }
    let missing: Vec<&str> = uris
        .iter()
        .filter(|(_, uri)| uri.is_none())
        .map(|(path, _)| *path)
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "These local images could not be read: {}. Use absolute paths to existing image \
             files, or remove them.",
            listed(&missing)
        ));
    }
    let mut out = String::with_capacity(total);
    let mut from = 0;
    for reference in &found {
        if let Some(Some(uri)) = uris.get(reference.path.as_str()) {
            out.push_str(&html[from..reference.span.start]);
            out.push_str(uri);
            from = reference.span.end;
        }
    }
    out.push_str(&html[from..]);
    Ok(out)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(chunk.get(1).copied().unwrap_or(0)) << 8
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
