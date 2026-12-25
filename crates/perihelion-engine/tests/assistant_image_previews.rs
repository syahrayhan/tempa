//! Use only generated flat-color pixels. Images never go through an external
//! provider, path loader, prompt, or copied item.
use perihelion_acp::AgentEvent;
use perihelion_core::{
    ItemKind,
    assistant_image::{OwnedAssistantImage, is_preview_item, normalize_image},
};
use perihelion_engine::{Engine, Isolation};

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEgAAAAkCAYAAAAq23xmAAAAVElEQVR4nO3QIREAIADAQOqQhzp0hwRoJl7M737MtY/ejd8D9QABAgQIUDhAgAABAhQOECBAgACFAwQIECBA4QABAgQIUDhAgAABAhQOECBAgH52AScZ5f4oWeY6AAAAAElFTkSuQmCC";

#[test]
fn recorder_stores_pure_pixels_for_original_and_not_for_fork_or_handoff() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let first = engine
        .create_thread(&project.id, "Source", Isolation::ProjectRoot)
        .unwrap();
    let other = engine
        .create_thread(&project.id, "Copy", Isolation::ProjectRoot)
        .unwrap();
    let offline = engine
        .workspace_agents()
        .into_iter()
        .find(|a| a.id == "perihelion-demo")
        .unwrap();
    let plan = engine
        .begin_turn(&first.id, &offline, "Synthetic picture", false)
        .unwrap();
    let mut recorder = engine.recorder(&plan);
    let send_image = |native: &str| AgentEvent::AssistantImage {
        session_id: native.to_owned(),
        preview: normalize_image("image/png", PNG),
    };
    assert!(recorder.apply(&send_image("native-source")).is_empty());
    recorder.prompt_dispatched("native-source");
    assert!(recorder.apply(&send_image("wrong-session")).is_empty());
    let rendered = recorder.apply(&send_image("native-source"));
    let item = &rendered[0].item;
    assert!(is_preview_item(item));
    assert!(item.text.is_empty());
    assert!(!serde_json::to_string(item).unwrap().contains(PNG));
    let owner = OwnedAssistantImage::from_item(item, &first.id).unwrap();
    let original = engine.store().assistant_image(&owner).unwrap().unwrap();
    assert_eq!(original.len(), 72 * 36 * 4);
    assert_eq!(&original[..4], &[41, 83, 124, 255]);

    let mut out_of_scope = owner.clone();
    out_of_scope.thread_id = other.id.clone();
    assert!(
        engine
            .store()
            .assistant_image(&out_of_scope)
            .unwrap()
            .is_none()
    );
    out_of_scope = owner.clone();
    out_of_scope.session_id = "another-session".into();
    assert!(
        engine
            .store()
            .assistant_image(&out_of_scope)
            .unwrap()
            .is_none()
    );

    let copies = engine
        .store()
        .copy_items_for_fork(&first.id, &item.id, &other.id)
        .unwrap();
    let copied = copies.iter().find(|msg| is_preview_item(msg)).unwrap();
    assert!(OwnedAssistantImage::from_item(copied, &other.id).is_none());
    let after = recorder.apply(&AgentEvent::MessageChunk {
        session_id: "native-source".to_owned(),
        text: "A normal answer after the picture".to_owned(),
    });
    assert_eq!(after[0].item.kind, ItemKind::AssistantMessage);
    recorder.apply(&AgentEvent::PromptFinished {
        session_id: "native-source".to_owned(),
        stop_reason: "end_turn".to_owned(),
    });
    assert!(recorder.apply(&send_image("native-source")).is_empty());

    let reopened = Engine::open(data.path()).unwrap();
    assert_eq!(
        reopened.store().assistant_image(&owner).unwrap().unwrap(),
        original
    );
    let alternative = engine
        .workspace_agents()
        .into_iter()
        .find(|a| a.id == "perihelion-demo-b")
        .unwrap();
    let new_plan = engine
        .begin_turn(&first.id, &alternative, "Describe the answer", false)
        .unwrap();
    assert!(!new_plan.prompt_text.contains(PNG));
    if let Some(handoff) = new_plan.handoff {
        assert!(!handoff.item_ids.contains(&item.id));
    }
}

#[test]
fn local_preview_retention_removes_oldest_pixels_not_conversation_rows() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "Retention", Isolation::ProjectRoot)
        .unwrap();
    let offline = engine
        .workspace_agents()
        .into_iter()
        .find(|a| a.id == "perihelion-demo")
        .unwrap();
    let run = engine
        .begin_turn(&thread.id, &offline, "Retention fixture", false)
        .unwrap();
    let mut recorder = engine.recorder(&run);
    recorder.prompt_dispatched("retention-native");
    let event = AgentEvent::AssistantImage {
        session_id: "retention-native".into(),
        preview: normalize_image("image/png", PNG),
    };
    let owners: Vec<_> = (0..13)
        .map(|_| {
            OwnedAssistantImage::from_item(&recorder.apply(&event)[0].item, &thread.id).unwrap()
        })
        .collect();
    assert!(
        engine
            .store()
            .assistant_image(&owners[0])
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .store()
            .get_item(&owners[0].item_id)
            .unwrap()
            .is_some()
    );
    for retained in &owners[1..] {
        assert!(engine.store().assistant_image(retained).unwrap().is_some());
    }
}
