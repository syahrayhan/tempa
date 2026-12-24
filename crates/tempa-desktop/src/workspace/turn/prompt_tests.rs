//! What reaches an agent: read back from a fake agent that logs every request.

use super::*;
use gpui_kit::base::Root;
use std::time::{Duration, Instant};

/// Answers `initialize`, `session/new` and `session/prompt`, and never confirms
/// a mode change.
const AGENT: &str = r#"while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
id=${line#*\"id\":}; id=${id%%[!0-9]*}
case "$line" in
*'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id" ;;
*'"method":"session/new"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"s1","modes":{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"},{"id":"plan","name":"Plan"}]}}}\n' "$id" ;;
*'"method":"session/prompt"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
esac
done"#;

#[gpui_kit::test]
fn commands_reach_an_agent_only_when_typed_and_allowed(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let log = data.path().join("requests");
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
        .unwrap();
    let id = engine
        .add_custom_provider(tempa_engine::CustomProviderConfig {
            id: String::new(),
            label: "Fake".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), AGENT.into(), log.display().to_string()],
            env: Vec::new(),
            default_model: "default".into(),
            enabled: true,
            registry: None,
        })
        .unwrap();
    let choice = engine
        .workspace_agents()
        .into_iter()
        .find(|a| a.provider == id)
        .unwrap();
    cx.update(gpui_kit::init);
    let mut workspace = None;
    let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |w, app| {
        let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        workspace = Some(entity.clone());
        Root::new(entity, w, app)
    });
    let workspace = workspace.unwrap();

    let prompts = || -> Vec<String> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("\"method\":\"session/prompt\""))
            .map(str::to_owned)
            .collect()
    };
    let key = live_key(&thread.id, &choice);
    let send = |cx: &mut gpui_kit::TestAppContext, message: TurnMessage| {
        let target = TurnTarget {
            thread_id: thread.id.clone(),
            workdir: folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        cx.update_window(frame.into(), |_, w, app| {
            workspace.update(app, |ws, cx| {
                ws.interaction_mode = InteractionMode::Plan;
                assert!(ws.launch_turn(target, choice.clone(), message, Vec::new(), w, cx));
            });
        })
        .unwrap();
    };
    let wait = |cx: &mut gpui_kit::TestAppContext, done: &dyn Fn(&Workspace) -> bool| {
        let started = Instant::now();
        loop {
            cx.run_until_parked();
            if workspace.read_with(cx, |ws, _| done(ws)) {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let idle = |ws: &Workspace| {
        !ws.preparing.contains(&thread.id)
            && ws
                .live
                .get(&key)
                .is_some_and(|live| live.recorder.as_ref().is_none_or(|r| r.is_finished()))
    };

    // A new chat of an agent known to plan lets a typed command through.
    cx.update_window(frame.into(), |_, _, app| {
        workspace.update(app, |ws, cx| {
            let plans = SessionConfig {
                available_modes: vec![tempa_acp::ModeOption {
                    id: "plan".into(),
                    name: "Plan".into(),
                    description: None,
                }],
                ..Default::default()
            };
            ws.remember_config(&catalog_scope(&choice), &plans);
            let deploy = tempa_acp::AgentCommand {
                name: "deploy".into(),
                description: String::new(),
            };
            ws.remember_commands(&thread.id, &key, &[deploy]);
            cx.notify();
        });
    })
    .unwrap();
    send(cx, TurnMessage::Typed("/deploy now".into()));
    wait(cx, &|ws| prompts().len() == 1 && idle(ws));
    let sent = prompts().remove(0);
    assert!(sent.contains("\"text\":\"/deploy now\""), "{sent}");

    // Another agent's `/deploy` is not one.
    send(cx, TurnMessage::from("/deploy now".to_owned()));
    wait(cx, &|ws| prompts().len() == 2 && idle(ws));
    let sent = prompts().remove(1);
    assert!(
        sent.contains("Message from another agent:\\n/deploy now"),
        "{sent}"
    );
    assert!(!sent.contains("\"text\":\"/"), "{sent}");

    // The running session never confirmed plan mode, so a typed command is held.
    send(cx, TurnMessage::Typed("/deploy now".into()));
    wait(cx, &|ws| {
        ws.notice.as_ref().is_some_and(|n| n.contains("plan mode"))
    });
    assert_eq!(prompts().len(), 2);

    // An ordinary message goes, asking for a plan in words.
    send(cx, TurnMessage::Typed("tidy up".into()));
    wait(cx, &|ws| prompts().len() == 3 && idle(ws));
    let sent = prompts().remove(2);
    let asked = serde_json::to_string(&format!("{PLAN_PREFIX}tidy up")).unwrap();
    assert!(sent.contains(asked.trim_matches('"')), "{sent}");
}
