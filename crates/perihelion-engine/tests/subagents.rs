//! An agent's own subagents, fed to the recorder by hand.

mod common;

use common::Fixture;
use perihelion_acp::{
    AgentEvent, PermissionKind, PermissionOption, SubagentState, ToolKind, ToolStatus,
};
use perihelion_core::{Item, ItemKind, ItemStatus, Thread, ThreadStatus};
use perihelion_engine::{
    Isolation, SUBAGENT_DETAIL, SUBAGENT_REPORT, SubagentStatus, TurnRecorder,
};

/// The chat's own session.
const MAIN: &str = "main";

struct Setup {
    fx: Fixture,
    thread: Thread,
    recorder: TurnRecorder,
}

fn turn(fx: &Fixture, thread: &Thread) -> TurnRecorder {
    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "do things", false)
        .unwrap();
    let mut recorder = fx.engine.recorder(&plan);
    recorder.prompt_dispatched(MAIN);
    recorder
}

fn setup() -> Setup {
    let fx = Fixture::new();
    let thread = fx.thread("Parent", Isolation::ProjectRoot);
    let recorder = turn(&fx, &thread);
    Setup {
        fx,
        thread,
        recorder,
    }
}

fn announce(parent: &str, child: &str, state: Option<SubagentState>) -> AgentEvent {
    AgentEvent::Subagent {
        session_id: parent.into(),
        subagent_id: child.into(),
        title: Some(format!("Agent {child}")),
        description: None,
        state,
    }
}

fn running(child: &str) -> AgentEvent {
    announce(MAIN, child, Some(SubagentState::Running))
}

fn message(session: &str, sender: &str, recipient: &str, text: &str) -> AgentEvent {
    AgentEvent::SessionMessage {
        session_id: session.into(),
        sender: Some(sender.into()),
        recipient: Some(recipient.into()),
        text: text.into(),
    }
}

fn chunk(session: &str, text: &str) -> AgentEvent {
    AgentEvent::MessageChunk {
        session_id: session.into(),
        text: text.into(),
    }
}

fn call(session: &str, id: &str) -> AgentEvent {
    AgentEvent::ToolCall {
        session_id: session.into(),
        tool_call_id: id.into(),
        title: format!("Run {id}"),
        kind: ToolKind::Execute,
        status: ToolStatus::Pending,
        raw_input: serde_json::Value::Null,
        locations: Vec::new(),
    }
}

fn ask(session: &str, request: &str) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id: request.into(),
        session_id: session.into(),
        tool_call_id: request.into(),
        title: "Run".into(),
        options: vec![PermissionOption {
            id: "allow".into(),
            label: "Allow".into(),
            kind: PermissionKind::AllowOnce,
        }],
    }
}

fn finished(reason: &str) -> AgentEvent {
    AgentEvent::PromptFinished {
        session_id: MAIN.into(),
        stop_reason: reason.into(),
    }
}

impl Setup {
    fn feed(&mut self, events: impl IntoIterator<Item = AgentEvent>) {
        for event in events {
            self.recorder.apply(&event);
        }
    }

    fn items(&self, thread: &Thread) -> Vec<Item> {
        self.fx.engine.thread_view(&thread.id).unwrap().items
    }

    fn texts(&self, thread: &Thread) -> Vec<(ItemKind, String)> {
        self.items(thread)
            .into_iter()
            .map(|item| (item.kind, item.text))
            .collect()
    }

    fn children(&self, parent: &Thread) -> Vec<(Thread, SubagentStatus)> {
        self.fx
            .engine
            .subagents_of(&parent.id)
            .unwrap()
            .into_iter()
            .map(|child| {
                let view = self.fx.engine.thread_view(&child.thread_id).unwrap();
                (view.thread, child.status)
            })
            .collect()
    }

    fn status(&self) -> ThreadStatus {
        let store = self.fx.engine.store();
        store.get_thread(&self.thread.id).unwrap().unwrap().status
    }

    fn rows(&self) -> Vec<Item> {
        let mut items = self.items(&self.thread);
        items.retain(|item| {
            let detail = item.detail.as_ref();
            detail.is_some_and(|detail| detail.get(SUBAGENT_DETAIL).is_some())
        });
        items
    }
}

#[test]
fn a_subagent_is_recorded_in_a_read_only_chat_of_its_own() {
    let mut s = setup();
    s.feed([
        chunk(MAIN, "I will ask."),
        running("a"),
        message("a", MAIN, "a", "Look around"),
        chunk("a", "Looking."),
        call("a", "a:t1"),
        AgentEvent::ToolCallUpdate {
            session_id: "a".into(),
            tool_call_id: "a:t1".into(),
            status: Some(ToolStatus::Completed),
            title: None,
            content_text: Some("src".into()),
            diff: None,
        },
        announce(
            MAIN,
            "a",
            Some(SubagentState::Idle(Some("end_turn".into()))),
        ),
        message(MAIN, "a", MAIN, "Found it."),
        chunk(MAIN, "Done."),
        finished("end_turn"),
    ]);

    let parent = s.texts(&s.thread);
    let kinds: Vec<ItemKind> = parent.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(
        kinds,
        [
            ItemKind::UserMessage,
            ItemKind::AssistantMessage,
            ItemKind::ToolCall,
            ItemKind::AssistantMessage
        ],
        "nothing of the subagent's session is in its parent's history: {parent:?}"
    );
    let row = &s.rows()[0];
    assert_eq!(row.text, "Subagent: Agent a");
    assert_eq!(row.status, ItemStatus::Completed);
    assert_eq!(row.detail.as_ref().unwrap()[SUBAGENT_REPORT], "Found it.");

    let children = s.children(&s.thread);
    let [(child, status)] = children.as_slice() else {
        panic!("{children:?}")
    };
    assert_eq!(*status, SubagentStatus::Completed);
    assert_eq!(child.title, "Agent a");
    assert_eq!(child.status, ThreadStatus::Idle);
    assert_eq!(child.parent_thread_id.as_ref(), Some(&s.thread.id));
    let own = s.texts(child);
    assert_eq!(own[0], (ItemKind::UserMessage, "Look around".into()));
    assert_eq!(own[1], (ItemKind::AssistantMessage, "Looking.".into()));
    assert_eq!(own[2].0, ItemKind::CommandExecution);
    assert_eq!(own.len(), 3, "{own:?}");

    // Not a chat of its own in any list, and nothing can be sent to it.
    let listed = s.fx.engine.threads(&s.thread.project_id).unwrap();
    assert_eq!(listed.len(), 1);
    let refused = s.fx.engine.begin_turn(&child.id, &s.fx.a, "hello", false);
    assert!(refused.unwrap_err().to_string().contains("read-only"));
}

#[test]
fn partial_and_unknown_messages_leave_the_parents_history_alone() {
    let mut s = setup();
    s.feed([
        chunk("stranger", "not mine"),
        call("stranger", "x"),
        message("stranger", "a", "stranger", "hi"),
        message(MAIN, "nobody", MAIN, "report of nobody"),
        announce("stranger", "b", Some(SubagentState::Running)),
        finished("end_turn"),
    ]);
    assert_eq!(s.texts(&s.thread).len(), 1);
    assert!(s.children(&s.thread).is_empty());
}

#[test]
fn a_subagent_without_an_end_is_closed_with_its_parents_turn() {
    for (reason, ended, row) in [
        ("end_turn", SubagentStatus::Ended, ItemStatus::Completed),
        ("cancelled", SubagentStatus::Stopped, ItemStatus::Failed),
    ] {
        let mut s = setup();
        s.feed([running("a"), call("a", "a:t1"), finished(reason)]);
        let children = s.children(&s.thread);
        assert_eq!(children[0].1, ended, "{reason}");
        assert_eq!(children[0].0.status, ThreadStatus::Idle);
        assert!(
            s.items(&children[0].0)
                .iter()
                .all(|item| item.status != ItemStatus::InProgress)
        );
        assert_eq!(s.rows()[0].status, row);
    }
    // The agent going away ends them too.
    let mut s = setup();
    s.feed([running("a"), AgentEvent::Exited { code: Some(1) }]);
    assert_eq!(s.children(&s.thread)[0].1, SubagentStatus::Failed);
}

#[test]
fn requests_of_subagents_wait_beside_each_other_and_keep_their_name() {
    let mut s = setup();
    s.feed([running("a"), running("b")]);
    s.feed([ask("a", "one"), ask("b", "two")]);
    let open = |s: &Setup| {
        s.recorder
            .permissions()
            .map(|asked| asked.request_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(open(&s), ["one", "two"]);
    assert_eq!(s.recorder.subagent_name("b"), Some("Agent b"));
    assert_eq!(s.recorder.subagent_name(MAIN), None);
    assert_eq!(s.status(), ThreadStatus::NeedsApproval);
    assert_eq!(s.children(&s.thread)[0].1, SubagentStatus::Waiting);

    // What the parent says while they wait answers nothing of theirs.
    s.feed([chunk(MAIN, "waiting"), running("c"), chunk("c", "hi")]);
    assert_eq!(open(&s), ["one", "two"]);
    // The one that goes on was answered; the other still waits.
    s.feed([chunk("b", "thanks")]);
    assert_eq!(open(&s), ["one"]);
    assert_eq!(s.status(), ThreadStatus::NeedsApproval);
    assert_eq!(s.children(&s.thread)[1].1, SubagentStatus::Running);
    s.feed([chunk("a", "thanks")]);
    assert!(open(&s).is_empty());
    assert_eq!(s.status(), ThreadStatus::Running);
}

#[test]
fn a_newer_request_of_one_session_takes_the_older_ones_place() {
    let mut s = setup();
    s.feed([
        running("a"),
        ask("a", "one"),
        ask(MAIN, "mine"),
        ask("a", "two"),
    ]);
    let open: Vec<&str> = s
        .recorder
        .permissions()
        .map(|asked| asked.request_id.as_str())
        .collect();
    assert_eq!(open, ["mine", "two"]);
}

#[test]
fn a_parents_own_request_is_not_answered_by_a_subagents_progress() {
    let mut s = setup();
    s.feed([running("a"), ask(MAIN, "mine"), chunk("a", "still going")]);
    assert_eq!(s.recorder.permissions().count(), 1);
    s.feed([chunk(MAIN, "thanks")]);
    assert_eq!(s.recorder.permissions().count(), 0);
}

#[test]
fn subagents_of_subagents_and_later_turns_keep_their_chats() {
    let mut s = setup();
    s.feed([
        running("a"),
        announce("a", "a2", Some(SubagentState::Running)),
        chunk("a2", "deep"),
        ask("a2", "one"),
    ]);
    assert_eq!(s.recorder.subagent_name("a2"), Some("Agent a2"));
    assert!(s.recorder.is_subagent("a2"));
    s.feed([chunk("a2", "er"), finished("end_turn")]);
    let first = s.children(&s.thread)[0].0.clone();
    let deep = s.children(&first)[0].0.clone();
    assert_eq!(
        s.texts(&deep),
        [(ItemKind::AssistantMessage, "deeper".into())]
    );
    assert_eq!(s.children(&first)[0].1, SubagentStatus::Ended);

    // The next turn's word of the same session goes to the same chat.
    s.recorder = turn(&s.fx, &s.thread);
    s.feed([chunk("a", "back again"), finished("end_turn")]);
    let children = s.children(&s.thread);
    assert_eq!(children.len(), 1);
    assert_eq!(
        s.texts(&first).last().unwrap(),
        &(ItemKind::AssistantMessage, "back again".into())
    );
    assert_eq!(s.rows().len(), 2, "one row per turn it worked in");
}

#[test]
fn deleting_a_chat_deletes_its_subagents_and_a_restart_ends_them() {
    let mut s = setup();
    s.feed([
        running("a"),
        announce("a", "a2", Some(SubagentState::Running)),
    ]);
    let first = s.children(&s.thread)[0].0.clone();
    let deep = s.children(&first)[0].0.clone();
    s.fx.engine.recover_interrupted_runs().unwrap();
    assert_eq!(s.children(&s.thread)[0].1, SubagentStatus::Ended);
    let interrupted = s.fx.engine.interrupted_turns().unwrap();
    assert_eq!(interrupted.len(), 1, "a subagent cannot be continued");
    let store = s.fx.engine.store();
    assert_eq!(store.subagents_of(&first.id).unwrap().len(), 1);
    s.fx.engine.delete_thread(&s.thread.id, false).unwrap();
    for gone in [&first, &deep] {
        assert!(s.fx.engine.store().get_thread(&gone.id).unwrap().is_none());
    }
}

#[test]
fn two_hundred_subagents_add_two_hundred_rows_and_no_listed_chat() {
    let mut s = setup();
    for n in 0..200 {
        let id = format!("a{n}");
        s.feed([running(&id), chunk(&id, "hi")]);
    }
    s.feed([finished("end_turn")]);
    assert_eq!(s.rows().len(), 200);
    assert_eq!(s.fx.engine.threads(&s.thread.project_id).unwrap().len(), 1);
    assert!(s.fx.engine.running_subagents().unwrap().is_empty());
}

#[test]
fn a_subagent_cannot_claim_a_chat_above_it() {
    let mut s = setup();
    s.feed([
        running("a"),
        announce("a", MAIN, Some(SubagentState::Running)),
        announce("a", "a2", Some(SubagentState::Running)),
        announce("a2", "a", Some(SubagentState::Running)),
        announce("a2", MAIN, Some(SubagentState::Running)),
        chunk(MAIN, "still here"),
    ]);
    assert!(!s.recorder.is_subagent(MAIN));
    let first = s.children(&s.thread)[0].0.clone();
    let deep = s.children(&first)[0].0.clone();
    assert!(s.children(&deep).is_empty());
    s.feed([finished("cancelled")]);
    assert!(s.recorder.is_finished());
    assert_eq!(s.status(), ThreadStatus::Idle);
    let said = (ItemKind::AssistantMessage, "still here".to_owned());
    assert!(s.texts(&s.thread).contains(&said));
}

#[test]
fn a_request_of_an_ended_subagent_takes_it_up_again() {
    for deep in [false, true] {
        let mut s = setup();
        let asker = if deep { "a2" } else { "a" };
        s.feed([running("a")]);
        if deep {
            s.feed([announce("a", "a2", Some(SubagentState::Running))]);
        }
        let done = Some(SubagentState::Idle(Some("end_turn".into())));
        s.feed([announce(MAIN, "a", done), ask(asker, "one")]);
        assert_eq!(s.status(), ThreadStatus::NeedsApproval);
        assert_eq!(
            s.recorder.subagent_name(asker),
            Some(&*format!("Agent {asker}"))
        );
        s.feed([chunk(asker, "after the answer"), finished("end_turn")]);
        assert_eq!(s.status(), ThreadStatus::Idle);
        assert!(
            s.fx.engine.running_subagents().unwrap().is_empty(),
            "{deep}"
        );
        let mut chat = s.children(&s.thread)[0].0.clone();
        if deep {
            chat = s.children(&chat)[0].0.clone();
        }
        let said = (ItemKind::AssistantMessage, "after the answer".to_owned());
        assert!(s.texts(&chat).contains(&said), "{deep}");
    }
}

#[test]
fn the_end_of_the_turn_closes_every_live_record() {
    let mut s = setup();
    let own = AgentEvent::PromptFinished {
        session_id: "a".into(),
        stop_reason: "end_turn".into(),
    };
    s.feed([running("a"), own, finished("end_turn")]);
    assert_eq!(s.children(&s.thread)[0].1, SubagentStatus::Ended);
    assert!(s.fx.engine.running_subagents().unwrap().is_empty());
}

#[test]
fn what_those_under_an_ended_subagent_ask_goes_with_it() {
    let done = || Some(SubagentState::Idle(Some("end_turn".into())));
    for end in [announce(MAIN, "a", done()), announce("a", "a2", done())] {
        let mut s = setup();
        s.feed([
            running("a"),
            announce("a", "a2", Some(SubagentState::Running)),
            ask("a2", "one"),
        ]);
        s.feed([end]);
        assert_eq!(s.recorder.permissions().count(), 0);
        assert_eq!(s.status(), ThreadStatus::Running);
    }
}

#[test]
fn nothing_writes_into_or_sends_to_a_subagents_chat() {
    let mut s = setup();
    s.feed([
        running("a"),
        message("a", MAIN, "a", "Look."),
        finished("end_turn"),
    ]);
    let child = s.children(&s.thread)[0].0.clone();
    let before = s.texts(&child);
    let prompt = s.items(&child)[0].clone();
    assert_eq!(prompt.kind, ItemKind::UserMessage);
    let engine = &s.fx.engine;
    let last = s.items(&child).last().unwrap().id.clone();
    let fork = engine.fork_thread(&child.id, Some(&last), "Fork").unwrap();
    let refused = [
        engine.merge_back(&fork.id).err(),
        engine.merge_back(&child.id).err(),
        engine.rewind_thread(&child.id, &prompt.id, false).err(),
        engine.arm_fresh_session(&child.id).err(),
        engine.start_fresh_context(&child.id).err(),
        engine.request_turn(&child.id, "go on", None, None).err(),
        engine
            .request_user_turn(&child.id, "go on", None, None)
            .err(),
        engine
            .watch_item(&child.id, "https://example.com/pr/1")
            .err(),
        engine.move_thread(&child.id, None).err(),
        engine.continue_without_project(&child.id).err(),
        engine
            .choose_chat_folder(&child.id, &std::env::temp_dir())
            .err(),
        engine.turn_into_project(&child.id, None).err(),
    ];
    for (nth, error) in refused.into_iter().enumerate() {
        let error = error.expect("refused").to_string();
        assert!(error.contains("read-only"), "{nth}: {error}");
    }
    assert_eq!(s.texts(&child), before);
}

#[test]
fn a_subagent_works_where_its_parent_does_and_keeps_no_folder() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    let mut s = Setup {
        recorder: turn(&fx, &parent),
        thread: parent,
        fx,
    };
    s.feed([
        running("a"),
        announce("a", "a2", Some(SubagentState::Running)),
        finished("end_turn"),
    ]);
    let child = s.children(&s.thread)[0].0.clone();
    let deep = s.children(&child)[0].0.clone();
    let engine = &s.fx.engine;
    let parent = engine.thread_view(&s.thread.id).unwrap().thread;
    let own = engine.workdir(&parent).unwrap();
    assert!(parent.worktree_path.is_some());
    for chat in [&child, &deep] {
        assert_eq!(chat.worktree_path, None, "no folder of its own is kept");
        assert_eq!(engine.workdir(chat).unwrap(), own);
        assert!(!engine.uses_project_folder(&chat.id).unwrap());
        assert_eq!(
            engine.worktree_env(chat).unwrap(),
            engine.worktree_env(&parent).unwrap()
        );
    }
    assert!(!engine.shares_worktree(&parent).unwrap());
    let beside = engine.create_thread_beside(&deep.id, "Beside").unwrap();
    assert_eq!(beside.worktree_path, parent.worktree_path);

    // A branch checked out from there is the parent's.
    let branch = |chat: &Thread| engine.thread_view(&chat.id).unwrap().thread.branch;
    engine.create_branch(&deep.id, "from-sub", None).unwrap();
    assert_eq!(branch(&parent).as_deref(), Some("from-sub"));
    let old = parent.branch.as_deref().unwrap();
    engine.checkout_branch(&child.id, old).unwrap();
    assert_eq!(branch(&parent).as_deref(), Some(old));
    assert_eq!((branch(&child), branch(&deep)), (None, None));

    // The parent goes elsewhere, and then that folder is removed.
    let elsewhere = own.with_file_name("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let moved = Some(elsewhere.display().to_string());
    engine
        .store()
        .modify_thread(&parent.id, |thread| thread.worktree_path = moved.clone())
        .unwrap();
    assert_eq!(engine.workdir(&deep).unwrap(), elsewhere);
    std::fs::remove_dir(&elsewhere).unwrap();
    assert_eq!(
        engine.workdir(&deep).unwrap(),
        elsewhere,
        "never the checkout"
    );

    let fork = engine.fork_thread(&deep.id, None, "Fork").unwrap();
    assert_eq!(fork.worktree_path, moved);
}

#[test]
fn a_moved_chat_takes_its_subagents_with_it() {
    let mut s = setup();
    s.feed([
        running("a"),
        announce("a", "a2", Some(SubagentState::Running)),
        finished("end_turn"),
    ]);
    let child = s.children(&s.thread)[0].0.clone();
    let deep = s.children(&child)[0].0.clone();
    let engine = &s.fx.engine;
    let fork = engine.fork_thread(&s.thread.id, None, "Fork").unwrap();
    let folder = tempfile::tempdir().unwrap();
    let other = engine.add_project(folder.path()).unwrap();
    engine.move_thread(&s.thread.id, Some(&other.id)).unwrap();
    let project = |id| engine.store().get_thread(id).unwrap().unwrap().project_id;
    for chat in [&s.thread, &child, &deep] {
        assert_eq!(project(&chat.id), other.id);
    }
    assert_eq!(project(&fork.id), s.thread.project_id, "a chat of its own");
}

#[test]
fn a_nested_subagent_of_an_earlier_turn_may_speak_first() {
    let mut s = setup();
    s.feed([
        running("a"),
        announce("a", "a2", Some(SubagentState::Running)),
        finished("end_turn"),
    ]);
    for asks in [true, false] {
        s.recorder = turn(&s.fx, &s.thread);
        if asks {
            s.feed([ask("a2", "one")]);
            assert_eq!(s.recorder.subagent_name("a2"), Some("Agent a2"));
        }
        s.feed([chunk("a2", "later"), finished("end_turn")]);
        let child = s.children(&s.thread)[0].0.clone();
        let deep = s.children(&child)[0].0.clone();
        let said = (ItemKind::AssistantMessage, "later".to_owned());
        let heard = s.texts(&deep);
        assert_eq!(
            heard.iter().filter(|text| **text == said).count(),
            if asks { 1 } else { 2 }
        );
    }
}

#[test]
fn a_rewind_takes_its_turns_subagents_out_of_the_list() {
    let mut s = setup();
    s.feed([running("a"), finished("end_turn")]);
    s.recorder = turn(&s.fx, &s.thread);
    s.feed([running("a"), running("b"), finished("end_turn")]);
    assert_eq!(s.children(&s.thread).len(), 2);
    let prompts: Vec<Item> = s
        .items(&s.thread)
        .into_iter()
        .filter(|item| item.kind == ItemKind::UserMessage)
        .collect();
    let engine = &s.fx.engine;
    engine
        .rewind_thread(&s.thread.id, &prompts[1].id, false)
        .unwrap();
    let names: Vec<_> = s.children(&s.thread);
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].0.title, "Agent a", "it also worked before");
    engine
        .rewind_thread(&s.thread.id, &prompts[0].id, false)
        .unwrap();
    assert!(s.children(&s.thread).is_empty());
    let kept = engine.store().subagents_of(&s.thread.id).unwrap();
    assert_eq!(kept.len(), 2, "rewound, not deleted");
}
