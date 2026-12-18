//! Agents starting and messaging chats through Tempa's MCP server: the
//! server queues the turn, the app takes it and runs it, and the asking agent
//! reads where the chat stands.

mod common;

use std::path::Path;

use common::Fixture;
use serde_json::{Value, json};
use tempa_core::ThreadId;
use tempa_engine::{ChatProgress, Engine, serve_mcp};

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
    assert!(status.contains("waits for the Tempa app"), "{status}");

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
        text.contains("done.") && text.contains("Final reply:"),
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
        error && text.contains("doesn't work in a Tempa project"),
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
    assert!(error && text.contains("No Tempa chat"), "{text}");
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
