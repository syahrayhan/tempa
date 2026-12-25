//! A full turn against the mock agent, and the failure paths of a turn.

mod common;

use common::{Fixture, of_kind};
use perihelion_acp::AgentEvent;
use perihelion_core::{DeliveryStatus, ItemKind, ItemStatus, RunStatus, ThreadStatus};
use perihelion_engine::Isolation;

#[test]
fn full_turn_records_user_assistant_command_and_plan_items() {
    let fx = Fixture::new();
    let thread = fx.thread("First", Isolation::Worktree);
    let mut driver = fx.driver();
    let result = driver.turn(&thread, &fx.a, "please summarize the repo");

    // The plan.
    let plan = &result.plan;
    assert_eq!(plan.run.ordinal, 1);
    assert_eq!(plan.run.status, RunStatus::Running);
    assert!(plan.handoff.is_none() && plan.marker_item.is_none());
    assert!(plan.needs_new_native_session);
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    assert_eq!(plan.new_items.len(), 1);
    assert_eq!(plan.new_items[0], plan.user_item);
    assert!(plan.prompt_text.ends_with("please summarize the repo"));
    assert!(
        plan.prompt_text.contains("Keep functions small"),
        "AGENTS.md is in the preamble"
    );
    assert!(plan.prompt_text.contains("### Repository map"));

    // The recorded history.
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let kinds: Vec<ItemKind> = view.items.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        [
            ItemKind::UserMessage,
            ItemKind::Reasoning,
            ItemKind::ProposedPlan,
            ItemKind::AssistantMessage,
            ItemKind::CommandExecution,
            ItemKind::AssistantMessage,
        ]
    );
    for item in &view.items {
        assert_eq!(item.status, ItemStatus::Completed, "{item:?}");
        assert_eq!(item.run_status, Some(RunStatus::Completed));
        assert_eq!(item.run_ordinal, 1);
        assert_eq!(item.run_id.as_ref(), Some(&plan.run.id));
        assert_eq!(item.session_id.as_ref(), Some(&plan.session.id));
    }
    assert_eq!(view.items[0].text, "please summarize the repo");
    assert!(
        view.items[3]
            .text
            .starts_with("Hello! I am the Perihelion mock agent.")
    );
    assert!(view.items[5].text.contains("The command finished"));

    let command = &view.items[4];
    assert_eq!(command.text, "Run `echo hello`\nhello");
    let detail = command.detail.as_ref().unwrap();
    assert_eq!(detail["output"], "hello");
    assert_eq!(detail["command"], "echo hello");
    assert_eq!(detail["tool_call_id"], "call_1");

    let plan_item = &view.items[2];
    assert_eq!(
        plan_item.text.matches("- [x] ").count(),
        3,
        "{}",
        plan_item.text
    );
    assert_eq!(
        plan_item.detail.as_ref().unwrap()["entries"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // Everything the UI saw matches what was stored.
    for item in &view.items[1..] {
        let last = result
            .changes
            .iter()
            .rev()
            .find(|c| c.item.id == item.id)
            .unwrap();
        assert_eq!(last.item.text, item.text, "{:?}", item.kind);
        assert_eq!(last.item.status, item.status);
    }
    let first_assistant = result
        .changes
        .iter()
        .find(|c| c.item.kind == ItemKind::AssistantMessage)
        .unwrap();
    assert!(first_assistant.created);
    assert_eq!(
        result
            .changes
            .iter()
            .filter(|c| c.created && c.item.kind == ItemKind::AssistantMessage)
            .count(),
        2
    );
    let command_changes: Vec<_> = result
        .changes
        .iter()
        .filter(|c| c.item.id == command.id)
        .collect();
    assert!(command_changes[0].created);
    assert_eq!(command_changes[0].item.status, ItemStatus::InProgress);
    assert_eq!(
        command_changes.last().unwrap().item.status,
        ItemStatus::Completed
    );

    // Run, session and thread.
    let runs = fx.engine.store().list_runs(&thread.id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, RunStatus::Completed);
    assert!(runs[0].finished_at.is_some());
    assert_eq!(view.sessions.len(), 1);
    let session = &view.sessions[0];
    assert_eq!(session.provider, "perihelion-demo");
    assert_eq!(session.native_session_id.as_deref(), Some("mock-session-1"));
    assert_eq!(session.last_completed_run_ordinal, 1);
    assert_eq!(session.used_tokens, Some(1234));
    assert_eq!(session.cost_micros, Some(12_340));
    assert_eq!(session.context_window, Some(200_000));
    assert_eq!(view.active_session.as_ref(), Some(session));
    assert_eq!(view.thread.status, ThreadStatus::Idle);

    // A checkpoint was taken before the turn and nothing has changed since.
    let checkpoints = fx.engine.checkpoints(&thread.id).unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].label, format!("run-1 {}", thread.id));
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());
}

#[test]
fn a_second_turn_on_the_same_live_session_needs_no_handoff() {
    let fx = Fixture::new();
    let thread = fx.thread("Two turns", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "one");
    let second = driver.turn(&thread, &fx.a, "two");
    assert_eq!(second.plan.run.ordinal, 2);
    assert!(!second.plan.needs_new_native_session);
    assert!(second.plan.handoff.is_none());
    assert_eq!(
        second.plan.prompt_text, "two",
        "a live session gets no preamble"
    );
    let view = fx.engine.thread_view(&thread.id).unwrap();
    assert_eq!(view.sessions.len(), 1);
    assert_eq!(view.sessions[0].last_completed_run_ordinal, 2);
    // The project root is not a checkout of its own worktree, but it is a git repo.
    let labels: Vec<_> = fx
        .engine
        .checkpoints(&thread.id)
        .unwrap()
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert_eq!(
        labels,
        [
            format!("run-1 {}", thread.id),
            format!("run-2 {}", thread.id)
        ]
    );
}

#[test]
fn an_agent_crash_fails_the_run_and_forgets_the_native_session() {
    let fx = Fixture::new();
    let thread = fx.thread("Crash", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    let result = driver.turn(&thread, &fx.a, "please crash now");

    assert!(matches!(
        result.events.last(),
        Some(AgentEvent::Exited { code: Some(3) })
    ));
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let runs = fx.engine.store().list_runs(&thread.id).unwrap();
    assert_eq!(runs[0].status, RunStatus::Failed);
    assert_eq!(view.thread.status, ThreadStatus::Failed);
    assert!(view.sessions[0].native_session_id.is_none());
    assert_eq!(view.sessions[0].last_completed_run_ordinal, 0);
    let errors = of_kind(&view.items, ItemKind::Error);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].text.contains("exit code 3"), "{}", errors[0].text);
    assert!(
        view.items
            .iter()
            .all(|i| i.status != ItemStatus::InProgress)
    );

    // The next turn starts a fresh native session and hands the history over.
    // (It is only planned: the handoff would carry the word that makes the
    // mock crash again.)
    driver.kill(&fx.a);
    let next = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "try again", false)
        .unwrap();
    assert!(next.needs_new_native_session);
    let handoff = next.handoff.expect("the failed run is handed over");
    assert_eq!(
        handoff.strategy,
        perihelion_core::HandoffStrategy::FullThreadSummary
    );
    assert!(next.prompt_text.contains("please crash now"));
}

#[test]
fn cancelling_a_turn_interrupts_the_run() {
    let fx = Fixture::new();
    let thread = fx.thread("Cancel", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    let result = driver.cancelled_turn(&thread, &fx.a, "start something long");

    let view = fx.engine.thread_view(&thread.id).unwrap();
    let runs = fx.engine.store().list_runs(&thread.id).unwrap();
    assert_eq!(runs[0].status, RunStatus::Interrupted);
    assert_eq!(view.thread.status, ThreadStatus::Idle);
    assert_eq!(of_kind(&view.items, ItemKind::RunInterruptResult).len(), 1);
    assert!(
        result
            .changes
            .iter()
            .any(|c| c.item.kind == ItemKind::RunInterruptResult && c.created)
    );
    assert!(
        view.items
            .iter()
            .all(|i| i.status != ItemStatus::InProgress)
    );
    // The provider saw the prompt, so the run counts as seen.
    assert_eq!(view.sessions[0].last_completed_run_ordinal, 1);
}

#[test]
fn a_dropped_turn_stays_failed_and_its_handoff_stays_pending() {
    let fx = Fixture::new();
    let thread = fx.thread("Dropped", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "first");

    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.b, "second", false)
        .unwrap();
    let handoff = plan.handoff.clone().expect("handoff");
    assert_eq!(handoff.status, DeliveryStatus::Pending);
    let stored = fx.engine.store().list_handoffs(&thread.id).unwrap();
    assert_eq!(stored.last().unwrap().status, DeliveryStatus::Pending);
    let mid = fx.engine.store().get_thread(&thread.id).unwrap().unwrap();
    assert_eq!(mid.status, ThreadStatus::Running);

    let mut recorder = fx.engine.recorder(&plan);
    assert!(!recorder.is_finished());
    recorder.finish_if_needed();
    assert!(recorder.is_finished());
    recorder.finish_if_needed();

    let stored = fx.engine.store().list_handoffs(&thread.id).unwrap();
    assert_eq!(
        stored.last().unwrap().status,
        DeliveryStatus::Pending,
        "delivery is unknown"
    );
    let runs = fx.engine.store().list_runs(&thread.id).unwrap();
    assert_eq!(runs.last().unwrap().status, RunStatus::Failed);
    let after = fx.engine.store().get_thread(&thread.id).unwrap().unwrap();
    assert_eq!(after.status, ThreadStatus::Failed);
}

#[test]
fn a_turn_left_running_by_a_closed_app_is_settled_on_the_next_start() {
    let fx = Fixture::new();
    let thread = fx.thread("Closed mid-turn", Isolation::ProjectRoot);
    let quiet = fx.thread("Quiet", Isolation::ProjectRoot);

    // The app closes after planning the turn: nothing ever finishes the run.
    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "first", false)
        .unwrap();
    let store = fx.engine.store();
    assert_eq!(
        store.get_thread(&thread.id).unwrap().unwrap().status,
        ThreadStatus::Running
    );

    assert_eq!(fx.engine.recover_interrupted_runs().unwrap(), 1);

    assert_eq!(
        store.get_thread(&thread.id).unwrap().unwrap().status,
        ThreadStatus::Idle
    );
    let runs = store.list_runs(&thread.id).unwrap();
    let run = runs.iter().find(|run| run.id == plan.run.id).unwrap();
    assert_eq!(run.status, RunStatus::Interrupted);
    assert!(run.finished_at.is_some());
    let marker = store
        .list_items(&thread.id)
        .unwrap()
        .into_iter()
        .find(|item| item.kind == perihelion_core::ItemKind::RunInterruptResult)
        .expect("an interrupted run leaves a marker");
    assert_eq!(marker.run_id.as_ref(), Some(&plan.run.id));
    assert_eq!(
        store.get_thread(&quiet.id).unwrap().unwrap().status,
        ThreadStatus::Idle
    );
    // Nothing is left to settle.
    assert_eq!(fx.engine.recover_interrupted_runs().unwrap(), 0);
}

#[test]
fn recovery_fails_items_left_in_progress_by_the_interrupted_run() {
    use perihelion_core::{Item, ItemId, ItemKind, now_ms};

    let fx = Fixture::new();
    let thread = fx.thread("Streaming", Isolation::ProjectRoot);
    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "go", false)
        .unwrap();
    let store = fx.engine.store();
    let item = Item {
        id: ItemId::generate(),
        thread_id: thread.id.clone(),
        run_id: Some(plan.run.id.clone()),
        run_ordinal: plan.run.ordinal,
        session_id: None,
        kind: ItemKind::AssistantMessage,
        text: "partial".into(),
        detail: None,
        status: ItemStatus::InProgress,
        run_status: None,
        created_at: now_ms(),
    };
    store.insert_item(&item).unwrap();

    assert_eq!(fx.engine.recover_interrupted_runs().unwrap(), 1);

    let settled = store.get_item(&item.id).unwrap().unwrap();
    assert_eq!(settled.status, ItemStatus::Failed);
    assert_eq!(settled.text, "partial");
}
