//! The pictures a tool call returns are kept with its row.
use perihelion_acp::{AgentEvent, ToolKind, ToolStatus};
use perihelion_core::assistant_image::{TOOL_IMAGES_KEY, ToolImage};
use perihelion_engine::{Engine, Isolation};

fn image(byte: u8) -> ToolImage {
    ToolImage {
        mime: "image/png".to_owned(),
        bytes: vec![byte; 8].into(),
    }
}

#[test]
fn a_tool_calls_pictures_are_stored_with_its_row_and_go_with_the_chat() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "Pictures", Isolation::ProjectRoot)
        .unwrap();
    let offline = engine
        .workspace_agents()
        .into_iter()
        .find(|a| a.id == "perihelion-demo")
        .unwrap();
    let plan = engine
        .begin_turn(&thread.id, &offline, "Draw", false)
        .unwrap();
    let mut recorder = engine.recorder(&plan);
    recorder.prompt_dispatched("native");
    recorder.apply(&AgentEvent::ToolCall {
        session_id: "native".into(),
        tool_call_id: "draw".into(),
        title: "Image generation".into(),
        kind: ToolKind::Other,
        status: ToolStatus::InProgress,
        raw_input: serde_json::Value::Null,
        locations: Vec::new(),
    });
    let pictures = |images| AgentEvent::ToolImages {
        session_id: "native".into(),
        tool_call_id: "draw".into(),
        images,
    };
    // While the call runs its row is not written yet: the pictures wait, and
    // the row does not say it has any.
    let changed = recorder.apply(&pictures(vec![image(1)]));
    let item = changed[0].item.clone();
    let named = |item: &perihelion_core::Item| {
        item.detail.as_ref().unwrap()[TOOL_IMAGES_KEY]
            .as_array()
            .map_or_else(Vec::new, Clone::clone)
    };
    assert!(named(&item).is_empty());
    let store = engine.store();
    assert!(store.tool_image(&item.id, 0).unwrap().is_none());
    let changed = recorder.apply(&AgentEvent::ToolCallUpdate {
        session_id: "native".into(),
        tool_call_id: "draw".into(),
        status: Some(ToolStatus::Completed),
        title: None,
        content_text: None,
        diff: None,
    });
    assert_eq!(store.tool_image(&item.id, 0).unwrap(), Some(image(1)));
    let first = named(&changed.last().unwrap().item);
    assert_eq!(first.len(), 1);
    // The same pictures again are not written again: what stands in the store
    // in their place is left there.
    store.set_tool_images(&item.id, &[image(9)]).unwrap();
    recorder.apply(&pictures(vec![image(1)]));
    assert_eq!(store.tool_image(&item.id, 0).unwrap(), Some(image(9)));
    // A later set replaces them under new names, so the view reads again.
    let changed = recorder.apply(&pictures(vec![image(2), image(3)]));
    assert_eq!(store.tool_image(&item.id, 1).unwrap(), Some(image(3)));
    let second = named(&changed[0].item);
    assert_eq!(second.len(), 2);
    assert_ne!(first[0], second[0]);
    let saved = store.list_items(&thread.id).unwrap();
    let saved = saved.iter().find(|row| row.id == item.id).unwrap();
    assert_eq!(named(saved), second);
    recorder.apply(&AgentEvent::PromptFinished {
        session_id: "native".into(),
        stop_reason: "end_turn".into(),
    });
    assert!(store.delete_thread(&thread.id).unwrap());
    assert!(store.tool_image(&item.id, 0).unwrap().is_none());
}
