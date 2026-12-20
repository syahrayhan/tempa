use super::*;
use gpui_kit::{base::Root, test::TestWindowExt as _};

#[gpui_kit::test]
fn project_disclosure_thread_navigation_and_filtered_model_choice(
    cx: &mut gpui_kit::TestAppContext,
) {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let first = engine
        .create_thread(&project.id, "First", Isolation::ProjectRoot)
        .unwrap();
    let next = engine
        .create_thread(&project.id, "Second", Isolation::ProjectRoot)
        .unwrap();
    let config = SessionConfig {
        available_models: vec![tempa_acp::ModelOption {
            id: "row-test".into(),
            name: "Row fixture".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for agent in engine.workspace_agents() {
        engine
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                &serde_json::to_string(&config).unwrap(),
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
    let header = SharedString::from(format!("project-toggle-{}", project.id));
    let row = SharedString::from(format!("thread-{}", next.id));
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, w, app| {
        workspace.update(app, |ws, cx| ws.open_thread(&first.id, w, cx));
        for reduced in [false, true] {
            app.set_reduce_motion(reduced);
            w.render_frame(app);
            let bounds = w.find(header.clone()).bounds();
            w.hover(header.clone(), app);
            w.click(header.clone(), app);
            assert!(w.try_find(row.clone()).is_none());
            assert_eq!(w.find(header.clone()).bounds(), bounds);
            w.click(header.clone(), app);
            w.click(row.clone(), app);
            let ws = workspace.read(app);
            assert_eq!(ws.open.as_ref().unwrap().thread.id, next.id);
            if reduced {
                assert_eq!(ws.motion.page.opacity(), 1.);
            } else {
                assert!(
                    ws.motion.page.opacity() < 1.,
                    "chat-to-chat switch must start a fade"
                );
            }
            workspace.update(app, |ws, cx| ws.open_thread(&first.id, w, cx));
        }
        // This fixture exercises the existing picker without running a vendor.
        workspace.update(app, |ws, cx| {
            let demo = ws
                .providers
                .all
                .iter_mut()
                .find(|agent| agent.offline)
                .unwrap();
            demo.available = true;
            ws.bound_scope = Some(demo.provider_scope());
            ws.refresh_picker();
            ws.ensure_model_list(cx);
        });
        w.render_frame(app);
        w.click("model-picker-button", app);
        workspace.update(app, |ws, cx| {
            ws.model_search
                .update(cx, |input, cx| input.set_value("Row fixture", w, cx));
        });
        w.render_frame(app);
        w.hover("model-choice-row-test", app);
        w.click("model-choice-row-test", app);
        assert_eq!(
            workspace.read(app).selected_model.as_deref(),
            Some("row-test")
        );
        assert!(!workspace.read(app).model_menu_open);
        assert!(w.try_find("model-picker-surface").is_none());
    })
    .unwrap();
}
