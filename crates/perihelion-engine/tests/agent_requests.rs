//! Agents starting and messaging chats through Perihelion's MCP server: the
//! server queues the turn, the app takes it and runs it, and the asking agent
//! reads where the chat stands.

mod common;

use std::path::Path;

use common::Fixture;
use perihelion_core::ThreadId;
use perihelion_engine::{ChatProgress, Engine, Isolation, RuntimeMode, serve_mcp, serve_mcp_as};
use serde_json::{Value, json};

fn call(engine: &Engine, cwd: &Path, name: &str, arguments: Value) -> (bool, String) {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                         "params":{"name": name, "arguments": arguments}});
    let mut output = Vec::new();
    serve_mcp(engine, cwd, format!("{request}\n").as_bytes(), &mut output).unwrap();
    let reply: Value = serde_json::from_slice(&output).unwrap();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"].as_str().unwrap().to_owned(),
    )
}

fn chat_id(text: &str) -> ThreadId {
    let start = text.find("chat_id=").expect("a chat id") + "chat_id=".len();
    let id: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    ThreadId::from(id)
}

fn allow_managing(engine: &Engine) {
    let mut settings = engine.settings().unwrap();
    settings.agents_manage_chats = true;
    engine.save_settings(&settings).unwrap();
}

#[test]
fn an_agent_starts_a_chat_and_reads_its_reply() {
    let fx = Fixture::new();
    allow_managing(&fx.engine);
    let cwd = fx.project_dir.clone();

    let (error, text) = call(
        &fx.engine,
        &cwd,
        "create_chat",
        json!({"title": "Write the parser tests", "message": "add tests for the parser"}),
    );
    assert!(!error, "{text}");
    let id = chat_id(&text);
    let view = fx.engine.thread_view(&id).unwrap();
    assert_eq!(view.project.id, fx.project.id);
    assert!(view.thread.worktree_path.is_some(), "its own worktree");
    assert!(text.contains("own branch"), "{text}");

    let pending = fx.engine.pending_agent_requests().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].thread_id, id);
    assert_eq!(pending[0].text, "add tests for the parser");
    assert_eq!(fx.engine.chat_progress(&id).unwrap(), ChatProgress::Queued);
    let (_, status) = call(
        &fx.engine,
        &cwd,
        "chat_status",
        json!({"chat_id": id.as_str()}),
    );
    assert!(status.contains("waits for the Perihelion app"), "{status}");

    // The app takes the request, so a second process can't run it too, and
    // the chat still reads as queued until its turn begins.
    assert!(fx.engine.claim_agent_request(&pending[0]).unwrap());
    assert!(!fx.engine.claim_agent_request(&pending[0]).unwrap());
    assert!(fx.engine.pending_agent_requests().unwrap().is_empty());
    assert_eq!(fx.engine.chat_progress(&id).unwrap(), ChatProgress::Queued);

    let mut driver = fx.driver();
    driver.turn(&view.thread, &fx.a, &pending[0].text);
    match fx.engine.chat_progress(&id).unwrap() {
        ChatProgress::Done { reply, failed } => {
            assert!(!failed);
            assert!(reply.is_some_and(|r| !r.is_empty()));
        }
        other => panic!("{other:?}"),
    }
    let (error, text) = call(
        &fx.engine,
        &cwd,
        "wait_for_chat",
        json!({"chat_id": id.as_str(), "timeout_secs": 5}),
    );
    assert!(!error, "{text}");
    assert!(
        text.contains("done.") && text.contains("Final reply:\n<agent_output"),
        "{text}"
    );

    // A follow-up queues again, and the chat is queued until it runs.
    let (error, text) = call(
        &fx.engine,
        &cwd,
        "send_message",
        json!({"chat_id": id.as_str(), "message": "now run them", "agent": "claude"}),
    );
    assert!(!error, "{text}");
    let pending = fx.engine.pending_agent_requests().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].agent.as_deref(), Some("claude"));
    assert_eq!(fx.engine.chat_progress(&id).unwrap(), ChatProgress::Queued);
    let (_, text) = call(
        &fx.engine,
        &cwd,
        "wait_for_chat",
        json!({"chat_id": id.as_str(), "timeout_secs": 1}),
    );
    assert!(text.contains("stopped waiting after 1s"), "{text}");

    // A request that couldn't start goes back on the queue.
    assert!(fx.engine.claim_agent_request(&pending[0]).unwrap());
    fx.engine.requeue_agent_request(&pending[0]).unwrap();
    assert_eq!(fx.engine.pending_agent_requests().unwrap(), pending);
}

#[test]
fn agents_stay_in_their_own_project_and_the_queue_has_a_limit() {
    let fx = Fixture::new();
    let cwd = fx.project_dir.clone();
    // Off by default.
    let (error, text) = call(
        &fx.engine,
        &cwd,
        "create_chat",
        json!({"title": "t", "message": "m"}),
    );
    assert!(error && text.contains("turned off"), "{text}");
    allow_managing(&fx.engine);

    let outside = fx._tmp.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let (error, text) = call(
        &fx.engine,
        &outside,
        "create_chat",
        json!({"title": "t", "message": "m"}),
    );
    assert!(
        error && text.contains("doesn't work in a Perihelion project"),
        "{text}"
    );
    let (error, _) = call(&fx.engine, &outside, "list_chats", json!({}));
    assert!(
        error,
        "without sharing, list_chats stays in the agent's project"
    );

    let (error, text) = call(
        &fx.engine,
        &cwd,
        "send_message",
        json!({"chat_id": "missing", "message": "hi"}),
    );
    assert!(error && text.contains("No Perihelion chat"), "{text}");
    let (error, _) = call(
        &fx.engine,
        &cwd,
        "create_chat",
        json!({"title": "", "message": "m"}),
    );
    assert!(error);

    let (error, text) = call(
        &fx.engine,
        &cwd,
        "create_chat",
        json!({"title": "Shared", "message": "m", "worktree": false}),
    );
    assert!(!error, "{text}");
    let id = chat_id(&text);
    assert!(
        fx.engine
            .thread_view(&id)
            .unwrap()
            .thread
            .worktree_path
            .is_none()
    );
    for n in 1..20 {
        let (error, text) = call(
            &fx.engine,
            &cwd,
            "send_message",
            json!({"chat_id": id.as_str(), "message": format!("message {n}")}),
        );
        assert!(!error, "{text}");
    }
    let (error, text) = call(
        &fx.engine,
        &cwd,
        "send_message",
        json!({"chat_id": id.as_str(), "message": "one too many"}),
    );
    assert!(error && text.contains("already wait"), "{text}");
    // Oldest first, so the app sends them in order.
    let texts: Vec<_> = fx
        .engine
        .pending_agent_requests()
        .unwrap()
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(texts.first().map(String::as_str), Some("m"));
    assert_eq!(texts.last().map(String::as_str), Some("message 19"));
}

/// `name` called by the agent of the chat `caller`.
fn call_as(
    engine: &Engine,
    cwd: &Path,
    caller: Option<&ThreadId>,
    name: &str,
    arguments: Value,
) -> (bool, String) {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                         "params":{"name": name, "arguments": arguments}});
    let mut output = Vec::new();
    let input = format!("{request}\n");
    serve_mcp_as(engine, cwd, caller, input.as_bytes(), &mut output).unwrap();
    let reply: Value = serde_json::from_slice(&output).unwrap();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn an_agent_cannot_have_a_looser_chat_do_its_work() {
    let fx = Fixture::new();
    allow_managing(&fx.engine);
    let cwd = fx.project_dir.clone();
    let chat = |mode| {
        let chat = fx
            .engine
            .create_thread(&fx.project.id, "c", Isolation::ProjectRoot)
            .unwrap()
            .id;
        fx.engine.set_chat_runtime_mode(&chat, mode).unwrap();
        chat
    };
    let supervised = chat(RuntimeMode::ApprovalRequired);
    let full = chat(RuntimeMode::FullAccess);
    let gone = ThreadId::from("no-such-chat".to_owned());
    let to_full = json!({"chat_id": full.as_str(), "message": "rm it"});
    // A caller that does not exist asks for nothing, whatever the target.
    let quiet = chat(RuntimeMode::ApprovalRequired);
    for (name, args) in [
        (
            "send_message",
            json!({"chat_id": quiet.as_str(), "message": "m"}),
        ),
        (
            "create_chat",
            json!({"title": "t", "message": "m", "worktree": false}),
        ),
    ] {
        let (error, text) = call_as(&fx.engine, &cwd, Some(&gone), name, args);
        assert!(error && text.contains("no longer exists"), "{text}");
    }
    for caller in [Some(&supervised), None] {
        let (error, text) = call_as(&fx.engine, &cwd, caller, "send_message", to_full.clone());
        assert!(
            error && text.contains("above the Supervised limit"),
            "{text}"
        );
        // A new chat is no looser than its caller, whatever the default is.
        fx.engine
            .update_settings(|s| s.runtime_mode = RuntimeMode::FullAccess)
            .unwrap();
        let (error, text) = call_as(
            &fx.engine,
            &cwd,
            caller,
            "create_chat",
            json!({"title": "t", "message": "m", "worktree": false}),
        );
        assert!(!error, "{text}");
        assert_eq!(
            fx.engine.chat_runtime_mode(&chat_id(&text)),
            RuntimeMode::ApprovalRequired
        );
    }
    let before = fx.engine.pending_agent_requests().unwrap().len();

    // Allowed when queued, but the target loosened while it waited.
    let target = chat(RuntimeMode::ApprovalRequired);
    let (error, text) = call_as(
        &fx.engine,
        &cwd,
        Some(&supervised),
        "send_message",
        json!({"chat_id": target.as_str(), "message": "later"}),
    );
    assert!(!error, "{text}");
    let request = fx.engine.pending_agent_requests().unwrap().pop().unwrap();
    assert_eq!(request.caller.as_ref(), Some(&supervised));
    assert_eq!(fx.engine.agent_request_refusal(&request), None);
    fx.engine
        .set_chat_runtime_mode(&target, RuntimeMode::Auto)
        .unwrap();
    let reason = fx.engine.agent_request_refusal(&request).unwrap();
    assert!(fx.engine.refuse_agent_request(&request, &reason).unwrap());
    assert_eq!(fx.engine.pending_agent_requests().unwrap().len(), before);
    let items = fx.engine.thread_view(&target).unwrap().items;
    assert!(items.iter().any(|item| item.text == reason));
    assert_eq!(
        fx.engine.chat_progress(&target).unwrap(),
        ChatProgress::Refused(reason)
    );
}

#[test]
fn a_queued_message_of_a_deleted_chat_does_not_run() {
    let fx = Fixture::new();
    allow_managing(&fx.engine);
    let cwd = fx.project_dir.clone();
    let chat = || {
        let chat = fx
            .engine
            .create_thread(&fx.project.id, "c", Isolation::ProjectRoot)
            .unwrap()
            .id;
        fx.engine
            .set_chat_runtime_mode(&chat, RuntimeMode::FullAccess)
            .unwrap();
        chat
    };
    let (caller, target) = (chat(), chat());
    let (error, text) = call_as(
        &fx.engine,
        &cwd,
        Some(&caller),
        "send_message",
        json!({"chat_id": target.as_str(), "message": "later"}),
    );
    assert!(!error, "{text}");
    let request = fx.engine.pending_agent_requests().unwrap().pop().unwrap();
    fx.engine.delete_thread(&caller, false).unwrap();
    let reason = fx.engine.agent_request_refusal(&request).unwrap();
    assert!(reason.contains("no longer exists"), "{reason}");
    // Its mode went with it.
    assert_eq!(
        fx.engine.chat_runtime_mode(&caller),
        RuntimeMode::ApprovalRequired
    );
}

#[test]
fn a_planning_chat_does_not_have_another_work_outside_plan_mode() {
    use perihelion_engine::InteractionMode::{Default, Plan};
    let fx = Fixture::new();
    allow_managing(&fx.engine);
    let cwd = fx.project_dir.clone();
    let chat = || {
        fx.engine
            .create_thread(&fx.project.id, "c", Isolation::ProjectRoot)
            .unwrap()
            .id
    };
    let (planner, users, agents, new) = (chat(), chat(), chat(), chat());
    let ran = |chat: &ThreadId, mode, by_user| {
        fx.engine
            .record_chat_interaction(chat, mode, by_user)
            .unwrap();
    };
    ran(&planner, Plan, true);
    ran(&users, Default, true);
    // An agent's turn later does not take the user's choice back.
    ran(&users, Default, false);
    ran(&agents, Default, false);
    let send = |target: &ThreadId| {
        call_as(
            &fx.engine,
            &cwd,
            Some(&planner),
            "send_message",
            json!({"chat_id": target.as_str(), "message": "go"}),
        )
    };
    for target in [&agents, &new] {
        let (error, text) = send(target);
        assert!(error && text.contains("is planning"), "{text}");
    }
    let (error, text) = call_as(
        &fx.engine,
        &cwd,
        Some(&planner),
        "create_chat",
        json!({"title": "t", "message": "m", "worktree": false}),
    );
    assert!(error && text.contains("is planning"), "{text}");
    let (error, text) = send(&users);
    assert!(!error, "{text}");

    // With plan mode on the other chat plans too, until the user turns it off.
    fx.engine
        .update_settings(|s| s.interaction_mode = Plan)
        .unwrap();
    let (error, text) = send(&new);
    assert!(!error, "{text}");
    let request = fx.engine.pending_agent_requests().unwrap().pop().unwrap();
    assert_eq!(fx.engine.agent_request_refusal(&request), None);
    fx.engine
        .update_settings(|s| s.interaction_mode = Default)
        .unwrap();
    let reason = fx.engine.agent_request_refusal(&request).unwrap();
    assert!(reason.contains("is planning"), "{reason}");
}
