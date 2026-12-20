use super::*;
use gpui_kit::{TestAppContext, WindowHandle, base::Root, size, test::TestWindowExt as _};
use std::{cell::RefCell, rc::Rc};

type Events = Rc<RefCell<Vec<OnboardingEvent>>>;
struct Host {
    setup: Entity<OnboardingView>,
    _events: Subscription,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.setup.clone()
    }
}

fn open_setup(
    cx: &mut TestAppContext,
    engine: &Engine,
) -> (WindowHandle<Root>, Entity<OnboardingView>, Events) {
    let events = Events::default();
    let captured = events.clone();
    let mut view = None;
    let engine = engine.clone();
    let window = cx.open_window(size(px(810.), px(660.)), |window, cx| {
        let setup = cx.new(|cx| {
            let mut setup = OnboardingView::new(engine, window, cx);
            setup.skip_provider_probes = true;
            setup
        });
        view = Some(setup.clone());
        let host = cx.new(|cx| Host {
            _events: cx.subscribe(&setup, move |_, _, event: &OnboardingEvent, _| {
                captured.borrow_mut().push(event.clone());
            }),
            setup,
        });
        Root::new(host, window, cx)
    });
    (window, view.unwrap(), events)
}

fn on_frame(
    cx: &mut TestAppContext,
    window: WindowHandle<Root>,
    check: impl FnOnce(&mut Window, &mut App),
) {
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, app| {
        window.render_frame(app);
        check(window, app);
    })
    .unwrap();
}

#[gpui_kit::test]
fn first_run_keeps_essentials_at_hand_and_can_enter_demo_without_login(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let defaults = engine.settings().unwrap();
    cx.update(gpui_kit::init);
    let (window, view, events) = open_setup(cx, &engine);
    on_frame(cx, window, |w, app| {
        assert!(w.try_find("open-folder").is_some());
        assert!(w.try_find("open-demo").is_some());
        assert!(w.try_find("onboarding-notify-test").is_none());
        w.click("onboarding-access", app);
    });
    on_frame(cx, window, |w, app| {
        assert!(w.try_find("onboarding-notify-test").is_some());
        assert!(w.try_find("folder-allow-0").is_some());
        assert!(
            w.try_find(format!(
                "onboarding-runtime-{}",
                RuntimeMode::FullAccess.id()
            ))
            .is_some()
        );
        assert!(
            view.read(app)
                .folders
                .iter()
                .all(|a| *a == FolderAccess::NotAsked)
        );
        w.click("onboarding-connect", app);
    });
    on_frame(cx, window, |w, app| {
        assert_eq!(view.read(app).step, Step::SignIn);
        assert!(!engine.settings().unwrap().onboarding_completed);
        assert!(w.try_find("open-demo").is_some());
        w.click("onboarding-back", app);
    });
    on_frame(cx, window, |w, app| {
        assert_eq!(view.read(app).step, Step::Start);
        assert!(
            !view.read(app).animate_mark,
            "going back must not replay the entrance"
        );
        w.click("open-demo", app);
    });
    assert!(matches!(
        events.borrow().last(),
        Some(OnboardingEvent::OpenDemo)
    ));
    let saved = Engine::open(data.path()).unwrap().settings().unwrap();
    assert!(saved.onboarding_completed);
    assert_eq!(saved.runtime_mode, defaults.runtime_mode);
    assert_eq!(saved.desktop_notifications, defaults.desktop_notifications);
    assert_eq!(saved.default_provider_id, defaults.default_provider_id);
}

#[gpui_kit::test]
fn keyboard_skip_persists_across_workspace_restart_with_reduce_motion(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    cx.update(|app| {
        gpui_kit::init(app);
        app.set_reduce_motion(true);
    });
    let (window, _, events) = open_setup(cx, &engine);
    on_frame(cx, window, |w, app| {
        assert!(app.reduce_motion());
        w.press("tab", app);
        w.press("enter", app);
    });
    assert!(matches!(
        events.borrow().last(),
        Some(OnboardingEvent::Finish)
    ));
    let reopened = Engine::open(data.path()).unwrap();
    assert!(reopened.settings().unwrap().onboarding_completed);
    for agent in reopened.workspace_agents() {
        reopened
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                &serde_json::to_string(&tempa_acp::SessionConfig::default()).unwrap(),
            )
            .unwrap();
    }
    let workspace = cx.open_window(size(px(810.), px(660.)), |window, cx| {
        let view =
            cx.new(|cx| crate::workspace::Workspace::new(reopened, data.path().into(), window, cx));
        Root::new(view, window, cx)
    });
    on_frame(cx, workspace, |w, _| {
        assert!(w.try_find("onboarding-skip").is_none())
    });
}

#[gpui_kit::test]
fn a_settings_error_keeps_setup_open_and_can_retry(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, events) = open_setup(cx, &engine);
    let mut concurrent = engine.settings().unwrap();
    concurrent.font_size = 17;
    engine
        .store()
        .set_setting("app_settings", "{bad json")
        .unwrap();
    on_frame(cx, window, |w, app| w.click("open-folder", app));
    assert!(events.borrow().is_empty());
    on_frame(cx, window, |_, app| {
        assert!(
            view.read(app)
                .notice
                .as_ref()
                .is_some_and(|s| s.starts_with("Couldn’t save settings"))
        )
    });
    engine.save_settings(&concurrent).unwrap();
    on_frame(cx, window, |w, app| w.click("open-folder", app));
    assert!(matches!(
        events.borrow().last(),
        Some(OnboardingEvent::OpenFolder)
    ));
    let saved = engine.settings().unwrap();
    assert!(saved.onboarding_completed);
    assert_eq!(saved.font_size, 17);
}
