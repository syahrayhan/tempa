//! The recorder fed with hand-made events, for cases the mock agent cannot produce.

mod common;

use common::Fixture;
use perihelion_acp::{
    AgentEvent, PermissionKind, PermissionOption, PlanEntry, PlanStatus, ToolDiff, ToolKind,
    ToolStatus,
};
use perihelion_core::{DeliveryStatus, ItemKind, ItemStatus, RunStatus, Thread, ThreadStatus};
use perihelion_engine::{Isolation, TurnPlan, TurnRecorder};

struct Setup {
    fx: Fixture,
    thread: Thread,
    plan: TurnPlan,
    recorder: TurnRecorder,
}

fn setup() -> Setup {
    let fx = Fixture::new();
    let thread = fx.thread("Synthetic", Isolation::ProjectRoot);
    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "do things", false)
        .unwrap();
    let recorder = fx.engine.recorder(&plan);
    Setup {
        fx,
        thread,
        plan,
        recorder,
    }
}

fn chunk(text: &str) -> AgentEvent {
    AgentEvent::MessageChunk {
        session_id: "s".into(),
        text: text.into(),
    }
}

fn tool_call(id: &str, title: &str, kind: ToolKind, locations: &[&str]) -> AgentEvent {
    AgentEvent::ToolCall {
        session_id: "s".into(),
        tool_call_id: id.into(),
        title: title.into(),
        kind,
        status: ToolStatus::Pending,
        raw_input: serde_json::Value::Null,
        locations: locations.iter().map(|l| (*l).to_owned()).collect(),
    }
}

fn update(
    id: &str,
    status: Option<ToolStatus>,
    content: Option<&str>,
    diff: Option<ToolDiff>,
) -> AgentEvent {
    AgentEvent::ToolCallUpdate {
        session_id: "s".into(),
        tool_call_id: id.into(),
        status,
        title: None,
        content_text: content.map(str::to_owned),
        diff,
    }
}

fn finished(reason: &str) -> AgentEvent {
    AgentEvent::PromptFinished {
        session_id: "s".into(),
        stop_reason: reason.into(),
    }
}

fn thread_status(s: &Setup) -> ThreadStatus {
    s.fx.engine
        .store()
        .get_thread(&s.thread.id)
        .unwrap()
        .unwrap()
        .status
}

fn stored(s: &Setup, id: &perihelion_core::ItemId) -> perihelion_core::Item {
    s.fx.engine
        .store()
        .get_item(id)
        .unwrap()
        .expect("stored item")
}

#[test]
fn the_recorder_can_move_to_another_thread() {
    fn assert_send<T: Send>() {}
    assert_send::<TurnRecorder>();
    assert_send::<perihelion_engine::ItemChange>();
}

#[test]
fn session_started_stores_the_native_id() {
    let mut s = setup();
    assert!(
        s.recorder
            .apply(&AgentEvent::SessionStarted {
                session_id: "native-1".into()
            })
            .is_empty()
    );
    let session =
        s.fx.engine
            .store()
            .get_session(&s.plan.session.id)
            .unwrap()
            .unwrap();
    assert_eq!(session.native_session_id.as_deref(), Some("native-1"));
}

#[test]
fn streamed_text_is_written_after_a_pause_and_at_boundaries() {
    let mut s = setup();
    let first = s.recorder.apply(&chunk("alpha "));
    assert!(first[0].created);
    let id = first[0].item.id.clone();
    assert_eq!(first[0].item.status, ItemStatus::InProgress);

    std::thread::sleep(std::time::Duration::from_millis(300));
    s.recorder.apply(&chunk("beta "));
    assert_eq!(
        stored(&s, &id).text,
        "alpha beta ",
        "a write is due after 250 ms"
    );

    let third = s.recorder.apply(&chunk("gamma"));
    assert!(!third[0].created);
    assert_eq!(third[0].item.text, "alpha beta gamma");

    // A tool call is an item boundary: the message is completed and written.
    s.recorder
        .apply(&tool_call("t1", "Read a file", ToolKind::Read, &[]));
    let message = stored(&s, &id);
    assert_eq!(message.text, "alpha beta gamma");
    assert_eq!(message.status, ItemStatus::Completed);

    // Text after a tool call starts a new message item.
    let after = s.recorder.apply(&chunk("delta"));
    assert!(after[0].created);
    assert_ne!(after[0].item.id, id);
}

#[test]
fn tool_calls_become_command_file_change_and_tool_items() {
    let mut s = setup();
    let workdir = s.fx.project_dir.canonicalize().unwrap();
    let abs = workdir.join("src").join("lib.rs");

    s.recorder
        .apply(&tool_call("c", "Run tests", ToolKind::Execute, &[]));
    s.recorder
        .apply(&update("c", Some(ToolStatus::InProgress), None, None));
    let done = s.recorder.apply(&update(
        "c",
        Some(ToolStatus::Failed),
        Some("test failed\nexit 1"),
        None,
    ));
    assert_eq!(done[0].item.kind, ItemKind::CommandExecution);
    assert_eq!(done[0].item.status, ItemStatus::Failed);
    assert_eq!(done[0].item.text, "Run tests\ntest failed\nexit 1");

    s.recorder.apply(&tool_call(
        "e",
        "Edit lib",
        ToolKind::Edit,
        &[abs.to_str().unwrap()],
    ));
    let edit = s.recorder.apply(&update(
        "e",
        Some(ToolStatus::Completed),
        None,
        Some(ToolDiff {
            path: abs.to_string_lossy().into_owned(),
            old_text: Some("a\nb\nc\n".into()),
            new_text: "a\nB\nc\nd\n".into(),
        }),
    ));
    let item = &edit[0].item;
    assert_eq!(item.kind, ItemKind::FileChange);
    assert_eq!(item.text, "src/lib.rs (+2 -1)");
    let detail = item.detail.as_ref().unwrap();
    assert_eq!(detail["path"], "src/lib.rs");
    assert_eq!(detail["old_text"], "a\nb\nc\n");
    assert_eq!(detail["new_text"], "a\nB\nc\nd\n");
    assert_eq!(stored(&s, &item.id).detail, item.detail);

    // A call of another kind that carries a diff reads as a file change.
    s.recorder
        .apply(&tool_call("o", "Apply patch", ToolKind::Other, &[]));
    let patch = s.recorder.apply(&update(
        "o",
        Some(ToolStatus::Completed),
        None,
        Some(ToolDiff {
            path: "new.txt".into(),
            old_text: None,
            new_text: "x\n".into(),
        }),
    ));
    assert_eq!(patch[0].item.kind, ItemKind::FileChange);
    assert_eq!(patch[0].item.text, "new.txt (+1 -0)");

    s.recorder
        .apply(&tool_call("r", "Read src/lib.rs", ToolKind::Read, &[]));
    let read = s.recorder.apply(&update(
        "r",
        Some(ToolStatus::Completed),
        Some("contents"),
        None,
    ));
    assert_eq!(read[0].item.kind, ItemKind::ToolCall);
    assert_eq!(read[0].item.text, "Read src/lib.rs\ncontents");
    assert_eq!(read[0].item.detail.as_ref().unwrap()["kind"], "read");

    // An update for a call that was never announced still shows up.
    let stray = s
        .recorder
        .apply(&update("ghost", Some(ToolStatus::Completed), None, None));
    assert!(stray[0].created);
    assert_eq!(stray[0].item.kind, ItemKind::ToolCall);
}

#[test]
fn unfinished_tool_calls_fail_with_a_failed_run_and_complete_with_a_good_one() {
    for (reason, expected) in [
        ("end_turn", ItemStatus::Completed),
        ("error", ItemStatus::Failed),
    ] {
        let mut s = setup();
        let started = s
            .recorder
            .apply(&tool_call("t", "Long command", ToolKind::Execute, &[]));
        let id = started[0].item.id.clone();
        assert!(
            s.fx.engine.store().get_item(&id).unwrap().is_none(),
            "in-progress tool items are not stored yet"
        );
        let end = s.recorder.apply(&finished(reason));
        assert!(
            end.iter()
                .any(|c| c.item.id == id && c.item.status == expected)
        );
        assert_eq!(stored(&s, &id).status, expected);
    }
}

#[test]
fn the_plan_is_one_item_updated_in_place() {
    let mut s = setup();
    let entries = |a, b| {
        vec![
            PlanEntry {
                content: "one".into(),
                status: a,
            },
            PlanEntry {
                content: "two".into(),
                status: b,
            },
        ]
    };
    let first = s.recorder.apply(&AgentEvent::Plan {
        session_id: "s".into(),
        entries: entries(PlanStatus::InProgress, PlanStatus::Pending),
    });
    assert!(first[0].created);
    assert_eq!(first[0].item.kind, ItemKind::ProposedPlan);
    assert_eq!(first[0].item.text, "- [~] one\n- [ ] two");
    let second = s.recorder.apply(&AgentEvent::Plan {
        session_id: "s".into(),
        entries: entries(PlanStatus::Completed, PlanStatus::InProgress),
    });
    assert!(!second[0].created);
    assert_eq!(second[0].item.id, first[0].item.id);
    s.recorder.apply(&finished("end_turn"));
    let item = stored(&s, &first[0].item.id);
    assert_eq!(item.text, "- [x] one\n- [~] two");
    assert_eq!(item.status, ItemStatus::Completed);
}

#[test]
fn usage_updates_the_session() {
    let mut s = setup();
    s.recorder.apply(&AgentEvent::Usage {
        session_id: "s".into(),
        used_tokens: 4200,
        context_window: 100_000,
        cost: Some(perihelion_acp::UsageCost {
            amount: 0.5,
            currency: "usd".into(),
        }),
    });
    let session =
        s.fx.engine
            .store()
            .get_session(&s.plan.session.id)
            .unwrap()
            .unwrap();
    assert_eq!(session.used_tokens, Some(4200));
    assert_eq!(session.context_window, Some(100_000));
    assert_eq!(session.cost_micros, Some(500_000));
    assert_eq!(session.cost_currency.as_deref(), Some("USD"));
}

#[test]
fn recorder_status_distinguishes_failed_completed_and_interrupted_fixture_events() {
    for (event, expected) in [
        (finished("end_turn"), RunStatus::Completed),
        (finished("error"), RunStatus::Failed),
        (finished("cancelled"), RunStatus::Interrupted),
        (AgentEvent::Exited { code: Some(42) }, RunStatus::Failed),
    ] {
        let mut s = setup();
        assert_eq!(s.recorder.outcome(), None);
        s.recorder.apply(&event);
        assert_eq!(s.recorder.outcome(), Some(expected));
    }
    let mut s = setup();
    s.recorder.finish_if_needed();
    assert_eq!(s.recorder.outcome(), Some(RunStatus::Failed));
}

#[test]
fn a_stopped_turn_is_interrupted_however_the_agent_ends_it() {
    for event in [
        finished("cancelled"),
        finished("end_turn"),
        finished("error"),
        AgentEvent::Exited { code: Some(1) },
    ] {
        let mut s = setup();
        s.recorder.stop_requested(true);
        let changes = s.recorder.apply(&event);
        assert_eq!(s.recorder.outcome(), Some(RunStatus::Interrupted));
        assert_eq!(thread_status(&s), ThreadStatus::Idle);
        let kinds: Vec<_> = changes.iter().map(|change| change.item.kind).collect();
        assert_eq!(kinds, [ItemKind::RunInterruptResult], "{event:?}");
    }
}

#[test]
fn a_permission_request_pauses_the_thread_until_the_next_event() {
    let mut s = setup();
    let mut settings = s.fx.engine.settings().unwrap();
    settings.desktop_notifications = false;
    settings.notify_on_approval = false;
    s.fx.engine.save_settings(&settings).unwrap();
    assert_eq!(thread_status(&s), ThreadStatus::Running);
    s.recorder.apply(&chunk("I need to edit a file."));
    s.recorder.apply(&AgentEvent::PermissionRequest {
        request_id: "req-1".into(),
        session_id: "s".into(),
        tool_call_id: "t".into(),
        title: "Edit file".into(),
        options: vec![PermissionOption {
            id: "allow".into(),
            label: "Allow".into(),
            kind: PermissionKind::AllowOnce,
        }],
    });
    assert_eq!(thread_status(&s), ThreadStatus::NeedsApproval);
    let pending = s.recorder.pending_permission().expect("pending");
    assert_eq!(
        (pending.request_id.as_str(), pending.title.as_str()),
        ("req-1", "Edit file")
    );
    assert_eq!(pending.options.len(), 1);

    // Noise on stderr does not mean the caller answered.
    s.recorder.apply(&AgentEvent::Stderr {
        line: "noise".into(),
    });
    assert!(s.recorder.pending_permission().is_some());
    assert_eq!(thread_status(&s), ThreadStatus::NeedsApproval);

    s.recorder.apply(&chunk(" Done."));
    assert!(s.recorder.pending_permission().is_none());
    assert_eq!(thread_status(&s), ThreadStatus::Running);
}

#[test]
fn a_taken_back_permission_request_stops_waiting() {
    let mut s = setup();
    let ask = |request: &str, session: &str| AgentEvent::PermissionRequest {
        request_id: request.into(),
        session_id: session.into(),
        tool_call_id: "t".into(),
        title: "Edit file".into(),
        options: Vec::new(),
    };
    s.recorder.apply(&ask("req-1", "s"));
    s.recorder.apply(&AgentEvent::PermissionWithdrawn {
        request_id: "another".into(),
    });
    assert!(s.recorder.pending_permission().is_some());
    s.recorder.apply(&AgentEvent::PermissionWithdrawn {
        request_id: "req-1".into(),
    });
    assert!(s.recorder.pending_permission().is_none());
    assert_eq!(thread_status(&s), ThreadStatus::Running);
}

#[test]
fn errors_become_error_items() {
    let mut s = setup();
    let changes = s.recorder.apply(&AgentEvent::Error {
        message: "rate limited".into(),
    });
    assert!(changes[0].created);
    assert_eq!(changes[0].item.kind, ItemKind::Error);
    assert_eq!(changes[0].item.status, ItemStatus::Failed);
    assert_eq!(stored(&s, &changes[0].item.id).text, "rate limited");
}

#[test]
fn a_failed_prompt_fails_the_run_and_keeps_the_handoff_pending() {
    let fx = Fixture::new();
    let thread = fx.thread("Failing", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "first");
    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.b, "second", false)
        .unwrap();
    let mut recorder = fx.engine.recorder(&plan);
    recorder.apply(&AgentEvent::Error {
        message: "boom".into(),
    });
    recorder.apply(&finished("error"));
    assert!(recorder.is_finished());
    let runs = fx.engine.store().list_runs(&thread.id).unwrap();
    assert_eq!(runs.last().unwrap().status, RunStatus::Failed);
    let thread = fx.engine.store().get_thread(&thread.id).unwrap().unwrap();
    assert_eq!(thread.status, ThreadStatus::Failed);
    let handoffs = fx.engine.store().list_handoffs(&thread.id).unwrap();
    assert_eq!(handoffs.last().unwrap().status, DeliveryStatus::Pending);
}

#[test]
fn events_after_the_end_of_the_turn_are_ignored() {
    let mut s = setup();
    s.recorder.apply(&chunk("hi"));
    s.recorder.apply(&finished("end_turn"));
    assert!(s.recorder.apply(&chunk("late")).is_empty());
    assert!(
        s.recorder
            .apply(&AgentEvent::Exited { code: Some(0) })
            .is_empty()
    );
    let runs = s.fx.engine.store().list_runs(&s.thread.id).unwrap();
    assert_eq!(runs[0].status, RunStatus::Completed);
    assert_eq!(thread_status(&s), ThreadStatus::Idle);
}

#[test]
fn exiting_before_the_prompt_finished_fails_the_run() {
    let mut s = setup();
    s.recorder.apply(&AgentEvent::SessionStarted {
        session_id: "native".into(),
    });
    s.recorder.apply(&chunk("partial"));
    let changes = s.recorder.apply(&AgentEvent::Exited { code: None });
    assert!(
        changes
            .iter()
            .any(|c| c.item.kind == ItemKind::Error && c.created)
    );
    assert!(s.recorder.is_finished());
    let runs = s.fx.engine.store().list_runs(&s.thread.id).unwrap();
    assert_eq!(runs[0].status, RunStatus::Failed);
    let session =
        s.fx.engine
            .store()
            .get_session(&s.plan.session.id)
            .unwrap()
            .unwrap();
    assert!(session.native_session_id.is_none());
    assert_eq!(thread_status(&s), ThreadStatus::Failed);
}

#[test]
fn pruned_tool_output_is_gone_from_the_row_and_from_search() {
    let mut s = setup();
    let command = |id: &str, title: &str| AgentEvent::ToolCall {
        session_id: "s".into(),
        tool_call_id: id.into(),
        title: title.into(),
        kind: ToolKind::Execute,
        status: ToolStatus::Pending,
        raw_input: serde_json::json!({ "command": "cat <<'END'\nquokka\nEND" }),
        locations: Vec::new(),
    };
    let output = format!("zyzzyva {}", "filler ".repeat(4096));
    s.recorder.apply(&command("t1", "print the list"));
    s.recorder.apply(&command("t2", ""));
    s.recorder
        .apply(&tool_call("t3", "read the notes", ToolKind::Read, &[]));
    for id in ["t1", "t2", "t3"] {
        s.recorder.apply(&update(
            id,
            Some(ToolStatus::Completed),
            Some(&output),
            None,
        ));
    }
    s.recorder.finish_if_needed();

    let store = s.fx.engine.store();
    let found = |word: &str| store.search_items(word, 10).unwrap().len();
    assert_eq!(found("zyzzyva"), 3, "the recorder indexes the output");
    // As a pass that edited only the detail left a row.
    let items = || store.list_items(&s.thread.id).unwrap();
    let first = items()
        .into_iter()
        .find(|item| item.text.starts_with("print the list"))
        .unwrap();
    let mut detail = first.detail.clone().unwrap();
    let detail_map = detail.as_object_mut().unwrap();
    detail_map.remove("output");
    detail_map.remove("raw_input");
    store.update_item_detail(&first.id, Some(&detail)).unwrap();

    let pruned = store.prune_chat(&s.thread.id, i64::MAX, 0).unwrap();
    assert_eq!(pruned.tool_calls, 3);
    assert_eq!((found("zyzzyva"), found("quokka")), (0, 0));
    let left = format!("{:?}", items());
    assert!(
        !left.contains("zyzzyva") && !left.contains("quokka"),
        "{left}"
    );
    for line in ["print the list", "cat <<'END'", "read the notes"] {
        assert!(left.contains(line), "{line}");
    }
}
