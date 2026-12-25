//! A restarted agent process: the stored native session comes back through
//! `session/resume` or `session/load` when the agent supports it, and the
//! thread is handed over again only when it doesn't.

mod common;

use common::Fixture;
use perihelion_acp::{AgentEvent, SessionRestore};
use perihelion_core::{HandoffStrategy, ItemKind};
use perihelion_engine::{AgentChoice, Isolation};

const FIRST: &str = "first request about parsing";
const SECOND: &str = "second request after a restart";

/// The assistant text of a turn's events.
fn message_text(events: &[AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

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
fn a_resumable_agent_keeps_its_session_across_a_restart() {
    let fx = Fixture::new();
    let a = restorable(&fx.a, "resume");
    let thread = fx.thread("Resume", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &a, FIRST);
    assert_eq!(driver.last_restore, None, "nothing stored yet");
    let before = fx.engine.store().list_sessions(&thread.id).unwrap();
    let native = before[0].native_session_id.clone().expect("native id");

    driver.kill(&a);
    let two = driver.turn(&thread, &a, SECOND);
    assert_eq!(driver.last_restore, Some(SessionRestore::Resumed));
    let plan = &two.plan;
    assert!(!plan.needs_new_native_session, "the session came back");
    assert_eq!(
        plan.session.native_session_id.as_deref(),
        Some(native.as_str())
    );
    assert!(plan.handoff.is_none(), "the agent already has run 1");
    assert!(
        !plan.prompt_text.contains(FIRST),
        "no history is sent again: {}",
        plan.prompt_text
    );
    assert!(
        !plan.prompt_text.contains("Keep functions small"),
        "a restored session needs no preamble"
    );
    assert!(plan.prompt_text.ends_with(SECOND));
    assert!(
        message_text(&two.events).starts_with("[restored via session/resume, 0 MCP servers] "),
        "{}",
        message_text(&two.events)
    );
    let after = fx.engine.store().list_sessions(&thread.id).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].native_session_id.as_deref(), Some(native.as_str()));
}

#[test]
fn a_loaded_session_does_not_record_the_replayed_history() {
    let fx = Fixture::new();
    let a = restorable(&fx.a, "load");
    let thread = fx.thread("Load", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &a, FIRST);
    let items_before = fx.engine.store().list_items(&thread.id).unwrap().len();

    driver.kill(&a);
    let two = driver.turn(&thread, &a, SECOND);
    assert_eq!(driver.last_restore, Some(SessionRestore::Loaded));
    assert!(!two.plan.needs_new_native_session);
    assert!(two.plan.handoff.is_none());

    let items = fx.engine.store().list_items(&thread.id).unwrap();
    assert!(
        !items.iter().any(|i| i.text.contains("an earlier answer")
            || i.text.contains("an earlier question")),
        "the replay must not land in the thread"
    );
    let user_messages = items
        .iter()
        .filter(|i| i.kind == ItemKind::UserMessage)
        .count();
    assert_eq!(user_messages, 2);
    assert!(items.len() > items_before);
}

#[test]
fn a_refused_restore_falls_back_to_a_full_handoff() {
    let fx = Fixture::new();
    let a = restorable(&fx.a, "both");
    let thread = fx.thread("Gone", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &a, FIRST);

    // The agent no longer knows the stored session.
    let mut session = fx.engine.store().list_sessions(&thread.id).unwrap()[0].clone();
    session.native_session_id = Some("forgotten".to_owned());
    fx.engine.store().upsert_session(&session).unwrap();

    driver.kill(&a);
    let two = driver.turn(&thread, &a, SECOND);
    assert_eq!(driver.last_restore, None);
    let plan = &two.plan;
    assert!(plan.needs_new_native_session);
    let handoff = plan.handoff.as_ref().expect("handoff");
    assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
    assert!(plan.prompt_text.contains(FIRST));
    let after = fx.engine.store().list_sessions(&thread.id).unwrap();
    assert_eq!(
        after[0].native_session_id.as_deref(),
        Some("mock-session-1")
    );
}

#[test]
fn an_agent_without_restore_support_is_not_asked() {
    let fx = Fixture::new();
    let thread = fx.thread("Plain", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, FIRST);
    driver.kill(&fx.a);
    let two = driver.turn(&thread, &fx.a, SECOND);
    assert_eq!(driver.last_restore, None);
    assert!(two.plan.needs_new_native_session);
    assert!(two.plan.prompt_text.contains(FIRST));
}
