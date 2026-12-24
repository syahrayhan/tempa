//! Choices for the browser pane.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::preview::normalize_address;

/// Page zoom steps in percent.
pub const BROWSER_ZOOM_LEVELS: [u16; 17] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];

/// The next zoom step above or below `current`, stopping at the ends.
pub fn step_zoom(current: u16, zoom_in: bool) -> u16 {
    let mut levels = BROWSER_ZOOM_LEVELS.into_iter();
    let next = if zoom_in {
        levels.find(|&level| level > current)
    } else {
        levels.rfind(|&level| level < current)
    };
    next.unwrap_or(current)
}

/// Whether a custom search URL is an http(s) URL with `%s` where the query
/// goes. `%s` in the host or credentials is rejected: the query would never
/// reach a search page.
pub fn is_search_template(template: &str) -> bool {
    let Some(rest) = template
        .strip_prefix("https://")
        .or_else(|| template.strip_prefix("http://"))
    else {
        return false;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    !authority.is_empty()
        && !authority.contains("%s")
        && !template.contains(char::is_whitespace)
        && path.contains("%s")
}

/// `query` percent-encoded, as `encodeURIComponent` does.
fn encode_query(query: &str) -> String {
    query
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Schemes that name something other than a web page.
const NON_WEB_SCHEMES: [&str; 14] = [
    "about",
    "blob",
    "chrome",
    "data",
    "file",
    "ftp",
    "javascript",
    "mailto",
    "sms",
    "ssh",
    "tel",
    "view-source",
    "ws",
    "wss",
];

/// The part before the first `:` when it reads as a URL scheme.
fn scheme(input: &str) -> Option<String> {
    let (scheme, _) = input.split_once(':')?;
    let mut chars = scheme.chars();
    (chars.next()?.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)))
    .then(|| scheme.to_ascii_lowercase())
}

/// Splits a trailing `:port` off a host.
fn split_port(host: &str) -> (&str, bool) {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, true)
        }
        _ => (host, false),
    }
}

/// `localhost` or a name under it.
fn is_localhost_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost")
}

/// A `localhost` name or an IP address.
fn is_address_host(host: &str) -> bool {
    is_localhost_name(host)
        || host.parse::<Ipv4Addr>().is_ok()
        || host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .is_some_and(|host| host.parse::<Ipv6Addr>().is_ok())
}

/// `user@domain` and nothing else.
fn is_bare_email(input: &str) -> bool {
    if input.contains(|c: char| c.is_whitespace() || ":/?#\\".contains(c)) {
        return false;
    }
    let Some((user, domain)) = input.split_once('@') else {
        return false;
    };
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    !user.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && domain.split('.').all(|label| !label.is_empty())
        && domain
            .rsplit('.')
            .next()
            .and_then(|label| label.chars().next())
            .is_some_and(char::is_alphabetic)
}

/// What the address bar does with `input`: the address it names, else a
/// search for it with `template`. `None` for empty input and for schemes the
/// pane does not open, such as `javascript:`.
pub fn address_or_search(input: &str, template: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let search = || Some(template.replace("%s", &encode_query(trimmed)));
    let port = trimmed.strip_prefix(':').unwrap_or(trimmed);
    let has_authority = trimmed
        .split_once("://")
        .is_some_and(|(before, _)| scheme(&format!("{before}:")).is_some());
    if has_authority
        || trimmed.starts_with("about:")
        || (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
    {
        return Some(normalize_address(trimmed));
    }
    let relative = trimmed
        .strip_prefix("//")
        .filter(|rest| rest.starts_with(|c: char| !c.is_whitespace() && !"/?#\\".contains(c)));
    let address = relative.unwrap_or(trimmed);
    let authority = &address[..address.find(['/', '?', '#']).unwrap_or(address.len())];
    let (host, has_port) = split_port(authority.rsplit('@').next().unwrap_or(authority));
    if address.contains(char::is_whitespace) {
        // Text with spaces is a search unless it starts with localhost, or an
        // IP address and a port, then a path, query or fragment.
        let local = authority.len() < address.len()
            && !authority.contains('@')
            && if has_port {
                is_address_host(host)
            } else {
                is_localhost_name(host)
            };
        return if local {
            Some(normalize_address(address))
        } else {
            search()
        };
    }
    // "host:port" reads like a scheme, so it is checked before one.
    let host_and_port = !authority.contains('@') && split_port(authority).1;
    if let Some(scheme) = scheme(trimmed) {
        if NON_WEB_SCHEMES.contains(&scheme.as_str()) {
            return None;
        }
        if scheme == "http" || scheme == "https" {
            return Some(trimmed.to_owned());
        }
        if !host_and_port {
            return search();
        }
    }
    if relative.is_none() && is_bare_email(address) && !address.ends_with("localhost") {
        return search();
    }
    let dotted = {
        let name = host.strip_suffix('.').unwrap_or(host);
        name.contains('.') && name.split('.').all(|label| !label.is_empty())
    };
    if has_port || is_address_host(host) || dotted {
        Some(normalize_address(address))
    } else {
        search()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_open_and_everything_else_searches() {
        let typed = |input| address_or_search(input, "https://find.test/?q=%s");
        for (input, address) in [
            ("3000", "http://localhost:3000"),
            (":8080", "http://localhost:8080"),
            ("localhost", "http://localhost"),
            ("localhost:3000/a b", "http://localhost:3000/a b"),
            ("127.0.0.1:9", "http://127.0.0.1:9"),
            ("myhost:8080", "https://myhost:8080"),
            ("example.com/path", "https://example.com/path"),
            ("//example.com", "https://example.com"),
            (" https://a.b ", "https://a.b"),
            ("about:blank", "about:blank"),
            ("file:///tmp/a.html", "file:///tmp/a.html"),
        ] {
            assert_eq!(typed(input).as_deref(), Some(address), "{input}");
        }
        for (input, query) in [
            ("rust borrow checker", "rust%20borrow%20checker"),
            ("tempa", "tempa"),
            ("std::vector", "std%3A%3Avector"),
            ("alice@example.com", "alice%40example.com"),
            ("16:9/4:3 ratio", "16%3A9%2F4%3A3%20ratio"),
            (
                "10.0.0.0/8 vs 172.16.0.0/12",
                "10.0.0.0%2F8%20vs%20172.16.0.0%2F12",
            ),
            ("a&b=c#d", "a%26b%3Dc%23d"),
        ] {
            assert_eq!(
                typed(input),
                Some(format!("https://find.test/?q={query}")),
                "{input}"
            );
        }
        for input in [
            "",
            "  ",
            "javascript:alert(1)",
            "mailto:a@b.co",
            "data:text/html,x",
        ] {
            assert_eq!(typed(input), None, "{input}");
        }
    }

    #[test]
    fn a_custom_search_url_keeps_the_query_out_of_the_host() {
        assert!(is_search_template("https://example.com/search?q=%s"));
        assert!(is_search_template("http://localhost:8080/%s"));
        for template in [
            "https://example.com/search",
            "https://%s.example.com/?q=1",
            "https://%s@example.com/",
            "https://example.com%s",
            "ftp://example.com/%s",
            "example.com/?q=%s",
        ] {
            assert!(!is_search_template(template), "{template}");
        }
    }

    #[test]
    fn zoom_moves_one_step_and_stops_at_the_ends() {
        assert_eq!(step_zoom(100, true), 110);
        assert_eq!(step_zoom(100, false), 90);
        assert_eq!(step_zoom(105, false), 100);
        assert_eq!(step_zoom(500, true), 500);
        assert_eq!(step_zoom(25, false), 25);
    }
}
