//! `chat_transfer` and `chat_send_attachments`.

mod common;

use common::Fixture;
use perihelion_core::{RunStatus, Thread, ThreadId};
use perihelion_engine::{AgentCatalog, Isolation, RuntimeMode};
use serde_json::{Value, json};

struct Setup {
    fx: Fixture,
    chat: Thread,
}

impl Setup {
    /// A full-access chat with a finished turn and one running.
    fn new() -> Self {
        let fx = Fixture::new();
        let mut settings = fx.engine.settings().unwrap();
        settings.agents_manage_chats = true;
        fx.engine.save_settings(&settings).unwrap();
        let chat = fx.thread("Parent", Isolation::ProjectRoot);
        fx.engine
            .set_chat_runtime_mode(&chat.id, RuntimeMode::FullAccess)
            .unwrap();
        let first = fx
            .engine
            .begin_turn(&chat.id, &fx.a, "first", false)
            .unwrap();
        fx.engine
            .store()
            .finish_run(&first.run.id, RunStatus::Completed, 1)
            .unwrap();
        fx.engine
            .begin_turn(&chat.id, &fx.a, "second", false)
            .unwrap();
        Self { fx, chat }
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let catalog = AgentCatalog {
            agents: Vec::new(),
            caller_options: Vec::new(),
            target_pick: None,
        };
        self.fx
            .engine
            .agent_tool(&self.chat.id, tool, &args, &catalog)
            .map(|answer| answer.reply)
    }
}

fn texts(s: &Setup, chat: &ThreadId) -> Vec<String> {
    let items = s.fx.engine.thread_view(chat).unwrap().items;
    items.into_iter().map(|item| item.text).collect()
}

#[test]
fn a_fork_takes_the_finished_turns_and_is_no_looser_than_its_caller() {
    let s = Setup::new();
    let reply = s.call("chat_transfer", json!({"action": "fork"})).unwrap();
    let fork = ThreadId::from(reply["targetChatId"].as_str().unwrap().to_owned());
    let copied = texts(&s, &fork);
    assert!(copied.iter().any(|text| text == "first"));
    assert!(!copied.iter().any(|text| text == "second"));
    let thread = s.fx.engine.thread_view(&fork).unwrap().thread;
    assert_eq!(thread.title, "Parent (fork)");
    // Into its own chat it waits for the turn to end.
    let args = json!({"action": "merge_back", "chat_id": fork.as_str()});
    let reply = s.call("chat_transfer", args).unwrap();
    assert_eq!(reply["mergesWhenTurnEnds"], true);
    assert!(s.fx.engine.merge_finished_forks().unwrap().is_empty());

    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    s.fx.engine
        .set_chat_runtime_mode(&fork, RuntimeMode::FullAccess)
        .unwrap();
    let args = json!({"action": "fork", "chat_id": fork.as_str()});
    assert!(s.call("chat_transfer", args).is_err());
}

#[test]
fn a_fork_merges_once_when_neither_chat_has_a_turn_running() {
    let s = Setup::new();
    let engine = &s.fx.engine;
    let reply = s.call("chat_transfer", json!({"action": "fork"})).unwrap();
    let fork = ThreadId::from(reply["targetChatId"].as_str().unwrap().to_owned());
    let turn = |chat: &ThreadId, text: &str| engine.begin_turn(chat, &s.fx.a, text, false);
    let work = turn(&fork, "work").unwrap();
    let args = json!({"action": "merge_back", "chat_id": fork.as_str()});
    s.call("chat_transfer", args.clone()).unwrap();
    let end = |chat: &ThreadId| {
        let run = engine.store().latest_run(chat).unwrap().unwrap();
        let done = RunStatus::Completed;
        engine.store().finish_run(&run.id, done, 1).unwrap();
        // The run is over a moment before the chat is idle.
        assert!(engine.merge_finished_forks().unwrap().is_empty());
        let idle = |thread: &mut Thread| thread.status = perihelion_core::ThreadStatus::Idle;
        engine.store().modify_thread(chat, idle).unwrap();
    };
    end(&s.chat.id);
    assert!(engine.merge_finished_forks().unwrap().is_empty());
    assert_eq!(work.run.thread_id, fork);
    end(&fork);
    let merged = engine.merge_finished_forks().unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].into, s.chat.id);
    assert_eq!(merged[0].failure, None);
    assert!(engine.merge_finished_forks().unwrap().is_empty());
    let there = texts(&s, &s.chat.id);
    assert_eq!(there.iter().filter(|text| *text == "work").count(), 1);
}

#[test]
fn files_go_to_another_chat_as_references_once() {
    let s = Setup::new();
    let other = s.fx.thread("Other", Isolation::ProjectRoot);
    let inside = s.fx.project_dir.join("note.txt");
    std::fs::write(&inside, "x").unwrap();
    let send = json!({"chat_id": other.id.as_str(), "attachments": [inside],
        "message": "read it", "clientRequestId": "k"});
    s.call("chat_send_attachments", send.clone()).unwrap();
    s.call("chat_send_attachments", send).unwrap();
    let queued = s.fx.engine.pending_agent_requests().unwrap();
    assert_eq!(queued.len(), 1);
    let real = inside.canonicalize().unwrap();
    assert_eq!(queued[0].text, format!("@{}\n\nread it", real.display()));

    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    s.fx.engine
        .set_chat_runtime_mode(&other.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    let outside = s.fx._tmp.path().join("outside.txt");
    std::fs::write(&outside, "x").unwrap();
    let send = json!({"chat_id": other.id.as_str(), "attachments": [outside]});
    let refused = s.call("chat_send_attachments", send).unwrap_err();
    assert!(refused.contains("outside this chat's folders"), "{refused}");
}
