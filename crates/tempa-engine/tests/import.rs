//! Importing an agent's own earlier sessions (`session/list`) as threads.

mod common;

use common::Fixture;
use tempa_acp::{AgentEvent, SessionRestore};
use tempa_engine::AgentChoice;

/// `choice` with the mock agent advertising `how` (`resume`, `load`, `both`).
fn restorable(choice: &AgentChoice, how: &str) -> AgentChoice {
    let mut choice = choice.clone();
    choice
        .launch
        .env
        .push(("TEMPA_MOCK_RESTORE".to_owned(), how.to_owned()));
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
