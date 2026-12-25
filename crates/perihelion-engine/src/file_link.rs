//! Links in replies that name a file: `src/a.rs:12`, `/home/me/b.md#L3`, `file://…`.

/// A link that names a file, and the place in it.
#[derive(Debug, PartialEq, Eq)]
pub struct FileLink {
    /// As written, percent-decoded: absolute, under `~/`, or relative to the chat's folder.
    pub path: String,
    pub line: Option<u32>,
    pub column: u32,
}

/// The file `url` names, or `None` for a web page, another scheme, a network
/// path or an anchor.
pub fn parse_file_link(url: &str) -> Option<FileLink> {
    let url = url.trim();
    let url = match url.strip_prefix("file://") {
        Some(rest) => {
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            // Another host's file is not on this computer.
            if !rest.starts_with('/') {
                return None;
            }
            rest
        }
        None => url,
    };
    let (path, anchor) = url.split_once('#').unwrap_or((url, ""));
    let (path, mut line, mut column) = split_position(path);
    if let Some(rest) = anchor.strip_prefix(['L', 'l']) {
        let mut parts = rest.split(['C', 'c', '-']);
        line = parts.next().and_then(|n| n.parse().ok()).or(line);
        if rest.contains(['C', 'c']) {
            column = parts.next().and_then(|n| n.parse().ok()).unwrap_or(column);
        }
    }
    // A colon before the first slash is a scheme, save for a Windows drive.
    let first = path.split(['/', '\\']).next().unwrap_or_default();
    let drive = first.len() == 2 && first.ends_with(':');
    if first.contains(':') && !drive {
        return None;
    }
    // `tel:123` is another scheme's address, `Makefile:12` a file.
    if line.is_some() && path.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    let path = percent_decode(path)?;
    if path.is_empty()
        || path.starts_with("//")
        || path.starts_with("\\\\")
        || path.ends_with('/')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    Some(FileLink { path, line, column })
}

/// Whether the system may be handed `url`: a web or mail address. Anything else, a
/// `file:` address or a path, could start an app or a script.
pub fn is_web_link(url: &str) -> bool {
    ["http://", "https://", "mailto:"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// Takes `:12`, `:12:3` or `:12-20` off the end.
fn split_position(path: &str) -> (&str, Option<u32>, u32) {
    let number = |text: &str| text.parse::<u32>().ok();
    let Some((head, last)) = path.rsplit_once(':') else {
        return (path, None, 1);
    };
    if let Some((first, end)) = last.split_once('-') {
        return match (number(first), number(end)) {
            (Some(line), Some(_)) => (head, Some(line), 1),
            _ => (path, None, 1),
        };
    }
    let Some(last) = number(last) else {
        return (path, None, 1);
    };
    match head.rsplit_once(':') {
        Some((head, line)) if number(line).is_some() => (head, number(line), last),
        _ => (head, Some(last), 1),
    }
}

/// `None` when the escapes do not spell UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_and_mail_addresses_leave_the_app() {
        for url in ["http://a.dev", "HTTPS://a.dev/x", "MailTo:a@a.dev"] {
            assert!(is_web_link(url), "{url}");
        }
        for url in [
            "file:///Applications/Calculator.app/",
            "FILE:///tmp/evil.command",
            "file://LOCALHOST/tmp/evil.command",
            "file:/tmp/evil.command",
            "/tmp/evil.app/",
            "evil.app/",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_web_link(url), "{url}");
        }
    }

    #[test]
    fn reads_the_file_and_the_place_a_link_names() {
        let link = |url| parse_file_link(url).map(|l| (l.path, l.line, l.column));
        let is = |url, path: &str, line, column| {
            assert_eq!(link(url), Some((path.to_string(), line, column)), "{url}");
        };
        is("src/a.rs", "src/a.rs", None, 1);
        is("a.rs:12", "a.rs", Some(12), 1);
        is("src/a.rs:12:3", "src/a.rs", Some(12), 3);
        is("src/a.rs:12-20", "src/a.rs", Some(12), 1);
        is("docs/b.md#L3C5-L9", "docs/b.md", Some(3), 5);
        is("docs/b.md#part", "docs/b.md", None, 1);
        is(
            "file:///tmp/My%20File.txt#L2",
            "/tmp/My File.txt",
            Some(2),
            1,
        );
        is("~/notes.md", "~/notes.md", None, 1);
        is("C:\\a\\b.txt:4", "C:\\a\\b.txt", Some(4), 1);
        for url in [
            "https://example.com/a.rs",
            "mailto:a@example.com",
            "tel:123",
            "file://server/share/a",
            "//server/share/a",
            "#section",
            "src/",
            "a%00b",
        ] {
            assert_eq!(parse_file_link(url), None, "{url}");
        }
    }
}
