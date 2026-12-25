//! Importing an agent's own earlier sessions (`session/list`) as threads.

mod common;

use common::Fixture;
use perihelion_acp::{AgentEvent, SessionRestore};
use perihelion_engine::AgentChoice;

/// `choice` with the mock agent advertising `how` (`resume`, `load`, `both`).
fn restorable(choice: &AgentChoice, how: &str) -> AgentChoice {
    let mut choice = choice.clone();
    choice
        .launch
        .env
        .push(("PERIHELION_MOCK_RESTORE".to_owned(), how.to_owned()));
    choice
}

#[test]
fn an_agent_without_session_list_is_refused() {
    let fx = Fixture::new();
    let error = fx
        .engine
        .importable_sessions(&fx.project.id, &fx.a)
        .unwrap_err();
    assert!(error.to_string().contains("can't list"), "{error}");
}

#[test]
fn an_imported_session_comes_back_on_the_first_turn() {
    let fx = Fixture::new();
    let a = restorable(&fx.a, "resume");
    let sessions = fx.engine.importable_sessions(&fx.project.id, &a).unwrap();
    let ids: Vec<_> = sessions
        .iter()
        .map(|s| s.info.session_id.as_str())
        .collect();
    assert_eq!(ids, ["mock-session-past-1", "mock-session-past-2"]);
    assert!(sessions.iter().all(|s| !s.imported));
    assert_eq!(sessions[1].thread_title("Mock"), "Mock session");

    let thread = fx
        .engine
        .import_session(&fx.project.id, &a, &sessions[0])
        .unwrap();
    assert_eq!(thread.title, "Fix the login bug");
    assert!(thread.worktree_path.is_none());
    assert!(
        fx.engine
            .import_session(&fx.project.id, &a, &sessions[0])
            .is_err(),
        "the same session is imported once"
    );
    let again = fx.engine.importable_sessions(&fx.project.id, &a).unwrap();
    assert!(again[0].imported && !again[1].imported);

    let mut driver = fx.driver();
    let turn = driver.turn(&thread, &a, "carry on with the fix");
    assert_eq!(driver.last_restore, Some(SessionRestore::Resumed));
    assert!(!turn.plan.needs_new_native_session);
    assert!(turn.plan.handoff.is_none());
    assert!(turn.plan.prompt_text.ends_with("carry on with the fix"));
    let text: String = turn
        .events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.starts_with("[restored via session/resume"), "{text}");
}

#[test]
fn isolated_accounts_do_not_share_imports_native_sessions_or_turn_usage() {
    let fx = Fixture::new();
    let a = fx.engine.add_provider_account("opencode", "A").unwrap();
    let b = fx.engine.add_provider_account("opencode", "B").unwrap();
    let choice = |account: Option<&str>| {
        let mut choice = fx
            .engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.provider == "opencode" && c.account_id() == account)
            .unwrap();
        // Exercise per-account persistence with the configurable ACP provider.
        // Managed launchers reject overrides; do not route a fixture through
        // a real Codex, Claude or Antigravity executable.
        choice.launch = restorable(&fx.a, "resume").launch;
        choice
    };
    let ac = choice(Some(&a.id));
    let bc = choice(Some(&b.id));
    let terminal = choice(None);
    let list = |c: &AgentChoice| fx.engine.importable_sessions(&fx.project.id, c).unwrap();
    let listed_a = list(&ac);
    let thread_a = fx
        .engine
        .import_session(&fx.project.id, &ac, &listed_a[0])
        .unwrap();
    assert!(
        fx.engine
            .import_session(&fx.project.id, &bc, &listed_a[0])
            .is_err(),
        "an outdated A listing may not be acted on as B"
    );
    let listed_b = list(&bc);
    assert_eq!(listed_a[0].info.session_id, listed_b[0].info.session_id);
    assert!(!listed_b[0].imported);
    assert!(!list(&terminal)[0].imported);
    let thread_b = fx
        .engine
        .import_session(&fx.project.id, &bc, &listed_b[0])
        .unwrap();
    assert!(list(&bc)[0].imported);
    let stored = |thread: &perihelion_core::Thread, c: &AgentChoice| {
        fx.engine.stored_native_session(&thread.id, c).unwrap()
    };
    assert!(stored(&thread_a, &bc).is_none());
    assert!(stored(&thread_b, &ac).is_none());
    assert!(stored(&thread_a, &terminal).is_none());
    let mut driver_a = fx.driver();
    let mut driver_b = fx.driver();
    let first = driver_a.turn(&thread_a, &ac, "A fixture");
    assert_eq!(driver_a.last_restore, Some(SessionRestore::Resumed));
    let second = driver_b.turn(&thread_a, &bc, "B fixture");
    assert!(second.plan.needs_new_native_session);
    assert_eq!(driver_b.last_restore, None);
    assert_ne!(first.plan.session.id, second.plan.session.id);
    assert_eq!(second.plan.session.account_id.as_ref(), Some(&b.id));
    assert_eq!(second.plan.session.used_tokens, None);
    fx.engine
        .set_active_provider_account("opencode", &b.id)
        .unwrap();
    driver_a.kill(&ac);
    let resumed_a = driver_a.turn(&thread_a, &ac, "back to A");
    assert_eq!(driver_a.last_restore, Some(SessionRestore::Resumed));
    assert_eq!(resumed_a.plan.session.id, first.plan.session.id);
    assert_eq!(
        stored(&thread_a, &ac).as_deref(),
        Some(listed_a[0].info.session_id.as_str())
    );

    fx.engine
        .remove_provider_account("opencode", &a.id)
        .unwrap();
    let replacement = fx.engine.add_provider_account("opencode", "A").unwrap();
    assert_ne!(a.id, replacement.id);
    assert!(stored(&thread_a, &choice(Some(&replacement.id))).is_none());
    assert!(fx.engine.connect(&ac, &fx.project_dir).is_err());
    assert!(
        fx.engine
            .import_session(&fx.project.id, &ac, &listed_a[1])
            .is_err()
    );
}
