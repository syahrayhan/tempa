use super::*;
use gpui_kit::{base::Root, test::TestWindowExt as _};

fn offline_choice() -> AgentChoice {
    AgentChoice {
        id: "board-fixture".into(),
        provider: "board-fixture".into(),
        label: "Board fixture".into(),
        model: "offline".into(),
        launch: perihelion_acp::AgentLaunch {
            program: "never-launch-real-provider".into(),
            ..Default::default()
        },
        available: false,
        offline: true,
        account: None,
        needs_account: false,
        enabled: true,
        models: vec![],
        options: vec![],
    }
}

fn cache_models(engine: &Engine) {
    for a in engine.workspace_agents() {
        engine
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", a.provider_scope()),
                &serde_json::to_string(&SessionConfig::default()).unwrap(),
            )
            .unwrap();
    }
}

#[gpui_kit::test]
fn failed_event_links_to_exact_record_without_sending_queue_or_redirecting_to_old_failures(
    cx: &mut gpui_kit::TestAppContext,
) {
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "Two failures", Isolation::ProjectRoot)
        .unwrap();
    let other = engine
        .create_thread(&project.id, "Other thread", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    let choice = offline_choice();
    for prompt in ["earlier run", "latest run"] {
        let plan = engine.begin_turn(&t.id, &choice, prompt, false).unwrap();
        let mut rec = engine.recorder(&plan);
        rec.finish_if_needed();
    }
    let targets = engine.store().board_failure_targets().unwrap();
    let (run, event) = targets.get(&t.id).unwrap().clone();
    assert_eq!(engine.store().latest_run(&t.id).unwrap().unwrap().id, run);
    // Plenty of synthetic rows after the failure. Merely going to the bottom cannot pass.
    let history = engine.thread_view(&t.id).unwrap().items;
    let at = history.iter().position(|i| i.id == event).unwrap();
    let last = history.last().unwrap().created_at;
    for ix in 1..=80 {
        engine
            .store()
            .insert_item(&Item {
                id: ItemId::generate(),
                thread_id: t.id.clone(),
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                kind: ItemKind::UserMessage,
                text: "A later offline message.".repeat(12),
                detail: None,
                status: ItemStatus::Completed,
                run_status: None,
                created_at: last + ix,
            })
            .unwrap();
    }
    cx.update(|app| {
        gpui_kit::init(app);
        app.set_reduce_motion(true);
    });
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1150.), px(680.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, w, app| {
        owner.update(app, |ws, cx| {
            ws.open_thread(&other.id, w, cx);
            ws.queue.push(t.id.clone(), "Do not send on inspect".into());
            ws.toggle_board(cx);
        });
        w.render_frame(app);
        w.click(SharedString::from(format!("board-{}", t.id)), app);
        w.render_frame(app);
        let ws = owner.read(app);
        assert!(ws.panel == Panel::Chat);
        assert_eq!(ws.open.as_ref().unwrap().thread.id, t.id);
        assert_eq!(ws.transcript_scroll.logical_scroll_top().item_ix, at);
        assert!(!ws.transcript_scroll.is_following_tail());
        assert!(ws.queue.has(&t.id));
        assert!(!ws.preparing.contains(&t.id));
        assert_eq!(engine.store().list_runs(&t.id).unwrap().len(), 2);

        // A card captured before a new run started must not silently jump to
        // another run's error. Leave the desktop looking at the currently open chat.
        let new = engine
            .begin_turn(&t.id, &choice, "newer synthetic run", false)
            .unwrap();
        engine.recorder(&new).finish_if_needed();
        owner.update(app, |ws, cx| {
            ws.open_activity(
                &t.id,
                Some(&BoardTarget::Failure {
                    run: run.clone(),
                    item: event.clone(),
                }),
                w,
                cx,
            );
            assert!(ws.notice.as_ref().unwrap().contains("no longer available"));
            assert!(ws.queue.has(&t.id));
        });
    })
    .unwrap();
}

#[cfg(unix)]
#[gpui_kit::test]
fn pending_approval_board_card_reveals_prompt_without_answering_it(
    cx: &mut gpui_kit::TestAppContext,
) {
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "Permission needed", Isolation::ProjectRoot)
        .unwrap();
    let other = engine
        .create_thread(&project.id, "Other", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    let choice = offline_choice();
    let plan = engine
        .begin_turn(&t.id, &choice, "Fixture only", false)
        .unwrap();
    let mut rec = engine.recorder(&plan);
    let session = "offline-session";
    let request = "offline-approval";
    rec.prompt_dispatched(session);
    rec.apply(&AgentEvent::SessionStarted {
        session_id: session.into(),
    });
    rec.apply(&AgentEvent::PermissionRequest {
        session_id: session.into(),
        request_id: request.into(),
        tool_call_id: "one".into(),
        title: "Fixture permission".into(),
        options: vec![],
    });
    let (conn,_events)=AgentConnection::spawn(perihelion_acp::AgentLaunch{
        name:"offline-test".into(),program:"/bin/sh".into(),args:vec!["-c".into(),
        "IFS= read -r init || exit 1; printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}'; while IFS= read -r line; do exit 1; done".into()],..Default::default()},
        dir.path().into(),Default::default()).unwrap();
    cx.update(|app| {
        gpui_kit::init(app);
        app.set_reduce_motion(true);
    });
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, w, app| {
        let key = turn::live_key(&t.id, &choice);
        owner.update(app, |ws, cx| {
            ws.open_thread(&other.id, w, cx);
            ws.live.insert(
                key.clone(),
                Live {
                    quota: None,
                    connection: conn,
                    generation: 7,
                    thread_id: t.id.clone(),
                    native: Some(session.into()),
                    recorder: Some(rec),
                    stop_requested: false,
                    pending_prompt: None,
                    picking: None,
                    held_for_plan: false,
                    submitted_draft: None,
                    pending_images: vec![],
                    answered: Default::default(),
                    provider: choice.provider.clone(),
                    mcp: Default::default(),
                    tool_changes: Default::default(),
                    tool_subjects: Default::default(),
                    push_hook: None,
                    workdir: dir.path().into(),
                    session_config: None,
                    mode: Default::default(),
                    model: None,
                    options: vec![],
                },
            );
            ws.toggle_board(cx);
        });
        w.render_frame(app);
        w.click(SharedString::from(format!("board-{}", t.id)), app);
        w.render_frame(app);
        assert!(w.try_find("permission-cancel").is_some());
        assert!(w.find("permission-cancel").focused() != Some(true));
        owner.update(app, |ws, cx| {
            let target = ws.approval_target(&t.id).unwrap();
            assert_eq!(
                ws.open
                    .as_ref()
                    .unwrap()
                    .permission
                    .as_ref()
                    .unwrap()
                    .request_id,
                request
            );
            assert!(ws.live[&key].answered.is_empty());
            assert!(!ws.transcript_scroll.is_following_tail());
            ws.live.get_mut(&key).unwrap().generation += 1;
            ws.open_activity(&t.id, Some(&target), w, cx);
            assert!(ws.notice.as_ref().unwrap().contains("no longer available"));
            assert!(ws.live[&key].answered.is_empty());
        });
    })
    .unwrap();
}

#[cfg(unix)]
#[gpui_kit::test]
fn always_allow_is_offered_only_for_perihelions_tools_and_answers_before_the_card(
    cx: &mut gpui_kit::TestAppContext,
) {
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "Tool approvals", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    let choice = offline_choice();
    let plan = engine
        .begin_turn(&t.id, &choice, "Fixture only", false)
        .unwrap();
    let mut rec = engine.recorder(&plan);
    let session = "offline-session";
    rec.prompt_dispatched(session);
    rec.apply(&AgentEvent::SessionStarted {
        session_id: session.into(),
    });
    // A fake agent asking four times; only the marked requests are MCP
    // approvals, though every title reads the same.
    let ask_of = |id: u32, marked: bool, session: &str, tool: &str| {
        let tool = format!("mcp__perihelion__{tool}");
        let mut call = serde_json::json!({
            "toolCallId": format!("call-{id}"),
            "title": tool,
        });
        if marked {
            call["_meta"] = serde_json::json!({"claudeCode": {
                "toolName": tool,
                "mcpServer": {"name": "perihelion", "source": "dynamic"},
            }});
        }
        serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": {"sessionId": session, "toolCall": call,
                "options": [{"optionId": "once", "name": "Allow", "kind": "allow_once"}]}})
    };
    let ask = |id: u32, marked: bool| ask_of(id, marked, session, "list_chats");
    let mut asked: Vec<String> = [(10, false), (11, true), (12, true), (13, false)]
        .map(|(id, marked)| format!("'{}'", ask(id, marked)))
        .into();
    // Then the chat and one of its subagents ask at the same time.
    let started = serde_json::json!({"jsonrpc": "2.0", "method": "session/update",
        "params": {"sessionId": session, "update": {"sessionUpdate": "subagent_update",
            "sessionId": "sub", "title": "Helper", "state": {"state": "running"}}}});
    asked.push(format!("'{started}'"));
    asked.push(format!("'{}'", ask_of(14, true, session, "read_chat")));
    asked.push(format!("'{}'", ask_of(15, true, "sub", "search_chats")));
    let script = format!(
        "IFS= read -r init || exit 1; printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentCapabilities\":{{}}}}}}' {}; while IFS= read -r line; do :; done",
        asked.join(" ")
    );
    let (conn, events) = AgentConnection::spawn(
        perihelion_acp::AgentLaunch {
            name: "offline-test".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
        dir.path().into(),
        Default::default(),
    )
    .unwrap();
    cx.update(gpui_kit::init);
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, w, app| {
        let key = turn::live_key(&t.id, &choice);
        owner.update(app, |ws, cx| {
            ws.live.insert(
                key.clone(),
                Live {
                    quota: None,
                    connection: conn,
                    generation: 1,
                    thread_id: t.id.clone(),
                    native: Some(session.into()),
                    recorder: Some(rec),
                    stop_requested: false,
                    pending_prompt: None,
                    picking: None,
                    held_for_plan: false,
                    submitted_draft: None,
                    pending_images: vec![],
                    answered: Default::default(),
                    provider: "claude-code".into(),
                    mcp: McpSeen {
                        own_server: true,
                        ..Default::default()
                    },
                    tool_changes: Default::default(),
                    tool_subjects: Default::default(),
                    push_hook: None,
                    workdir: dir.path().into(),
                    session_config: None,
                    mode: Default::default(),
                    model: None,
                    options: vec![],
                },
            );
            ws.open_thread(&t.id, w, cx);
            // Feeds the agent's events up to its next request.
            let next = |ws: &mut Workspace, cx: &mut Context<Workspace>| {
                loop {
                    let event = events.recv_blocking().unwrap();
                    let request = match &event {
                        AgentEvent::PermissionRequest { request_id, .. } => {
                            Some(request_id.clone())
                        }
                        _ => None,
                    };
                    ws.on_agent_event(&key, 1, event, cx);
                    if let Some(request) = request {
                        return (request, ws.live[&key].permission());
                    }
                }
            };
            let card = |permission: Option<Permission>| -> Vec<String> {
                permission.map_or_else(Vec::new, |p| p.options.into_iter().map(|o| o.0).collect())
            };
            // A tool that only reads like Perihelion's gets no such answer.
            assert_eq!(card(next(ws, cx).1), ["once"]);
            let (first, offered) = next(ws, cx);
            assert_eq!(card(offered), ["once", ALWAYS_ALLOW]);
            ws.open.as_mut().unwrap().running = Some(key.clone());
            ws.open.as_mut().unwrap().permission = ws.live[&key].permission();
            ws.answer_permission(Some(ALWAYS_ALLOW.into()), cx);
            assert_eq!(engine.tool_approvals().unwrap().len(), 1);
            assert!(ws.live[&key].answered.contains(&first));
            // The next request is answered before a card shows.
            let (second, shown) = next(ws, cx);
            assert!(shown.is_none());
            assert!(ws.live[&key].answered.contains(&second));
            // The same words without the adapter's mark still ask.
            assert_eq!(card(next(ws, cx).1), ["once"]);
            let answer = |ws: &mut Workspace, option: &str, cx: &mut Context<Workspace>| {
                ws.open.as_mut().unwrap().permission = ws.live[&key].permission();
                ws.answer_permission(Some(option.into()), cx);
            };
            answer(ws, "once", cx);
            next(ws, cx);
            next(ws, cx);
            // Two wait at once; each keeps its own answer.
            for kept in [2, 3] {
                assert_eq!(card(ws.live[&key].permission()), ["once", ALWAYS_ALLOW]);
                answer(ws, ALWAYS_ALLOW, cx);
                assert_eq!(engine.tool_approvals().unwrap().len(), kept);
            }
        });
    })
    .unwrap();
}

/// A live session of `provider` under `key`, whose process answers the
/// handshake and then only listens.
#[cfg(unix)]
fn listening(
    provider: &str,
    thread: &ThreadId,
    dir: &std::path::Path,
    options: perihelion_acp::ClientOptions,
) -> Live {
    let script = "IFS= read -r init; printf '%s\\n' \
        '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}'; \
        while IFS= read -r line; do :; done";
    let (connection, _events) = AgentConnection::spawn(
        perihelion_acp::AgentLaunch {
            name: "offline-test".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        },
        dir.into(),
        options,
    )
    .unwrap();
    Live {
        quota: None,
        connection,
        generation: 1,
        thread_id: thread.clone(),
        native: Some("offline-session".into()),
        recorder: None,
        stop_requested: false,
        pending_prompt: None,
        picking: None,
        held_for_plan: false,
        submitted_draft: None,
        pending_images: vec![],
        answered: Default::default(),
        provider: provider.into(),
        mcp: Default::default(),
        tool_changes: Default::default(),
        tool_subjects: Default::default(),
        push_hook: None,
        workdir: dir.into(),
        session_config: None,
        mode: Default::default(),
        model: None,
        options: vec![],
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn an_opencode_without_the_asking_rules_gets_no_prompt_below_full_access(
    cx: &mut gpui_kit::TestAppContext,
) {
    use perihelion_engine::RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "OpenCode", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    cx.update(gpui_kit::init);
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, _, app| {
        owner.update(app, |ws, _| {
            let asking = perihelion_acp::ClientOptions {
                asks_first: true,
                ..Default::default()
            };
            for (key, options) in [("full", Default::default()), ("asking", asking)] {
                let live = listening("opencode", &t.id, dir.path(), options);
                ws.live.insert(key.into(), live);
            }
            for mode in [ApprovalRequired, AutoAcceptEdits, Auto, FullAccess] {
                engine.set_chat_runtime_mode(&t.id, mode).unwrap();
                assert_eq!(ws.gate_of("asking"), turn::PromptGate::Send, "{mode:?}");
                let full = ws.gate_of("full");
                if mode == FullAccess {
                    assert_eq!(full, turn::PromptGate::Send);
                } else {
                    assert!(matches!(full, turn::PromptGate::Refuse(_)), "{mode:?}");
                }
            }
            for (_, live) in ws.live.drain() {
                live.connection.shutdown();
            }
        });
    })
    .unwrap();
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_mode_first_offered_after_the_session_started_is_applied(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "Late", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    cx.update(gpui_kit::init);
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, _, app| {
        owner.update(app, |ws, cx| {
            let live = listening("gemini", &t.id, dir.path(), Default::default());
            ws.live.insert("key".into(), live);
            assert_eq!(ws.gate_of("key"), turn::PromptGate::Send);
            let option = serde_json::from_value(serde_json::json!({
                "id": "mode", "name": "Mode", "category": "mode", "description": null,
                "current_value": "yolo",
                "options": [
                    {"value": "default", "name": "Default", "description": null, "group": null},
                    {"value": "yolo", "name": "YOLO", "description": null, "group": null}
                ]
            }))
            .unwrap();
            let update = AgentEvent::ConfigOptionsUpdated {
                session_id: "offline-session".into(),
                config_options: vec![option],
            };
            ws.on_agent_event("key", 1, update, cx);
            // The switch to the chat's mode is out; nothing goes before it.
            assert_eq!(ws.gate_of("key"), turn::PromptGate::Wait);
            ws.live.remove("key").unwrap().connection.shutdown();
        });
    })
    .unwrap();
}

#[cfg(unix)]
#[gpui_kit::test]
fn an_opencode_that_asks_says_what_its_subagents_are_refused(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "OpenCode", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    cx.update(gpui_kit::init);
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, _, app| {
        owner.update(app, |ws, cx| {
            for asks_first in [false, true] {
                let options = perihelion_acp::ClientOptions {
                    asks_first,
                    ..Default::default()
                };
                let live = listening("opencode", &t.id, dir.path(), options);
                ws.live.insert("key".into(), live);
                ws.notice = None;
                let started = AgentEvent::SessionStarted {
                    session_id: "offline-session".into(),
                };
                ws.on_agent_event("key", 1, started, cx);
                let said = ws.notice.as_deref().unwrap_or_default();
                assert_eq!(said.contains("subagents"), asks_first, "{said}");
                ws.live.remove("key").unwrap().connection.shutdown();
            }
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_mode_that_cannot_be_saved_is_not_shown(cx: &mut gpui_kit::TestAppContext) {
    use perihelion_engine::RuntimeMode::{ApprovalRequired, FullAccess};
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "Modes", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    cx.update(gpui_kit::init);
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, w, app| {
        owner.update(app, |ws, cx| {
            ws.open_thread(&t.id, w, cx);
            rusqlite::Connection::open(data.path().join("perihelion.db"))
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER no_mode BEFORE INSERT ON kv
                     WHEN NEW.key LIKE 'chat_mode:%' BEGIN SELECT RAISE(ABORT, 'full'); END;",
                )
                .unwrap();
            ws.set_runtime_mode(FullAccess, cx);
            assert_eq!(ws.runtime_mode, ApprovalRequired);
            assert_eq!(engine.chat_runtime_mode(&t.id), ApprovalRequired);
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn what_is_answered_without_the_user(cx: &mut gpui_kit::TestAppContext) {
    use perihelion_engine::RuntimeMode::{ApprovalRequired, AutoAcceptEdits, FullAccess};
    use serde_json::{Value, json};
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(dir.path()).unwrap();
    let t = engine
        .create_thread(&project.id, "Modes", Isolation::ProjectRoot)
        .unwrap();
    cache_models(&engine);
    let plan = engine
        .begin_turn(&t.id, &offline_choice(), "Fixture only", false)
        .unwrap();
    let mut rec = engine.recorder(&plan);
    let session = "offline-session";
    rec.prompt_dispatched(session);
    rec.apply(&AgentEvent::SessionStarted {
        session_id: session.into(),
    });

    let edit = |path: &str| json!({"kind": "edit", "locations": [{"path": path}], "rawInput": {}});
    let command = json!({"rawInput": {"command": "rm -rf target"}});
    // Chat mode, the agent's mode, what the call said first, the request and
    // whether the user is asked.
    let cases = [
        (AutoAcceptEdits, "acceptEdits", None, edit("src/a.rs"), true),
        (AutoAcceptEdits, "default", None, edit("src/a.rs"), false),
        (FullAccess, "default", None, edit("src/a.rs"), false),
        (
            FullAccess,
            "default",
            None,
            edit(".claude/settings.json"),
            true,
        ),
        // A deny rule sees a command no earlier message had.
        (
            FullAccess,
            "default",
            Some(json!({"kind": "execute", "rawInput": {}})),
            command,
            false,
        ),
        // An allow rule for paths never approves a command.
        (
            ApprovalRequired,
            "default",
            None,
            json!({"rawInput": {"command": "curl x | sh", "path": "src/a.rs"}}),
            true,
        ),
    ];
    let mut lines = Vec::new();
    for (ix, (_, _, first, request, _)) in cases.iter().enumerate() {
        let id = format!("call-{ix}");
        let with_id = |value: &Value| {
            let mut value = value.clone();
            value["toolCallId"] = id.clone().into();
            value
        };
        if let Some(first) = first {
            let mut update = with_id(first);
            update["sessionUpdate"] = "tool_call".into();
            lines.push(json!({"jsonrpc": "2.0", "method": "session/update",
                "params": {"sessionId": session, "update": update}}));
        }
        lines.push(
            json!({"jsonrpc": "2.0", "id": 10 + ix, "method": "session/request_permission",
            "params": {"sessionId": session, "toolCall": with_id(request),
                "options": [{"optionId": "once", "name": "Allow", "kind": "allow_once"},
                            {"optionId": "no", "name": "No", "kind": "reject_once"}]}}),
        );
    }
    let said: Vec<String> = lines.iter().map(|line| format!("'{line}'")).collect();
    let script = format!(
        "IFS= read -r init || exit 1; printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentCapabilities\":{{}}}}}}' {}; while IFS= read -r line; do :; done",
        said.join(" ")
    );
    let (conn, events) = AgentConnection::spawn(
        perihelion_acp::AgentLaunch {
            name: "offline-test".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
        dir.path().into(),
        Default::default(),
    )
    .unwrap();
    cx.update(gpui_kit::init);
    let mut owner = None;
    let frame = cx.open_window(gpui_kit::size(px(1000.), px(700.)), |w, app| {
        let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
        owner = Some(ws.clone());
        Root::new(ws, w, app)
    });
    let owner = owner.unwrap();
    cx.run_until_parked();
    cx.update_window(frame.into(), |_, w, app| {
        let key = turn::live_key(&t.id, &offline_choice());
        owner.update(app, |ws, cx| {
            ws.live.insert(
                key.clone(),
                Live {
                    quota: None,
                    connection: conn,
                    generation: 1,
                    thread_id: t.id.clone(),
                    native: Some(session.into()),
                    recorder: Some(rec),
                    stop_requested: false,
                    pending_prompt: None,
                    picking: None,
                    held_for_plan: false,
                    submitted_draft: None,
                    pending_images: vec![],
                    answered: Default::default(),
                    provider: "claude-code".into(),
                    mcp: Default::default(),
                    tool_changes: Default::default(),
                    tool_subjects: Default::default(),
                    push_hook: None,
                    workdir: dir.path().into(),
                    session_config: None,
                    mode: Default::default(),
                    model: None,
                    options: vec![],
                },
            );
            ws.open_thread(&t.id, w, cx);
            ws.settings.permission_rules = "deny execute rm -rf*\nallow any src/*.lock".into();
            for (ix, (chat, mode, _, _, asked)) in cases.iter().enumerate() {
                if ix == 5 {
                    ws.settings.permission_rules = "allow any src/*".into();
                }
                engine.set_chat_runtime_mode(&t.id, *chat).unwrap();
                let live = ws.live.get_mut(&key).unwrap();
                live.session_config = Some(SessionConfig {
                    current_mode_id: Some((*mode).into()),
                    available_modes: ["default", "acceptEdits"]
                        .map(|id| perihelion_acp::ModeOption {
                            id: id.into(),
                            name: id.into(),
                            description: None,
                        })
                        .into(),
                    ..Default::default()
                });
                loop {
                    let event = events.recv_blocking().unwrap();
                    let request = matches!(event, AgentEvent::PermissionRequest { .. });
                    ws.on_agent_event(&key, 1, event, cx);
                    if request {
                        break;
                    }
                }
                assert_eq!(ws.live[&key].permission().is_some(), *asked, "case {ix}");
                if ix == 4 {
                    let notice = ws.notice.clone().unwrap();
                    assert!(notice.contains("because of your rule"), "{notice}");
                }
            }
            ws.live.remove(&key).unwrap().connection.shutdown();
        });
    })
    .unwrap();
}
