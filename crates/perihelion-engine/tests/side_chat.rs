//! Side chats (`/btw`): a separate, read-only agent answers a question about
//! a thread without touching the thread.

mod common;

use std::time::{Duration, Instant};

use async_channel::{Receiver, TryRecvError};
use common::{Fixture, TIMEOUT};
use perihelion_acp::{AgentConnection, AgentEvent, PermissionDecision};
use perihelion_core::Thread;
use perihelion_engine::{Isolation, SIDE_CHAT_RULES, side_chat_permission};

const ASKED: &str = "please add a streaming parser for the config";

/// What the thread holds: its runs and items, compared before and after a
/// side chat.
fn snapshot(fx: &Fixture, thread: &Thread) -> (usize, Vec<String>) {
    let store = fx.engine.store();
    let runs = store.list_runs(&thread.id).unwrap().len();
    let items = store
        .list_items(&thread.id)
        .unwrap()
        .into_iter()
        .map(|item| format!("{:?} {}", item.id, item.text))
        .collect();
    (runs, items)
}

/// Runs one side chat prompt to the end, answering permission requests with
/// `answer`, and returns the agent's reply and the requests it made.
fn ask(
    conn: &AgentConnection,
    rx: &Receiver<AgentEvent>,
    workdir: &std::path::Path,
    prompt: &str,
    answer: impl Fn(&[perihelion_acp::PermissionOption]) -> PermissionDecision,
) -> (String, usize) {
    conn.new_session(workdir.to_path_buf())
        .expect("new_session");
    let mut reply = String::new();
    let mut requests = 0;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let event = match rx.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out; reply so far: {reply}"
                );
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(TryRecvError::Closed) => panic!("the side agent exited; reply: {reply}"),
        };
        match event {
            AgentEvent::SessionStarted { session_id } => {
                conn.prompt(&session_id, prompt).expect("prompt");
            }
            AgentEvent::MessageChunk { text, .. } => reply.push_str(&text),
            AgentEvent::PermissionRequest {
                request_id,
                options,
                ..
            } => {
                requests += 1;
                conn.respond_permission(&request_id, answer(&options))
                    .expect("respond");
            }
            AgentEvent::PromptFinished { .. } => return (reply, requests),
            _ => {}
        }
    }
}

#[test]
fn the_side_chat_sees_the_thread_and_leaves_it_alone() {
    let fx = Fixture::new();
    let thread = fx.thread("Parser", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, ASKED);
    let before = snapshot(&fx, &thread);

    let prompt = fx
        .engine
        .side_chat_prompt(&thread.id, "  which command did you run?  ")
        .unwrap();
    assert!(prompt.starts_with(SIDE_CHAT_RULES));
    assert!(
        prompt.contains(ASKED),
        "the thread is in the prompt: {prompt}"
    );
    assert!(prompt.contains("echo hello"), "tool calls too: {prompt}");
    assert!(prompt.ends_with("Side question:\nwhich command did you run?"));

    let workdir = fx.engine.workdir(&thread).unwrap();
    let (conn, rx) = fx
        .engine
        .connect_side_chat(&thread.id, &fx.b, &workdir)
        .unwrap();
    let (reply, _) = ask(&conn, &rx, &workdir, &prompt, |_| {
        PermissionDecision::Cancelled
    });
    conn.shutdown();
    assert!(
        reply.contains("which command did you run?"),
        "the side agent answers the question: {reply}"
    );
    assert_eq!(snapshot(&fx, &thread), before, "the thread is unchanged");
}

#[test]
fn the_side_chat_includes_the_turn_in_progress() {
    let fx = Fixture::new();
    let thread = fx.thread("Busy", Isolation::ProjectRoot);
    // A turn that has started and not finished: the main agent is working.
    fx.engine
        .begin_turn(&thread.id, &fx.a, "still refactoring the lexer", false)
        .unwrap();
    let prompt = fx
        .engine
        .side_chat_prompt(&thread.id, "how far along is it?")
        .unwrap();
    assert!(
        prompt.contains("still refactoring the lexer"),
        "the running turn is shown: {prompt}"
    );
}

#[test]
fn the_side_chat_cannot_change_files() {
    let fx = Fixture::new();
    let thread = fx.thread("Read only", Isolation::ProjectRoot);
    let workdir = fx.engine.workdir(&thread).unwrap();
    let written = workdir.join("PERIHELION_MOCK.md");

    // The side chat's own answer to an edit permission is a rejection.
    let prompt = fx
        .engine
        .side_chat_prompt(&thread.id, "could you edit a file?")
        .unwrap();
    let (conn, rx) = fx
        .engine
        .connect_side_chat(&thread.id, &fx.a, &workdir)
        .unwrap();
    let (reply, requests) = ask(&conn, &rx, &workdir, &prompt, |options| {
        side_chat_permission(Some(perihelion_acp::ToolKind::Edit), options)
    });
    conn.shutdown();
    assert_eq!(requests, 1);
    assert!(reply.contains("left your files untouched"), "{reply}");
    assert!(!written.exists());

    // The side chat's client writes nothing, allowed or not. What an agent's
    // own tool writes after an "allow" is why that answer is never given.
    let (conn, rx) = fx
        .engine
        .connect_side_chat(&thread.id, &fx.a, &workdir)
        .unwrap();
    let (reply, _) = ask(&conn, &rx, &workdir, &prompt, |_| {
        PermissionDecision::Selected("allow".into())
    });
    conn.shutdown();
    assert!(reply.contains("wrote the file myself"), "{reply}");
}
