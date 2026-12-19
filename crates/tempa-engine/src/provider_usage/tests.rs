use super::*;

fn win(label: &str, pct: f64, minutes: Option<u64>, reset: Option<i64>) -> UsageWindow {
    UsageWindow {
        label: label.to_string(),
        amount: UsageAmount::UsedPercent(pct),
        window_minutes: minutes,
        resets_at: reset,
    }
}

#[test]
fn multibucket_is_authoritative_and_labels_keep_reported_durations() {
    let r = parse_codex(&json!({
        "rateLimits":{"primary":{"usedPercent":33}},
        "rateLimitsByLimitId":{
            "codex":{"limitId":"codex","limitName":"General","primary":{"usedPercent":0,"windowDurationMins":240,"resetsAt":1890000001},"secondary":{"usedPercent":100}},
            "spark":{"primary":{"usedPercent":10.5,"windowDurationMins":1440,"resetsAt":1890000002},"secondary":null}
        }
    }));
    assert_eq!(
        r,
        ProviderUsage::Reported {
            source: "Codex account rate limits",
            windows: vec![
                win("General · Primary", 0., Some(240), Some(1890000001)),
                win("General · Secondary", 100., None, None),
                win("spark · Primary", 10.5, Some(1440), Some(1890000002))
            ]
        }
    );
}

#[test]
fn empty_map_uses_legacy_response_and_missing_windows_are_not_zero() {
    assert_eq!(
        parse_codex(
            &json!({"rateLimitsByLimitId":{},"rateLimits":{"primary":{"usedPercent":13,"windowDurationMins":-12,"resetsAt":-2}}})
        ),
        ProviderUsage::Reported {
            source: "Codex account rate limits",
            windows: vec![win("Codex · Primary", 13., None, None)]
        }
    );
    for bad in [
        json!(null),
        json!({}),
        json!({"rateLimits":{"primary":{"usedPercent":-1},"secondary":{"usedPercent":102}}}),
        json!({"rateLimits":{"credits":{"balance":"10"},"primary":{"usedPercent":"0","resetsAt":1200}}}),
        json!({"used":222,"size":10000,"cost":{"amount":2.5,"currency":"USD"}}),
    ] {
        assert_eq!(parse_codex(&bad), UNAVAILABLE);
    }
}

#[test]
fn wrong_reply_notifications_and_vendor_errors_never_show_as_quota_or_leak_raw_text() {
    let mut data = std::io::Cursor::new(b"{\"method\":\"account/rateLimits/updated\",\"params\":{}}\n{\"id\":99,\"result\":{}}\n{\"id\":2,\"error\":{\"code\":-32000,\"message\":\"sensitive example\"}}\n");
    assert_eq!(response(&mut data, 2), Err(UNAVAILABLE));
    let mut unsupported = std::io::Cursor::new(
        b"{\"id\":2,\"error\":{\"code\":-32601,\"message\":\"unsupported\"}}\n",
    );
    assert_eq!(
        response(&mut unsupported, 2),
        Err(ProviderUsage::Unsupported)
    );
    assert_eq!(response(&mut &b"not json\n"[..], 2), Err(PROTOCOL_ERROR));
}

#[cfg(unix)]
fn fixture(dir: &Path, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("synthetic-codex");
    std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn scoped_engine_reads_never_follow_active_selection_or_unknown_ids() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    let work = engine.add_provider_account("codex", "Work").unwrap();
    let personal = engine.add_provider_account("codex", "Personal").unwrap();
    engine
        .set_active_provider_account("codex", &personal.id)
        .unwrap();
    // Bind the protocol fixture to the profile directories created by this
    // engine. No assumptions about the allocator or the active login.
    for (account, pct) in [(&work, 17), (&personal, 82)] {
        let dir = engine.provider_account_dir(account).unwrap();
        std::fs::write(dir.join("fixture-percent"), format!("{pct}\n")).unwrap();
    }
    let cli = fixture(
        temp.path(),
        r#"
[ "$#" -eq 3 ] && [ "$1" = app-server ] && [ "$2" = --listen ] && [ "$3" = stdio:// ] || exit 8
[ -z "${OPENAI_API_KEY+x}" ] && [ -z "${CODEX_API_KEY+x}" ] || exit 9
case "$CODEX_HOME" in */accounts/codex/*) :;; *) exit 11;; esac
IFS= read -r pct < "$CODEX_HOME/fixture-percent" || exit 11
IFS= read -r first; case "$first" in *'"method":"initialize"'*) :;; *) exit 12;; esac
echo '{"id":1,"result":{}}'
IFS= read -r ready; case "$ready" in *'"method":"initialized"'*) :;; *) exit 13;; esac
IFS= read -r method; case "$method" in *'"method":"account/rateLimits/read"'*) :;; *) exit 14;; esac
printf '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":%s}}}}\n' "$pct"
"#,
    );
    for (account, pct) in [(&work, 17.), (&personal, 82.)] {
        assert_eq!(
            engine.provider_usage("codex", Some(&account.id), &cli),
            ProviderUsage::Reported {
                source: "Codex account rate limits",
                windows: vec![win("Codex · Primary", pct, None, None)]
            }
        );
    }
    let absent = Path::new("/__missing__/no-cli");
    assert_eq!(
        engine.provider_usage("codex", Some("../escape"), absent),
        MISSING_PROFILE
    );
    assert_eq!(
        engine.provider_usage("codex", Some("unregistered"), absent),
        MISSING_PROFILE
    );
    assert_eq!(
        engine.provider_usage("antigravity", Some(&work.id), absent),
        ProviderUsage::Unsupported
    );
    engine.remove_provider_account("codex", &work.id).unwrap();
    assert_eq!(
        engine.provider_usage("codex", Some(&work.id), &cli),
        MISSING_PROFILE
    );
    // Neither a replacement profile nor the active sibling can answer for a
    // deleted ID, and a fresh login must not inherit the deleted one's quota.
    let replacement = engine.add_provider_account("codex", "New account").unwrap();
    assert_ne!(work.id, replacement.id);
    assert_eq!(
        engine.provider_usage("codex", Some(&work.id), &cli),
        MISSING_PROFILE
    );
    assert!(matches!(
        engine.provider_usage("codex", Some(&replacement.id), &cli),
        ProviderUsage::Unavailable { .. }
    ));
}

#[cfg(unix)]
#[test]
fn unresponsive_or_excessive_output_returns_promptly_without_a_model_call() {
    let tmp = tempfile::tempdir().unwrap();
    let silent = fixture(tmp.path(), "sleep 30");
    let before = std::time::Instant::now();
    let r = codex_probe(Command::new(&silent), Duration::from_millis(250));
    assert_eq!(
        r,
        ProviderUsage::Unavailable {
            reason: "Timed out reading account quota."
        }
    );
    assert!(before.elapsed() < Duration::from_secs(5));
    let noisy = fixture(tmp.path(), "dd if=/dev/zero bs=1024 count=600 2>/dev/null");
    assert_eq!(
        codex_probe(Command::new(noisy), Duration::from_secs(4)),
        PROTOCOL_ERROR
    );
}

#[cfg(unix)]
#[test]
fn replaced_directory_invalidates_in_flight_profile_identity() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("account1");
    std::fs::create_dir(&dir).unwrap();
    let scope = ProfileGuard::open(&dir).unwrap();
    assert!(scope.matches(&dir));
    std::fs::remove_dir(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    assert!(!scope.matches(&dir));
    let link = root.path().join("account2");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert!(ProfileGuard::open(&link).is_none());
}
