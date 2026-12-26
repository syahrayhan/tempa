//! What the agent gets of a captured window: in the prompt, not in the message.

use perihelion_engine::snapshots::{
    Accessibility, Bounds, Element, ElementState, SnapShotSource, WALK_TIME, read,
};
use perihelion_engine::{
    Engine, Isolation, SavedComposerDraft, SavedFile, StashedPrompt, UserMessageContext,
};

/// `0` buttons one inside the other; only the outermost says anything.
struct Chain(usize, bool);

impl Element for Chain {
    fn role(&self) -> String {
        "button".into()
    }
    fn secret(&self) -> bool {
        false
    }
    fn name(&self) -> Option<String> {
        self.1.then(|| "Window".into())
    }
    fn value(&self) -> Option<String> {
        None
    }
    fn description(&self) -> Option<String> {
        None
    }
    fn bounds(&self) -> Option<Bounds> {
        None
    }
    fn state(&self) -> ElementState {
        ElementState::default()
    }
    fn actions(&self) -> Vec<String> {
        Vec::new()
    }
    fn children(&self) -> Vec<Self> {
        (self.0 > 0)
            .then(|| Chain(self.0 - 1, false))
            .into_iter()
            .collect()
    }
}

#[test]
fn the_deepest_tree_reads_back_from_a_draft_and_a_stash_entry() {
    let data = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let project = engine.add_project(work.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "Deep", Isolation::ProjectRoot)
        .unwrap();
    engine
        .update_settings(|settings| settings.recover_composer_drafts = true)
        .unwrap();
    let accessibility = read(&Chain(400, true), (10, 10), WALK_TIME).unwrap();
    assert!(matches!(
        accessibility,
        Accessibility::ElementTree {
            truncated: true,
            ..
        }
    ));
    let source = SnapShotSource {
        app_name: "Editor".into(),
        window_title: "main.rs".into(),
        captured_at: 1,
        app_identifier: None,
        app_icon: None,
        accessibility: Some(accessibility),
    };
    let picture = work.path().join("window.png");
    std::fs::write(&picture, b"png").unwrap();
    let file = SavedFile {
        path: picture.clone(),
        copy: None,
        snap: Some(serde_json::to_string(&source).unwrap()),
    };
    let draft = SavedComposerDraft {
        text: "Look".into(),
        files: vec![file.clone()],
        ..Default::default()
    };
    engine.save_composer_draft(&thread.id, &draft).unwrap();
    let loaded = engine
        .store()
        .saved_composer_draft(&thread.id)
        .unwrap()
        .unwrap();
    let stored = loaded.files[0].snap.as_deref().unwrap();
    assert_eq!(
        serde_json::from_str::<SnapShotSource>(stored).unwrap(),
        source
    );

    let stashed = engine
        .stash_prompt(
            StashedPrompt {
                id: String::new(),
                created_at: 0,
                project: "p".into(),
                thread: Some(thread.id.clone()),
                draft,
                files: vec![file],
                references: Vec::new(),
            },
            vec![(picture, false)],
        )
        .unwrap();
    assert_eq!(engine.stashed_prompts().unwrap(), vec![stashed]);
}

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
        app_icon: None,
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
