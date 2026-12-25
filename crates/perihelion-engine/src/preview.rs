//! Addresses for the browser pane: which page shows a worktree's running
//! app, how a typed address becomes a URL, and whether a URL points at this
//! machine (so the pane can wait for a dev server to start listening).

/// `template` with `$NAME` and `${NAME}` replaced by the values in `env`.
/// Names that are not in `env` are left as written.
pub fn expand_vars(template: &str, env: &[(String, String)]) -> String {
    let lookup = |name: &str| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, consumed) = if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match lookup(name).filter(|_| !name.is_empty()) {
            Some(value) => out.push_str(value),
            None => out.push_str(&rest[at..at + 1 + consumed]),
        }
        rest = &after[consumed..];
    }
    out.push_str(rest);
    out
}

/// `http://localhost:<PERIHELION_PORT>` for a worktree's variables, if it has a port.
pub fn default_preview_url(env: &[(String, String)]) -> Option<String> {
    env.iter()
        .find(|(key, _)| key == "PERIHELION_PORT")
        .map(|(_, port)| format!("http://localhost:{port}"))
}

/// The first address on this machine that `text` mentions, such as the
/// `Local: http://localhost:5173/` line a dev server prints. `0.0.0.0` and
/// `[::]` (listening on every interface) are opened as `localhost`.
pub fn find_local_url(text: &str) -> Option<String> {
    for (start, _) in text.match_indices("http") {
        let candidate = &text[start..];
        let end = candidate
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(candidate.len());
        let url = candidate[..end].trim_end_matches(['.', ',', ';', ')', ']', '/']);
        let Some((scheme, rest)) = url.split_once("://") else {
            continue;
        };
        if scheme != "http" && scheme != "https" {
            continue;
        }
        let (host, _) = split_host(rest);
        let host = match host {
            "0.0.0.0" | "[::]" => "localhost",
            other => other,
        };
        if !is_local_host(host) {
            continue;
        }
        let tail = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
        let port = split_host(rest)
            .1
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        return Some(format!("{scheme}://{host}{port}{tail}"));
    }
    None
}

/// Host and port of a URL on this machine, for checking whether a server
/// listens there yet. `None` for other hosts and for addresses that are not
/// `http` or `https`.
pub fn local_endpoint(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let (host, port) = split_host(rest);
    if !is_local_host(host) {
        return None;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = if host == "localhost" || host.ends_with(".localhost") {
        "127.0.0.1"
    } else {
        host
    };
    Some((host.to_owned(), port.unwrap_or(default_port)))
}

/// What the user typed in the address bar as a URL: `localhost:3000` and
/// bare ports become `http://localhost:…`, other bare hosts get `https://`.
/// Empty input stays empty.
pub fn normalize_address(input: &str) -> String {
    let input = input.trim();
    if input.is_empty() || input.contains("://") || input.starts_with("about:") {
        return input.to_owned();
    }
    if let Some(port) = input.strip_prefix(':').or(Some(input))
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return format!("http://localhost:{port}");
    }
    let (host, _) = split_host(input);
    if is_local_host(host) {
        format!("http://{input}")
    } else {
        format!("https://{input}")
    }
}

/// Host and optional port of the authority at the start of `rest` (the part
/// after `scheme://`).
fn split_host(rest: &str) -> (&str, Option<u16>) {
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.starts_with('[') {
        return match authority.find(']') {
            Some(end) => {
                let port = authority[end + 1..]
                    .strip_prefix(':')
                    .and_then(|p| p.parse().ok());
                (&authority[..=end], port)
            }
            None => (authority, None),
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => match port.parse() {
            Ok(port) => (host, Some(port)),
            Err(_) => (authority, None),
        },
        None => (authority, None),
    }
}

fn is_local_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "[::1]"
        || host.starts_with("127.")
}

/// Whether two addresses name the same page, ignoring a trailing `/`, as a
/// server adds when it answers `http://localhost:3000` at `http://localhost:3000/`.
pub fn same_page(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Vec<(String, String)> {
        vec![
            ("PERIHELION_PORT".into(), "50010".into()),
            ("PERIHELION_BRANCH".into(), "feat/x".into()),
        ]
    }

    #[test]
    fn variables_are_filled_in() {
        assert_eq!(
            expand_vars("http://localhost:$PERIHELION_PORT/app", &env()),
            "http://localhost:50010/app"
        );
        assert_eq!(
            expand_vars("http://localhost:${PERIHELION_PORT}0", &env()),
            "http://localhost:500100"
        );
        assert_eq!(expand_vars("$MISSING and ${X", &env()), "$MISSING and ${X");
        assert_eq!(expand_vars("cost $5", &env()), "cost $5");
        assert_eq!(expand_vars("trailing $", &env()), "trailing $");
    }

    #[test]
    fn default_url_uses_the_worktree_port() {
        assert_eq!(
            default_preview_url(&env()).as_deref(),
            Some("http://localhost:50010")
        );
        assert_eq!(default_preview_url(&[]), None);
    }

    #[test]
    fn dev_server_banners_are_recognised() {
        let vite = "  VITE v6.0.0  ready in 312 ms\n\n  ➜  Local:   http://localhost:5173/\n  ➜  Network: use --host to expose";
        assert_eq!(
            find_local_url(vite).as_deref(),
            Some("http://localhost:5173")
        );
        let next = "   ▲ Next.js 15.1.0\n   - Local:        http://localhost:3000\n   - Network:      http://192.168.1.4:3000";
        assert_eq!(
            find_local_url(next).as_deref(),
            Some("http://localhost:3000")
        );
        let rails = "* Listening on http://127.0.0.1:3000";
        assert_eq!(
            find_local_url(rails).as_deref(),
            Some("http://127.0.0.1:3000")
        );
        let django = "Starting development server at http://0.0.0.0:8000/.";
        assert_eq!(
            find_local_url(django).as_deref(),
            Some("http://localhost:8000")
        );
        let path = "Serving at \"http://localhost:4000/docs/\"";
        assert_eq!(
            find_local_url(path).as_deref(),
            Some("http://localhost:4000/docs")
        );
        assert_eq!(find_local_url("see https://example.com:3000"), None);
        assert_eq!(find_local_url("nothing here"), None);
    }

    #[test]
    fn only_local_urls_have_an_endpoint() {
        assert_eq!(
            local_endpoint("http://localhost:5173/x"),
            Some(("127.0.0.1".into(), 5173))
        );
        assert_eq!(
            local_endpoint("https://app.localhost"),
            Some(("127.0.0.1".into(), 443))
        );
        assert_eq!(
            local_endpoint("http://[::1]:8080"),
            Some(("::1".into(), 8080))
        );
        assert_eq!(
            local_endpoint("http://127.0.0.1"),
            Some(("127.0.0.1".into(), 80))
        );
        assert_eq!(local_endpoint("https://example.com"), None);
        assert_eq!(local_endpoint("file:///tmp/x.html"), None);
    }

    #[test]
    fn typed_addresses_become_urls() {
        assert_eq!(normalize_address("3000"), "http://localhost:3000");
        assert_eq!(normalize_address(":8080"), "http://localhost:8080");
        assert_eq!(
            normalize_address("localhost:3000/a"),
            "http://localhost:3000/a"
        );
        assert_eq!(normalize_address("127.0.0.1:9"), "http://127.0.0.1:9");
        assert_eq!(normalize_address("example.com"), "https://example.com");
        assert_eq!(normalize_address(" https://a.b "), "https://a.b");
        assert_eq!(normalize_address(""), "");
    }

    #[test]
    fn a_trailing_slash_is_the_same_page() {
        assert!(same_page("http://localhost:3000", "http://localhost:3000/"));
        assert!(!same_page(
            "http://localhost:3000/a",
            "http://localhost:3000/b"
        ));
    }
}
