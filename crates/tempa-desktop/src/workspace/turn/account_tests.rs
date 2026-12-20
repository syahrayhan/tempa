use super::*;
use gpui_kit::base::Root;

#[gpui_kit::test]
fn late_model_results_stay_with_the_originating_chat_and_login(cx: &mut gpui_kit::TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let left = engine
        .create_thread(&project.id, "Left", Isolation::ProjectRoot)
        .unwrap();
    let right = engine
        .create_thread(&project.id, "Right", Isolation::ProjectRoot)
        .unwrap();
    let a = engine.add_provider_account("codex", "A").unwrap();
    let b = engine.add_provider_account("codex", "B").unwrap();
    for choice in engine.workspace_agents() {
        engine
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", choice.provider_scope()),
                &serde_json::to_string(&SessionConfig::default()).unwrap(),
            )
            .unwrap();
    }
    cx.update(gpui_kit::init);
    let mut workspace = None;
    let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |w, app| {
        let entity = app.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
        workspace = Some(entity.clone());
        Root::new(entity, w, app)
    });
    let workspace = workspace.unwrap();
    cx.update_window(frame.into(), |_, w, app| {
        workspace.update(app, |ws, cx| {
            for c in &mut ws.providers.all {
                if c.provider == "codex" {
                    c.available = true;
                }
            }
            for account in [&a, &b] {
                ws.provider_auth_changed(
                    "codex",
                    Some(&account.id),
                    Some(&tempa_acp::AuthStatus::SignedIn { detail: None }),
                    cx,
                );
            }
            let ai = ws
                .agents
                .iter()
                .position(|c| c.account_id() == Some(a.id.as_str()))
                .unwrap();
            let bi = ws
                .agents
                .iter()
                .position(|c| c.account_id() == Some(b.id.as_str()))
                .unwrap();
            let late = SessionConfig {
                available_models: vec![tempa_acp::ModelOption {
                    id: "only-on-a".into(),
                    name: "Fixture A".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let has_a = |ws: &Workspace| ws.model_choices().iter().any(|(id, _)| id == "only-on-a");
            ws.open_thread(&left.id, w, cx);
            ws.select_agent(ai, cx);
            let origin = live_key(&left.id, &ws.agents[ai]);
            ws.select_agent(bi, cx);
            ws.remember_config(&origin, &late); // A answered after B was selected.
            assert!(!has_a(ws));
            ws.selected_model = Some("only-on-left".into());
            ws.open_thread(&right.id, w, cx);
            assert_eq!(ws.selected_model, None);
            ws.select_agent(ai, cx);
            assert!(!has_a(ws));
            ws.open_thread(&left.id, w, cx);
            ws.select_agent(ai, cx);
            assert!(
                has_a(ws),
                "only the original thread/login sees the cached result"
            );
        });
    })
    .unwrap();
}
