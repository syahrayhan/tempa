//! Sources are fake servers on this computer; tokens stay in the in-memory store.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

const TOKEN: &str = "very-secret-token";

pub(crate) type Seen = Arc<Mutex<Vec<String>>>;

/// Serves what `answer` says for each request, as `(status, extra header, body)`,
/// and keeps what was sent.
pub(crate) fn serve(
    answer: impl Fn(&str) -> (&'static str, String, String) + Send + Sync + 'static,
) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let requests = seen.clone();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (answer, requests) = (answer.clone(), requests.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("expect:") {
                        let _ = reader.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                    }
                    request.push_str(&line);
                }
                let mut sent = vec![0; length];
                let _ = reader.read_exact(&mut sent);
                request.push_str(&String::from_utf8_lossy(&sent));
                requests.lock().unwrap().push(request.clone());
                let (status, header, body) = answer(&request);
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (url, seen)
}

fn ok(body: Value) -> (&'static str, String, String) {
    ("200 OK", String::new(), body.to_string())
}

fn engine() -> (tempfile::TempDir, Engine) {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(dir.path()).unwrap();
    (dir, engine)
}

#[test]
fn a_token_goes_to_https_or_this_computer_only() {
    for url in [
        "https://hub.example.com:8318",
        "http://localhost:8318",
        "http://127.0.0.1/quota",
        "http://[::1]:1",
    ] {
        assert!(source_url(url).is_ok(), "{url}");
    }
    for url in [
        "http://hub.example.com",
        "http://127.0.0.1.example.com",
        "ftp://localhost",
        "https://user:pass@example.com",
        "https://example.com/quota?token=abc",
        "https://169.254.169.254/latest",
        // The same address written as one number, and inside IPv6.
        "https://2852039166",
        "https://[::ffff:169.254.169.254]",
        "https://[fe80::1]",
        "not an address",
        "https://example.com/#secret",
        "https://example.com/management.html#/quota",
    ] {
        assert!(source_url(url).is_err(), "{url}");
    }
}

#[test]
fn an_added_sources_token_is_in_the_secret_store_alone_and_leaves_with_it() {
    let (_dir, engine) = engine();
    assert!(
        engine
            .add_limit_source(LimitSourceKind::Hub, "", "https://hub.example.com", " ")
            .is_err()
    );
    engine
        .add_limit_source(LimitSourceKind::Http, "", "https://q.example.com", TOKEN)
        .unwrap();
    let stored = serde_json::to_string(&engine.settings().unwrap()).unwrap();
    assert!(stored.contains("q.example.com") && !stored.contains(TOKEN));
    let source = engine.settings().unwrap().usage.limit_sources.remove(0);
    assert_eq!(source.name(), "q.example.com");
    assert_eq!(engine.source_token(&source).unwrap(), TOKEN);
    // Another server under the same entry finds no token.
    let moved = LimitSource {
        url: "https://elsewhere.example.com/".into(),
        ..source.clone()
    };
    assert!(engine.source_token(&moved).is_err());
    assert_eq!(engine.fake_secret_count(), 1);
    engine.remove_limit_source(&source.id).unwrap();
    assert_eq!(engine.fake_secret_count(), 0);
    assert!(engine.settings().unwrap().usage.limit_sources.is_empty());
}

#[test]
fn an_http_source_is_read_in_t3s_format_and_tied_to_an_account() {
    let (url, seen) = serve(|_| {
        ok(json!({"version": 1, "accounts": [{
            "id": "a", "label": "Team", "providerInstanceId": "codex@work",
            "windows": [{"id": "s", "kind": "session", "label": "Session",
                "usedPercent": 40, "resetsAt": "2027-01-02T03:04:05Z"}]
        }]}))
    });
    let (_dir, engine) = engine();
    let account = engine.add_provider_account("codex", "Work").unwrap();
    engine
        .add_limit_source(LimitSourceKind::Http, "Mine", &url, TOKEN)
        .unwrap();
    let reading = engine.read_limit_sources().remove(0);
    assert_eq!(reading.error, None);
    let found = &reading.accounts[0];
    assert_eq!(found.label, "Team");
    assert_eq!(found.provider.as_deref(), Some("codex"));
    assert_eq!(
        found.scope,
        Some(perihelion_core::provider_scope("codex", Some(&account.id)))
    );
    let ProviderUsage::Reported { windows, .. } = &found.usage else {
        panic!("{:?}", found.usage)
    };
    assert_eq!(windows[0].amount, UsageAmount::UsedPercent(40.));
    assert!(windows[0].resets_at.is_some());
    let request = seen.lock().unwrap()[0].clone();
    assert!(request.starts_with("GET / "));
    assert!(request.contains(&format!("Authorization: Bearer {TOKEN}")));
}

#[test]
fn a_redirect_is_not_followed_and_a_bad_or_huge_answer_is_an_error() {
    let (other, elsewhere) = serve(|_| ok(json!({"version": 1, "accounts": []})));
    for (answer, says) in [
        (
            ("302 Found", format!("Location: {other}\r\n"), String::new()),
            "redirect",
        ),
        (("500 Oops", String::new(), TOKEN.to_owned()), "HTTP 500"),
        (
            ("200 OK", String::new(), "<html>".to_owned()),
            "could not be read",
        ),
        (
            ("200 OK", String::new(), r#"{"version":2}"#.to_owned()),
            "usage format",
        ),
        (("200 OK", String::new(), " ".repeat(2 << 20)), ""),
    ] {
        let (url, _) = serve(move |_| answer.clone());
        let (_dir, engine) = engine();
        engine
            .add_limit_source(LimitSourceKind::Http, "", &url, TOKEN)
            .unwrap();
        let reading = engine.read_limit_sources().remove(0);
        let error = reading.error.unwrap();
        assert!(error.contains(says) && !error.contains(TOKEN), "{error}");
        assert!(reading.accounts.is_empty());
    }
    assert!(elsewhere.lock().unwrap().is_empty());
}

/// A hub with one Codex, one Claude, one disabled and one unknown account.
pub(crate) fn hub_answer(request: &str) -> (&'static str, String, String) {
    if request.contains("/v0/management/auth-files ") {
        return ok(json!({"files": [
            {"id": "e.json", "auth_index": "2", "provider": "claude"},
            {"id": "c.json", "auth_index": "1", "provider": "codex", "email": "me@x.io",
             "id_token": {"chatgpt_account_id": "org"}},
            {"id": "d.json", "auth_index": "3", "provider": "codex", "disabled": true},
            {"id": "g.json", "auth_index": "4", "provider": "gemini"},
        ]}));
    }
    let body = if request.contains("rate-limit-reset-credits/consume") {
        json!({"code": "reset"})
    } else if request.contains("rate-limit-reset-credits") {
        json!({"credits": [
            {"id": "later", "status": "available", "reset_type": "codex_rate_limits",
             "expires_at": "2099-02-01T00:00:00Z"},
            {"id": "sooner", "status": "available", "reset_type": "codex_rate_limits",
             "expires_at": "2099-01-01T00:00:00Z"},
            {"id": "spent", "status": "redeemed", "reset_type": "codex_rate_limits",
             "expires_at": "2099-01-01T00:00:00Z"},
        ]})
    } else if request.contains("wham/usage") {
        json!({"plan_type": "plus", "rate_limit": {
            "primary_window": {"used_percent": 25, "reset_after_seconds": 60},
            "secondary_window": {"used_percent": 50, "limit_window_seconds": 604800},
        }})
    } else {
        json!({"five_hour": {"utilization": 10, "resets_at": null},
               "seven_day": {"utilization": 20, "resets_at": null}})
    };
    ok(json!({"status_code": 200, "body": body.to_string()}))
}

#[test]
fn a_hub_reports_each_account_it_pools() {
    let (url, seen) = serve(hub_answer);
    let (_dir, engine) = engine();
    let panel = format!("{url}/management.html");
    engine
        .add_limit_source(LimitSourceKind::Hub, "", &panel, TOKEN)
        .unwrap();
    let reading = engine.read_limit_sources().remove(0);
    assert_eq!(reading.error, None);
    assert_eq!(reading.unread, ["gemini"]);
    let labels: Vec<_> = reading.accounts.iter().map(|a| a.label.as_str()).collect();
    assert_eq!(labels, ["Codex · m…@x.io", "Claude Code"]);
    let codex = &reading.accounts[0];
    let ProviderUsage::Reported { windows, .. } = &codex.usage else {
        panic!("{:?}", codex.usage)
    };
    let labels: Vec<_> = windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, ["Session", "Weekly"]);
    let credits = codex.credits.as_ref().unwrap();
    assert_eq!(credits.available, 2);
    assert_eq!(credits.next.as_deref(), Some("sooner"));
    assert!(matches!(
        reading.accounts[1].usage,
        ProviderUsage::Reported { .. }
    ));
    let seen = seen.lock().unwrap();
    // The key goes to the hub, which puts each account's own token in itself.
    assert!(
        seen.iter()
            .all(|r| r.contains(&format!("Bearer {TOKEN}\r\n")))
    );
    assert!(seen.iter().any(|r| r.contains("Bearer $TOKEN$")));
    assert!(!seen.iter().any(|r| r.contains("d.json")));
}

#[test]
fn accounts_that_mask_alike_are_told_apart() {
    let files = [
        ("codex", "mary@x.io"),
        ("codex", "mike@x.io"),
        ("codex", "al@x.io"),
        ("codex", "ali@x.io"),
        ("codex", "zed@x.io"),
        ("codex", "zed@x.io"),
        ("claude", "mary@x.io"),
        ("claude", "team1@x.io"),
        ("claude", "team2@x.io"),
        ("claude", "team12@x.io"),
        ("claude", "o@x.io"),
    ]
    .map(|(provider, email)| json!({"provider": provider, "email": email}));
    assert_eq!(
        labels(&files.iter().collect::<Vec<_>>()),
        [
            "Codex · ma…@x.io",
            "Codex · mi…@x.io",
            "Codex · a…@x.io",
            "Codex · a…i@x.io",
            "Codex · z…@x.io",
            "Codex · z…@x.io (2)",
            "Claude Code · m…@x.io",
            "Claude Code · t…1@x.io",
            "Claude Code · t…m2@x.io",
            "Claude Code · t…12@x.io",
            "Claude Code · …@x.io",
        ]
    );
}

#[test]
fn a_label_that_would_read_backwards_is_dropped() {
    for hidden in ['\u{202e}', '\u{2066}', '\u{200f}', '\u{61c}'] {
        assert_eq!(text(&json!(format!("a{hidden}b"))), None);
    }
    assert_eq!(text(&json!("ab")), Some("ab".to_owned()));
}

#[test]
fn accounts_past_the_number_read_are_counted() {
    let (url, _) = serve(|_| {
        let account = json!({"id": "a", "label": "A", "windows": []});
        ok(json!({"version": 1, "accounts": vec![account; MAX_ACCOUNTS + 3]}))
    });
    let (_dir, engine) = engine();
    engine
        .add_limit_source(LimitSourceKind::Http, "", &url, "")
        .unwrap();
    let reading = engine.read_limit_sources().remove(0);
    assert_eq!(
        (reading.accounts.len(), reading.not_shown),
        (MAX_ACCOUNTS, 3)
    );
}
