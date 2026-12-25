//! Every provider here is a fake: a script, or a server on this computer.

use super::*;
use crate::limit_sources::tests::{hub_answer, serve};

fn done(outcome: ResetOutcome) -> ResetDone {
    ResetDone {
        outcome,
        warning: None,
    }
}

#[test]
fn a_reset_without_an_answer_blocks_the_next_until_the_account_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(dir.path()).unwrap();
    let target = ResetTarget::Agent {
        provider: "codex".into(),
        account: None,
        credit: None,
    };
    let key = engine.reset_key(&target.account_key());
    let mut ids = Vec::new();

    let mut began = 0;
    let lost = redeem(key.clone(), None, |id| {
        ids.push(id.to_owned());
        began = tick();
        // A second press while this one is out sends nothing.
        let second = redeem(key.clone(), None, |_| unreachable!("sent twice"));
        assert_eq!(second, Err("A reset is already being sent.".into()));
        Err(ResetFailure::Unknown("lost".into()))
    });
    assert_eq!(lost, Err("lost".into()));
    assert!(engine.reset_held(&target));
    assert!(redeem(key.clone(), None, |_| unreachable!("sent while unknown")).is_err());

    // A read that began before the answer was lost says nothing about it.
    engine.account_read("codex", began);
    assert!(engine.reset_held(&target));
    engine.account_read("codex", tick());
    assert!(!engine.reset_held(&target));
    let again = redeem(key.clone(), None, |id| {
        ids.push(id.to_owned());
        Ok(done(ResetOutcome::AlreadyRedeemed))
    });
    assert_eq!(again, Ok(done(ResetOutcome::AlreadyRedeemed)));
    assert_eq!(ids[0], ids[1], "an unanswered reset keeps its id");

    let _ = redeem(key.clone(), None, |id| {
        ids.push(id.to_owned());
        Err(ResetFailure::Settled("no".into()))
    });
    assert_ne!(ids[1], ids[2], "a settled one is forgotten");
    assert!(!engine.reset_held(&target));
}

#[test]
fn claude_credits_are_read_by_kind_and_claimed_once() {
    let (api, seen) = serve(|request| {
        let body = if request.starts_with("GET /api/oauth/usage?cedar_ember=1&skip_spend=1 ") {
            json!({"cedar_ember": {"eligible": true, "next_grant_id": "week-1", "grants": [
                {"id": "week-1", "usable_now": true, "resets_left": 2, "type": "weekly",
                 "ends_at": "2099-01-01T00:00:00Z"},
                {"id": "five", "usable_now": true, "resets_left": 1, "clears": ["five_hour"]},
                {"id": "paused", "usable_now": true, "resets_left": 9, "paused": true},
                {"id": "over", "usable_now": true, "resets_left": 9,
                 "ends_at": "2000-01-01T00:00:00Z"},
            ]}})
        } else if request.contains("\"grant_id\":\"limited\"") {
            return ("429 Too Many Requests", String::new(), String::new());
        } else if request.contains("\"grant_id\":\"broken\"") {
            return ("500 Internal Server Error", String::new(), String::new());
        } else {
            json!({"result": "reset"})
        };
        ("200 OK", String::new(), body.to_string())
    });
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"claude-token"}}"#,
    )
    .unwrap();
    let account = dir.path().join(".claude.json");
    std::fs::write(&account, r#"{"oauthAccount":{"organizationUuid":"org-1"}}"#).unwrap();
    let login = ClaudeLogin::read_files(dir.path(), &account).unwrap();

    let credits = login.credits(Some(&api)).unwrap();
    assert_eq!(credits.available, 3);
    assert_eq!(credits.next.as_deref(), Some("week-1"));
    let options: Vec<_> = credits
        .options
        .iter()
        .map(|o| (o.label, o.id.as_str(), o.available))
        .collect();
    assert_eq!(
        options,
        [("5-hour reset", "five", 1), ("Weekly reset", "week-1", 2)]
    );

    assert_eq!(
        login.claim(Some(&api), "week-1", "req-1"),
        Ok(done(ResetOutcome::Reset))
    );
    let sent = seen.lock().unwrap().last().unwrap().clone();
    assert!(sent.starts_with("POST /api/organizations/org-1/reset_rate_limits "));
    assert!(sent.contains("Authorization: Bearer claude-token"));
    assert!(sent.contains("anthropic-beta: oauth-2025-04-20"));
    assert!(sent.contains(r#""request_id":"req-1""#));
    assert!(matches!(
        login.claim(Some(&api), "limited", "req-2"),
        Err(ResetFailure::Settled(_))
    ));
    assert!(matches!(
        login.claim(Some(&api), "broken", "req-3"),
        Err(ResetFailure::Unknown(_))
    ));
    let requests = seen.lock().unwrap().len();
    assert!(login.claim(Some(&api), "../x", "req-4").is_err());
    assert_eq!(seen.lock().unwrap().len(), requests, "nothing was sent");
}

#[test]
fn a_hub_reset_spends_the_named_credit_and_clears_the_cooldown() {
    let (url, seen) = serve(hub_answer);
    let hub = Hub::new(&url, "key".into()).unwrap();
    assert_eq!(
        hub_consume(&hub, "c.json", "sooner"),
        Ok(done(ResetOutcome::Reset))
    );
    let sent = seen.lock().unwrap().clone();
    let consume = sent
        .iter()
        .find(|r| r.contains("rate-limit-reset-credits/consume"))
        .unwrap();
    assert!(consume.contains(&hub_request_id("org", "sooner")));
    assert_eq!(
        hub_request_id("org", "sooner"),
        hub_request_id("org", "sooner")
    );
    assert_ne!(
        hub_request_id("org", "sooner"),
        hub_request_id("org", "later")
    );
    assert!(
        sent.iter()
            .any(|r| r.contains("/v0/management/reset-quota "))
    );
    // A disabled account, or one of another provider, is never spent from.
    for account in ["d.json", "e.json", "none"] {
        assert!(matches!(
            hub_consume(&hub, account, "sooner"),
            Err(ResetFailure::Settled(_))
        ));
    }
}

#[test]
fn another_kind_of_reset_gets_its_own_request_id() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(dir.path()).unwrap();
    let key = engine.reset_key("claude-code");
    let ids = std::cell::RefCell::new(Vec::new());
    let lose = |credit| {
        let _ = redeem(key.clone(), Some(credit), |id| {
            ids.borrow_mut().push(id.to_owned());
            Err(ResetFailure::Unknown("lost".into()))
        });
        engine.account_read("claude-code", tick());
    };
    lose("five");
    lose("week");
    lose("five");
    let ids = ids.into_inner();
    assert_ne!(ids[0], ids[1], "a request id belongs to its grant");
    assert_eq!(ids[0], ids[2], "and stays with it");
}
