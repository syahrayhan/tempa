//! Switching provider mid-thread: portable context handoff between the two
//! offline demo agents.

mod common;

use std::collections::HashSet;

use common::Fixture;
use perihelion_core::{
    DeliveryStatus, HandoffStrategy, ItemKind, MemoryScope, RunStatus, ThreadStatus,
};
use perihelion_engine::Isolation;

const FIRST: &str = "first request about parsing";
const SECOND: &str = "second parsing request from provider b";
const THIRD: &str = "third request back on a";

#[test]
fn switching_provider_hands_the_whole_thread_over() {
    let fx = Fixture::new();
    fx.engine
        .add_memory(
            &fx.project.id,
            "parsing must stay streaming",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    let thread = fx.thread("Switch", Isolation::Worktree);
    let mut driver = fx.driver();

    let one = driver.turn(&thread, &fx.a, FIRST);
    assert!(
        one.plan.handoff.is_none(),
        "nothing to hand over on the first turn"
    );
    assert!(
        one.plan.prompt_text.contains("parsing must stay streaming"),
        "memory is in the preamble"
    );

    let two = driver.turn(&thread, &fx.b, SECOND);
    let plan = &two.plan;
    assert_eq!(plan.run.ordinal, 2);
    assert!(
        plan.needs_new_native_session,
        "provider B has no native session"
    );
    let handoff = plan.handoff.as_ref().expect("handoff");
    assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
    assert_eq!((handoff.covered_run_from, handoff.covered_run_to), (1, 1));
    assert_eq!(handoff.status, DeliveryStatus::Pending);
    assert_eq!(handoff.to_session_id, plan.session.id);
    assert_eq!(handoff.native_session_id, None);
    assert!(handoff.item_ids.contains(&one.plan.user_item.id));
    assert!(handoff.omitted_item_ids.is_empty());
    assert!(handoff.bytes > 0);

    // The prompt: memory preamble, the handoff with the earlier request, the new request.
    let prompt = &plan.prompt_text;
    assert!(prompt.contains("Keep functions small"));
    assert!(
        prompt.contains("parsing must stay streaming"),
        "memory follows the thread to B"
    );
    assert!(prompt.contains("Context handoff (full_thread_summary)"));
    assert!(
        prompt.contains(FIRST),
        "the earlier user request is in the handoff"
    );
    assert!(prompt.ends_with(&format!("User message:\n{SECOND}")));
    assert!(prompt.find("Keep functions small") < prompt.find("Context handoff"));

    // The marker item.
    let marker = plan.marker_item.as_ref().expect("marker");
    assert_eq!(marker.kind, ItemKind::HandoffMarker);
    assert_eq!(plan.new_items, [plan.user_item.clone(), marker.clone()]);
    assert!(
        marker
            .text
            .contains("perihelion-demo/demo to perihelion-demo-b/demo-b"),
        "{}",
        marker.text
    );
    let detail = marker.detail.as_ref().unwrap();
    assert_eq!(detail["from_provider"], "perihelion-demo");
    assert_eq!(detail["from_model"], "demo");
    assert_eq!(detail["to_provider"], "perihelion-demo-b");
    assert_eq!(detail["to_model"], "demo-b");
    assert_eq!(detail["strategy"], "full_thread_summary");
    assert_eq!(detail["bytes"], handoff.bytes);
    assert!(detail["tokens"].as_u64().unwrap() > 0);
    assert_eq!(
        detail["items"].as_u64().unwrap() as usize,
        handoff.item_ids.len()
    );
    assert_eq!(detail["omitted"], 0);
    assert!(detail["elapsed_micros"].is_u64());

    // Pending became Inline when the turn finished.
    let view = fx.engine.thread_view(&thread.id).unwrap();
    assert_eq!(view.handoffs.len(), 1);
    assert_eq!(view.handoffs[0].status, DeliveryStatus::Inline);
    assert_eq!(view.handoffs[0].id, handoff.id);
    assert!(view.items.iter().any(|i| i.id == marker.id));
    assert_eq!(view.sessions.len(), 2);
    let session_b = view
        .sessions
        .iter()
        .find(|s| s.provider == "perihelion-demo-b")
        .unwrap();
    assert_eq!(session_b.last_completed_run_ordinal, 2);
    assert_eq!(view.active_session.as_ref().unwrap().id, session_b.id);
    assert_eq!(view.thread.status, ThreadStatus::Idle);
}

#[test]
fn switching_back_carries_only_what_the_first_provider_missed() {
    let fx = Fixture::new();
    let thread = fx.thread("Back and forth", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, FIRST);
    driver.turn(&thread, &fx.b, SECOND);

    let three = driver.turn(&thread, &fx.a, THIRD);
    let plan = &three.plan;
    assert!(!plan.needs_new_native_session, "A's process is still alive");
    let handoff = plan.handoff.as_ref().expect("handoff");
    assert_eq!(handoff.strategy, HandoffStrategy::DeltaSinceTargetLastSeen);
    assert_eq!((handoff.covered_run_from, handoff.covered_run_to), (2, 2));
    assert_eq!(handoff.native_session_id.as_deref(), Some("mock-session-1"));

    let view = fx.engine.thread_view(&thread.id).unwrap();
    let carried: HashSet<_> = handoff.item_ids.iter().collect();
    assert!(!carried.is_empty());
    for item in &view.items {
        if carried.contains(&item.id) {
            assert_eq!(item.run_ordinal, 2, "only run 2 was missed: {item:?}");
        }
    }
    let run_two_user = view
        .items
        .iter()
        .find(|i| i.run_ordinal == 2 && i.kind == ItemKind::UserMessage)
        .unwrap();
    assert!(carried.contains(&run_two_user.id));
    let run_one_user = view
        .items
        .iter()
        .find(|i| i.run_ordinal == 1 && i.kind == ItemKind::UserMessage)
        .unwrap();
    assert!(!carried.contains(&run_one_user.id));

    let prompt = &plan.prompt_text;
    assert!(prompt.contains("Context handoff (delta_since_target_last_seen)"));
    assert!(prompt.contains(SECOND));
    assert!(
        !prompt.contains(FIRST),
        "run 1 is already in A's native session"
    );
    assert!(
        !prompt.contains("Keep functions small"),
        "a live session needs no preamble"
    );
    assert!(prompt.ends_with(&format!("User message:\n{THIRD}")));

    let marker = plan.marker_item.as_ref().unwrap();
    let detail = marker.detail.as_ref().unwrap();
    assert_eq!(detail["from_provider"], "perihelion-demo-b");
    assert_eq!(detail["to_provider"], "perihelion-demo");
    assert_eq!(detail["strategy"], "delta_since_target_last_seen");
    let handoffs = fx.engine.store().list_handoffs(&thread.id).unwrap();
    assert_eq!(handoffs.len(), 2);
    assert!(handoffs.iter().all(|h| h.status == DeliveryStatus::Inline));

    // Everything is caught up now: another turn on A needs nothing.
    let four = driver.turn(&thread, &fx.a, "fourth request");
    assert!(four.plan.handoff.is_none());
    assert_eq!(four.plan.prompt_text, "fourth request");
}

#[test]
fn a_dead_agent_process_forces_a_full_summary() {
    let fx = Fixture::new();
    let thread = fx.thread("Restart", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, FIRST);
    let before = fx.engine.store().list_sessions(&thread.id).unwrap();
    assert!(before[0].native_session_id.is_some());

    driver.kill(&fx.a);
    let two = driver.turn(&thread, &fx.a, "second request after a restart");
    let plan = &two.plan;
    assert!(plan.needs_new_native_session);
    assert!(
        plan.session.native_session_id.is_none(),
        "the dead native session id is cleared"
    );
    assert_eq!(
        plan.session.id, before[0].id,
        "the same provider session is reused"
    );
    let handoff = plan.handoff.as_ref().expect("handoff");
    assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
    assert_eq!((handoff.covered_run_from, handoff.covered_run_to), (1, 1));
    assert!(plan.prompt_text.contains(FIRST));
    assert!(plan.prompt_text.contains("Keep functions small"));
    let detail = plan.marker_item.as_ref().unwrap().detail.as_ref().unwrap();
    assert_eq!(detail["from_provider"], detail["to_provider"]);

    let after = fx.engine.store().list_sessions(&thread.id).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].native_session_id.as_deref(),
        Some("mock-session-1"),
        "a new process, a new native session"
    );
}

#[test]
fn an_exhausted_budget_drops_the_native_session_and_goes_on_without_history() {
    let fx = Fixture::new();
    let thread = fx.thread("Tiny window", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, FIRST);
    driver.turn(&thread, &fx.b, SECOND);

    // A's window is too small for any history.
    let mut session_a = fx
        .engine
        .store()
        .find_session(&thread.id, &fx.a.provider, &fx.a.model, None)
        .unwrap()
        .unwrap();
    session_a.context_window = Some(1_000);
    fx.engine.store().upsert_session(&session_a).unwrap();

    let three = driver.turn(&thread, &fx.a, THIRD);
    let plan = &three.plan;
    assert!(plan.handoff.is_none() && plan.marker_item.is_none());
    assert!(
        plan.needs_new_native_session,
        "the native session was dropped"
    );
    assert!(
        plan.warnings.iter().any(|w| w.contains("history budget")),
        "{:?}",
        plan.warnings
    );
    assert!(!plan.prompt_text.contains(SECOND));
    let runs = fx.engine.store().list_runs(&thread.id).unwrap();
    assert_eq!(runs.last().unwrap().status, RunStatus::Completed);
}

#[test]
fn an_unreported_native_context_is_estimated_and_can_call_for_a_fresh_session() {
    let fx = Fixture::new();
    let thread = fx.thread("Full window", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    let long = format!("{FIRST} {}", "padding ".repeat(12_000));
    driver.turn(&thread, &fx.a, &long);
    driver.turn(&thread, &fx.b, SECOND);

    // A reports no usage, and holds some 24,000 tokens of a 40,000 window.
    let mut session_a = fx
        .engine
        .store()
        .find_session(&thread.id, &fx.a.provider, &fx.a.model, None)
        .unwrap()
        .unwrap();
    session_a.context_window = Some(40_000);
    session_a.used_tokens = None;
    fx.engine.store().upsert_session(&session_a).unwrap();

    let plan = driver.turn(&thread, &fx.a, THIRD).plan;
    assert!(plan.needs_new_native_session, "{:?}", plan.warnings);
    let handoff = plan.handoff.expect("a bounded history");
    assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
}

#[test]
fn items_that_do_not_fit_the_budget_are_omitted_and_listed() {
    let fx = Fixture::new();
    let thread = fx.thread("Long history", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    let long = format!("{FIRST} {}", "padding ".repeat(1_500));
    driver.turn(&thread, &fx.a, &long);

    // Provider B already has a session with a small context window.
    let session_b = perihelion_core::ProviderSession {
        id: perihelion_core::ProviderSessionId::generate(),
        thread_id: thread.id.clone(),
        account_id: None,
        provider: fx.b.provider.clone(),
        model: fx.b.model.clone(),
        native_session_id: None,
        last_completed_run_ordinal: 0,
        context_window: Some(5_000),
        used_tokens: None,
        created_at: perihelion_core::now_ms(),
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
    };
    fx.engine.store().upsert_session(&session_b).unwrap();

    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.b, "short follow up", false)
        .unwrap();
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    let handoff = plan.handoff.expect("handoff");
    let items = fx.engine.thread_view(&thread.id).unwrap().items;
    let long_item = items.iter().find(|i| i.text == long).unwrap();
    assert!(
        handoff.omitted_item_ids.contains(&long_item.id),
        "the long message is left out"
    );
    assert!(!handoff.item_ids.contains(&long_item.id));
    assert!(!handoff.item_ids.is_empty());
    assert!(
        plan.prompt_text.contains(long_item.id.as_str()),
        "its id is listed for thread_read"
    );
    assert!(!plan.prompt_text.contains("padding padding"));
    let detail = plan.marker_item.unwrap().detail.unwrap();
    assert_eq!(
        detail["omitted"].as_u64().unwrap() as usize,
        handoff.omitted_item_ids.len()
    );

    // The agent can recover the omitted item page by page.
    let first = fx
        .engine
        .thread_read(&thread.id, &long_item.id, 100, 0)
        .unwrap();
    assert_eq!(first.text.chars().count(), 100);
    assert!(first.next_text_offset.is_some());
}

#[test]
fn history_after_a_budgeted_handoff_can_be_read_back_page_by_page() {
    let fx = Fixture::new();
    let thread = fx.thread("Read back", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, FIRST);
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let message = view
        .items
        .iter()
        .find(|i| i.kind == ItemKind::AssistantMessage)
        .unwrap();

    let mut offset = 0;
    let mut text = String::new();
    loop {
        let chunk = fx
            .engine
            .thread_read(&thread.id, &message.id, 16, offset)
            .unwrap();
        assert!(chunk.text.chars().count() <= 16);
        text.push_str(&chunk.text);
        match chunk.next_text_offset {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert_eq!(text, message.text);
}
