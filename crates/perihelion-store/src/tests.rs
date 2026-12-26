use crate::{Store, StoreError};
use perihelion_core::*;
use std::collections::HashSet;
use std::sync::Arc;

// ---- fixtures ----------------------------------------------------------------

fn store() -> Store {
    Store::open_in_memory().unwrap()
}

fn project(store: &Store) -> Project {
    let project = Project {
        id: ProjectId::generate(),
        name: "perihelion".into(),
        root_path: "/work/perihelion".into(),
        created_at: 1_000,
    };
    store.upsert_project(&project).unwrap();
    project
}

fn thread_in(store: &Store, project: &Project, title: &str, updated_at: i64) -> Thread {
    let thread = Thread {
        id: ThreadId::generate(),
        project_id: project.id.clone(),
        title: title.into(),
        worktree_path: None,
        branch: None,
        parent_thread_id: None,
        forked_from_item_id: None,
        active_session_id: None,
        status: ThreadStatus::Idle,
        created_at: updated_at,
        updated_at,
    };
    store.insert_thread(&thread).unwrap();
    thread
}

fn session_in(
    store: &Store,
    thread: &Thread,
    provider: &str,
    model: &str,
    at: i64,
) -> ProviderSession {
    let session = ProviderSession {
        id: ProviderSessionId::generate(),
        thread_id: thread.id.clone(),
        account_id: None,
        provider: provider.into(),
        model: model.into(),
        native_session_id: Some(format!("native-{provider}-{model}")),
        last_completed_run_ordinal: 0,
        context_window: Some(200_000),
        used_tokens: None,
        created_at: at,
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
    };
    store.upsert_session(&session).unwrap();
    session
}

fn run_in(store: &Store, thread: &Thread, session: &ProviderSession, status: RunStatus) -> Run {
    let run = Run {
        id: RunId::generate(),
        thread_id: thread.id.clone(),
        ordinal: store.next_run_ordinal(&thread.id).unwrap(),
        session_id: session.id.clone(),
        status,
        started_at: 5_000,
        finished_at: None,
    };
    store.insert_run(&run).unwrap();
    run
}

fn item(thread: &Thread, kind: ItemKind, text: &str, at: i64) -> Item {
    Item {
        id: ItemId::generate(),
        thread_id: thread.id.clone(),
        run_id: None,
        run_ordinal: 0,
        session_id: None,
        kind,
        text: text.into(),
        detail: None,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: at,
    }
}

fn item_in_run(thread: &Thread, run: &Run, kind: ItemKind, text: &str, at: i64) -> Item {
    Item {
        run_id: Some(run.id.clone()),
        run_ordinal: run.ordinal,
        session_id: Some(run.session_id.clone()),
        ..item(thread, kind, text, at)
    }
}

fn memory(project: Option<&Project>, text: &str, at: i64) -> Memory {
    Memory {
        id: MemoryId::generate(),
        project_id: project.map(|p| p.id.clone()),
        scope: MemoryScope::Project,
        branch: None,
        text: text.into(),
        anchor: None,
        freshness: MemoryFreshness::Unanchored,
        supersedes: None,
        source_thread_id: None,
        created_at: at,
        verified_at: None,
    }
}

// ---- engine ----------------------------------------------------------------

#[test]
fn store_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Store>();
}

#[test]
fn fts5_is_compiled_in() {
    let store = store();
    store
        .with_conn(|conn| {
            conn.execute_batch(
                "CREATE VIRTUAL TABLE probe USING fts5(body);
                 INSERT INTO probe(body) VALUES ('hello full text world');",
            )?;
            let hits: i64 = conn.query_row(
                "SELECT count(*) FROM probe WHERE probe MATCH 'text'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(hits, 1);
            Ok(())
        })
        .unwrap();
}

#[test]
fn pragmas_are_applied_in_memory() {
    let store = store();
    store
        .with_conn(|conn| {
            let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            let busy: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            assert_eq!(fk, 1);
            assert_eq!(busy, 5000);
            assert_eq!(sync, 1, "NORMAL");
            assert_eq!(version, crate::schema::MIGRATIONS.len() as i64);
            Ok(())
        })
        .unwrap();
}

#[test]
fn file_store_uses_wal_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("perihelion.db");

    let (project, thread, item_id) = {
        let store = Store::open(&path).unwrap();
        let mode: String = store
            .with_conn(|conn| Ok(conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(mode, "wal");

        let project = project(&store);
        let thread = thread_in(&store, &project, "persisted", 10);
        let it = item(&thread, ItemKind::UserMessage, "remember the milk", 11);
        store.insert_item(&it).unwrap();
        store.set_setting("theme", "dark").unwrap();
        (project, thread, it.id)
    };

    // Reopening runs the migrations again; they must be a no-op.
    let store = Store::open(&path).unwrap();
    assert_eq!(store.get_project(&project.id).unwrap(), Some(project));
    assert_eq!(store.get_thread(&thread.id).unwrap(), Some(thread.clone()));
    assert_eq!(
        store.get_item(&item_id).unwrap().unwrap().text,
        "remember the milk"
    );
    assert_eq!(store.get_setting("theme").unwrap().as_deref(), Some("dark"));
    assert_eq!(store.search_items("milk", 5).unwrap().len(), 1);
}

#[test]
fn database_from_a_newer_version_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("future.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
    }
    match Store::open(&path) {
        Err(StoreError::SchemaTooNew { found: 999, .. }) => {}
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn foreign_keys_are_enforced() {
    let store = store();
    let orphan = Thread {
        id: ThreadId::generate(),
        project_id: ProjectId::generate(),
        title: "orphan".into(),
        worktree_path: None,
        branch: None,
        parent_thread_id: None,
        forked_from_item_id: None,
        active_session_id: None,
        status: ThreadStatus::Idle,
        created_at: 1,
        updated_at: 1,
    };
    assert!(matches!(
        store.insert_thread(&orphan),
        Err(StoreError::Sqlite(_))
    ));
}

// ---- projects, settings ------------------------------------------------------

#[test]
fn projects_round_trip_and_upsert_keeps_created_at() {
    let store = store();
    assert!(store.list_projects().unwrap().is_empty());
    let mut project = project(&store);
    assert_eq!(
        store.get_project(&project.id).unwrap(),
        Some(project.clone())
    );
    assert_eq!(store.get_project(&ProjectId::generate()).unwrap(), None);

    let newer = Project {
        id: ProjectId::generate(),
        name: "second".into(),
        root_path: "/work/second".into(),
        created_at: 2_000,
    };
    store.upsert_project(&newer).unwrap();

    let renamed = Project {
        name: "renamed".into(),
        root_path: "/elsewhere".into(),
        created_at: 9_999,
        ..project.clone()
    };
    store.upsert_project(&renamed).unwrap();
    project.name = "renamed".into();
    project.root_path = "/elsewhere".into();
    assert_eq!(store.list_projects().unwrap(), vec![project, newer]);
}

#[test]
fn settings_round_trip() {
    let store = store();
    assert_eq!(store.get_setting("missing").unwrap(), None);
    store.set_setting("font_size", "14").unwrap();
    store.set_setting("font_size", "16").unwrap();
    assert_eq!(
        store.get_setting("font_size").unwrap().as_deref(),
        Some("16")
    );
}

#[test]
fn settings_by_prefix_and_delete() {
    let store = store();
    store.set_setting("queue:b", "2").unwrap();
    store.set_setting("queue:a", "1").unwrap();
    store.set_setting("queued", "x").unwrap();
    store.set_setting("other", "y").unwrap();
    assert_eq!(
        store.settings_with_prefix("queue:").unwrap(),
        [
            ("queue:a".to_owned(), "1".to_owned()),
            ("queue:b".to_owned(), "2".to_owned())
        ]
    );
    // `%` and `_` are plain characters, not patterns.
    assert!(store.settings_with_prefix("q%").unwrap().is_empty());
    assert!(store.delete_setting("queue:a").unwrap());
    assert!(!store.delete_setting("queue:a").unwrap());
    assert_eq!(store.settings_with_prefix("queue:").unwrap().len(), 1);
}

// ---- threads -----------------------------------------------------------------

#[test]
fn an_unsent_thread_has_nothing_in_it() {
    let store = store();
    let project = project(&store);
    let new = |at| thread_in(&store, &project, "New chat", at);
    let unsent = new(1);
    thread_in(&store, &project, "Named", 2);
    let sent = new(3);
    let session = session_in(&store, &sent, "claude", "opus", 3);
    let run = run_in(&store, &sent, &session, RunStatus::Failed);
    let answered = new(4);
    let mut item = item_in_run(&sent, &run, ItemKind::UserMessage, "Hi", 4);
    (item.run_id, item.session_id) = (None, None);
    item.thread_id = answered.id.clone();
    store.insert_item(&item).unwrap();
    let elsewhere = Thread {
        worktree_path: Some("/work/perihelion-wt".into()),
        ..new(5)
    };
    store.update_thread(&elsewhere).unwrap();
    let child = Thread {
        id: ThreadId::generate(),
        parent_thread_id: Some(unsent.id.clone()),
        ..unsent.clone()
    };
    store.insert_thread(&child).unwrap();

    let found = store.unsent_threads("New chat").unwrap();
    assert_eq!(found, HashSet::from([unsent.id]));
}

#[test]
fn threads_round_trip_update_and_order() {
    let store = store();
    let project = project(&store);
    let other_project = Project {
        id: ProjectId::generate(),
        name: "other".into(),
        root_path: "/other".into(),
        created_at: 1,
    };
    store.upsert_project(&other_project).unwrap();

    let old = thread_in(&store, &project, "old", 100);
    let mid = thread_in(&store, &project, "mid", 200);
    let new = thread_in(&store, &project, "new", 300);
    thread_in(&store, &other_project, "elsewhere", 400);

    let titles: Vec<_> = store
        .list_threads(&project.id)
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, ["new", "mid", "old"]);

    let session = session_in(&store, &old, "claude", "opus", 1);
    let updated = Thread {
        title: "old, renamed".into(),
        status: ThreadStatus::NeedsApproval,
        active_session_id: Some(session.id.clone()),
        worktree_path: Some("/work/perihelion-wt".into()),
        branch: Some("feature/x".into()),
        updated_at: 500,
        ..old.clone()
    };
    store.update_thread(&updated).unwrap();
    assert_eq!(store.get_thread(&old.id).unwrap(), Some(updated.clone()));
    assert_eq!(
        store.list_threads(&project.id).unwrap()[0],
        updated,
        "bumped to the top"
    );

    for status in [
        ThreadStatus::Idle,
        ThreadStatus::Running,
        ThreadStatus::NeedsApproval,
        ThreadStatus::Failed,
        ThreadStatus::Archived,
    ] {
        let t = Thread {
            status,
            ..mid.clone()
        };
        store.update_thread(&t).unwrap();
        assert_eq!(store.get_thread(&mid.id).unwrap().unwrap().status, status);
    }

    assert_eq!(store.get_thread(&new.id).unwrap(), Some(new));
    let ghost = Thread {
        id: ThreadId::generate(),
        ..mid
    };
    assert!(matches!(
        store.update_thread(&ghost),
        Err(StoreError::NotFound {
            entity: "thread",
            ..
        })
    ));
}

#[test]
fn child_threads_are_listed_and_survive_parent_deletion() {
    let store = store();
    let project = project(&store);
    let parent = thread_in(&store, &project, "parent", 100);
    let anchor = item(&parent, ItemKind::UserMessage, "start", 101);
    store.insert_item(&anchor).unwrap();

    let make_child = |title: &str, at: i64| {
        let child = Thread {
            parent_thread_id: Some(parent.id.clone()),
            forked_from_item_id: Some(anchor.id.clone()),
            ..thread_in(&store, &project, title, at)
        };
        // thread_in already inserted a plain thread; rewrite lineage via a fresh insert.
        store.delete_thread(&child.id).unwrap();
        store.insert_thread(&child).unwrap();
        child
    };
    let first = make_child("fork a", 110);
    let second = make_child("fork b", 120);

    assert_eq!(
        store.list_child_threads(&parent.id).unwrap(),
        vec![first.clone(), second]
    );
    assert!(store.list_child_threads(&first.id).unwrap().is_empty());

    assert!(store.delete_thread(&parent.id).unwrap());
    let survivor = store.get_thread(&first.id).unwrap().unwrap();
    assert_eq!(survivor.parent_thread_id, None);
    assert!(
        !store.delete_thread(&parent.id).unwrap(),
        "second delete reports nothing deleted"
    );
}

#[test]
fn delete_thread_cascades_to_everything_it_owns() {
    let store = store();
    let project = project(&store);
    let doomed = thread_in(&store, &project, "doomed", 100);
    let kept = thread_in(&store, &project, "kept", 200);

    let session = session_in(&store, &doomed, "claude", "opus", 1);
    let run = run_in(&store, &doomed, &session, RunStatus::Completed);
    let it = item_in_run(&doomed, &run, ItemKind::UserMessage, "zebra crossing", 3);
    store.insert_item(&it).unwrap();
    store
        .insert_handoff(&handoff(
            &doomed,
            &session,
            DeliveryStatus::Injected,
            &[&it.id],
            &[],
        ))
        .unwrap();

    let kept_session = session_in(&store, &kept, "codex", "gpt", 1);
    let kept_run = run_in(&store, &kept, &kept_session, RunStatus::Completed);
    store
        .insert_item(&item_in_run(
            &kept,
            &kept_run,
            ItemKind::UserMessage,
            "zebra stays",
            4,
        ))
        .unwrap();

    assert_eq!(store.search_items("zebra", 10).unwrap().len(), 2);
    assert!(store.delete_thread(&doomed.id).unwrap());

    assert_eq!(store.get_thread(&doomed.id).unwrap(), None);
    assert_eq!(store.get_session(&session.id).unwrap(), None);
    assert!(store.list_sessions(&doomed.id).unwrap().is_empty());
    assert!(store.list_runs(&doomed.id).unwrap().is_empty());
    assert!(store.list_items(&doomed.id).unwrap().is_empty());
    assert_eq!(store.get_item(&it.id).unwrap(), None);
    assert!(store.list_handoffs(&doomed.id).unwrap().is_empty());

    // The search index forgot the deleted items but kept the other thread's.
    let hits = store.search_items("zebra", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].item.thread_id, kept.id);
    assert_eq!(store.list_items(&kept.id).unwrap().len(), 1);
}

// ---- sessions & runs ------------------------------------------------------------

#[test]
fn sessions_round_trip_upsert_and_find() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let other = thread_in(&store, &project, "other", 2);

    let mut claude = session_in(&store, &thread, "claude", "opus", 10);
    let codex = session_in(&store, &thread, "codex", "gpt-5", 20);
    session_in(&store, &other, "claude", "opus", 30);

    assert_eq!(store.get_session(&claude.id).unwrap(), Some(claude.clone()));
    assert_eq!(
        store.get_session(&ProviderSessionId::generate()).unwrap(),
        None
    );
    assert_eq!(
        store.list_sessions(&thread.id).unwrap(),
        vec![claude.clone(), codex.clone()]
    );

    claude.native_session_id = None;
    claude.last_completed_run_ordinal = 4;
    claude.used_tokens = Some(12_345);
    claude.context_window = None;
    claude.created_at = 9_999; // immutable: must be ignored by the upsert
    store.upsert_session(&claude).unwrap();
    let stored = store.get_session(&claude.id).unwrap().unwrap();
    assert_eq!(stored.native_session_id, None);
    assert_eq!(stored.last_completed_run_ordinal, 4);
    assert_eq!(stored.used_tokens, Some(12_345));
    assert_eq!(stored.context_window, None);
    assert_eq!(stored.created_at, 10);

    assert_eq!(
        store
            .find_session(&thread.id, "codex", "gpt-5", None)
            .unwrap()
            .unwrap()
            .id,
        codex.id
    );
    assert_eq!(
        store
            .find_session(&thread.id, "codex", "other-model", None)
            .unwrap(),
        None
    );

    let newer = session_in(&store, &thread, "codex", "gpt-5", 50);
    assert_eq!(
        store
            .find_session(&thread.id, "codex", "gpt-5", None)
            .unwrap()
            .unwrap()
            .id,
        newer.id,
        "newest matching session wins"
    );
}

#[test]
fn runs_round_trip_finish_and_ordinals() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let session = session_in(&store, &thread, "claude", "opus", 1);

    assert_eq!(store.next_run_ordinal(&thread.id).unwrap(), 1);
    assert_eq!(store.latest_run(&thread.id).unwrap(), None);

    let first = run_in(&store, &thread, &session, RunStatus::Running);
    let second = run_in(&store, &thread, &session, RunStatus::Running);
    assert_eq!((first.ordinal, second.ordinal), (1, 2));
    assert_eq!(store.next_run_ordinal(&thread.id).unwrap(), 3);

    store
        .finish_run(&first.id, RunStatus::Completed, 7_000)
        .unwrap();
    let finished = Run {
        status: RunStatus::Completed,
        finished_at: Some(7_000),
        ..first.clone()
    };
    assert_eq!(
        store.list_runs(&thread.id).unwrap(),
        vec![finished, second.clone()]
    );
    assert_eq!(store.latest_run(&thread.id).unwrap(), Some(second.clone()));

    for status in [
        RunStatus::Failed,
        RunStatus::Interrupted,
        RunStatus::RolledBack,
        RunStatus::Running,
    ] {
        store.finish_run(&second.id, status, 8_000).unwrap();
        assert_eq!(
            store.latest_run(&thread.id).unwrap().unwrap().status,
            status
        );
    }

    assert!(matches!(
        store.finish_run(&RunId::generate(), RunStatus::Completed, 1),
        Err(StoreError::NotFound { entity: "run", .. })
    ));
    let duplicate = Run {
        id: RunId::generate(),
        ..first
    };
    assert!(matches!(
        store.insert_run(&duplicate),
        Err(StoreError::Sqlite(_))
    ));
}

// ---- items -------------------------------------------------------------------

#[test]
fn items_round_trip_with_detail_and_run_status() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let session = session_in(&store, &thread, "claude", "opus", 1);
    let run = run_in(&store, &thread, &session, RunStatus::Running);

    let mut with_run = item_in_run(
        &thread,
        &run,
        ItemKind::CommandExecution,
        "$ ls\nCargo.toml",
        10,
    );
    with_run.detail = Some(serde_json::json!({ "exit_code": 0, "argv": ["ls"] }));
    with_run.status = ItemStatus::InProgress;
    store.insert_item(&with_run).unwrap();

    let mut stored = store.get_item(&with_run.id).unwrap().unwrap();
    assert_eq!(
        stored.run_status,
        Some(RunStatus::Running),
        "derived from the run"
    );
    stored.run_status = None;
    assert_eq!(stored, with_run);

    store
        .finish_run(&run.id, RunStatus::RolledBack, 20)
        .unwrap();
    assert_eq!(
        store.get_item(&with_run.id).unwrap().unwrap().run_status,
        Some(RunStatus::RolledBack)
    );

    let plain = item(&thread, ItemKind::Reasoning, "thinking", 11);
    store.insert_item(&plain).unwrap();
    assert_eq!(store.get_item(&plain.id).unwrap(), Some(plain));
    assert_eq!(store.get_item(&ItemId::generate()).unwrap(), None);

    for kind in [
        ItemKind::UserMessage,
        ItemKind::AssistantMessage,
        ItemKind::Reasoning,
        ItemKind::ToolCall,
        ItemKind::CommandExecution,
        ItemKind::FileChange,
        ItemKind::ProposedPlan,
        ItemKind::Error,
        ItemKind::RunInterruptResult,
        ItemKind::HandoffMarker,
    ] {
        let it = item(&thread, kind, "x", 12);
        store.insert_item(&it).unwrap();
        assert_eq!(store.get_item(&it.id).unwrap().unwrap().kind, kind);
    }
}

#[test]
fn items_list_chronologically_with_insertion_order_tie_break() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let other = thread_in(&store, &project, "other", 2);

    // Inserted out of timestamp order, with a three-way tie at created_at = 20.
    for (text, at) in [
        ("late", 30),
        ("tie-1", 20),
        ("early", 10),
        ("tie-2", 20),
        ("tie-3", 20),
    ] {
        store
            .insert_item(&item(&thread, ItemKind::AssistantMessage, text, at))
            .unwrap();
    }
    store
        .insert_item(&item(&other, ItemKind::AssistantMessage, "not mine", 5))
        .unwrap();

    let texts: Vec<_> = store
        .list_items(&thread.id)
        .unwrap()
        .into_iter()
        .map(|i| i.text)
        .collect();
    assert_eq!(texts, ["early", "tie-1", "tie-2", "tie-3", "late"]);
}

#[test]
fn item_text_update_and_streaming_append() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let mut streaming = item(&thread, ItemKind::AssistantMessage, "", 1);
    streaming.status = ItemStatus::InProgress;
    store.insert_item(&streaming).unwrap();

    store.append_item_text(&streaming.id, "Hello, ").unwrap();
    store.append_item_text(&streaming.id, "wor").unwrap();
    store.append_item_text(&streaming.id, "ld").unwrap();
    let got = store.get_item(&streaming.id).unwrap().unwrap();
    assert_eq!(got.text, "Hello, world");
    assert_eq!(got.status, ItemStatus::InProgress);
    assert_eq!(store.search_items("world", 5).unwrap().len(), 1);

    store
        .update_item_text_status(&streaming.id, "Final answer", ItemStatus::Completed)
        .unwrap();
    let got = store.get_item(&streaming.id).unwrap().unwrap();
    assert_eq!(
        (got.text.as_str(), got.status),
        ("Final answer", ItemStatus::Completed)
    );
    assert!(
        store.search_items("world", 5).unwrap().is_empty(),
        "index follows the update"
    );
    assert_eq!(store.search_items("final", 5).unwrap().len(), 1);

    let ghost = ItemId::generate();
    assert!(matches!(
        store.append_item_text(&ghost, "x"),
        Err(StoreError::NotFound { entity: "item", .. })
    ));
    assert!(matches!(
        store.update_item_text_status(&ghost, "x", ItemStatus::Failed),
        Err(StoreError::NotFound { entity: "item", .. })
    ));
}

#[test]
fn handoff_items_filters_kinds_runs_and_rollbacks() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let session = session_in(&store, &thread, "claude", "opus", 1);

    let run1 = run_in(&store, &thread, &session, RunStatus::Completed);
    let run2 = run_in(&store, &thread, &session, RunStatus::RolledBack);
    let run3 = run_in(&store, &thread, &session, RunStatus::Completed);
    let run4 = run_in(&store, &thread, &session, RunStatus::Completed);

    let mut expected = Vec::new();
    let mut at = 100;
    let mut add = |run: &Run, kind: ItemKind, keep: bool| {
        at += 1;
        let it = item_in_run(&thread, run, kind, kind.as_str(), at);
        store.insert_item(&it).unwrap();
        if keep {
            expected.push(it.id.clone());
        }
    };

    // Run 1: every kind; only the seven handoff kinds survive.
    add(&run1, ItemKind::UserMessage, true);
    add(&run1, ItemKind::Reasoning, false);
    add(&run1, ItemKind::ToolCall, false);
    add(&run1, ItemKind::AssistantMessage, true);
    add(&run1, ItemKind::CommandExecution, true);
    add(&run1, ItemKind::FileChange, true);
    add(&run1, ItemKind::HandoffMarker, false);
    add(&run1, ItemKind::ProposedPlan, true);
    add(&run1, ItemKind::Error, true);
    add(&run1, ItemKind::RunInterruptResult, true);
    // Run 2 was rolled back: nothing from it.
    add(&run2, ItemKind::UserMessage, false);
    add(&run2, ItemKind::AssistantMessage, false);
    // Run 3 is in range.
    add(&run3, ItemKind::UserMessage, true);
    // Run 4 is out of range.
    add(&run4, ItemKind::UserMessage, false);

    let got: Vec<_> = store
        .handoff_items(&thread.id, 1, 3)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(got, expected);

    let only_run3: Vec<_> = store.handoff_items(&thread.id, 3, 3).unwrap();
    assert_eq!(only_run3.len(), 1);
    assert_eq!(only_run3[0].run_ordinal, 3);

    // Imported history (ordinal 0, no run) is included when 0 is in range.
    let imported = item(&thread, ItemKind::UserMessage, "imported", 1);
    store.insert_item(&imported).unwrap();
    assert_eq!(
        store.handoff_items(&thread.id, 0, 0).unwrap(),
        vec![imported]
    );

    // Rolling back run 3 afterwards removes it too.
    store
        .finish_run(&run3.id, RunStatus::RolledBack, 9)
        .unwrap();
    assert_eq!(store.handoff_items(&thread.id, 3, 3).unwrap(), vec![]);
}

#[test]
fn a_fork_keeps_no_text_of_a_captured_window() {
    let store = store();
    let project = project(&store);
    let parent = thread_in(&store, &project, "parent", 1);
    let session = session_in(&store, &parent, "claude", "opus", 1);
    let run = run_in(&store, &parent, &session, RunStatus::Completed);
    let mut item = item_in_run(&parent, &run, ItemKind::UserMessage, "look", 10);
    let detail = |captured| serde_json::json!({ "k": 1, "sent_attachments": { "entries": [{ "name": "a" }, { "captured": captured }] } });
    item.detail = Some(detail(
        serde_json::json!({ "app_name": "Notes", "source": "private" }),
    ));
    store.insert_item(&item).unwrap();
    let child = thread_in(&store, &project, "child", 50);
    let copies = store
        .copy_items_for_fork(&parent.id, &item.id, &child.id)
        .unwrap();
    assert_eq!(
        copies[0].detail,
        Some(detail(serde_json::json!({ "app_name": "Notes" })))
    );
}

#[test]
fn copy_items_for_fork_copies_history_up_to_and_including_item() {
    let store = store();
    let project = project(&store);
    let parent = thread_in(&store, &project, "parent", 1);
    let session = session_in(&store, &parent, "claude", "opus", 1);
    let run1 = run_in(&store, &parent, &session, RunStatus::Completed);
    let run2 = run_in(&store, &parent, &session, RunStatus::Completed);
    let rolled = run_in(&store, &parent, &session, RunStatus::RolledBack);

    let mut a = item_in_run(&parent, &run1, ItemKind::UserMessage, "first prompt", 10);
    a.detail = Some(serde_json::json!({ "k": 1 }));
    let b = item_in_run(
        &parent,
        &run1,
        ItemKind::AssistantMessage,
        "first answer",
        20,
    );
    let reverted = item_in_run(&parent, &rolled, ItemKind::FileChange, "reverted edit", 25);
    let c = item_in_run(&parent, &run2, ItemKind::UserMessage, "second prompt", 30);
    let d = item_in_run(
        &parent,
        &run2,
        ItemKind::AssistantMessage,
        "second answer",
        40,
    );
    for it in [&a, &b, &reverted, &c, &d] {
        store.insert_item(it).unwrap();
    }

    let child = thread_in(&store, &project, "child", 50);
    let copies = store
        .copy_items_for_fork(&parent.id, &c.id, &child.id)
        .unwrap();

    // Up to and including c; the rolled-back item is left out; d is after c.
    let texts: Vec<_> = copies.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(texts, ["first prompt", "first answer", "second prompt"]);
    for (copy, original) in copies.iter().zip([&a, &b, &c]) {
        assert_ne!(copy.id, original.id, "fresh id");
        assert_eq!(copy.thread_id, child.id);
        assert_eq!(copy.run_id, None);
        assert_eq!(copy.run_status, None);
        assert_eq!(
            copy.run_ordinal, original.run_ordinal,
            "run ordinal preserved"
        );
        assert_eq!(copy.kind, original.kind);
        assert_eq!(copy.detail, original.detail);
        assert_eq!(copy.created_at, original.created_at);
        assert_eq!(copy.session_id, original.session_id);
    }
    assert_eq!(store.list_items(&child.id).unwrap(), copies);

    // The parent is untouched and the copies are searchable.
    assert_eq!(store.list_items(&parent.id).unwrap().len(), 5);
    assert_eq!(store.search_items("second prompt", 10).unwrap().len(), 2);

    // Copying up to the very first item yields just that item.
    let child2 = thread_in(&store, &project, "child2", 60);
    let only_first = store
        .copy_items_for_fork(&parent.id, &a.id, &child2.id)
        .unwrap();
    assert_eq!(only_first.len(), 1);

    // An item of another thread is rejected, and nothing is written.
    let child3 = thread_in(&store, &project, "child3", 70);
    let foreign = item(&child3, ItemKind::UserMessage, "foreign", 1);
    store.insert_item(&foreign).unwrap();
    assert!(matches!(
        store.copy_items_for_fork(&parent.id, &foreign.id, &child3.id),
        Err(StoreError::NotFound { entity: "item", .. })
    ));
    assert_eq!(store.list_items(&child3.id).unwrap().len(), 1);

    // A missing child thread fails atomically.
    let before = store.search_items("first", 50).unwrap().len();
    assert!(
        store
            .copy_items_for_fork(&parent.id, &c.id, &ThreadId::generate())
            .is_err()
    );
    assert_eq!(store.search_items("first", 50).unwrap().len(), before);
}

// ---- handoffs ----------------------------------------------------------------

fn handoff(
    thread: &Thread,
    session: &ProviderSession,
    status: DeliveryStatus,
    delivered: &[&ItemId],
    omitted: &[&ItemId],
) -> HandoffRecord {
    HandoffRecord {
        id: HandoffId::generate(),
        thread_id: thread.id.clone(),
        to_session_id: session.id.clone(),
        native_session_id: session.native_session_id.clone(),
        strategy: HandoffStrategy::FullThreadSummary,
        covered_run_from: 1,
        covered_run_to: 2,
        item_ids: delivered.iter().map(|id| (*id).clone()).collect(),
        omitted_item_ids: omitted.iter().map(|id| (*id).clone()).collect(),
        status,
        bytes: 1_234,
        elapsed_micros: 5_678,
        created_at: 100,
    }
}

#[test]
fn handoffs_round_trip_and_status_update() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let session = session_in(&store, &thread, "codex", "gpt", 1);
    let ids: Vec<ItemId> = (0..3).map(|_| ItemId::generate()).collect();

    let mut first = handoff(
        &thread,
        &session,
        DeliveryStatus::Pending,
        &[&ids[0], &ids[1]],
        &[&ids[2]],
    );
    first.strategy = HandoffStrategy::DeltaSinceTargetLastSeen;
    first.elapsed_micros = u64::from(u32::MAX) * 4;
    let mut second = handoff(&thread, &session, DeliveryStatus::Inline, &[], &[]);
    second.created_at = 200;
    second.native_session_id = None;
    store.insert_handoff(&first).unwrap();
    store.insert_handoff(&second).unwrap();

    assert_eq!(
        store.list_handoffs(&thread.id).unwrap(),
        vec![first.clone(), second.clone()]
    );

    store
        .update_handoff_status(&first.id, DeliveryStatus::Injected)
        .unwrap();
    let got = store.list_handoffs(&thread.id).unwrap();
    assert_eq!(got[0].status, DeliveryStatus::Injected);
    assert_eq!(got[0].item_ids, first.item_ids);

    assert!(matches!(
        store.update_handoff_status(&HandoffId::generate(), DeliveryStatus::Inline),
        Err(StoreError::NotFound {
            entity: "handoff",
            ..
        })
    ));

    for strategy in [
        HandoffStrategy::FullThreadSummary,
        HandoffStrategy::ForkDeltaSummary,
    ] {
        let mut h = handoff(&thread, &session, DeliveryStatus::Inline, &[], &[]);
        h.strategy = strategy;
        store.insert_handoff(&h).unwrap();
        let stored = store
            .list_handoffs(&thread.id)
            .unwrap()
            .into_iter()
            .find(|x| x.id == h.id)
            .unwrap();
        assert_eq!(stored.strategy, strategy);
    }
}

#[test]
fn covered_item_ids_unions_non_pending_handoffs_for_the_native_session() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let session = session_in(&store, &thread, "codex", "gpt", 1);
    let other_session = session_in(&store, &thread, "claude", "opus", 2);
    let ids: Vec<ItemId> = (0..8).map(|_| ItemId::generate()).collect();

    let native = session.native_session_id.clone().unwrap();
    let insert = |to: &ProviderSession,
                  native: Option<&str>,
                  status,
                  delivered: &[usize],
                  omitted: &[usize]| {
        let mut h = handoff(
            &thread,
            to,
            status,
            &delivered.iter().map(|&i| &ids[i]).collect::<Vec<_>>(),
            &omitted.iter().map(|&i| &ids[i]).collect::<Vec<_>>(),
        );
        h.native_session_id = native.map(str::to_owned);
        store.insert_handoff(&h).unwrap();
    };
    insert(
        &session,
        Some(&native),
        DeliveryStatus::Injected,
        &[0, 1],
        &[2],
    );
    insert(
        &session,
        Some(&native),
        DeliveryStatus::Inline,
        &[1, 3],
        &[],
    );
    insert(&session, Some(&native), DeliveryStatus::Pending, &[4], &[5]); // unknown outcome
    insert(
        &session,
        Some("a-different-native-session"),
        DeliveryStatus::Injected,
        &[6],
        &[],
    );
    insert(
        &other_session,
        Some(&native),
        DeliveryStatus::Injected,
        &[7],
        &[],
    );

    let covered = store.covered_item_ids(&session.id, &native).unwrap();
    let expected: HashSet<ItemId> = [0, 1, 2, 3].iter().map(|&i| ids[i].clone()).collect();
    assert_eq!(covered, expected);

    assert!(
        store
            .covered_item_ids(&session.id, "unknown")
            .unwrap()
            .is_empty()
    );
}

// ---- memories ----------------------------------------------------------------

#[test]
fn memories_round_trip_freshness_update_and_delete() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);

    let anchored = Memory {
        scope: MemoryScope::Branch,
        branch: Some("main".into()),
        anchor: Some(CodeAnchor {
            path: "src/store.rs".into(),
            symbol: Some("Store::open".into()),
            ast_hash: "hash-1".into(),
        }),
        freshness: MemoryFreshness::Fresh,
        source_thread_id: Some(thread.id.clone()),
        verified_at: Some(50),
        ..memory(Some(&project), "open enables WAL", 10)
    };
    let file_anchor = Memory {
        anchor: Some(CodeAnchor {
            path: "README.md".into(),
            symbol: None,
            ast_hash: "hash-f".into(),
        }),
        freshness: MemoryFreshness::Fresh,
        ..memory(Some(&project), "readme note", 11)
    };
    let global = Memory {
        scope: MemoryScope::User,
        ..memory(None, "prefers tabs", 12)
    };
    for m in [&anchored, &file_anchor, &global] {
        store.insert_memory(m).unwrap();
    }

    let all = store.list_memories(None).unwrap();
    assert_eq!(
        all,
        vec![global.clone(), file_anchor.clone(), anchored.clone()],
        "newest first"
    );

    store
        .update_memory_freshness(&anchored.id, MemoryFreshness::Stale, None, None)
        .unwrap();
    let got = store.list_memories(Some(&project.id)).unwrap();
    let stale = got.iter().find(|m| m.id == anchored.id).unwrap();
    assert_eq!(stale.freshness, MemoryFreshness::Stale);
    assert_eq!(stale.verified_at, Some(50), "None keeps verified_at");
    assert_eq!(
        stale.anchor.as_ref().unwrap().ast_hash,
        "hash-1",
        "None keeps the hash"
    );

    store
        .update_memory_freshness(
            &anchored.id,
            MemoryFreshness::Fresh,
            Some(99),
            Some("hash-2"),
        )
        .unwrap();
    let got = store.list_memories(None).unwrap();
    let fresh = got.iter().find(|m| m.id == anchored.id).unwrap();
    assert_eq!(fresh.freshness, MemoryFreshness::Fresh);
    assert_eq!(fresh.verified_at, Some(99));
    assert_eq!(fresh.anchor.as_ref().unwrap().ast_hash, "hash-2");
    assert_eq!(
        fresh.anchor.as_ref().unwrap().symbol.as_deref(),
        Some("Store::open")
    );

    // A memory without an anchor never grows one.
    store
        .update_memory_freshness(
            &global.id,
            MemoryFreshness::Unanchored,
            Some(1),
            Some("ignored"),
        )
        .unwrap();
    assert_eq!(store.list_memories(None).unwrap()[0].anchor, None);

    assert!(matches!(
        store.update_memory_freshness(&MemoryId::generate(), MemoryFreshness::Orphaned, None, None),
        Err(StoreError::NotFound {
            entity: "memory",
            ..
        })
    ));

    assert!(store.delete_memory(&global.id).unwrap());
    assert!(!store.delete_memory(&global.id).unwrap());
    assert_eq!(store.list_memories(None).unwrap().len(), 2);
}

#[test]
fn list_memories_filters_by_project_and_hides_superseded() {
    let store = store();
    let project = project(&store);
    let other = Project {
        id: ProjectId::generate(),
        name: "other".into(),
        root_path: "/other".into(),
        created_at: 2,
    };
    store.upsert_project(&other).unwrap();

    let old = memory(Some(&project), "use make", 10);
    let new = Memory {
        supersedes: Some(old.id.clone()),
        ..memory(Some(&project), "use cargo", 20)
    };
    let theirs = memory(Some(&other), "other project note", 30);
    let global = memory(None, "global note", 40);
    for m in [&old, &new, &theirs, &global] {
        store.insert_memory(m).unwrap();
    }

    let ids = |memories: Vec<Memory>| memories.into_iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(
        ids(store.list_memories(Some(&project.id)).unwrap()),
        vec![global.id.clone(), new.id.clone()]
    );
    assert_eq!(
        ids(store.list_memories(None).unwrap()),
        vec![global.id.clone(), theirs.id.clone(), new.id.clone()]
    );
    assert!(
        store.search_memories("make", None, 10).unwrap().is_empty(),
        "superseded is not recalled"
    );

    // Deleting the replacement unlinks and revives the original.
    store.delete_memory(&new.id).unwrap();
    assert!(ids(store.list_memories(Some(&project.id)).unwrap()).contains(&old.id));
}

// ---- search ------------------------------------------------------------------

#[test]
fn search_items_ranks_by_relevance_and_returns_snippets() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);

    let weak = item(
        &thread,
        ItemKind::AssistantMessage,
        "the database was mentioned once among many unrelated words of filler text",
        1,
    );
    let strong = item(
        &thread,
        ItemKind::AssistantMessage,
        "database database database",
        2,
    );
    let none = item(
        &thread,
        ItemKind::AssistantMessage,
        "nothing relevant here",
        3,
    );
    for it in [&weak, &strong, &none] {
        store.insert_item(it).unwrap();
    }

    let hits = store.search_items("database", 10).unwrap();
    let ids: Vec<_> = hits.iter().map(|h| h.item.id.clone()).collect();
    assert_eq!(ids, vec![strong.id.clone(), weak.id.clone()]);
    assert!(
        hits[0].snippet.contains("<mark>database</mark>"),
        "{}",
        hits[0].snippet
    );
    assert_eq!(hits[0].item.text, strong.text);

    assert_eq!(store.search_items("database", 1).unwrap().len(), 1);
    assert_eq!(store.search_items("database", 0).unwrap().len(), 0);

    // Stemming: "databases" finds "database".
    assert_eq!(store.search_items("databases", 10).unwrap().len(), 2);
    // Multiple terms must all match.
    assert_eq!(store.search_items("database filler", 10).unwrap().len(), 1);
}

#[test]
fn message_search_gives_each_wanted_chat_its_best_message() {
    let store = store();
    let project = project(&store);
    let [busy, quiet, tool, other] =
        ["busy", "quiet", "tool", "other"].map(|title| thread_in(&store, &project, title, 1));
    for _ in 0..60 {
        let said = item(&busy, ItemKind::AssistantMessage, "zebra", 1);
        store.insert_item(&said).unwrap();
    }
    let long = "a zebra among many more words than the short ones have";
    let said = item(&quiet, ItemKind::UserMessage, long, 2);
    store.insert_item(&said).unwrap();
    let printed = item(&tool, ItemKind::CommandExecution, "zebra", 3);
    store.insert_item(&printed).unwrap();
    let elsewhere = item(&other, ItemKind::UserMessage, "zebra", 4);
    store.insert_item(&elsewhere).unwrap();

    let found = |limit, wanted: &[&Thread]| {
        let hits = store
            .search_messages("zebra", limit, |id| wanted.iter().any(|t| t.id == *id))
            .unwrap();
        assert!(
            hits.iter()
                .all(|h| h.snippet.contains("<mark>zebra</mark>"))
        );
        let chats: Vec<_> = hits.into_iter().map(|hit| hit.item.thread_id).collect();
        chats
    };
    let all = [&busy, &quiet, &tool, &other];
    assert_eq!(
        found(50, &all),
        [busy.id.clone(), other.id.clone(), quiet.id.clone()]
    );
    assert!(found(1, &[&quiet, &tool]).iter().eq([&quiet.id]));
    assert!(found(0, &all).is_empty());
}

#[test]
fn search_leaves_out_rolled_back_runs() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let session = session_in(&store, &thread, "claude", "opus", 1);
    let kept = run_in(&store, &thread, &session, RunStatus::Completed);
    let gone = run_in(&store, &thread, &session, RunStatus::RolledBack);
    store
        .insert_item(&item_in_run(
            &thread,
            &kept,
            ItemKind::UserMessage,
            "zebra kept",
            10,
        ))
        .unwrap();
    store
        .insert_item(&item_in_run(
            &thread,
            &gone,
            ItemKind::UserMessage,
            "zebra rewound",
            11,
        ))
        .unwrap();
    let hits = store.search_items("zebra", 10).unwrap();
    let texts: Vec<&str> = hits.iter().map(|h| h.item.text.as_str()).collect();
    assert_eq!(texts, ["zebra kept"]);
}

#[test]
fn search_survives_punctuation_quotes_and_fts_operators() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    store
        .insert_item(&item(
            &thread,
            ItemKind::UserMessage,
            r#"He said "hello world" and ran foo.bar(baz) in the shell"#,
            1,
        ))
        .unwrap();
    store
        .insert_item(&item(
            &thread,
            ItemKind::UserMessage,
            "NEAR the AND OR NOT keywords",
            2,
        ))
        .unwrap();

    let search = |q: &str| store.search_items(q, 10).unwrap();

    assert_eq!(
        search(r#""hello world""#).len(),
        1,
        "quotes inside the query"
    );
    assert_eq!(
        search(r#"say "hello"#).len(),
        0,
        "unbalanced quote does not error"
    );
    assert_eq!(search(r#"hello" "#).len(), 1, "stray quote on a term");
    assert_eq!(
        search("hello OR world").len(),
        0,
        "OR is a term, not an operator"
    );
    assert_eq!(search("foo.bar(baz)").len(), 1);
    assert_eq!(search("shell)").len(), 1);

    // Operators and syntax characters are plain text, not FTS5 syntax.
    assert_eq!(search("NEAR").len(), 1);
    assert_eq!(search("AND").len(), 2, "plain word in both items");
    assert_eq!(search("NOT keywords").len(), 1);

    // Queries that must not error and have nothing to match.
    for q in [
        "",
        "   ",
        "*",
        "\"",
        "\"\"",
        "()",
        ":",
        "text:hello",
        "^hello",
        "hello*",
        "C++",
        "a-b",
        "--",
        "NEAR(",
        "'; DROP TABLE items; --",
        "\u{0}",
        "{",
        "}",
        "-hello",
    ] {
        let _ = search(q); // only asserts "does not return Err"
    }
    assert!(search("").is_empty());
    assert!(search("   ").is_empty());
    assert!(search("*").is_empty());
    assert!(search("\"\"").is_empty());
    assert!(
        search("text:hello").is_empty(),
        "column filter syntax is not interpreted"
    );
    assert_eq!(
        search("-hello").len(),
        1,
        "a leading dash is just punctuation"
    );
    assert_eq!(
        store.list_items(&thread.id).unwrap().len(),
        2,
        "table intact"
    );
}

#[test]
fn search_memories_ranks_and_handles_punctuation() {
    let store = store();
    let project = project(&store);
    let a = memory(
        Some(&project),
        r#"Run "cargo test -p perihelion-store" before pushing"#,
        1,
    );
    let b = memory(Some(&project), "cargo cargo cargo is the build tool", 2);
    let c = memory(Some(&project), "unrelated note", 3);
    for m in [&a, &b, &c] {
        store.insert_memory(m).unwrap();
    }

    let hits = store.search_memories("cargo", None, 10).unwrap();
    assert_eq!(
        hits.iter().map(|m| &m.id).collect::<Vec<_>>(),
        vec![&b.id, &a.id]
    );
    assert_eq!(
        store
            .search_memories(r#""cargo test" -p"#, None, 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.search_memories("cargo", None, 1).unwrap().len(), 1);
    assert!(store.search_memories("(((", None, 10).unwrap().is_empty());

    // Index follows deletes.
    store.delete_memory(&b.id).unwrap();
    assert_eq!(store.search_memories("cargo", None, 10).unwrap(), vec![a]);
}

#[test]
fn search_memories_scopes_to_project_and_user() {
    let store = store();
    let mine = project(&store);
    let other = Project {
        id: ProjectId::generate(),
        name: "other".into(),
        root_path: "/work/other".into(),
        created_at: 2_000,
    };
    store.upsert_project(&other).unwrap();
    let own = memory(Some(&mine), "deploy with make release", 1);
    let user = memory(None, "deploy notes apply everywhere", 2);
    let theirs = memory(Some(&other), "deploy via other pipeline", 3);
    for m in [&own, &user, &theirs] {
        store.insert_memory(m).unwrap();
    }

    let ids = |hits: Vec<Memory>| {
        let mut ids: Vec<_> = hits.into_iter().map(|m| m.id).collect();
        ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        ids
    };
    let mut expected = vec![own.id.clone(), user.id.clone()];
    expected.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    assert_eq!(
        ids(store.search_memories("deploy", Some(&mine.id), 10).unwrap()),
        expected
    );
    assert_eq!(store.search_memories("deploy", None, 10).unwrap().len(), 3);
}

#[test]
fn update_memory_rewrites_text_anchor_and_fts() {
    let store = store();
    let project = project(&store);
    let m = memory(Some(&project), "alpha convention", 1);
    store.insert_memory(&m).unwrap();

    let anchor = CodeAnchor {
        path: "src/lib.rs".into(),
        symbol: Some("run".into()),
        ast_hash: "h1".into(),
    };
    store
        .update_memory(
            &m.id,
            "beta convention",
            Some(&anchor),
            MemoryFreshness::Fresh,
            42,
        )
        .unwrap();
    assert!(store.search_memories("alpha", None, 10).unwrap().is_empty());
    let hits = store.search_memories("beta", None, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "beta convention");
    assert_eq!(hits[0].anchor, Some(anchor));
    assert_eq!(hits[0].freshness, MemoryFreshness::Fresh);
    assert_eq!(hits[0].verified_at, Some(42));

    store
        .update_memory(
            &m.id,
            "beta convention",
            None,
            MemoryFreshness::Unanchored,
            43,
        )
        .unwrap();
    let got = &store.search_memories("beta", None, 10).unwrap()[0];
    assert_eq!(got.anchor, None);
    assert_eq!(got.freshness, MemoryFreshness::Unanchored);

    assert!(matches!(
        store.update_memory(
            &MemoryId::generate(),
            "x",
            None,
            MemoryFreshness::Unanchored,
            1
        ),
        Err(StoreError::NotFound {
            entity: "memory",
            ..
        })
    ));
}

#[test]
fn update_item_detail_round_trips() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let it = item(&thread, ItemKind::CommandExecution, "$ ls", 1);
    store.insert_item(&it).unwrap();

    let detail = serde_json::json!({ "exit_code": 0, "argv": ["ls"] });
    store.update_item_detail(&it.id, Some(&detail)).unwrap();
    assert_eq!(
        store.get_item(&it.id).unwrap().unwrap().detail,
        Some(detail)
    );

    store.update_item_detail(&it.id, None).unwrap();
    assert_eq!(store.get_item(&it.id).unwrap().unwrap().detail, None);

    assert!(matches!(
        store.update_item_detail(&ItemId::generate(), None),
        Err(StoreError::NotFound { entity: "item", .. })
    ));
}

// ---- concurrency ---------------------------------------------------------------

#[test]
fn concurrent_writes_through_an_arc_do_not_lose_data() {
    const PER_THREAD: usize = 100;

    let store = Arc::new(store());
    let project = project(&store);
    let ui = thread_in(&store, &project, "ui thread", 1);
    let agent = thread_in(&store, &project, "agent thread", 2);
    let agent_session = session_in(&store, &agent, "claude", "opus", 1);

    let ui_writer = {
        let store = Arc::clone(&store);
        let thread = ui.clone();
        std::thread::spawn(move || {
            for n in 0..PER_THREAD {
                let it = item(
                    &thread,
                    ItemKind::UserMessage,
                    &format!("ui message {n}"),
                    n as i64,
                );
                store.insert_item(&it).unwrap();
                store.set_setting("last_ui_write", &n.to_string()).unwrap();
            }
        })
    };
    let agent_writer = {
        let store = Arc::clone(&store);
        let thread = agent.clone();
        std::thread::spawn(move || {
            for n in 0..PER_THREAD {
                let run = Run {
                    id: RunId::generate(),
                    thread_id: thread.id.clone(),
                    ordinal: n as u32 + 1,
                    session_id: agent_session.id.clone(),
                    status: RunStatus::Running,
                    started_at: n as i64,
                    finished_at: None,
                };
                store.insert_run(&run).unwrap();
                let it = Item {
                    status: ItemStatus::InProgress,
                    ..item_in_run(&thread, &run, ItemKind::AssistantMessage, "", n as i64)
                };
                store.insert_item(&it).unwrap();
                store.append_item_text(&it.id, "agent ").unwrap();
                store
                    .append_item_text(&it.id, &format!("reply {n}"))
                    .unwrap();
                store
                    .finish_run(&run.id, RunStatus::Completed, n as i64 + 1)
                    .unwrap();
                // Interleave reads with the other writer.
                store.list_threads(&thread.project_id).unwrap();
            }
        })
    };
    ui_writer.join().unwrap();
    agent_writer.join().unwrap();

    assert_eq!(store.list_items(&ui.id).unwrap().len(), PER_THREAD);
    let agent_items = store.list_items(&agent.id).unwrap();
    assert_eq!(agent_items.len(), PER_THREAD);
    assert!(
        agent_items
            .iter()
            .all(|i| i.text.starts_with("agent reply "))
    );
    assert!(
        agent_items
            .iter()
            .all(|i| i.run_status == Some(RunStatus::Completed))
    );
    assert_eq!(store.list_runs(&agent.id).unwrap().len(), PER_THREAD);
    assert_eq!(
        store.search_items("agent", 1_000).unwrap().len(),
        PER_THREAD
    );
    assert_eq!(
        store.search_items("ui message", 1_000).unwrap().len(),
        PER_THREAD
    );
}

#[test]
fn two_connections_to_one_file_can_write_concurrently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.db");
    let a = Arc::new(Store::open(&path).unwrap());
    let b = Arc::new(Store::open(&path).unwrap());
    let project = project(&a);

    let spawn = |store: Arc<Store>, label: &'static str| {
        std::thread::spawn(move || {
            for n in 0..50 {
                store.set_setting(&format!("{label}-{n}"), "v").unwrap();
            }
        })
    };
    let (ha, hb) = (spawn(Arc::clone(&a), "a"), spawn(Arc::clone(&b), "b"));
    ha.join().unwrap();
    hb.join().unwrap();

    assert_eq!(a.get_setting("b-49").unwrap().as_deref(), Some("v"));
    assert_eq!(b.get_setting("a-49").unwrap().as_deref(), Some("v"));
    assert_eq!(b.get_project(&project.id).unwrap(), Some(project));
}

// ---- bookmarks ------------------------------------------------------------------

#[test]
fn bookmark_toggle_round_trips() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let it = item(&thread, ItemKind::AssistantMessage, "keep me", 2);
    store.insert_item(&it).unwrap();

    assert!(
        store
            .list_bookmarked_items_for_thread(&thread.id)
            .unwrap()
            .is_empty()
    );
    assert!(store.toggle_item_bookmark(&it.id, 10).unwrap());
    assert_eq!(
        store.list_bookmarked_items_for_thread(&thread.id).unwrap(),
        vec![it.id.clone()]
    );
    assert!(!store.toggle_item_bookmark(&it.id, 11).unwrap());
    assert!(
        store
            .list_bookmarked_items_for_thread(&thread.id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn bookmark_unknown_item_is_not_found() {
    let store = store();
    assert!(matches!(
        store.toggle_item_bookmark(&ItemId::generate(), 1),
        Err(StoreError::NotFound { entity: "item", .. })
    ));
}

#[test]
fn bookmarks_are_scoped_to_thread_and_chronological() {
    let store = store();
    let project = project(&store);
    let a = thread_in(&store, &project, "a", 1);
    let b = thread_in(&store, &project, "b", 2);
    let first = item(&a, ItemKind::UserMessage, "first", 10);
    let second = item(&a, ItemKind::AssistantMessage, "second", 20);
    let other = item(&b, ItemKind::UserMessage, "other", 15);
    for it in [&second, &first, &other] {
        store.insert_item(it).unwrap();
    }
    // Bookmark in reverse order: result must follow item order, not bookmark order.
    for (it, at) in [(&second, 1), (&first, 2), (&other, 3)] {
        assert!(store.toggle_item_bookmark(&it.id, at).unwrap());
    }

    assert_eq!(
        store.list_bookmarked_items_for_thread(&a.id).unwrap(),
        vec![first.id.clone(), second.id.clone()]
    );
    assert_eq!(
        store.list_bookmarked_items_for_thread(&b.id).unwrap(),
        vec![other.id.clone()]
    );
}

#[test]
fn bookmarks_cascade_when_thread_deleted() {
    let store = store();
    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let it = item(&thread, ItemKind::UserMessage, "bye", 2);
    store.insert_item(&it).unwrap();
    assert!(store.toggle_item_bookmark(&it.id, 3).unwrap());

    assert!(store.delete_thread(&thread.id).unwrap());
    let rows: i64 = store
        .with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM item_bookmarks", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn v1_database_upgrades_to_v2() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(crate::schema::MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }

    let store = Store::open(&path).unwrap();
    let version: i64 = store
        .with_conn(|conn| Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(version, crate::schema::MIGRATIONS.len() as i64);

    let project = project(&store);
    let thread = thread_in(&store, &project, "t", 1);
    let it = item(&thread, ItemKind::UserMessage, "x", 2);
    store.insert_item(&it).unwrap();
    assert!(store.toggle_item_bookmark(&it.id, 3).unwrap());
}

#[test]
fn v2_sessions_keep_their_rows_and_gain_cost() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(crate::schema::MIGRATIONS[0]).unwrap();
        conn.execute_batch(crate::schema::MIGRATIONS[1]).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            "INSERT INTO projects VALUES ('p', 'p', '/tmp/p', 0);
             INSERT INTO threads (id, project_id, title, status, created_at, updated_at)
                 VALUES ('t', 'p', 't', 'idle', 0, 0);
             INSERT INTO provider_sessions
                 (id, thread_id, provider, model, last_completed_run_ordinal,
                  used_tokens, created_at)
                 VALUES ('s', 't', 'claude', 'default', 2, 900, 0);",
        )
        .unwrap();
    }

    let store = Store::open(&path).unwrap();
    let mut session = store.get_session(&"s".to_string().into()).unwrap().unwrap();
    assert_eq!(session.used_tokens, Some(900));
    assert_eq!(session.cost_micros, None);

    session.record_cost(1.25, "USD");
    store.upsert_session(&session).unwrap();
    let stored = store.get_session(&session.id).unwrap().unwrap();
    assert_eq!(stored.cost_micros, Some(1_250_000));
    assert_eq!(stored.native_cost_micros, Some(1_250_000));
    assert_eq!(stored.cost_currency.as_deref(), Some("USD"));
}

#[test]
fn legacy_multi_account_sessions_keep_history_but_never_resume_as_terminal_or_named_login() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for migration in &crate::schema::MIGRATIONS[..3] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute_batch("INSERT INTO projects VALUES ('p','p','/fixture',0);
            INSERT INTO threads(id,project_id,title,status,created_at,updated_at) VALUES('t','p','Fixture','idle',0,0);
            INSERT INTO provider_sessions(id,thread_id,provider,model,native_session_id,used_tokens,created_at)
              VALUES('s','t','codex','m','fixture-native',7,0),
                    ('safe','t','offline-demo','m','demo-native',0,0);").unwrap();
    }
    let store = Store::open(&path).unwrap();
    let thread = "t".to_string().into();
    let old = store.get_session(&"s".to_string().into()).unwrap().unwrap();
    assert_eq!(old.used_tokens, Some(7));
    assert_eq!(old.account_id.as_deref(), Some("legacy:unknown"));
    for id in [None, Some("account1")] {
        assert!(
            store
                .find_session(&thread, "codex", "m", id)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        store
            .find_session(&thread, "offline-demo", "m", None)
            .unwrap()
            .is_some()
    );
}

#[test]
fn durable_drafts_are_opt_in_and_removed_with_their_owner() {
    use crate::SavedComposerDraft;

    let data = tempfile::tempdir().unwrap();
    let database = data.path().join("perihelion.db");
    let first = Store::open(&database).unwrap();
    let first_project = project(&first);
    let other_project = project(&first);
    let a = thread_in(&first, &first_project, "Draft A", 1);
    let b = thread_in(&first, &other_project, "Draft B", 2);
    let source = item(&a, ItemKind::AssistantMessage, "Draft source", 1);
    first.insert_item(&source).unwrap();
    let draft = SavedComposerDraft {
        text: "  Private draft 📝".into(),
        reply: ReplyContext::from_source(&source),
        ..SavedComposerDraft::default()
    };

    first.save_composer_draft(&a.id, &draft).unwrap();
    assert!(first.saved_composer_draft(&a.id).unwrap().is_none());
    first
        .set_setting("app_settings", r#"{"recover_composer_drafts":true}"#)
        .unwrap();
    first.save_composer_draft(&a.id, &draft).unwrap();
    first.save_composer_draft(&b.id, &draft).unwrap();
    drop(first);

    let reopened = Store::open(&database).unwrap();
    assert_eq!(
        reopened.saved_composer_draft(&a.id).unwrap(),
        Some(draft.clone())
    );
    assert_eq!(reopened.list_items(&a.id).unwrap(), vec![source]);
    assert!(reopened.list_runs(&a.id).unwrap().is_empty());
    reopened.delete_thread(&a.id).unwrap();
    reopened.save_composer_draft(&a.id, &draft).unwrap();
    assert!(reopened.saved_composer_draft(&a.id).unwrap().is_none());
    assert!(reopened.saved_composer_draft(&b.id).unwrap().is_some());
    reopened.delete_project(&other_project.id).unwrap();
    assert!(reopened.saved_composer_draft(&b.id).unwrap().is_none());
}

#[test]
fn turning_off_recovery_atomically_clears_only_drafts() {
    use crate::SavedComposerDraft;

    let store = store();
    let project = project(&store);
    let chat = thread_in(&store, &project, "Draft", 1);
    let draft = SavedComposerDraft {
        text: "Never send automatically".into(),
        ..SavedComposerDraft::default()
    };
    let on = r#"{"recover_composer_drafts":true}"#;
    let off = r#"{"recover_composer_drafts":false}"#;
    store.set_setting("app_settings", on).unwrap();
    store.set_setting("unrelated", "retain").unwrap();
    store.save_composer_draft(&chat.id, &draft).unwrap();
    store.save_settings_without_composer_drafts(off).unwrap();
    // An old window with stale settings cannot resurrect deleted copies.
    store.save_composer_draft(&chat.id, &draft).unwrap();
    assert!(store.saved_composer_draft(&chat.id).unwrap().is_none());
    assert_eq!(
        store.get_setting("app_settings").unwrap().as_deref(),
        Some(off)
    );
    assert_eq!(
        store.get_setting("unrelated").unwrap().as_deref(),
        Some("retain")
    );
}

#[test]
fn a_busy_log_is_reported_without_waiting_for_the_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("perihelion.db");
    let store = Store::open(&path).unwrap();
    store.set_setting("k", "v").unwrap();
    let reader = rusqlite::Connection::open(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM sqlite_master;")
        .unwrap();
    store.set_setting("k", "w").unwrap();

    let started = std::time::Instant::now();
    assert!(!store.truncate_wal().unwrap());
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    store
        .with_conn(|conn| {
            let ms: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            assert_eq!(ms, 5_000);
            Ok(())
        })
        .unwrap();

    drop(reader);
    assert!(store.truncate_wal().unwrap());
}

#[test]
fn a_replaced_value_is_gone_from_the_database_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("perihelion.db")).unwrap();
    // Long enough to need overflow pages, which are freed when replaced.
    let plain = "plain-secret-".repeat(2_000);
    store.set_setting("k", &plain).unwrap();
    store.truncate_wal().unwrap();
    store.set_setting("k", "").unwrap();
    store.truncate_wal().unwrap();
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let file = entry.unwrap().path();
        let bytes = std::fs::read(&file).unwrap();
        assert!(
            !bytes.windows(13).any(|w| w == b"plain-secret-"),
            "{}",
            file.display()
        );
    }
}

#[test]
fn an_import_that_fails_leaves_neither_the_chat_nor_its_mode() {
    let store = store();
    let project = project(&store);
    let mut thread = thread_in(&store, &project, "Kept", 1_000);
    thread.id = ThreadId::from("import-codex-a");
    let item = Item {
        id: ItemId::generate(),
        thread_id: thread.id.clone(),
        run_id: None,
        run_ordinal: 1,
        session_id: None,
        kind: ItemKind::UserMessage,
        text: "Fix the login".into(),
        detail: None,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: 1_000,
    };
    // The same item twice fails after the chat and its mode are written.
    let items = [item.clone(), item];
    store
        .insert_imported_thread(&thread, None, &items, ("chat_mode:import-codex-a", "full"))
        .unwrap_err();
    assert!(store.get_thread(&thread.id).unwrap().is_none());
    assert!(
        store
            .get_setting("chat_mode:import-codex-a")
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_database_from_when_the_app_was_called_tempa_is_used_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let [now, old] = ["perihelion.db", "tempa.db"].map(|name| dir.path().join(name));
    assert_eq!(crate::database_path(dir.path()), now);
    std::fs::write(&old, "").unwrap();
    assert_eq!(crate::database_path(dir.path()), old);
    std::fs::write(&now, "").unwrap();
    assert_eq!(crate::database_path(dir.path()), now);
}
