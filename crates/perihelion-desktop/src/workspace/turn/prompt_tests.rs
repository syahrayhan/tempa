//! What reaches an agent: read back from a fake agent that logs every request.

use super::*;
use gpui_kit::base::Root;
use std::time::{Duration, Instant};

/// Logs every request. The word in `<log>.how` says how it treats plan mode:
/// `confirm` or `refuse` a switch, stay `silent` about it, or offer `noplan`. A `mute`
/// one never starts a session.
pub(super) const AGENT: &str = r#"while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
how=$(cat "$0.how")
id=${line#*\"id\":}; id=${id%%[!0-9]*}
modes='{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"},{"id":"plan","name":"Plan"}]}'
[ "$how" = loose ] && modes='{"currentModeId":"yolo","availableModes":[{"id":"yolo","name":"YOLO"}]}'
[ "$how" = stuck ] && modes='{"currentModeId":"yolo","availableModes":[{"id":"yolo","name":"YOLO"},{"id":"ask","name":"Ask"}]}'
[ "$how" = noplan ] && modes='{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"}]}'
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}' ;;
*'"method":"session/new"'*) case "$how" in
    mute) ;;
    nosession) reply '"error":{"code":-32603,"message":"no session"}' ;;
    *) reply "\"result\":{\"sessionId\":\"s1\",\"modes\":$modes}" ;;
  esac ;;
*'"method":"session/load"'*) case "$how" in
    nosession) reply '"error":{"code":-32603,"message":"no session"}' ;;
    *) reply "\"result\":{\"modes\":$modes}" ;;
  esac ;;
*'"method":"session/set_mode"'*) case "$how" in
    confirm|later) reply '"result":{}' ;;
    refuse|stuck) reply '"error":{"code":-32603,"message":"not now"}' ;;
  esac ;;
*'"method":"session/prompt"'*) said=
  case "$how" in
    limit) said='Claude AI usage limit reached' ;;
    soon) said='usage limit reached, try again in 20 seconds' ;;
    later) said='usage limit reached, try again in 5 minutes' ;;
    say) said='Done.' ;;
  esac
  [ -n "$said" ] && printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$said"
  [ "$how" = hang ] || reply '"result":{"stopReason":"end_turn"}' ;;
esac
done"#;

pub(super) struct Fake {
    pub(super) _data: tempfile::TempDir,
    pub(super) folder: tempfile::TempDir,
    log: PathBuf,
    pub(super) thread: ThreadId,
    pub(super) choice: AgentChoice,
    pub(super) key: String,
    pub(super) workspace: Entity<Workspace>,
    pub(super) frame: gpui_kit::AnyWindowHandle,
}

impl Fake {
    pub(super) fn new(cx: &mut gpui_kit::TestAppContext) -> Self {
        Self::with_agent(cx, AGENT)
    }

    /// The same with another shell script as the agent.
    pub(super) fn with_agent(cx: &mut gpui_kit::TestAppContext, script: &str) -> Self {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let log = data.path().join("requests");
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let id = engine
            .add_custom_provider(perihelion_engine::CustomProviderConfig {
                id: String::new(),
                label: "Fake".into(),
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into(), log.display().to_string()],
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
        let fake = Self {
            key: live_key(&thread, &choice),
            workspace: workspace.unwrap(),
            frame: frame.into(),
            _data: data,
            folder,
            log,
            thread,
            choice,
        };
        fake.how("confirm");
        fake.act(cx, |ws, w, cx| {
            ws.open_thread(&fake.thread, w, cx);
            // The agent is known to offer a plan mode and one command.
            let plans = SessionConfig {
                available_modes: vec![perihelion_acp::ModeOption {
                    id: "plan".into(),
                    name: "Plan".into(),
                    description: None,
                }],
                ..Default::default()
            };
            ws.remember_config(&catalog_scope(&fake.choice), &plans);
            let deploy = perihelion_acp::AgentCommand {
                name: "deploy".into(),
                description: String::new(),
            };
            ws.remember_commands(&fake.thread, &fake.key, &[deploy]);
        });
        fake
    }

    pub(super) fn how(&self, how: &str) {
        std::fs::write(self.log.with_extension("how"), how).unwrap();
    }

    pub(super) fn act(
        &self,
        cx: &mut gpui_kit::TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        cx.update_window(self.frame, |_, w, app| {
            self.workspace.update(app, |ws, cx| f(ws, w, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// Holds the agent's answer to a pick until the file is removed.
    pub(super) fn hold(&self) -> PathBuf {
        self.file("hold")
    }

    /// An empty file beside the request log, which the agent looks for.
    pub(super) fn file(&self, extension: &str) -> PathBuf {
        let path = self.log.with_extension(extension);
        std::fs::write(&path, "").unwrap();
        path
    }

    fn send(&self, cx: &mut gpui_kit::TestAppContext, message: TurnMessage) {
        let target = TurnTarget {
            thread_id: self.thread.clone(),
            workdir: self.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        let choice = self.choice.clone();
        self.act(cx, |ws, w, cx| {
            ws.interaction_mode = InteractionMode::Plan;
            assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
        });
    }

    fn deploy(&self, cx: &mut gpui_kit::TestAppContext) {
        self.send(cx, TurnMessage::Typed("/deploy now".into()));
    }

    pub(super) fn requests(&self, method: &str) -> Vec<String> {
        let method = format!("\"method\":\"{method}\"");
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(&method))
            .map(str::to_owned)
            .collect()
    }

    /// What went back for the agent's request 99.
    pub(super) fn answers(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("\"id\":99,"))
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn open_thread_id(&self, cx: &mut gpui_kit::TestAppContext) -> ThreadId {
        self.workspace
            .read_with(cx, |ws, _| ws.open.as_ref().unwrap().thread.id.clone())
    }

    /// The logged lines that hold `part`.
    pub(super) fn requests_with(&self, part: &str) -> Vec<String> {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines = log.lines().filter(|line| line.contains(part));
        lines.map(str::to_owned).collect()
    }

    pub(super) fn prompts(&self) -> Vec<String> {
        self.requests("session/prompt")
    }

    pub(super) fn wait(
        &self,
        cx: &mut gpui_kit::TestAppContext,
        done: impl Fn(&Workspace) -> bool,
    ) {
        let started = Instant::now();
        loop {
            cx.run_until_parked();
            if self.workspace.read_with(cx, |ws, _| done(ws)) {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn idle(&self, ws: &Workspace) -> bool {
        !ws.preparing.contains(&self.thread)
            && ws
                .live
                .get(&self.key)
                .is_none_or(|live| live.recorder.as_ref().is_none_or(|r| r.is_finished()))
    }

    /// Waits until the command is held and the switch was asked for.
    fn wait_held(&self, cx: &mut gpui_kit::TestAppContext, switches: usize) {
        self.wait(cx, |ws| {
            ws.live
                .get(&self.key)
                .is_some_and(|live| live.held_for_plan)
                && self.requests("session/set_mode").len() >= switches
        });
    }

    /// The held command came back to the composer, unsent, with `reason`.
    fn assert_returned(&self, cx: &mut gpui_kit::TestAppContext, reason: &str) {
        self.wait(cx, |ws| {
            self.idle(ws) && ws.notice.as_ref().is_some_and(|n| n.contains(reason))
        });
        cx.run_until_parked();
        self.act(cx, |ws, w, cx| {
            assert_eq!(ws.composer.read(cx).value().as_ref(), "/deploy now");
            assert!(ws.open.as_ref().unwrap().running.is_none());
            ws.composer
                .update(cx, |state, cx| state.set_value("", w, cx));
            ws.notice = None;
        });
    }

    fn end_session(&self, cx: &mut gpui_kit::TestAppContext) {
        self.act(cx, |ws, _, _| {
            ws.live.remove(&self.key).unwrap().connection.shutdown();
        });
    }
}

#[gpui_kit::test]
fn commands_reach_an_agent_only_when_typed_and_allowed(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);

    // A new session confirms plan mode, then gets the command, once.
    fake.deploy(cx);
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let sent = fake.prompts().remove(0);
    assert!(sent.contains("\"text\":\"/deploy now\""), "{sent}");
    assert!(!fake.requests("session/set_mode").is_empty());

    // Another agent's `/deploy` is not one.
    fake.send(cx, TurnMessage::from("/deploy now".to_owned()));
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    let sent = fake.prompts().remove(1);
    assert!(
        sent.contains("Message from another agent:\\n/deploy now"),
        "{sent}"
    );
    assert!(!sent.contains("\"text\":\"/"), "{sent}");

    // An ordinary message goes, asking for a plan in words.
    fake.send(cx, TurnMessage::Typed("tidy up".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 3 && fake.idle(ws));
    let sent = fake.prompts().remove(2);
    let asked = serde_json::to_string(&format!("{PLAN_PREFIX}tidy up")).unwrap();
    assert!(sent.contains(asked.trim_matches('"')), "{sent}");
}

#[gpui_kit::test]
fn a_new_session_without_the_plan_mode_gets_no_command(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("noplan");
    fake.deploy(cx);
    fake.assert_returned(cx, "offers no plan mode");
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_command_waits_for_the_session_to_confirm_plan_mode(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);

    // A new session that refuses the switch.
    fake.how("refuse");
    fake.deploy(cx);
    fake.assert_returned(cx, "did not switch to plan mode");
    assert!(fake.prompts().is_empty());

    // The running session never answers: Stop gives the command back.
    fake.how("silent");
    fake.deploy(cx);
    fake.wait_held(cx, 2);
    fake.act(cx, |ws, _, cx| ws.stop(cx));
    fake.assert_returned(cx, "Stopped before");

    // So does turning plan mode off. What was to follow the command waits.
    fake.deploy(cx);
    fake.wait_held(cx, 3);
    fake.act(cx, |ws, _, cx| {
        assert!(!ws.queue.is_paused(&fake.thread), "a pause ends when empty");
        ws.queue
            .push(fake.thread.clone(), "remove the old files".into());
        ws.set_interaction_mode(InteractionMode::Default, cx)
    });
    fake.assert_returned(cx, "turned off");
    fake.act(cx, |ws, _, _| {
        assert!(ws.queue.is_paused(&fake.thread) && ws.queue.has(&fake.thread));
        ws.queue.clear();
    });

    // And the session ending.
    fake.deploy(cx);
    fake.wait_held(cx, 4);
    fake.act(cx, |ws, _, _| {
        ws.live.get(&fake.key).unwrap().connection.shutdown()
    });
    fake.assert_returned(cx, "ended before");
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_restored_session_confirms_plan_mode_before_a_command(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.send(cx, TurnMessage::Typed("hello".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));

    fake.end_session(cx);
    fake.how("silent");
    fake.deploy(cx);
    fake.wait_held(cx, 2);
    assert_eq!(fake.requests("session/load").len(), 1);
    assert_eq!(fake.prompts().len(), 1);
    fake.act(cx, |ws, _, cx| ws.stop(cx));
    fake.assert_returned(cx, "Stopped before");

    fake.end_session(cx);
    fake.how("confirm");
    fake.deploy(cx);
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(fake.requests("session/load").len(), 2);
    assert_eq!(fake.requests("session/new").len(), 1);
    let sent = fake.prompts().remove(1);
    assert!(sent.contains("\"text\":\"/deploy now\""), "{sent}");
}

#[gpui_kit::test]
fn a_steered_message_goes_whatever_the_stopped_agent_still_says(cx: &mut gpui_kit::TestAppContext) {
    for session_started in [false, true] {
        let fake = Fake::new(cx);
        fake.how("mute");
        fake.deploy(cx);
        fake.wait(cx, |ws| {
            ws.live
                .get(&fake.key)
                .is_some_and(|live| live.held_for_plan)
        });
        fake.how("confirm");
        fake.act(cx, |ws, w, cx| {
            let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
            ws.agent_ix = ws.agents.iter().position(mine).unwrap();
            let id = ws.queue.push(fake.thread.clone(), "do this instead".into());
            ws.steer_queued(id, w, cx);
            // Its last words come before it is gone.
            let live = ws.live.get_mut(&fake.key).unwrap();
            assert!(live.stop_requested && live.held_for_plan);
            let generation = live.generation;
            if session_started {
                live.native = Some("s1".into());
                ws.drop_held_command(&fake.key, plan_hold::NOT_SWITCHED, cx);
            } else {
                let message = "too late".into();
                ws.on_agent_event(&fake.key, generation, AgentEvent::Error { message }, cx);
            }
            assert!(!ws.queue.is_paused(&fake.thread));
        });
        // The one that was shut down cannot take it, so a new agent does.
        fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
        assert!(fake.prompts()[0].contains("do this instead"));
        fake.act(cx, |ws, _, _| assert!(!ws.queue.has(&fake.thread)));
    }
}

#[gpui_kit::test]
fn nothing_is_sent_to_an_agent_left_looser_than_the_chat(cx: &mut gpui_kit::TestAppContext) {
    // No mode that fits, and a switch the agent refuses.
    for how in ["loose", "stuck"] {
        let fake = Fake::new(cx);
        fake.how(how);
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        let choice = fake.choice.clone();
        fake.act(cx, |ws, w, cx| {
            let text = TurnMessage::Typed("do it".into());
            assert!(ws.launch_turn(target, choice, text, Vec::new(), w, cx));
        });
        fake.wait(cx, |ws| {
            fake.idle(ws)
                && ws
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.starts_with("Not sent:"))
        });
        assert!(fake.prompts().is_empty(), "{how}");
    }
}

#[gpui_kit::test]
fn a_muse_reply_says_it_keeps_its_mode_until_it_ends(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("go".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, _, cx| {
        // The fake stands in for a running Muse session in Auto.
        let live = ws.live.get_mut(&fake.key).unwrap();
        live.provider = "muse".into();
        live.session_config = Some(SessionConfig {
            available_modes: ["supervised", "auto", "full-access"]
                .map(|id| perihelion_acp::ModeOption {
                    id: id.into(),
                    name: id.into(),
                    description: None,
                })
                .into(),
            current_mode_id: Some("auto".into()),
            ..Default::default()
        });
        ws.notice = None;
        ws.set_runtime_mode(RuntimeMode::ApprovalRequired, cx);
        let notice = ws.notice.clone().unwrap_or_default();
        assert!(notice.contains("keeps its mode until it ends"), "{notice}");
    });
}

/// A request already on its way when Stop was pressed gets no card, and the
/// next message is sent as usual.
#[gpui_kit::test]
fn a_request_that_arrives_after_stop_waits_for_nobody(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("go".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, _, cx| {
        ws.stop(cx);
        let live = &ws.live[&fake.key];
        assert!(live.stop_requested);
        let generation = live.generation;
        let late = AgentEvent::PermissionRequest {
            request_id: "late".into(),
            session_id: "s1".into(),
            tool_call_id: "t".into(),
            title: "bash".into(),
            options: Vec::new(),
        };
        ws.on_agent_event(&fake.key, generation, late, cx);
        assert!(ws.live[&fake.key].permission().is_none());
        assert!(ws.open.as_ref().unwrap().permission.is_none());
    });
    fake.how("confirm");
    fake.act(cx, |ws, _, cx| {
        let generation = ws.live[&fake.key].generation;
        let ended = AgentEvent::PromptFinished {
            session_id: "s1".into(),
            stop_reason: "cancelled".into(),
        };
        ws.on_agent_event(&fake.key, generation, ended, cx);
    });
    fake.send(cx, TurnMessage::Typed("again".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert!(!fake.workspace.read_with(cx, |ws, _| {
        ws.live
            .get(&fake.key)
            .is_some_and(|live| live.stop_requested)
    }));
    fake.end_session(cx);
}

#[test]
fn the_subagent_notice_says_what_else_does_not_run_and_how_to_end_a_wait() {
    let notice = plan_hold::SUBAGENTS_REFUSED;
    for part in [
        "mode `all`",
        "started as subagents",
        "/review",
        "press Stop",
    ] {
        assert!(notice.contains(part), "{part}: {notice}");
    }
}

/// Saves a task that the fake agent runs: in a new chat, or bound to the
/// fake's own.
fn fake_task(
    fake: &Fake,
    cx: &mut gpui_kit::TestAppContext,
    change: impl FnOnce(&mut perihelion_engine::ScheduledTask),
) -> String {
    let mut id = String::new();
    fake.act(cx, |ws, _, _| {
        let chat = ws.engine.store().get_thread(&fake.thread).unwrap().unwrap();
        let mut task = perihelion_engine::ScheduledTask {
            name: "Check".into(),
            prompt: "Check the build.".into(),
            project_id: Some(chat.project_id),
            agent: Some(perihelion_engine::TaskAgent {
                scope: fake.choice.provider_scope(),
                model: None,
            }),
            workspace: perihelion_engine::TaskWorkspace::Project,
            ..Default::default()
        };
        change(&mut task);
        id = ws
            .engine
            .save_scheduled_task(task, &perihelion_engine::local_now())
            .unwrap()
            .id;
    });
    id
}

fn bound_to(fake: &Fake) -> impl FnOnce(&mut perihelion_engine::ScheduledTask) + '_ {
    |task| {
        task.destination = perihelion_engine::TaskDestination::Continue;
        task.thread_id = Some(fake.thread.clone());
    }
}

/// "Run now", sent as the workspace sends it.
fn send_run(fake: &Fake, cx: &mut gpui_kit::TestAppContext, id: &str) {
    fake.act(cx, |ws, w, cx| {
        // The test opened the chat before the fake agent had worked in it.
        ws.thread_models.remove(&fake.thread);
        let due = ws
            .engine
            .run_scheduled_task_now(id, &perihelion_engine::local_now())
            .unwrap()
            .unwrap();
        ws.send_task_run(due, w, cx);
    });
}

fn last_run(ws: &Workspace, id: &str) -> Option<perihelion_engine::TaskRun> {
    ws.engine.scheduled_task(id).unwrap()?.runs.first().cloned()
}

#[gpui_kit::test]
fn a_scheduled_run_ends_as_its_own_turn_does(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    let id = fake_task(&fake, cx, |_| {});
    // Nothing to say: the new chat settles without an alert.
    fake.how("ok");
    send_run(&fake, cx, &id);
    fake.wait(cx, |ws| {
        last_run(ws, &id).is_some_and(|run| run.state == perihelion_engine::RunState::Succeeded)
    });
    cx.run_until_parked();
    fake.act(cx, |ws, _, _| {
        let run = last_run(ws, &id).unwrap();
        assert_eq!(run.turn, Some(1));
        let chat = run.thread_id.unwrap();
        assert_ne!(chat, fake.thread);
        assert!(!ws.unseen.contains(&chat));
        assert!(ws.settings.settle_marks[&chat.to_string()].settled);
    });
    // Something to say: it alerts like any turn.
    fake.how("say");
    send_run(&fake, cx, &id);
    fake.wait(cx, |ws| {
        last_run(ws, &id)
            .and_then(|run| run.thread_id)
            .is_some_and(|chat| ws.unseen.contains(&chat))
    });
}

#[gpui_kit::test]
fn a_run_in_a_chat_is_not_read_off_an_earlier_turn(cx: &mut gpui_kit::TestAppContext) {
    use perihelion_core::RunStatus;
    for earlier in [RunStatus::Completed, RunStatus::Failed] {
        let fake = Fake::new(cx);
        fake.act(cx, |ws, _, _| {
            let plan = ws
                .engine
                .begin_turn(&fake.thread, &fake.choice, "before", false)
                .unwrap();
            let store = ws.engine.store();
            store.finish_run(&plan.run.id, earlier, now_ms()).unwrap();
            store
                .modify_thread(&fake.thread, |t| {
                    t.status = perihelion_core::ThreadStatus::Idle
                })
                .unwrap();
        });
        // Once, at a time that passes while it waits to be run by hand.
        let id = fake_task(&fake, cx, |task| {
            bound_to(&fake)(task);
            task.schedule = perihelion_engine::Schedule::Once { at: now_ms() + 300 };
        });
        std::thread::sleep(Duration::from_millis(400));
        fake.how("hang");
        send_run(&fake, cx, &id);
        fake.wait(cx, |_| fake.prompts().len() == 1);
        fake.act(cx, |ws, _, _| {
            ws.engine
                .finish_scheduled_runs(&Default::default())
                .unwrap();
            let run = last_run(ws, &id).expect("the task is still there");
            assert_eq!(
                run.state,
                perihelion_engine::RunState::Running,
                "{earlier:?}"
            );
            assert_eq!(run.turn, Some(2), "{earlier:?}");
        });
    }
}

#[gpui_kit::test]
fn a_run_that_cannot_start_fails_and_leaves_the_chat_alone(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    let id = fake_task(&fake, cx, bound_to(&fake));
    // The chat is archived while the run is on its way.
    fake.act(cx, |ws, w, cx| {
        let due = ws
            .engine
            .run_scheduled_task_now(&id, &perihelion_engine::local_now())
            .unwrap()
            .unwrap();
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        let task = TurnMessage::Task(Box::new(due));
        assert!(ws.launch_turn(target, fake.choice.clone(), task, Vec::new(), w, cx));
        ws.engine
            .store()
            .modify_thread(&fake.thread, |t| {
                t.status = perihelion_core::ThreadStatus::Archived
            })
            .unwrap();
    });
    fake.wait(cx, |ws| {
        last_run(ws, &id).is_some_and(|run| run.state == perihelion_engine::RunState::Failed)
    });
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
        assert!(!ws.queue.has(&fake.thread));
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("didn't run"), "{notice}");
    });
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_scheduled_run_leaves_a_planned_resume(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("later");
    fake.act(cx, |ws, w, cx| {
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        let words = TurnMessage::Typed("work".into());
        assert!(ws.launch_turn(target, fake.choice.clone(), words, Vec::new(), w, cx));
    });
    fake.wait(cx, |ws| {
        ws.resumes.contains_key(&fake.thread) && fake.idle(ws)
    });
    let id = fake_task(&fake, cx, bound_to(&fake));
    fake.how("say");
    send_run(&fake, cx, &id);
    fake.wait(cx, |ws| {
        last_run(ws, &id).is_some_and(|run| run.state == perihelion_engine::RunState::Succeeded)
    });
    cx.run_until_parked();
    fake.act(cx, |ws, _, _| {
        assert!(ws.resumes.contains_key(&fake.thread));
    });
}

#[gpui_kit::test]
fn a_task_without_an_agent_takes_the_app_s_default(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    let id = fake_task(&fake, cx, |task| task.agent = None);
    fake.act(cx, |ws, _, _| {
        ws.settings.default_provider_id = Some(fake.choice.provider_scope());
        // The composer shows another agent, for whatever is on screen.
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.offline && a.available)
            .unwrap();
    });
    send_run(&fake, cx, &id);
    fake.wait(cx, |ws| {
        last_run(ws, &id).is_some_and(|run| run.turn.is_some())
    });
    fake.act(cx, |ws, _, _| {
        let chat = last_run(ws, &id).unwrap().thread_id.unwrap();
        let sessions = ws.engine.store().list_sessions(&chat).unwrap();
        assert_eq!(sessions[0].provider, fake.choice.provider);
    });
}

#[gpui_kit::test]
fn a_chat_no_agent_worked_in_takes_the_task_s_agent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    let id = fake_task(&fake, cx, bound_to(&fake));
    // What its composer happens to show is left in place.
    fake.act(cx, |ws, w, cx| {
        let due = ws
            .engine
            .run_scheduled_task_now(&id, &perihelion_engine::local_now())
            .unwrap()
            .unwrap();
        ws.send_task_run(due, w, cx);
    });
    fake.wait(cx, |ws| {
        last_run(ws, &id).is_some_and(|run| run.turn.is_some())
    });
}

#[gpui_kit::test]
fn a_run_waits_for_what_was_sent_while_its_chat_was_made_ready(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.send(cx, TurnMessage::Typed("hello".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let id = fake_task(&fake, cx, |task| {
        bound_to(&fake)(task);
        task.destination = perihelion_engine::TaskDestination::FreshSession;
    });
    fake.act(cx, |ws, w, cx| {
        ws.thread_models.remove(&fake.thread);
        let due = ws
            .engine
            .run_scheduled_task_now(&id, &perihelion_engine::local_now())
            .unwrap()
            .unwrap();
        ws.send_task_run(due, w, cx);
        // A message of the person's own, on its way.
        ws.preparing.insert(fake.thread.clone());
    });
    fake.wait(cx, |ws| {
        last_run(ws, &id).is_some_and(|run| run.state == perihelion_engine::RunState::Queued)
    });
    fake.act(cx, |ws, _, _| {
        assert!(ws.live.contains_key(&fake.key), "its agent was shut down");
    });
    // Sent once the chat is free, to a session that was told nothing.
    fake.act(cx, |ws, w, cx| {
        ws.preparing.remove(&fake.thread);
        let due = ws
            .engine
            .tick_scheduled_tasks(&perihelion_engine::local_now())
            .unwrap();
        ws.send_task_run(due.into_iter().next().unwrap(), w, cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    let sent = fake.prompts().remove(1);
    assert!(!sent.contains("hello"), "{sent}");
}

#[gpui_kit::test]
fn a_restarted_session_starts_the_agent_again_and_keeps_the_conversation(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::new(cx);
    fake.send(cx, TurnMessage::Typed("hello".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));

    fake.act(cx, |ws, _, cx| ws.restart_agent_session(cx));
    fake.workspace
        .read_with(cx, |ws, _| assert!(!ws.live.contains_key(&fake.key)));
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("again".into()));
    fake.wait(cx, |ws| {
        fake.prompts().len() == 2 && ws.live.contains_key(&fake.key)
    });
    assert_eq!(fake.requests("initialize").len(), 2);
    assert_eq!(fake.requests("session/load").len(), 1);

    // Not while a turn runs.
    fake.act(cx, |ws, _, cx| ws.restart_agent_session(cx));
    fake.workspace
        .read_with(cx, |ws, _| assert!(ws.live.contains_key(&fake.key)));
}

#[gpui_kit::test]
fn a_cleared_chat_s_next_message_starts_a_new_session(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.send(cx, TurnMessage::Typed("the word is heron".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));

    fake.act(cx, |ws, w, cx| {
        // The composer sends with its picked agent.
        let ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider);
        ws.agent_ix = ix.unwrap();
        ws.composer
            .update(cx, |state, cx| state.set_value("/clear", w, cx));
        ws.submit(w, cx);
        ws.composer
            .update(cx, |state, cx| state.set_value("what did I say?", w, cx));
        ws.submit(w, cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    // A new process and a new session: nothing is resumed and nothing handed over.
    assert_eq!(fake.requests("initialize").len(), 2);
    assert_eq!(fake.requests("session/new").len(), 2);
    assert_eq!(fake.requests("session/load").len(), 0);
    let sent = fake.prompts().remove(1);
    assert!(!sent.contains("heron"), "{sent}");
    fake.workspace.read_with(cx, |ws, _| {
        let open = ws.open.as_ref().unwrap();
        let dividers = open
            .items
            .iter()
            .filter(|item| perihelion_engine::is_new_session(item));
        assert_eq!(dividers.count(), 1);
        assert!(!ws.fresh_session_due(&open.thread.id));
    });
}

#[gpui_kit::test]
fn a_clear_during_a_turn_waits_in_the_queue(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("the word is heron".into()));
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1 && ws.live.contains_key(&fake.key)
    });

    fake.act(cx, |ws, w, cx| {
        for text in ["/clear", "start over", "and then"] {
            ws.composer
                .update(cx, |state, cx| state.set_value(text, w, cx));
            // Steer never joins the running turn with a fresh session.
            if text == "start over" {
                ws.steer(w, cx);
            } else {
                ws.submit(w, cx);
            }
        }
        let open = ws.open.as_ref().unwrap();
        assert!(open.running.is_some());
        let fresh: Vec<bool> = ws
            .queue
            .for_thread(&open.thread.id)
            .map(|item| item.fresh)
            .collect();
        // "and then" steers, ahead of the queue, on the session that is running.
        assert_eq!(fresh.iter().filter(|fresh| **fresh).count(), 1);
        let queued: Vec<(&str, bool)> = ws
            .queue
            .for_thread(&open.thread.id)
            .map(|item| (item.draft.text.as_str(), item.fresh))
            .collect();
        assert!(queued.contains(&("start over", true)), "{queued:?}");
    });
}

#[gpui_kit::test]
fn a_changed_github_account_starts_claude_again(cx: &mut gpui_kit::TestAppContext) {
    let mut fake = Fake::new(cx);
    fake.choice.provider = "claude-code".into();
    fake.key = live_key(&fake.thread, &fake.choice);
    let turn = |fake: &Fake, cx: &mut gpui_kit::TestAppContext, prompts: usize| {
        fake.send(cx, TurnMessage::Typed("hello".into()));
        fake.wait(cx, |ws| fake.prompts().len() == prompts && fake.idle(ws));
    };
    turn(&fake, cx, 1);
    turn(&fake, cx, 2);
    assert_eq!(fake.requests("initialize").len(), 1);
    // A host no repository of any other test is on: the choice is shared by the whole process.
    let choose = |fake: &Fake, cx: &mut gpui_kit::TestAppContext, login: Option<&str>| {
        fake.act(cx, |ws, _, _| {
            let host = "perihelion-test.ghe.com";
            let scope = perihelion_engine::LoginScope::Host;
            ws.engine.set_github_login(host, scope, login).unwrap();
        });
    };
    choose(&fake, cx, Some("work"));
    turn(&fake, cx, 3);
    assert_eq!(fake.requests("initialize").len(), 2);
    choose(&fake, cx, None);
}
