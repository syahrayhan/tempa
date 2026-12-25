use perihelion_core::CITATIONS_PLAIN;
use perihelion_core::{Item, ItemId, ItemKind, ItemStatus, ThreadId};
use perihelion_engine::{Engine, Isolation, REFERENCE_DIVIDER};

fn add(engine: &Engine, id: &ThreadId, kind: ItemKind, status: ItemStatus, text: &str, time: i64) {
    engine
        .store()
        .insert_item(&Item {
            id: ItemId::generate(),
            thread_id: id.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind,
            text: text.into(),
            detail: Some(serde_json::json!({"hidden": "do not copy"})),
            status,
            run_status: None,
            created_at: time,
        })
        .unwrap();
}

#[test]
fn chat_preview_only_reads_completed_visible_text_from_same_project() {
    let data = tempfile::tempdir().unwrap();
    let folders = tempfile::tempdir().unwrap();
    for name in ["one", "two"] {
        std::fs::create_dir(folders.path().join(name)).unwrap();
    }
    let engine = Engine::open(data.path()).unwrap();
    let one = engine.add_project(&folders.path().join("one")).unwrap();
    let two = engine.add_project(&folders.path().join("two")).unwrap();
    let make = |project: &perihelion_core::Project, title| {
        engine
            .create_thread(&project.id, title, Isolation::ProjectRoot)
            .unwrap()
    };
    let a = make(&one, "A");
    let b = make(&one, "B");
    let c = make(&two, "C");
    assert!(
        engine
            .chat_reference_preview(&a.id, &c.id)
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .chat_reference_preview(&c.id, &b.id)
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .chat_reference_preview(&a.id, &a.id)
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .chat_reference_preview(&ThreadId::generate(), &b.id)
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .chat_reference_preview(&a.id, &b.id)
            .unwrap()
            .unwrap()
            .messages
            .is_empty()
    );

    add(
        &engine,
        &a.id,
        ItemKind::UserMessage,
        ItemStatus::Completed,
        &format!("@\"file name.txt\"\n\nOriginal request{REFERENCE_DIVIDER}Old quote"),
        0,
    );
    add(
        &engine,
        &a.id,
        ItemKind::AssistantMessage,
        ItemStatus::Completed,
        &"你好".repeat(600),
        1,
    );
    add(
        &engine,
        &a.id,
        ItemKind::AssistantMessage,
        ItemStatus::InProgress,
        "not done",
        2,
    );
    add(
        &engine,
        &a.id,
        ItemKind::ToolCall,
        ItemStatus::Completed,
        "hidden tool payload",
        3,
    );
    add(
        &engine,
        &a.id,
        ItemKind::UserMessage,
        ItemStatus::Completed,
        &format!("@\"{}\"\n\nbody", "long path ".repeat(150)),
        4,
    );
    let entry = r#"[{"id":"assistant-quote-1","citation":{"version":1,"threadId":"t","messageId":"m","text":"the cache"}}]"#;
    add(
        &engine,
        &a.id,
        ItemKind::UserMessage,
        ItemStatus::Completed,
        &format!(
            "Why [assistant-quote-1]?\n\n<assistant_citations>\n{CITATIONS_PLAIN}\n{entry}\n</assistant_citations>"
        ),
        5,
    );
    // Too long to be read whole, so the block is cut off.
    add(
        &engine,
        &a.id,
        ItemKind::UserMessage,
        ItemStatus::Completed,
        &format!(
            "And this?\n\n<assistant_citations>\n{CITATIONS_PLAIN}\n{}",
            "x".repeat(2000)
        ),
        6,
    );

    let result = engine
        .chat_reference_preview(&a.id, &b.id)
        .unwrap()
        .unwrap();
    assert_eq!(result.title, "A");
    assert_eq!(result.source, a.id);
    assert_eq!(result.destination, b.id);
    assert_eq!(result.messages.len(), 4);
    assert_eq!(result.messages[2].text, "Why the cache?");
    assert_eq!(result.messages[3].text, "And this?");
    assert_eq!(result.messages[0].text, "Original request");
    assert_eq!(result.messages[1].text.chars().count(), 800);
    assert!(result.messages[1].truncated);
}
