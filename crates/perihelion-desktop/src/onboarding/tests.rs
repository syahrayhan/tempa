use super::agents::{arrange, to_set_up};
use super::projects::{Projects, report_lines};
use super::*;
use crate::settings_view::{WelcomeAgent, WelcomeState};
use gpui_kit::{TestAppContext, WindowHandle, base::Root, size, test::TestWindowExt as _};
use std::{cell::RefCell, rc::Rc, sync::Mutex};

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
    let window = cx.open_window(size(px(810.), px(1400.)), |window, cx| {
        let setup = cx.new(|cx| {
            let mut setup = OnboardingView::new(engine, window, cx);
            setup.skip_provider_probes = true;
            // Nothing of this computer is read, and nothing is installed.
            setup.computer = Computer {
                home: None,
                var: Arc::new(|_| None),
                install: Arc::new(|_, _, _| panic!("no test installs without asking for it")),
            };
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
    });
    on_frame(cx, window, |w, app| {
        assert!(!engine.settings().unwrap().onboarding_completed);
        assert!(matches!(view.read(app).projects, Projects::Idle));
        assert!(
            w.try_find("welcome-find").is_none(),
            "no agent is ready yet"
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
                &serde_json::to_string(&perihelion_acp::SessionConfig::default()).unwrap(),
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

fn agent(id: &str, state: WelcomeState) -> WelcomeAgent {
    WelcomeAgent {
        id: id.to_owned(),
        label: id.to_owned(),
        state,
    }
}

#[test]
fn agents_keep_t3_order_and_only_found_others_show_unasked() {
    let (main, more) = arrange(vec![
        agent("pi", WelcomeState::SignedOut),
        agent("antigravity", WelcomeState::NotInstalled),
        agent("gemini", WelcomeState::NotInstalled),
        agent("opencode", WelcomeState::Ready),
        agent("codex", WelcomeState::SignedOut),
        agent("claude-code", WelcomeState::Ready),
    ]);
    let ids = |list: &[WelcomeAgent]| list.iter().map(|a| a.id.clone()).collect::<Vec<_>>();
    assert_eq!(
        ids(&main),
        ["claude-code", "codex", "antigravity", "opencode", "pi"]
    );
    assert_eq!(ids(&more), ["gemini"]);
    assert_eq!(
        to_set_up(&main)
            .iter()
            .map(|a| a.id.as_str())
            .collect::<Vec<_>>(),
        ["codex", "antigravity", "pi"]
    );
}

/// Puts `agents` on the page and records what an installer was asked to run;
/// it fails the first time.
fn fake_agents(
    cx: &mut TestAppContext,
    view: &Entity<OnboardingView>,
    agents: Vec<WelcomeAgent>,
) -> Arc<Mutex<Vec<String>>> {
    let ran = Arc::new(Mutex::new(Vec::<String>::new()));
    let record = ran.clone();
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.test_agents = agents;
            view.computer.install = Arc::new(move |command, _, progress| {
                let mut ran = record.lock().unwrap();
                ran.push(command.args.join(" "));
                progress("downloading".into());
                if ran.len() == 1 {
                    return Err(perihelion_acp::provider_release::UpdateFailure {
                        message: "failed".into(),
                        output: "no network".into(),
                    });
                }
                Ok(())
            });
            cx.notify();
        })
    });
    ran
}

#[gpui_kit::test]
fn an_agent_installs_only_after_a_press_and_can_retry(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, _) = open_setup(cx, &engine);
    let ran = fake_agents(cx, &view, vec![agent("codex", WelcomeState::NotInstalled)]);
    on_frame(cx, window, |w, app| w.click("welcome-agent-codex", app));
    on_frame(cx, window, |w, app| {
        assert!(ran.lock().unwrap().is_empty());
        w.click("welcome-command-codex", app);
    });
    on_frame(cx, window, |w, app| w.click("welcome-install-codex", app));
    on_frame(cx, window, |w, app| {
        assert_eq!(ran.lock().unwrap().len(), 1);
        assert!(ran.lock().unwrap()[0].contains("chatgpt.com/codex/install"));
        w.click("welcome-install-codex", app);
    });
    on_frame(cx, window, |_, _| assert_eq!(ran.lock().unwrap().len(), 2));
}

#[gpui_kit::test]
fn an_installed_agent_goes_on_to_its_sign_in_once(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, _) = open_setup(cx, &engine);
    let _ran = fake_agents(cx, &view, vec![agent("codex", WelcomeState::NotInstalled)]);
    let begun = |app: &App| view.read(app).setup.begun.contains("codex");
    on_frame(cx, window, |w, app| w.click("welcome-agent-codex", app));
    on_frame(cx, window, |w, app| {
        view.update(app, |view, cx| view.begin_sign_in(w, cx));
        assert!(!begun(app), "nothing to sign in to before it is installed");
        view.update(app, |view, cx| {
            view.test_agents = vec![agent("codex", WelcomeState::SignedOut)];
            view.begin_sign_in(w, cx);
        });
        assert!(begun(app));
    });
    // Closing the row and opening it again lets the sign-in start anew.
    on_frame(cx, window, |w, app| w.click("welcome-cancel-codex", app));
    on_frame(cx, window, |w, app| {
        view.update(app, |view, cx| view.begin_sign_in(w, cx));
        assert!(begun(app), "a closed row starts nothing and keeps its mark");
        w.click("welcome-agent-codex", app);
    });
    on_frame(cx, window, |_, app| assert!(begun(app)));
}

#[gpui_kit::test]
fn set_up_all_lists_what_it_will_do_before_it_does_it(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, _) = open_setup(cx, &engine);
    let ran = fake_agents(
        cx,
        &view,
        vec![
            agent("claude-code", WelcomeState::NotInstalled),
            agent("codex", WelcomeState::SignedOut),
        ],
    );
    on_frame(cx, window, |w, app| w.click("welcome-set-up-all", app));
    on_frame(cx, window, |w, app| {
        assert!(ran.lock().unwrap().is_empty());
        w.click("welcome-set-up-all-confirm", app);
    });
    on_frame(cx, window, |w, _| {
        let ran = ran.lock().unwrap();
        assert_eq!(ran.len(), 1);
        assert!(ran[0].contains("claude.ai/install"));
        assert!(w.try_find("welcome-install-claude-code").is_some());
    });
}

#[gpui_kit::test]
fn projects_are_read_after_a_press_and_imported_once(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().canonicalize().unwrap();
    let repo = root.join("home/app");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let history = root.join("home/.claude/projects/p");
    std::fs::create_dir_all(&history).unwrap();
    for id in ["a-1", "a-2", "a-3"] {
        let line = serde_json::json!({"type":"user","cwd":repo,"sessionId":id,
            "message":{"role":"user","content":"Fix the login"}});
        std::fs::write(history.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
    }
    let engine = Engine::in_memory(&root.join("data")).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, events) = open_setup(cx, &engine);
    fake_agents(cx, &view, vec![agent("codex", WelcomeState::Ready)]);
    cx.update(|app| view.update(app, |view, _| view.computer.home = Some(root.join("home"))));
    on_frame(cx, window, |w, app| {
        assert!(matches!(view.read(app).projects, Projects::Idle));
        w.click("welcome-find", app);
    });
    on_frame(cx, window, |w, app| {
        assert_eq!(view.read(app).selected_projects(), 1);
        w.click("welcome-review", app);
    });
    on_frame(cx, window, |w, app| w.click("welcome-start", app));
    on_frame(cx, window, |_, app| {
        let Projects::Done(report) = &view.read(app).projects else {
            panic!("the import did not finish");
        };
        assert_eq!((report.projects, report.threads), (1, 3));
        assert_eq!(
            report_lines(report)[0],
            "Imported 3 threads from 1 project."
        );
    });
    assert!(matches!(
        events.borrow().last(),
        Some(OnboardingEvent::ProjectsImported)
    ));
    assert_eq!(engine.projects().unwrap().len(), 1);
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_failed_add_to_path_keeps_the_button_and_says_why(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let home = data.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    // A file where the folder must go.
    std::fs::write(home.join(".local"), "").unwrap();
    let plan = perihelion_engine::CliPath::plan(
        &home.join("perihelion"),
        &home,
        std::ffi::OsStr::new("/usr/bin"),
        &|name| (name == "SHELL").then(|| "/bin/zsh".to_owned()),
    );
    assert!(plan.is_some());
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, _) = open_setup(cx, &engine);
    fake_agents(cx, &view, vec![agent("codex", WelcomeState::Ready)]);
    cx.update(|app| view.update(app, |view, _| view.setup.path = plan));
    on_frame(cx, window, |w, app| w.click("welcome-path", app));
    on_frame(cx, window, |w, app| {
        assert!(w.try_find("welcome-path").is_some());
        assert!(view.read(app).setup.path_error.is_some());
    });
}

#[gpui_kit::test]
fn no_exit_works_while_an_import_runs(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (window, view, events) = open_setup(cx, &engine);
    cx.update(|app| {
        view.update(app, |view, _| {
            view.projects = Projects::Importing { done: 0, total: 1 }
        })
    });
    on_frame(cx, window, |w, app| {
        for exit in [
            "onboarding-skip",
            "open-folder",
            "open-demo",
            "welcome-start-without",
        ] {
            w.click(exit, app);
        }
    });
    on_frame(cx, window, |_, _| assert!(events.borrow().is_empty()));
}

#[gpui_kit::test]
fn quitting_stops_a_running_install(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    cx.update(gpui_kit::init);
    let (_, view, _) = open_setup(cx, &engine);
    let stopped = Arc::new(Mutex::new(None));
    let seen = stopped.clone();
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.computer.install = Arc::new(move |_, cancel, _| {
                *seen.lock().unwrap() = Some(cancel.cancelled());
                Ok(())
            });
            view.queue_install("codex", cx);
        });
        // Before the installer gets to run.
        app.shutdown();
    });
    cx.run_until_parked();
    assert_eq!(*stopped.lock().unwrap(), Some(true));
}
