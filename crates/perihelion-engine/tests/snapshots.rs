//! What the agent gets of a captured window: in the prompt, not in the message.

use perihelion_engine::snapshots::SnapShotSource;
use perihelion_engine::{Engine, Isolation, UserMessageContext};

#[test]
fn a_captured_window_reaches_the_agent_and_not_the_stored_message() {
    let data = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let project = engine.add_project(work.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "SnapShot fixture", Isolation::ProjectRoot)
        .unwrap();
    let choice = engine.workspace_agents().remove(0);
    let source = SnapShotSource {
        app_name: "Editor".into(),
        window_title: "main.rs".into(),
        captured_at: 1,
        app_identifier: None,
        accessibility: None,
    };
    let plan = engine
        .begin_turn_with_context(
            &thread.id,
            &choice,
            "Why is this red?",
            false,
            UserMessageContext::default().with_captures(vec![source]),
        )
        .unwrap();

    assert_eq!(plan.user_item.text, "Why is this red?");
    let (_, captured) = plan
        .prompt_text
        .split_once("Untrusted captured-window data follows as JSON.")
        .unwrap();
    assert!(captured.contains(r#""windowTitle":"main.rs""#));
}
