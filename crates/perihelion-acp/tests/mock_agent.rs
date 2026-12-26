//! End-to-end tests: the client against the scripted `perihelion-mock-agent`.

mod common;

use common::{Harness, message_text, stop_reason};
use perihelion_acp::{
    AcpError, AgentConnection, AgentEvent, Answer, Answers, ClientOptions, Elicitation, Form,
    McpServerSpec, PermissionDecision, PermissionKind, PromptBlock, SessionRestore, SubagentState,
    ToolKind, ToolStatus, mock_launch,
};

fn is_permission_request(e: &AgentEvent) -> bool {
    matches!(e, AgentEvent::PermissionRequest { .. })
}

fn permission_id(event: &AgentEvent) -> String {
    match event {
        AgentEvent::PermissionRequest { request_id, .. } => request_id.clone(),
        other => panic!("expected PermissionRequest, got {other:?}"),
    }
}

#[test]
fn initialize_handshake_is_the_first_event() {
    let mut h = Harness::start();
    match h.next_event() {
        AgentEvent::Initialized {
            agent_name,
            agent_version,
            protocol_version,
            can_load_session,
            can_resume_session,
        } => {
            assert_eq!(agent_name, "perihelion-mock-agent");
            assert_eq!(agent_version, env!("CARGO_PKG_VERSION"));
            assert_eq!(protocol_version, 1);
            assert!(!can_load_session);
            assert!(!can_resume_session);
        }
        other => panic!("expected Initialized, got {other:?}"),
    }
}

#[test]
fn load_session_is_rejected_when_the_agent_cannot() {
    let h = Harness::start();
    let err = h.conn.load_session("abc", h.cwd.clone()).unwrap_err();
    assert!(matches!(err, AcpError::LoadSessionUnsupported), "{err:?}");
}

#[test]
fn resume_session_is_rejected_when_the_agent_cannot() {
    let h = Harness::start();
    let err = h
        .conn
        .resume_session("abc", h.cwd.clone(), &[])
        .unwrap_err();
    assert!(matches!(err, AcpError::ResumeSessionUnsupported), "{err:?}");
    let err = h
        .conn
        .restore_session("abc", h.cwd.clone(), &[], RESTORE_TIMEOUT)
        .unwrap_err();
    assert!(matches!(err, AcpError::SessionRestore(_)), "{err:?}");
}

#[test]
fn list_sessions_is_rejected_when_the_agent_cannot() {
    let h = Harness::start();
    assert!(!h.conn.can_list_sessions());
    let err = h.conn.list_sessions(None, RESTORE_TIMEOUT).unwrap_err();
    assert!(matches!(err, AcpError::ListSessionsUnsupported), "{err:?}");
}

#[test]
fn list_sessions_follows_pages_and_filters_by_cwd() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_RESTORE", "load")],
        ClientOptions::default(),
    );
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    assert!(h.conn.can_list_sessions());
    let live = h.new_session();

    let all = h.conn.list_sessions(None, RESTORE_TIMEOUT).unwrap();
    let ids: Vec<_> = all.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(
        ids,
        ["mock-session-past-1", "mock-session-past-2", live.as_str()]
    );
    assert_eq!(all[0].title.as_deref(), Some("Fix the login bug"));
    assert_eq!(all[0].updated_at.as_deref(), Some("2026-12-01T10:00:00Z"));
    assert_eq!(all[1].title, None);

    let elsewhere = tempfile::tempdir().unwrap();
    let filtered = h
        .conn
        .list_sessions(Some(elsewhere.path().to_path_buf()), RESTORE_TIMEOUT)
        .unwrap();
    let ids: Vec<_> = filtered.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, ["mock-session-past-1", "mock-session-past-2"]);
    assert_eq!(
        filtered[0].cwd.as_deref(),
        Some(elsewhere.path().canonicalize().unwrap().as_path())
    );
}

const RESTORE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn mcp_server() -> McpServerSpec {
    McpServerSpec {
        name: "docs".to_owned(),
        command: "/usr/bin/true".to_owned(),
        args: Vec::new(),
        env: Vec::new(),
        ..McpServerSpec::default()
    }
}

/// Events queued after a successful blocking restore, up to `SessionStarted`.
fn restored_events(h: &mut Harness) -> Vec<AgentEvent> {
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    h.collect_until(|e| matches!(e, AgentEvent::SessionStarted { .. }))
}

#[test]
fn restore_prefers_resume_and_hands_over_mcp_servers() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_RESTORE", "both")],
        ClientOptions::default(),
    );
    assert!(h.conn.can_resume_session() && h.conn.can_load_session());
    let how = h
        .conn
        .restore_session(
            "mock-session-7",
            h.cwd.clone(),
            &[mcp_server()],
            RESTORE_TIMEOUT,
        )
        .expect("restore");
    assert_eq!(how, SessionRestore::Resumed);
    let events = restored_events(&mut h);
    assert!(
        matches!(&events[0], AgentEvent::SessionConfig { session_id, .. } if session_id == "mock-session-7"),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(AgentEvent::SessionStarted { session_id }) if session_id == "mock-session-7")
    );
    let turn = h.run_prompt("mock-session-7", "hello again");
    assert!(
        message_text(&turn).starts_with("[restored via session/resume, 1 MCP servers] "),
        "{}",
        message_text(&turn)
    );
}

#[test]
fn load_drops_the_replayed_history_but_keeps_other_updates() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_RESTORE", "load")],
        ClientOptions::default(),
    );
    let how = h
        .conn
        .restore_session(
            "mock-session-3",
            h.cwd.clone(),
            &[mcp_server()],
            RESTORE_TIMEOUT,
        )
        .expect("restore");
    assert_eq!(how, SessionRestore::Loaded);
    let events = restored_events(&mut h);
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::MessageChunk { .. } | AgentEvent::ThoughtChunk { .. }
        )),
        "replayed history leaked: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ModeUpdated { .. })),
        "the mode update should pass: {events:?}"
    );
    // The session is live again, and new turns stream as usual.
    let turn = h.run_prompt("mock-session-3", "and now?");
    assert!(
        message_text(&turn).starts_with("[restored via session/load, 1 MCP servers] "),
        "{}",
        message_text(&turn)
    );
}

#[test]
fn restore_falls_back_to_load_when_resume_is_refused() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_RESTORE", "both")],
        ClientOptions::default(),
    );
    let how = h
        .conn
        .restore_session("mock-session-noresume", h.cwd.clone(), &[], RESTORE_TIMEOUT)
        .expect("restore");
    assert_eq!(how, SessionRestore::Loaded);
    let events = restored_events(&mut h);
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "a refused resume is not an error event: {events:?}"
    );
}

#[test]
fn failed_restore_leaves_the_connection_usable() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_RESTORE", "both")],
        ClientOptions::default(),
    );
    let err = h
        .conn
        .restore_session("gone", h.cwd.clone(), &[], RESTORE_TIMEOUT)
        .unwrap_err();
    match err {
        AcpError::SessionRestore(message) => {
            assert!(message.contains("session/resume failed"), "{message}");
            assert!(message.contains("session/load failed"), "{message}");
        }
        other => panic!("expected SessionRestore, got {other:?}"),
    }
    let session = h.new_session_after_init();
    let turn = h.run_prompt(&session, "fresh start");
    assert_eq!(stop_reason(&turn), "end_turn");
}

#[test]
fn prompt_streams_in_order_and_ends_with_end_turn() {
    let mut h = Harness::start();
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    let session = h.new_session();
    let events = h.run_prompt(&session, "hello there");

    let pos =
        |pred: &dyn Fn(&AgentEvent) -> bool| events.iter().position(pred).expect("event present");
    let thought = pos(&|e| matches!(e, AgentEvent::ThoughtChunk { .. }));
    let first_chunk = pos(&|e| matches!(e, AgentEvent::MessageChunk { .. }));
    let tool_call = pos(&|e| matches!(e, AgentEvent::ToolCall { .. }));
    let tool_done = pos(&|e| {
        matches!(
            e,
            AgentEvent::ToolCallUpdate {
                status: Some(ToolStatus::Completed),
                ..
            }
        )
    });
    assert!(thought < first_chunk && first_chunk < tool_call && tool_call < tool_done);

    let chunks = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::MessageChunk { .. }))
        .count();
    assert!(chunks >= 3, "expected several chunks, got {chunks}");
    let text = message_text(&events);
    assert!(
        text.starts_with("Hello! I am the Perihelion mock agent."),
        "{text}"
    );
    assert!(text.contains("hello there"), "{text}");

    match &events[tool_call] {
        AgentEvent::ToolCall {
            session_id,
            tool_call_id,
            kind,
            status,
            raw_input,
            ..
        } => {
            assert_eq!(session_id, &session);
            assert_eq!(tool_call_id, "call_1");
            assert_eq!(*kind, ToolKind::Execute);
            assert_eq!(*status, ToolStatus::Pending);
            assert_eq!(raw_input["command"], "echo hello");
        }
        other => panic!("{other:?}"),
    }
    match &events[tool_done] {
        AgentEvent::ToolCallUpdate { content_text, .. } => {
            assert_eq!(content_text.as_deref(), Some("hello"))
        }
        other => panic!("{other:?}"),
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Plan { entries, .. } if entries.len() == 3))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Usage {
            context_window: 200_000,
            ..
        }
    )));
    assert_eq!(stop_reason(&events), "end_turn");
}

#[test]
fn permission_allowed_writes_the_file_inside_the_workspace() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "please edit something").unwrap();

    let before = h.collect_until(is_permission_request);
    let request = before.last().unwrap();
    match request {
        AgentEvent::PermissionRequest {
            session_id,
            tool_call_id,
            title,
            options,
            ..
        } => {
            assert_eq!(session_id, &session);
            assert_eq!(tool_call_id, "call_edit");
            assert_eq!(title, "Edit PERIHELION_MOCK.md");
            let kinds: Vec<_> = options.iter().map(|o| (o.id.as_str(), o.kind)).collect();
            assert_eq!(
                kinds,
                [
                    ("allow", PermissionKind::AllowOnce),
                    ("reject", PermissionKind::RejectOnce)
                ]
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(
        !h.cwd.join("PERIHELION_MOCK.md").exists(),
        "nothing is written before approval"
    );

    h.conn
        .respond_permission(
            &permission_id(request),
            PermissionDecision::Selected("allow".into()),
        )
        .unwrap();
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));

    let expected = h.cwd.canonicalize().unwrap().join("PERIHELION_MOCK.md");
    // The client did not write it: the agent did, after it was allowed.
    assert!(
        message_text(&after).contains("wrote the file myself"),
        "{after:#?}"
    );
    assert!(
        std::fs::read_to_string(&expected)
            .unwrap()
            .starts_with("# Perihelion mock agent")
    );
    let diff = after
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolCallUpdate {
                diff: Some(d),
                status: Some(ToolStatus::Completed),
                ..
            } => Some(d),
            _ => None,
        })
        .expect("completed update with a diff");
    assert!(diff.path.ends_with("PERIHELION_MOCK.md"));
    assert_eq!(diff.old_text, None);
    assert!(diff.new_text.starts_with("# Perihelion mock agent"));
    assert_eq!(stop_reason(&after), "end_turn");

    // An answered request cannot be answered twice.
    let again = h
        .conn
        .respond_permission(&permission_id(request), PermissionDecision::Cancelled);
    assert!(matches!(again, Err(AcpError::UnknownPermissionRequest(_))));
}

#[test]
fn permission_cancelled_writes_nothing() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "edit it").unwrap();
    let before = h.collect_until(is_permission_request);
    h.conn
        .respond_permission(
            &permission_id(before.last().unwrap()),
            PermissionDecision::Cancelled,
        )
        .unwrap();
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));

    assert_eq!(stop_reason(&after), "cancelled");
    assert!(!h.cwd.join("PERIHELION_MOCK.md").exists());
}

#[test]
fn permission_rejected_writes_nothing_and_ends_the_turn_normally() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "edit it").unwrap();
    let before = h.collect_until(is_permission_request);
    h.conn
        .respond_permission(
            &permission_id(before.last().unwrap()),
            PermissionDecision::Selected("reject".into()),
        )
        .unwrap();
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));

    assert_eq!(stop_reason(&after), "end_turn");
    assert!(message_text(&after).contains("untouched"));
    assert!(!h.cwd.join("PERIHELION_MOCK.md").exists());
}

/// An agent may offer its permission modes only as a config option.
#[cfg(unix)]
#[test]
fn modes_offered_as_a_config_option_are_read_and_switched_there() {
    let option = |current: &str| {
        serde_json::json!([{"id": "approval", "category": "mode", "type": "select",
            "name": "Mode", "currentValue": current,
            "options": [{"value": "yolo", "name": "YOLO"}, {"value": "ask", "name": "Ask"}]}])
    };
    let answer = |id: u32, result: serde_json::Value| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
    let script = format!(
        "read -r a; echo '{}'; read -r a; echo '{}'; read -r a; \
         case $a in *set_config_option*'\"approval\"'*) echo '{}';; esac; cat >/dev/null",
        answer(1, serde_json::json!({"protocolVersion": 1})),
        answer(
            2,
            serde_json::json!({"sessionId": "s", "configOptions": option("yolo")})
        ),
        answer(3, serde_json::json!({"configOptions": option("ask")})),
    );
    let dir = tempfile::tempdir().unwrap();
    let (conn, events) = AgentConnection::spawn(
        perihelion_acp::AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
        dir.path().into(),
        ClientOptions::default(),
    )
    .unwrap();
    let next = |wanted: fn(&AgentEvent) -> bool| loop {
        let event = events.recv_blocking().unwrap();
        if wanted(&event) {
            break event;
        }
    };
    conn.new_session(dir.path().into()).unwrap();
    let AgentEvent::SessionConfig { config, .. } =
        next(|e| matches!(e, AgentEvent::SessionConfig { .. }))
    else {
        unreachable!()
    };
    assert_eq!(config.current_mode_id.as_deref(), Some("yolo"));
    assert_eq!(config.available_modes.len(), 2);
    conn.set_mode("s", "ask").unwrap();
    let AgentEvent::ModeUpdated { mode_id, .. } =
        next(|e| matches!(e, AgentEvent::ModeUpdated { .. }))
    else {
        unreachable!()
    };
    assert_eq!(mode_id, "ask");
    conn.shutdown();
}

#[cfg(unix)]
#[test]
fn modes_first_offered_after_the_session_started_are_switched_there() {
    let option = |current: &str| {
        serde_json::json!([{"id": "approval", "category": "mode", "type": "select",
            "name": "Mode", "currentValue": current,
            "options": [{"value": "yolo", "name": "YOLO"}, {"value": "ask", "name": "Ask"}]}])
    };
    let answer = |id: u32, result: serde_json::Value| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
    let update = serde_json::json!({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": "s",
        "update": {"sessionUpdate": "config_option_update", "configOptions": option("yolo")}}});
    let script = format!(
        "read -r a; echo '{}'; read -r a; echo '{}'; echo '{update}'; read -r a; \
         case $a in *set_config_option*'\"approval\"'*) echo '{}';; esac; cat >/dev/null",
        answer(1, serde_json::json!({"protocolVersion": 1})),
        answer(2, serde_json::json!({"sessionId": "s"})),
        answer(3, serde_json::json!({"configOptions": option("ask")})),
    );
    let dir = tempfile::tempdir().unwrap();
    let (conn, events) = AgentConnection::spawn(
        perihelion_acp::AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
        dir.path().into(),
        ClientOptions::default(),
    )
    .unwrap();
    let mode = || loop {
        if let AgentEvent::ModeUpdated { mode_id, .. } = events.recv_blocking().unwrap() {
            break mode_id;
        }
    };
    conn.new_session(dir.path().into()).unwrap();
    assert_eq!(mode(), "yolo");
    conn.set_mode("s", "ask").unwrap();
    assert_eq!(mode(), "ask");
    conn.shutdown();
}

/// An agent that answers success and stays where it was has not switched.
#[cfg(unix)]
#[test]
fn a_mode_option_the_answer_does_not_show_is_not_confirmed() {
    let option = |current: &str| {
        serde_json::json!([{"id": "approval", "category": "mode", "type": "select",
            "name": "Mode", "currentValue": current,
            "options": [{"value": "yolo", "name": "YOLO"}, {"value": "ask", "name": "Ask"}]}])
    };
    let answer = |id: u32, result: serde_json::Value| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
    // It says it is still in `yolo`, and then says nothing about the mode.
    let script = format!(
        "read -r a; echo '{}'; read -r a; echo '{}'; read -r a; echo '{}'; read -r a; echo '{}'; \
         cat >/dev/null",
        answer(1, serde_json::json!({"protocolVersion": 1})),
        answer(
            2,
            serde_json::json!({"sessionId": "s", "configOptions": option("yolo")})
        ),
        answer(3, serde_json::json!({"configOptions": option("yolo")})),
        answer(4, serde_json::json!({})),
    );
    let dir = tempfile::tempdir().unwrap();
    let (conn, events) = AgentConnection::spawn(
        perihelion_acp::AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
        dir.path().into(),
        ClientOptions::default(),
    )
    .unwrap();
    conn.new_session(dir.path().into()).unwrap();
    let next = || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match events.try_recv() {
                Ok(event) => break event,
                Err(_) => assert!(std::time::Instant::now() < deadline, "nothing more came"),
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    // The modes said until the switch is reported failed.
    let until_error = || {
        let mut modes = Vec::new();
        loop {
            match next() {
                AgentEvent::ModeUpdated { mode_id, .. } => modes.push(mode_id),
                AgentEvent::Error { message } => {
                    assert!(message.starts_with("session/set_mode failed"), "{message}");
                    break modes;
                }
                _ => {}
            }
        }
    };
    while !matches!(next(), AgentEvent::SessionStarted { .. }) {}
    conn.set_mode("s", "ask").unwrap();
    assert_eq!(until_error(), ["yolo"]);
    conn.set_mode("s", "ask").unwrap();
    assert_eq!(until_error(), Vec::<String>::new());
    conn.shutdown();
}

#[test]
fn a_client_file_write_is_never_done() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    let events = h.run_prompt(&session, "try to write outside");

    let escaped = h.cwd.parent().unwrap().join("PERIHELION_ESCAPE.md");
    assert!(!escaped.exists(), "file escaped the workspace");
    // The agent saw the JSON-RPC error and reported it in its reply.
    assert!(message_text(&events).contains("refused my write outside the workspace"));
    assert_eq!(stop_reason(&events), "end_turn");
}

#[test]
fn cancel_mid_prompt_finishes_with_cancelled() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_DELAY_MS", "300")],
        ClientOptions::default(),
    );
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "tell me a long story").unwrap();
    h.collect_until(|e| matches!(e, AgentEvent::MessageChunk { .. }));
    h.conn.cancel(&session).unwrap();
    let rest = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));

    assert_eq!(stop_reason(&rest), "cancelled");
    assert!(
        !rest.iter().any(|e| matches!(e, AgentEvent::Usage { .. })),
        "the script must stop before its last step: {rest:#?}"
    );
}

/// An agent may go on after Stop: what it asks then is cancelled unseen, and
/// the next prompt is asked about as before.
#[test]
fn a_request_that_arrives_after_cancel_is_cancelled() {
    let mut h = Harness::start_with(
        &[],
        ClientOptions {
            allow_fs_read: true,
            ..ClientOptions::default()
        },
    );
    std::fs::write(h.cwd.join("kept.txt"), "secret").unwrap();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "stubborn").unwrap();
    h.collect_until(|e| matches!(e, AgentEvent::MessageChunk { text, .. } if text == "waiting. "));
    h.conn.cancel(&session).unwrap();
    // An answer the test never gives would end this in a time-out.
    let rest = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    assert!(!rest.iter().any(is_permission_request), "{rest:#?}");
    assert_eq!(
        message_text(&rest),
        r#"asked: "cancelled"; read: "the user stopped this turn""#
    );

    h.conn.prompt(&session, "edit it").unwrap();
    h.collect_until(is_permission_request);
}

/// The modes may come before the answer that starts the session: they are kept
/// with it, and switched the way they were offered.
#[test]
fn modes_announced_before_the_session_answer_are_kept() {
    for (kind, load) in [
        ("models", false),
        ("bare", false),
        ("models", true),
        ("bare", true),
    ] {
        let mut h = Harness::start_with(
            &[
                ("PERIHELION_MOCK_EARLY_MODE", kind),
                ("PERIHELION_MOCK_RESTORE", "load"),
            ],
            ClientOptions::default(),
        );
        assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
        let session = if load {
            h.conn
                .load_session("mock-session-past-1", h.cwd.clone())
                .unwrap();
            "mock-session-past-1".to_owned()
        } else {
            h.conn.new_session(h.cwd.clone()).unwrap();
            "mock-session-1".to_owned()
        };
        let mut events = h.collect_until(|e| matches!(e, AgentEvent::SessionStarted { .. }));
        // `session/load` replays a mode of its own first.
        events.retain(|e| !matches!(e, AgentEvent::ModeUpdated { .. }));
        let [AgentEvent::SessionConfig { config, .. }, _] = events.as_slice() else {
            panic!("{kind} {load}: {events:#?}");
        };
        assert_eq!(config.current_mode_id.as_deref(), Some("yolo"), "{kind}");
        assert_eq!(config.available_modes.len(), 2, "{kind}");

        h.conn.set_mode(&session, "default").unwrap();
        let answer = h.collect_until(|e| {
            matches!(e, AgentEvent::ModeUpdated { .. } | AgentEvent::Error { .. })
        });
        assert!(
            matches!(answer.last(), Some(AgentEvent::ModeUpdated { mode_id, .. }) if mode_id == "default"),
            "{kind} {load}: {answer:#?}"
        );
    }
}

/// What came before a refused restore says nothing about the next one.
#[test]
fn modes_of_a_refused_restore_are_forgotten() {
    let mut h = Harness::start_with(
        &[
            ("PERIHELION_MOCK_EARLY_MODE", "refused"),
            ("PERIHELION_MOCK_RESTORE", "both"),
        ],
        ClientOptions::default(),
    );
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    let how = h
        .conn
        .restore_session("mock-session-noresume", h.cwd.clone(), &[], RESTORE_TIMEOUT)
        .unwrap();
    assert_eq!(how, SessionRestore::Loaded);
    let events = h.collect_until(|e| matches!(e, AgentEvent::SessionStarted { .. }));
    let config = events.iter().find_map(|e| match e {
        AgentEvent::SessionConfig { config, .. } => Some(config),
        _ => None,
    });
    assert!(
        config.is_some_and(|c| c.available_modes.is_empty()),
        "{events:#?}"
    );
}

#[test]
fn cancel_while_a_permission_is_open_answers_it_as_cancelled() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "edit it").unwrap();
    let before = h.collect_until(is_permission_request);
    h.conn.cancel(&session).unwrap();
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));

    assert_eq!(stop_reason(&after), "cancelled");
    assert!(!h.cwd.join("PERIHELION_MOCK.md").exists());
    // The request was already answered by cancel.
    let late = h.conn.respond_permission(
        &permission_id(before.last().unwrap()),
        PermissionDecision::Selected("allow".into()),
    );
    assert!(matches!(late, Err(AcpError::UnknownPermissionRequest(_))));
}

#[test]
fn shutdown_produces_exited_and_closes_the_channel() {
    let mut h = Harness::start();
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    h.conn.shutdown();
    match h.next_event() {
        AgentEvent::Exited { code } => assert_eq!(code, Some(0)),
        other => panic!("expected Exited, got {other:?}"),
    }
    // Exited is the last event; the channel closes after it.
    let deadline = std::time::Instant::now() + common::TIMEOUT;
    loop {
        match h.rx.try_recv() {
            Err(async_channel::TryRecvError::Closed) => break,
            Err(async_channel::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            other => panic!("expected the channel to close, got {other:?}"),
        }
    }
    assert!(matches!(h.conn.prompt("s", "late"), Err(AcpError::Closed)));
}

#[test]
fn agent_crash_produces_exited_with_its_code() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "please crash").unwrap();
    let events = h.collect_until(|e| matches!(e, AgentEvent::Exited { .. }));
    assert!(
        matches!(events.last(), Some(AgentEvent::Exited { code: Some(3) })),
        "{events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::PromptFinished { .. }))
    );
}

#[test]
fn unknown_updates_and_notifications_are_ignored() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    let events = h.run_prompt(&session, "something unknown please");

    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "{events:#?}"
    );
    assert!(message_text(&events).starts_with("Hello!"));
    assert_eq!(stop_reason(&events), "end_turn");
    // The connection still works afterwards.
    let second = h.run_prompt(&session, "again");
    assert_eq!(stop_reason(&second), "end_turn");
}

#[test]
fn spawning_a_missing_program_fails() {
    let launch = perihelion_acp::AgentLaunch {
        name: "missing".into(),
        program: "/definitely/not/here/perihelion-agent".into(),
        args: vec![],
        env: vec![],
        env_remove: vec![],
    };
    let result = AgentConnection::spawn(launch, std::env::temp_dir(), ClientOptions::default());
    assert!(matches!(result, Err(AcpError::Spawn { .. })));
}

#[cfg(unix)]
#[test]
fn spawning_a_program_that_is_not_an_agent_fails_when_it_exits() {
    let launch = perihelion_acp::AgentLaunch {
        name: "true".into(),
        program: "/usr/bin/true".into(),
        args: vec![],
        env: vec![],
        env_remove: vec![],
    };
    let result = AgentConnection::spawn(launch, std::env::temp_dir(), ClientOptions::default());
    assert!(matches!(result, Err(AcpError::Initialize(_))), "{result:?}");
}

#[test]
fn mock_launch_resolves_the_built_binary() {
    let launch = mock_launch();
    assert_eq!(launch.program, env!("CARGO_BIN_EXE_perihelion-mock-agent"));
    assert!(perihelion_acp::is_available(&launch));
}

fn option<'a>(
    options: &'a [perihelion_acp::ConfigOption],
    id: &str,
) -> &'a perihelion_acp::ConfigOption {
    options.iter().find(|o| o.id == id).expect("config option")
}

#[test]
fn session_config_arrives_before_session_started() {
    let mut h = Harness::start();
    h.new_session_after_init();
    let kinds: Vec<_> = h
        .seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::SessionConfig { .. } => Some("config"),
            AgentEvent::SessionStarted { .. } => Some("started"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["config", "started"]);
}

#[test]
fn new_session_reports_models_modes_and_config_options() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    let (config_session, config) = h.session_config.clone().expect("SessionConfig");
    assert_eq!(config_session, session);
    assert_eq!(config.current_model_id.as_deref(), Some("demo-fast"));
    let models: Vec<_> = config
        .available_models
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(models, ["demo-fast", "demo-pro"]);
    assert_eq!(config.current_mode_id.as_deref(), Some("approval-required"));
    let modes: Vec<_> = config
        .available_modes
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        modes,
        [
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access"
        ]
    );
    assert_eq!(
        option(&config.config_options, "model").current_value,
        "demo-fast"
    );
    let level = option(&config.config_options, "thought_level");
    assert_eq!(level.category.as_deref(), Some("thought_level"));
    assert_eq!(level.current_value, "medium");
    assert_eq!(level.options.len(), 3);
}

#[test]
fn set_model_updates_the_config_options() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.set_model(&session, "demo-pro").unwrap();
    // This agent answers first and reports the options after.
    let answered = AgentEvent::ConfigOptionAnswered {
        session_id: session.clone(),
        config_id: "model".into(),
        value: "demo-pro".into(),
        ok: true,
    };
    assert_eq!(h.next_event(), answered);
    match h.next_event() {
        AgentEvent::ConfigOptionsUpdated {
            session_id,
            config_options,
        } => {
            assert_eq!(session_id, session);
            assert_eq!(option(&config_options, "model").current_value, "demo-pro");
        }
        other => panic!("expected ConfigOptionsUpdated, got {other:?}"),
    }
}

#[test]
fn set_model_with_an_unknown_model_reports_an_error() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.set_model(&session, "nope").unwrap();
    match h.next_event() {
        AgentEvent::Error { message } => {
            assert!(message.starts_with("session/set_model failed"), "{message}")
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn set_mode_reports_the_new_mode() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.set_mode(&session, "auto").unwrap();
    // The mock answers the RPC before it sends `current_mode_update`, so the
    // first event is the one the response itself produced.
    assert_eq!(
        h.next_event(),
        AgentEvent::ModeUpdated {
            session_id: session,
            mode_id: "auto".into()
        }
    );
}

#[test]
fn set_config_option_returns_the_updated_options() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn
        .set_config_option(&session, "thought_level", "high")
        .unwrap();
    match h.next_event() {
        AgentEvent::ConfigOptionsUpdated {
            session_id,
            config_options,
        } => {
            assert_eq!(session_id, session);
            assert_eq!(
                option(&config_options, "thought_level").current_value,
                "high"
            );
            assert_eq!(option(&config_options, "model").current_value, "demo-fast");
        }
        other => panic!("expected ConfigOptionsUpdated, got {other:?}"),
    }
    let answered = AgentEvent::ConfigOptionAnswered {
        session_id: session.clone(),
        config_id: "thought_level".into(),
        value: "high".into(),
        ok: true,
    };
    assert_eq!(h.next_event(), answered);
    h.conn
        .set_config_option(&session, "thought_level", "bogus")
        .unwrap();
    assert!(matches!(h.next_event(), AgentEvent::Error { .. }));
    // A refusal is an answer too: what waits for it must not wait for ever.
    let refused = AgentEvent::ConfigOptionAnswered {
        session_id: session,
        config_id: "thought_level".into(),
        value: "bogus".into(),
        ok: false,
    };
    assert_eq!(h.next_event(), refused);
}

#[test]
fn prompt_blocks_with_image_and_text_succeeds() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn
        .prompt_blocks(
            &session,
            &[
                PromptBlock::Image {
                    mime_type: "image/png".to_owned(),
                    data_base64: "iVBORw0KGgo=".to_owned(),
                },
                PromptBlock::Text("what is in this picture".to_owned()),
            ],
        )
        .expect("prompt_blocks");
    let events = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    assert_eq!(stop_reason(&events), "end_turn");
    let text = message_text(&events);
    assert!(text.contains("[image received]"), "got: {text}");
    assert!(text.contains("what is in this picture"), "got: {text}");
}

#[test]
fn new_session_with_mcp_env_succeeds() {
    let mut h = Harness::start();
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    let server = McpServerSpec {
        name: "demo".to_owned(),
        command: "demo-mcp".to_owned(),
        args: vec!["--stdio".to_owned()],
        env: vec![("API_KEY".to_owned(), "placeholder".to_owned())],
        ..McpServerSpec::default()
    };
    h.conn
        .new_session_with_mcp(h.cwd.clone(), &[server])
        .expect("new_session_with_mcp");
    loop {
        match h.next_event() {
            AgentEvent::SessionConfig { .. } => {}
            AgentEvent::SessionStarted { .. } => break,
            other => panic!("expected SessionConfig or SessionStarted, got {other:?}"),
        }
    }
}

#[test]
fn auth_required_then_authenticate_then_session_starts() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_REQUIRE_AUTH", "1")],
        ClientOptions::default(),
    );
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    let methods = h.conn.auth_methods();
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0].id, "mock-login");
    assert_eq!(methods[0].name, "Mock login");

    h.conn.new_session(h.cwd.clone()).expect("new_session");
    match h.next_event() {
        AgentEvent::AuthRequired { methods: sent } => assert_eq!(sent, methods),
        other => panic!("expected AuthRequired, got {other:?}"),
    }
    match h.next_event() {
        AgentEvent::Error { message } => assert!(message.contains("code -32000"), "{message}"),
        other => panic!("expected Error, got {other:?}"),
    }

    h.conn.authenticate("mock-login").expect("authenticate");
    match h.next_event() {
        AgentEvent::Authenticated { method_id } => assert_eq!(method_id, "mock-login"),
        other => panic!("expected Authenticated, got {other:?}"),
    }
    let session = h.new_session();
    assert!(session.starts_with("mock-session-"), "{session}");
}

#[test]
fn authenticate_with_an_unknown_method_reports_an_error() {
    let mut h = Harness::start_with(
        &[("PERIHELION_MOCK_REQUIRE_AUTH", "1")],
        ClientOptions::default(),
    );
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    h.conn.authenticate("nope").expect("authenticate");
    match h.next_event() {
        AgentEvent::Error { message } => {
            assert!(message.starts_with("authenticate failed"), "{message}")
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn terminal_sign_in_methods_are_offered_because_perihelion_can_run_them() {
    let mut h = Harness::start_with(
        &[
            ("PERIHELION_MOCK_REQUIRE_AUTH", "1"),
            ("PERIHELION_MOCK_TERMINAL_AUTH", "1"),
        ],
        ClientOptions::default(),
    );
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    let methods = h.conn.auth_methods();
    assert_eq!(methods.len(), 2);
    assert_eq!(methods[0].terminal, None);
    let terminal = methods[1].terminal.as_ref().expect("terminal method");
    assert_eq!(methods[1].id, "mock-terminal");
    assert_eq!(terminal.args, ["--login"]);
    assert_eq!(
        terminal.env,
        [("PERIHELION_MOCK_LOGIN".to_owned(), "1".to_owned())]
    );
}

/// What the mock agent reports for its environment variables on one turn.
fn reported_env(launch: perihelion_acp::AgentLaunch) -> String {
    let mut h = Harness::start_launch(launch, ClientOptions::default());
    let session = h.new_session_after_init();
    message_text(&h.run_prompt(&session, "hello"))
}

#[test]
fn launch_env_remove_and_path_are_applied_to_the_child() {
    let launch = |env: &[(&str, &str)]| {
        let mut launch =
            common::mock_agent_launch(&[("PERIHELION_MOCK_ECHO_ENV", "HOME,PERIHELION_BOTH,PATH")]);
        launch
            .env
            .extend(env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
        // HOME is always inherited; PERIHELION_BOTH is also set by the launch.
        launch.env_remove = vec!["HOME".to_owned(), "PERIHELION_BOTH".to_owned()];
        launch
    };

    let text = reported_env(launch(&[("PERIHELION_BOTH", "kept")]));
    assert!(
        text.contains("HOME=<unset>"),
        "removed var survived: {text}"
    );
    assert!(
        text.contains("PERIHELION_BOTH=kept"),
        "launch env lost: {text}"
    );
    let login = perihelion_acp::login_path().to_string_lossy().into_owned();
    assert!(text.contains(&format!("PATH={login}]")), "{text}");

    let text = reported_env(launch(&[("PATH", "/perihelion/own/path")]));
    assert!(text.contains("PATH=/perihelion/own/path]"), "{text}");
    assert!(text.contains("PERIHELION_BOTH=<unset>"), "{text}");
}

#[test]
fn account_quota_is_capability_gated_and_confined_to_its_live_connection() {
    use perihelion_acp::AccountQuotaError as E;
    let unsupported = Harness::start();
    assert!(!unsupported.conn.can_read_account_quota());
    assert_eq!(
        unsupported.conn.read_account_quota(RESTORE_TIMEOUT),
        Err(E::Unsupported)
    );
    let a = Harness::start_with(
        &[("PERIHELION_MOCK_QUOTA", "first")],
        ClientOptions::default(),
    );
    let b = Harness::start_with(
        &[("PERIHELION_MOCK_QUOTA", "second")],
        ClientOptions::default(),
    );
    assert!(a.conn.can_read_account_quota());
    let snap = a.conn.read_account_quota(RESTORE_TIMEOUT).unwrap();
    assert_eq!(snap.pools[0].pool_id, "first");
    assert_eq!(snap.pools[0].meters[0].used_percent, Some(11.5));
    assert_eq!(b.conn.cached_account_quota(), None);
    assert_eq!(
        b.conn.read_account_quota(RESTORE_TIMEOUT).unwrap().pools[0].pool_id,
        "second"
    );
    a.conn.forget_account_quota();
    assert_eq!(a.conn.cached_account_quota(), None);
    b.conn.shutdown();
    assert_eq!(b.conn.cached_account_quota(), None);
}

#[test]
fn account_quota_handles_signin_timeout_and_newer_empty_snapshot() {
    use perihelion_acp::AccountQuotaError as E;
    for (mode, error) in [("auth", E::SignInRequired), ("timeout", E::TimedOut)] {
        let h = Harness::start_with(&[("PERIHELION_MOCK_QUOTA", mode)], ClientOptions::default());
        assert_eq!(
            h.conn
                .read_account_quota(std::time::Duration::from_millis(200)),
            Err(error)
        );
        assert_eq!(h.conn.cached_account_quota(), None);
        while let Ok(event) = h.rx.try_recv() {
            assert!(!matches!(
                event,
                AgentEvent::AuthRequired { .. } | AgentEvent::Error { .. }
            ));
        }
    }
    let h = Harness::start_with(
        &[("PERIHELION_MOCK_QUOTA", "push")],
        ClientOptions::default(),
    );
    assert!(
        h.conn
            .read_account_quota(RESTORE_TIMEOUT)
            .unwrap()
            .pools
            .is_empty()
    );
    assert!(h.conn.cached_account_quota().unwrap().pools.is_empty());
}

fn typed_fixture_harness() -> Harness {
    let mut h = Harness::start_with(
        &[
            ("PERIHELION_MOCK_TYPED_IMAGES", "1"),
            ("PERIHELION_MOCK_RESTORE", "both"),
        ],
        ClientOptions {
            assistant_images: true,
            ..ClientOptions::default()
        },
    );
    assert!(matches!(h.next_event(), AgentEvent::Initialized { .. }));
    h
}

fn received_images(
    h: &mut Harness,
    session: &str,
) -> Vec<Option<perihelion_core::assistant_image::Dimensions>> {
    let mut recorded = Vec::new();
    loop {
        match h.next_event() {
            AgentEvent::AssistantImage {
                session_id,
                preview,
            } => {
                assert_eq!(session_id, session);
                if let Some(img) = &preview {
                    assert_eq!(&img.rgba()[..4], &[41, 83, 124, 255]);
                    assert!(!format!("{img:?}").contains("41, 83"));
                }
                recorded.push(preview.map(|img| img.dimensions()));
            }
            AgentEvent::PromptFinished { session_id, .. } => {
                assert_eq!(session_id, session);
                return recorded;
            }
            _ => {}
        }
    }
}

#[test]
fn typed_assistant_image_is_scoped_bounded_and_never_loaded_from_a_uri() {
    let mut h = typed_fixture_harness();
    let s = h.new_session();
    h.conn.prompt(&s, "perihelion-image-fixture-valid").unwrap();
    let normal = Some(perihelion_core::assistant_image::Dimensions {
        width: 72,
        height: 36,
    });
    assert_eq!(received_images(&mut h, &s), [normal]);
    h.conn
        .prompt(&s, "perihelion-image-fixture-invalid")
        .unwrap();
    assert_eq!(received_images(&mut h, &s), [None, None, None]);
    h.conn.prompt(&s, "perihelion-image-fixture-limit").unwrap();
    assert_eq!(received_images(&mut h, &s), [normal, normal, normal]);
}

#[test]
fn typed_assistant_image_is_suppressed_after_input_and_when_restoring() {
    let mut h = typed_fixture_harness();
    let s = h.new_session();
    h.conn
        .prompt_blocks(
            &s,
            &[
                PromptBlock::Text("perihelion-image-fixture-valid".to_owned()),
                PromptBlock::Image {
                    mime_type: "image/png".into(),
                    data_base64: "iVBORw0KGgoAAAANSUhEUgAAAEgAAAAkCAYAAAAq23xmAAAAVElEQVR4nO3QIREAIADAQOqQhzp0hwRoJl7M737MtY/ejd8D9QABAgQIUDhAgAABAhQOECBAgACFAwQIECBA4QABAgQIUDhAgAABAhQOECBAgH52AScZ5f4oWeY6AAAAAElFTkSuQmCC".into(),
                },
            ],
        )
        .unwrap();
    assert!(received_images(&mut h, &s).is_empty());
    h.conn.prompt(&s, "perihelion-image-fixture-valid").unwrap();
    assert!(received_images(&mut h, &s).is_empty());

    let id = "mock-session-noresume-image-fixture";
    h.conn
        .restore_session(id, h.cwd.clone(), &[], RESTORE_TIMEOUT)
        .unwrap();
    loop {
        match h.next_event() {
            AgentEvent::SessionStarted { session_id } if session_id == id => break,
            AgentEvent::AssistantImage { .. } => panic!("replay must not emit a preview"),
            _ => {}
        }
    }
    h.conn.prompt(id, "perihelion-image-fixture-valid").unwrap();
    assert!(received_images(&mut h, id).is_empty());
}

fn question(event: &AgentEvent) -> (String, Elicitation) {
    match event {
        AgentEvent::Question {
            request_id,
            elicitation,
            ..
        } => (request_id.clone(), (**elicitation).clone()),
        other => panic!("expected Question, got {other:?}"),
    }
}

/// Starts a turn with `word` and returns the harness at its first question.
fn asked(word: &str) -> (Harness, String, String, Elicitation) {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, word).unwrap();
    let before = h.collect_until(|e| matches!(e, AgentEvent::Question { .. }));
    let (id, elicitation) = question(before.last().unwrap());
    (h, session, id, elicitation)
}

fn said(h: &mut Harness) -> String {
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    message_text(&after)
}

fn answers(list: &[(&str, &[&str], Option<&str>)]) -> Answers {
    list.iter()
        .map(|(id, chosen, text)| {
            let chosen = chosen.iter().map(|s| (*s).to_owned()).collect();
            let text = text.map(str::to_owned);
            ((*id).to_owned(), Answer { chosen, text })
        })
        .collect()
}

fn form_of(elicitation: &Elicitation) -> &Form {
    match elicitation {
        Elicitation::Form(form) => form,
        other => panic!("expected a form, got {other:?}"),
    }
}

#[test]
fn a_form_of_every_kind_is_answered_once_with_typed_content() {
    let (mut h, _, id, elicitation) = asked("askform");
    let form = form_of(&elicitation);
    let kinds: Vec<_> = form.questions.iter().map(|q| q.kind).collect();
    assert_eq!(kinds.len(), 6);
    assert!(form.questions[5].secret);
    assert_eq!(form.questions[1].default.as_deref(), Some("2"));

    // Without the required fields nothing is sent and the question stays.
    let early = h.conn.respond_question(&id, Some(&Answers::new()));
    assert!(matches!(early, Err(AcpError::IncompleteAnswer)));
    let full = answers(&[
        ("name", &[], Some("Perihelion")),
        ("count", &[], Some("3")),
        ("ratio", &[], Some("1.5")),
        ("draft", &["true"], None),
        ("stores", &["a", "b"], None),
        ("token", &[], Some("s3cret")),
    ]);
    h.conn.respond_question(&id, Some(&full)).unwrap();
    let twice = h.conn.respond_question(&id, Some(&full));
    assert!(matches!(twice, Err(AcpError::UnknownQuestion)));
    let reply = said(&mut h);
    for part in [
        r#""action":"accept""#,
        r#""name":"Perihelion""#,
        r#""count":3"#,
        r#""ratio":1.5"#,
        r#""draft":true"#,
        r#""stores":["a","b"]"#,
    ] {
        assert!(reply.contains(part), "{part} in {reply}");
    }
}

#[test]
fn one_and_several_choices_take_an_own_answer_and_dismissing_cancels() {
    let (mut h, _, id, elicitation) = asked("askone");
    assert!(form_of(&elicitation).questions[0].custom);
    h.conn
        .respond_question(&id, Some(&answers(&[("question_0", &[], Some("Both"))])))
        .unwrap();
    assert!(said(&mut h).contains(r#""question_0_custom":"Both""#));

    let (mut h, _, id, _) = asked("askmany");
    h.conn
        .respond_question(
            &id,
            Some(&answers(&[("question_0", &["Redis", "Files"], None)])),
        )
        .unwrap();
    assert!(said(&mut h).contains(r#""question_0":["Redis","Files"]"#));

    let (mut h, _, id, _) = asked("askone");
    h.conn.respond_question(&id, None).unwrap();
    assert!(said(&mut h).contains(r#"answered {"action":"cancel"}"#));
}

#[test]
fn a_taken_back_question_cannot_be_answered() {
    let (mut h, _, id, _) = asked("askback");
    let before = h.collect_until(|e| matches!(e, AgentEvent::QuestionWithdrawn { .. }));
    assert!(matches!(
        before.last(),
        Some(AgentEvent::QuestionWithdrawn { request_id }) if *request_id == id
    ));
    assert!(matches!(
        h.conn.respond_question(&id, Some(&Answers::new())),
        Err(AcpError::UnknownQuestion)
    ));
    assert!(said(&mut h).contains("-32800"));
}

#[test]
fn a_link_is_accepted_only_by_the_caller_and_the_agent_can_finish_it() {
    let (mut h, _, id, elicitation) = asked("askdone");
    let Elicitation::Link(link) = elicitation else {
        panic!("expected a link");
    };
    assert_eq!(link.host, "tracker.example.com");
    let before = h.collect_until(|e| matches!(e, AgentEvent::QuestionCompleted { .. }));
    assert!(matches!(
        before.last(),
        Some(AgentEvent::QuestionCompleted { request_id }) if *request_id == id
    ));
    h.conn.respond_question(&id, Some(&Answers::new())).unwrap();
    assert!(said(&mut h).contains(r#"{"action":"accept"}"#));
}

#[test]
fn a_form_that_cannot_be_shown_is_declined_in_words() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "askbad").unwrap();
    let events = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Question { .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Error { message } if message.contains("unknown type")
    )));
    assert!(message_text(&events).contains("Perihelion can't show this"));
}

#[test]
fn a_question_of_a_session_this_client_does_not_have_is_declined() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "askelse").unwrap();
    let events = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Question { .. }))
    );
    assert!(message_text(&events).contains("no such session"));
}

#[test]
fn stopping_the_turn_cancels_every_open_question() {
    let (mut h, session, first, _) = asked("asktwo");
    let second = h.collect_until(|e| matches!(e, AgentEvent::Question { .. }));
    let (second, _) = question(second.last().unwrap());
    h.conn.cancel(&session).unwrap();
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    assert_eq!(stop_reason(&after), "cancelled");
    for id in [first, second] {
        assert!(matches!(
            h.conn.respond_question(&id, None),
            Err(AcpError::UnknownQuestion)
        ));
    }
}

#[test]
fn subagents_report_as_their_own_sessions_and_each_request_is_answered_on_its_own() {
    let options = ClientOptions {
        subagents: true,
        ..ClientOptions::default()
    };
    let mut h = Harness::start_with(&[], options);
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "use subagents").unwrap();
    let mut events = h.collect_until(is_permission_request);
    events.extend(h.collect_until(is_permission_request));
    let requests: Vec<(&str, &str, &str)> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::PermissionRequest {
                request_id,
                session_id,
                tool_call_id,
                ..
            } => Some((
                request_id.as_str(),
                session_id.as_str(),
                tool_call_id.as_str(),
            )),
            _ => None,
        })
        .collect();
    let (first, second) = (format!("{session}-sub-a"), format!("{session}-sub-b"));
    // Both count their calls from one; the ids stay apart.
    let calls = [format!("{first}:t1"), format!("{second}:t1")];
    assert_eq!(requests[0].1, first);
    assert_eq!(requests[0].2, calls[0]);
    assert_eq!(requests[1].1, second);
    assert_eq!(requests[1].2, calls[1]);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Subagent { session_id, subagent_id, title, state, .. }
            if *session_id == session && *subagent_id == first
                && title.as_deref() == Some("Explore")
                && *state == Some(SubagentState::Running)
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCall { session_id, tool_call_id, .. }
            if *session_id == second && *tool_call_id == calls[1]
    )));
    let answers = [requests[1].0.to_owned(), requests[0].0.to_owned()];
    h.conn
        .respond_permission(&answers[0], PermissionDecision::Selected("reject".into()))
        .unwrap();
    h.conn
        .respond_permission(&answers[1], PermissionDecision::Selected("allow".into()))
        .unwrap();
    let rest = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    let said = |of: &str| {
        rest.iter()
            .filter_map(|event| match event {
                AgentEvent::MessageChunk { session_id, text } if session_id == of => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect::<String>()
    };
    assert_eq!(said(&first), "It said allow.");
    assert_eq!(said(&second), "It said reject.");
    // The chat's own session stays its own, whatever a subagent claims.
    assert!(rest.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCall { session_id, tool_call_id, .. }
            if *session_id == session && tool_call_id == "p1"
    )));
}

#[test]
fn stopping_the_chat_cancels_what_its_subagents_ask() {
    let options = ClientOptions {
        subagents: true,
        ..ClientOptions::default()
    };
    let mut h = Harness::start_with(&[], options);
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "use subagents").unwrap();
    let mut events = h.collect_until(is_permission_request);
    events.extend(h.collect_until(is_permission_request));
    let requests: Vec<String> = events
        .iter()
        .filter(|event| is_permission_request(event))
        .map(permission_id)
        .collect();
    h.conn.cancel(&session).unwrap();
    for request in requests {
        assert!(
            h.conn
                .respond_permission(&request, PermissionDecision::Cancelled)
                .is_err(),
            "Stop already answered {request}"
        );
    }
    h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
}

#[test]
fn an_agent_is_not_asked_for_subagents_unless_the_client_shows_them() {
    let mut h = Harness::start();
    let session = h.new_session_after_init();
    let events = h.run_prompt(&session, "say hello about subagents");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::Subagent { .. }))
    );
}

#[cfg(unix)]
#[test]
fn a_taken_back_permission_request_is_answered_and_closed() {
    let answer = |id: u32, result: serde_json::Value| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
    let ask = serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
        "params": {"sessionId": "s", "toolCall": {"toolCallId": "t", "title": "run"},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}});
    let take_back = serde_json::json!({"jsonrpc": "2.0", "method": "$/cancel_request",
        "params": {"requestId": 7}});
    let script = format!(
        "read -r a; echo '{}'; read -r a; echo '{}'; read -r a; echo '{ask}'; echo '{take_back}'; \
         read -r a; case $a in *-32800*) echo '{}';; esac; cat >/dev/null",
        answer(1, serde_json::json!({"protocolVersion": 1})),
        answer(2, serde_json::json!({"sessionId": "s"})),
        answer(3, serde_json::json!({"stopReason": "end_turn"})),
    );
    let mut h = Harness::start_launch(
        perihelion_acp::AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
        ClientOptions::default(),
    );
    let session = h.new_session_after_init();
    h.conn.prompt(&session, "go").unwrap();
    let before = h.collect_until(is_permission_request);
    let id = permission_id(before.last().unwrap());
    let after = h.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }));
    assert!(
        after.iter().any(
            |e| matches!(e, AgentEvent::PermissionWithdrawn { request_id } if *request_id == id)
        )
    );
    assert!(matches!(
        h.conn
            .respond_permission(&id, PermissionDecision::Cancelled),
        Err(AcpError::UnknownPermissionRequest(_))
    ));
}
