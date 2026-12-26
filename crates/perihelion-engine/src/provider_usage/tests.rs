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
            credits: None,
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
            credits: None,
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
    allow(&engine, crate::UsageProvider::Codex);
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
                credits: None,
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

fn allow(engine: &Engine, provider: crate::UsageProvider) {
    let mut settings = engine.settings().unwrap();
    settings.usage.access.insert(provider.id().into(), true);
    engine.save_settings(&settings).unwrap();
}

#[cfg(unix)]
#[test]
fn the_terminal_login_reads_limits_with_the_variables_set_in_settings() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    let account = engine.add_provider_account("claude-code", "Work").unwrap();
    allow(&engine, crate::UsageProvider::Claude);
    let row = crate::EnvVar {
        name: "CLAUDE_CONFIG_DIR".into(),
        value: "/set/in/settings".into(),
        ..Default::default()
    };
    engine
        .set_provider_env("claude-code", vec![row.clone()])
        .unwrap();
    // The account's own variables, but none that would leave its folder.
    let own = crate::EnvVar {
        name: "PERIHELION_OWN".into(),
        value: "account-value".into(),
        ..Default::default()
    };
    let scope = perihelion_core::provider_scope("claude-code", Some(&account.id));
    engine.set_provider_env(&scope, vec![row, own]).unwrap();
    let seen = temp.path().join("seen");
    let cli = fixture(
        temp.path(),
        &format!(
            "echo \"$CLAUDE_CONFIG_DIR ${{PERIHELION_OWN-}}\" >> '{}'",
            seen.display()
        ),
    );
    engine.provider_usage("claude-code", None, &cli);
    engine.provider_usage("claude-code", Some(&account.id), &cli);
    let seen = std::fs::read_to_string(seen).unwrap();
    let folders: Vec<&str> = seen.lines().collect();
    assert_eq!(folders[0].trim_end(), "/set/in/settings");
    assert!(folders[1].contains("/accounts/claude-code/"), "{seen}");
    assert!(folders[1].ends_with(" account-value"), "{seen}");
    // OpenCode is asked without its command.
    let set = [("OPENCODE_API_KEY".to_owned(), "work".to_owned())];
    let auth = limits::OpenCodeAuth::of(None, &set);
    assert_eq!(auth.api_key.as_deref(), Some("work"));
    let account = limits::OpenCodeAuth::of(Some(temp.path()), &set);
    assert_eq!(account.api_key, None);
}

#[cfg(unix)]
#[test]
fn claude_limits_need_access_and_use_no_model_turn() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    let account = engine.add_provider_account("claude-code", "Work").unwrap();
    let cli = fixture(
        temp.path(),
        r#"
case "${CLAUDE_CONFIG_DIR-}" in ""|*/accounts/claude-code/*) :;; *) exit 11;; esac
case "$*" in *'--settings {"disableAllHooks":true}'*) :;; *) exit 14;; esac
case "$*" in *--strict-mcp-config*--no-session-persistence*) :;; *) exit 15;; esac
[ "$ENABLE_CLAUDEAI_MCP_SERVERS" = false ] || exit 16
IFS= read -r first; case "$first" in *'"subtype":"initialize"'*) :;; *) exit 12;; esac
echo '{"type":"system","subtype":"init"}'
echo '{"type":"control_response","response":{"subtype":"success","request_id":"perihelion-init","response":{}}}'
IFS= read -r second; case "$second" in *'"subtype":"get_usage"'*) :;; *) exit 13;; esac
echo '{"type":"control_response","response":{"subtype":"success","request_id":"perihelion-usage","response":{"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":25,"resets_at":"2026-01-02T03:04:05Z"},"model_scoped":[{"display_name":"Fable","utilization":150,"resets_at":null}],"spend":{"enabled":true,"used":{"amount_minor":50,"currency":"USD","exponent":2},"limit":{"amount_minor":200,"currency":"USD","exponent":2}}}}}}'
"#,
    );
    assert_eq!(
        engine.provider_usage("claude-code", Some(&account.id), &cli),
        ProviderUsage::Unsupported
    );
    allow(&engine, crate::UsageProvider::Claude);
    // The terminal login has limits too.
    assert!(matches!(
        engine.provider_usage("claude-code", None, &cli),
        ProviderUsage::Reported { .. }
    ));
    assert_eq!(
        engine.provider_usage("claude-code", Some(&account.id), &cli),
        ProviderUsage::Reported {
            credits: None,
            source: "Claude account usage",
            windows: vec![
                win("Session", 25., Some(300), Some(1_767_323_045)),
                win("Fable", 100., Some(10_080), None),
                win("Monthly spend", 25., None, None),
            ]
        }
    );
}

#[cfg(unix)]
#[test]
fn antigravity_limits_use_a_private_copy_of_the_sign_in() {
    let temp = tempfile::tempdir().unwrap();
    let account = temp.path().join("account");
    let homes = limits::AgyHomes::new(temp.path().join("agy-temp"));
    std::fs::create_dir_all(account.join("antigravity-acp")).unwrap();
    let cli = fixture(
        temp.path(),
        r#"
[ "$3 $4" = "usage --json" ] || exit 8
copy="$HOME/.gemini/antigravity-cli/antigravity-oauth-token"
[ -z "${GEMINI_HOME+x}" ] && [ -f "$copy" ] && [ ! -L "$copy" ] || exit 9
case "$(ls -l "$copy")" in -rw-------*) :;; *) exit 10;; esac
echo changed > "$copy"
echo '{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.75,"reset_time":"1970-01-01T00:00:00Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0.5}]}]}}}'
"#,
    );
    let timeout = Duration::from_secs(10);
    assert!(matches!(
        limits::antigravity(&homes, &account, &cli, &[], timeout),
        ProviderUsage::Unavailable { reason } if reason.starts_with("Sign in")
    ));
    let token = account.join("antigravity-acp/antigravity-oauth-token");
    std::fs::write(&token, "synthetic").unwrap();
    assert_eq!(
        limits::antigravity(&homes, &account, &cli, &[], timeout),
        ProviderUsage::Reported {
            credits: None,
            source: "Antigravity account usage",
            windows: vec![
                win("Session", 25., Some(300), None),
                win("Claude and GPT weekly", 50., Some(10_080), None),
            ]
        }
    );
    assert_eq!(std::fs::read_to_string(&token).unwrap(), "synthetic");
    let old = fixture(
        temp.path(),
        r#"echo 'error: unexpected argument "usage"' >&2; exit 2"#,
    );
    assert!(matches!(
        limits::antigravity(&homes, &account, &old, &[], timeout),
        ProviderUsage::Unavailable { reason } if reason.starts_with("Update")
    ));
}

#[cfg(unix)]
#[test]
fn the_copy_of_the_sign_in_goes_on_every_path_and_a_changed_one_is_not_reported() {
    let temp = tempfile::tempdir().unwrap();
    let account = temp.path().join("account");
    let homes = limits::AgyHomes::new(temp.path().join("agy-temp"));
    std::fs::create_dir_all(account.join("antigravity-acp")).unwrap();
    let token = account.join("antigravity-acp/antigravity-oauth-token");
    std::fs::write(&token, "synthetic").unwrap();
    let seen = temp.path().join("home");
    let note = format!("echo \"$HOME\" > '{}'", seen.display());
    let gone = || {
        let home = std::fs::read_to_string(&seen).unwrap();
        std::fs::remove_file(&seen).unwrap();
        !Path::new(home.trim()).exists()
    };
    for (end, timeout) in [("exit 1", 10_000), ("sleep 30", 2_000)] {
        let cli = fixture(temp.path(), &format!("{note}\n{end}"));
        assert!(matches!(
            limits::antigravity(&homes, &account, &cli, &[], Duration::from_millis(timeout)),
            ProviderUsage::Unavailable { .. }
        ));
        assert!(gone(), "{end}");
    }
    let answer = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"remaining_fraction":0.5}]}]}}}"#;
    let cli = fixture(
        temp.path(),
        &format!(
            "{note}\necho other > '{}'\necho '{answer}'",
            token.display()
        ),
    );
    assert!(matches!(
        limits::antigravity(&homes, &account, &cli, &[], Duration::from_secs(10)),
        ProviderUsage::Unavailable { .. }
    ));
    assert!(gone());
}

#[cfg(unix)]
#[test]
fn nothing_is_started_before_access_is_allowed_or_after_it_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    let started = temp.path().join("started");
    let cli = fixture(temp.path(), &format!("touch '{}'", started.display()));
    let accounts: Vec<_> = ["codex", "claude-code", "antigravity", "opencode"]
        .into_iter()
        .map(|p| (p, engine.add_provider_account(p, "Work").unwrap()))
        .collect();
    let read_all = || {
        for (provider, account) in &accounts {
            for id in [None, Some(account.id.as_str())] {
                assert_eq!(
                    engine.provider_usage(provider, id, &cli),
                    ProviderUsage::Unsupported
                );
            }
        }
        assert!(!started.exists());
    };
    // Not asked yet.
    read_all();
    for (provider, _) in &accounts {
        engine
            .update_usage_settings(|usage| {
                usage.access.insert((*provider).into(), false);
            })
            .unwrap();
    }
    read_all();
}

#[cfg(unix)]
#[test]
fn a_left_behind_sign_in_copy_is_swept_a_used_one_is_not_and_quitting_removes_it() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    let homes = engine.data_dir().join("agy-temp");
    let stale = homes.join("stale");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("antigravity-oauth-token"), "synthetic").unwrap();
    engine.sweep_sign_in_copies();
    assert!(!stale.exists());

    let account = engine.add_provider_account("antigravity", "Work").unwrap();
    let dir = engine.provider_account_dir(&account).unwrap();
    std::fs::create_dir_all(dir.join("antigravity-acp")).unwrap();
    std::fs::write(
        dir.join("antigravity-acp/antigravity-oauth-token"),
        "synthetic",
    )
    .unwrap();
    allow(&engine, crate::UsageProvider::Antigravity);
    let started = temp.path().join("started");
    let cli = fixture(
        temp.path(),
        &format!(
            "sleep 60 &\necho \"$HOME $!\" > '{0}.new'\nmv '{0}.new' '{0}'\nwait",
            started.display()
        ),
    );
    let reading = {
        let (engine, id, cli) = (engine.clone(), account.id.clone(), cli.clone());
        std::thread::spawn(move || engine.provider_usage("antigravity", Some(&id), &cli))
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !started.exists() {
        assert!(std::time::Instant::now() < deadline, "agy never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    let said = std::fs::read_to_string(&started).unwrap();
    let (home, helper) = said.trim().rsplit_once(' ').unwrap();
    let home = Path::new(home);
    assert!(home.starts_with(&homes));
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(&homes).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    // A second Perihelion on the same data folder starts while this one reads.
    Engine::open(temp.path()).unwrap().sweep_sign_in_copies();
    assert!(home.exists());

    let asked = std::time::Instant::now();
    engine.stop_usage_reads();
    assert!(!home.exists());
    assert!(matches!(
        reading.join().unwrap(),
        ProviderUsage::Unavailable { .. }
    ));
    assert!(
        asked.elapsed() < Duration::from_secs(20),
        "agy kept running"
    );
    let alive = || {
        Command::new("/bin/kill")
            .args(["-0", helper])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    while alive() {
        assert!(asked.elapsed() < Duration::from_secs(20), "helper survived");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Nothing starts while quitting.
    std::fs::remove_file(&started).unwrap();
    engine.provider_usage("antigravity", Some(&account.id), &cli);
    assert!(!started.exists());
}

#[test]
fn an_inline_opencode_sign_in_replaces_the_stored_one() {
    let temp = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(temp.path().join("opencode.db")).unwrap();
    database
        .execute_batch(
            "CREATE TABLE credential (id TEXT, integration_id TEXT, value TEXT, active INTEGER, time_created INTEGER);
             INSERT INTO credential VALUES ('1','opencode','{\"type\":\"key\",\"key\":\"stored\"}',1,1);",
        )
        .unwrap();
    let auth = limits::OpenCodeAuth {
        data: temp.path().into(),
        content: Some(r#"{"opencode-go":{"type":"api","key":"inline"}}"#.into()),
        ..Default::default()
    };
    assert_eq!(auth.keys(), ["inline"]);
}

#[cfg(unix)]
#[test]
fn opencode_limits_send_the_key_on_stdin_to_its_own_host_without_redirects() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let database = rusqlite::Connection::open(data.join("opencode.db")).unwrap();
    database
        .execute_batch(
            "CREATE TABLE credential (id TEXT, integration_id TEXT, value TEXT, active INTEGER, time_created INTEGER);
             INSERT INTO credential VALUES ('1','opencode','{\"type\":\"key\",\"key\":\"stale\"}',1,1);
             INSERT INTO credential VALUES ('2','opencode-go','{\"type\":\"key\",\"key\":\"other\",\"metadata\":{\"server\":\"https://example.test\"}}',1,1);",
        )
        .unwrap();
    std::fs::write(
        data.join("auth.json"),
        r#"{"opencode-go":{"type":"api","key":"file-key"}}"#,
    )
    .unwrap();
    let auth = limits::OpenCodeAuth {
        data,
        ..Default::default()
    };
    // A key for another server is never sent to OpenCode's host.
    assert_eq!(auth.keys(), ["stale", "file-key"]);
    let curl = fixture(
        temp.path(),
        r#"
case "$*" in *key*|*stale*|*--location*) exit 8;; esac
case "$1 $*" in "-q "*"--proto =https"*"https://opencode.ai/zen/go/v1/usage") :;; *) exit 9;; esac
IFS= read -r header
case "$header" in
  "Authorization: Bearer file-key") printf '{"usage":{"rolling":{"percent":12,"resetsAt":"2026-01-02T03:04:05Z"}}}\n200';;
  *) printf '{}\n401';;
esac
"#,
    );
    assert_eq!(
        limits::opencode(&auth, &curl, Duration::from_secs(5)),
        ProviderUsage::Reported {
            credits: None,
            source: "OpenCode Go usage",
            windows: vec![win("Go session", 12., Some(300), Some(1_767_323_045))]
        }
    );
}

#[test]
fn codex_credits_count_and_lapse_from_the_available_ones() {
    let summary = json!({"availableCount": 2, "credits": [
        {"status": "available", "expiresAt": 90},
        {"status": "available", "expiresAt": 40},
        {"status": "redeemed", "expiresAt": 10},
    ]});
    let credits = codex_credits(&summary).unwrap();
    assert_eq!((credits.available, credits.expires_at), (2, Some(40)));
    assert_eq!(codex_credits(&Value::Null), None);
}

#[cfg(unix)]
#[test]
fn a_codex_reset_is_asked_once_and_a_lost_answer_is_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    // Answers the handshake, keeps what was asked, then does `last`.
    let codex = |last: &str| {
        fixture(
            tmp.path(),
            &format!(
                r#"read a; echo '{{"id":1,"result":{{}}}}'; read b
read c; printf '%s\n' "$c" >> "{}/asked"; {last}"#,
                tmp.path().display()
            ),
        )
    };
    let run = |cli, timeout| codex_consume(Command::new(cli), "req-1", timeout);
    let long = Duration::from_secs(10);

    let done = run(
        codex(r#"echo '{"id":2,"result":{"outcome":"reset"}}'"#),
        long,
    );
    assert_eq!(done.unwrap().outcome, ResetOutcome::Reset);
    let asked = std::fs::read_to_string(tmp.path().join("asked")).unwrap();
    assert_eq!(asked.lines().count(), 1);
    assert!(asked.contains("account/rateLimitResetCredit/consume"));
    assert!(asked.contains(r#""idempotencyKey":"req-1""#));

    assert!(matches!(
        run(codex("sleep 30"), Duration::from_secs(2)),
        Err(ResetFailure::Unknown(_))
    ));
    assert!(matches!(
        run(codex("exit 0"), long),
        Err(ResetFailure::Unknown(_))
    ));
    // An older Codex spent nothing, and neither did one that never started.
    assert!(matches!(
        run(
            codex(r#"echo '{"id":2,"error":{"code":-32601,"message":"no"}}'"#),
            long
        ),
        Err(ResetFailure::Settled(_))
    ));
    assert!(matches!(
        run(fixture(tmp.path(), "exit 1"), long),
        Err(ResetFailure::Settled(_))
    ));
    assert!(matches!(
        run(tmp.path().join("missing"), long),
        Err(ResetFailure::Settled(_))
    ));
}

#[cfg(unix)]
#[test]
fn cursor_limits_trade_the_key_for_a_token_and_keep_both_off_the_command_line() {
    let temp = tempfile::tempdir().unwrap();
    let curl = fixture(
        temp.path(),
        r#"
case "$*" in *api-key*|*access-token*|*--location*) exit 8;; esac
case "$1 $*" in "-q "*"--proto =https"*"https://api2.cursor.sh/"*) :;; *) exit 9;; esac
headers=$(cat)
case "$*" in
  */auth/exchange_user_api_key)
    case "$headers" in *"Authorization: Bearer api-key"*) :;; *) exit 10;; esac
    printf '{"accessToken":"access-token"}\n200';;
  */aiserver.v1.DashboardService/GetCurrentPeriodUsage)
    case "$headers" in *"Authorization: Bearer access-token"*"connect-protocol-version: 1"*) :;; *) exit 11;; esac
    printf '{"billingCycleStart":"1787198000000","billingCycleEnd":"1789876386000","planUsage":{"totalPercentUsed":72.4,"apiPercentUsed":130}}\n200';;
  *) exit 12;;
esac
"#,
    );
    let set = |vars: &[(&str, &str)]| -> Vec<(String, String)> {
        vars.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    };
    let read = |vars: &[(&str, &str)], curl: &Path| {
        limits::cursor(&set(vars), curl, Duration::from_secs(5))
    };
    let minutes = Some(44_640);
    let reset = Some(1_789_876_386);
    assert_eq!(
        read(&[("CURSOR_API_KEY", "api-key")], &curl),
        ProviderUsage::Reported {
            credits: None,
            source: "Cursor account usage",
            windows: vec![
                win("Overall", 72.4, minutes, reset),
                win("Other Models", 100., minutes, reset),
            ]
        }
    );
    // Without a key, or with one for another server, nothing is run.
    let absent = Path::new("/__missing__/curl");
    for vars in [
        &[][..],
        &[("CURSOR_API_KEY", "two\nlines")][..],
        &[
            ("CURSOR_API_KEY", "api-key"),
            ("CURSOR_API_ENDPOINT", "http://localhost:3000"),
        ][..],
    ] {
        let ProviderUsage::Unavailable { reason } = read(vars, absent) else {
            panic!("read without a usable key");
        };
        assert!(reason.contains("CURSOR_API_KEY") || reason.contains("default Cursor endpoint"));
    }
    let refused = fixture(temp.path(), "cat >/dev/null; printf '{}\\n401'");
    assert_eq!(
        read(&[("CURSOR_API_KEY", "api-key")], &refused),
        ProviderUsage::Unavailable {
            reason: "Cursor did not accept the API key."
        }
    );
    assert_eq!(limits::parse_cursor("{}"), ProviderUsage::Unsupported);
    assert_eq!(limits::parse_cursor("<html>"), UNAVAILABLE);
}

#[test]
fn cursor_limits_need_usage_access() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    let cli = Path::new("");
    assert_eq!(
        engine.provider_usage("cursor", None, cli),
        ProviderUsage::Unsupported
    );
    allow(&engine, crate::UsageProvider::Cursor);
    // No key set in Settings: nothing is asked of anyone.
    assert!(matches!(
        engine.provider_usage("cursor", None, cli),
        ProviderUsage::Unavailable { reason } if reason.contains("CURSOR_API_KEY")
    ));
}
