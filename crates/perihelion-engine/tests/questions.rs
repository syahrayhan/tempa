//! A question of the agent, from the request to what the history keeps.

mod common;

use std::time::{Duration, Instant};

use common::Fixture;
use perihelion_acp::{AgentConnection, AgentEvent, Answer, Answers};
use perihelion_core::{Item, ItemKind, ItemStatus, Thread, ThreadStatus};
use perihelion_engine::{
    AnswerFiles, Isolation, QuestionOutcome, QuestionRecord, QuestionState, TurnRecorder,
};

struct Asked {
    fx: Fixture,
    thread: Thread,
    connection: AgentConnection,
    events: async_channel::Receiver<AgentEvent>,
    recorder: TurnRecorder,
    request: String,
}

fn next(events: &async_channel::Receiver<AgentEvent>) -> AgentEvent {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(event) = events.try_recv() {
            return event;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A turn whose prompt makes the mock agent ask, up to the question.
fn ask(prompt: &str) -> Asked {
    let fx = Fixture::new();
    let thread = fx.thread("Asking", Isolation::ProjectRoot);
    let workdir = fx.engine.workdir(&thread).unwrap();
    let (connection, events) = fx.engine.connect(&fx.a, &workdir).unwrap();
    let plan = fx
        .engine
        .begin_turn(&thread.id, &fx.a, prompt, false)
        .unwrap();
    let mut recorder = fx.engine.recorder(&plan);
    connection.new_session(workdir).unwrap();
    let request = loop {
        let event = next(&events);
        recorder.apply(&event);
        match event {
            AgentEvent::SessionStarted { session_id } => {
                connection.prompt(&session_id, &plan.prompt_text).unwrap();
            }
            AgentEvent::Question { request_id, .. } => break request_id,
            _ => {}
        }
    };
    Asked {
        fx,
        thread,
        connection,
        events,
        recorder,
        request,
    }
}

impl Asked {
    fn status(&self) -> ThreadStatus {
        let store = self.fx.engine.store();
        store.get_thread(&self.thread.id).unwrap().unwrap().status
    }

    fn question_item(&self) -> Item {
        let store = self.fx.engine.store();
        let items = store.list_items(&self.thread.id).unwrap();
        items
            .into_iter()
            .find(|item| item.kind == ItemKind::Question)
            .expect("a question item")
    }

    fn finish(&mut self) {
        while !self.recorder.is_finished() {
            let event = next(&self.events);
            self.recorder.apply(&event);
        }
    }
}

fn typed(id: &str, text: &str) -> (String, Answer) {
    let answer = Answer {
        chosen: Vec::new(),
        text: Some(text.into()),
    };
    (id.into(), answer)
}

#[test]
fn an_answer_is_kept_in_the_history_and_a_secret_is_not() {
    let mut asked = ask("askform");
    assert_eq!(asked.status(), ThreadStatus::NeedsApproval);
    let item = asked.question_item();
    assert_eq!(item.status, ItemStatus::InProgress);
    assert!(item.text.starts_with("Input requested"), "{}", item.text);

    let answers: Answers = [
        typed("name", "limiter"),
        typed("token", "hunter2"),
        (
            "stores".into(),
            Answer {
                chosen: vec!["a".into(), "b".into()],
                text: None,
            },
        ),
    ]
    .into_iter()
    .collect();
    asked
        .connection
        .respond_question(&asked.request, Some(&answers))
        .unwrap();
    let outcome = QuestionOutcome::Answered {
        answers: &answers,
        files: &AnswerFiles::new(),
    };
    assert_eq!(
        asked.recorder.close_question(&asked.request, outcome).len(),
        1
    );
    assert_eq!(asked.status(), ThreadStatus::Running);
    // It is closed once.
    let again = asked
        .recorder
        .close_question(&asked.request, QuestionOutcome::Dismissed);
    assert!(again.is_empty());

    let item = asked.question_item();
    assert_eq!(item.status, ItemStatus::Completed);
    assert!(item.text.starts_with("Answered questions"), "{}", item.text);
    assert!(item.text.contains("Answer: limiter"), "{}", item.text);
    assert!(item.text.contains("Answer: (hidden)"), "{}", item.text);
    let record = QuestionRecord::of(&item).unwrap();
    assert_eq!(record.state, QuestionState::Answered);
    assert!(!format!("{item:?}").contains("hunter2"));
    asked.finish();
}

#[test]
fn a_stopped_turn_leaves_the_question_not_answered() {
    let mut asked = ask("askone");
    asked.recorder.stop_requested(true);
    let session = asked
        .recorder
        .questions()
        .next()
        .unwrap()
        .session_id
        .clone();
    asked.connection.cancel(&session.unwrap()).unwrap();
    asked.finish();
    assert_eq!(asked.recorder.questions().count(), 0);
    assert_eq!(asked.status(), ThreadStatus::Idle);
    let item = asked.question_item();
    assert_eq!(item.status, ItemStatus::Failed);
    let record = QuestionRecord::of(&item).unwrap();
    assert_eq!(record.state, QuestionState::Withdrawn);
}

#[test]
fn a_dismissed_question_says_so_and_one_taken_back_ends() {
    let mut asked = ask("askone");
    asked
        .connection
        .respond_question(&asked.request, None)
        .unwrap();
    asked
        .recorder
        .close_question(&asked.request, QuestionOutcome::Dismissed);
    let item = asked.question_item();
    assert!(item.text.starts_with("Question dismissed"), "{}", item.text);
    asked.finish();

    let mut asked = ask("askback");
    asked.finish();
    let record = QuestionRecord::of(&asked.question_item()).unwrap();
    assert_eq!(record.state, QuestionState::Withdrawn);
}

#[test]
fn files_of_an_answer_go_with_the_messages_and_the_chat() {
    let mut asked = ask("askone");
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("notes.txt");
    std::fs::write(&file, "limits").unwrap();
    let files: AnswerFiles = [("question_0".to_owned(), vec![file.clone()])].into();
    let engine = asked.fx.engine.clone();
    let kept = engine.keep_answer_files(&asked.thread.id, &files).unwrap();
    let copy = kept["question_0"][0].clone();
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "limits");

    let answers: Answers = [typed("question_0", "see the notes")].into_iter().collect();
    asked
        .connection
        .respond_question(&asked.request, Some(&answers))
        .unwrap();
    let outcome = QuestionOutcome::Answered {
        answers: &answers,
        files: &kept,
    };
    asked.recorder.close_question(&asked.request, outcome);
    let record = QuestionRecord::of(&asked.question_item()).unwrap();
    assert_eq!(record.entries[0].files, std::slice::from_ref(&copy));
    asked.finish();

    // Rewinding past the message takes them; the user's own file stays.
    let prompt = engine
        .store()
        .list_items(&asked.thread.id)
        .unwrap()
        .into_iter()
        .find(|item| item.kind == ItemKind::UserMessage)
        .unwrap();
    engine
        .rewind_thread(&asked.thread.id, &prompt.id, false)
        .unwrap();
    assert!(!copy.exists() && file.exists());

    let again = engine.keep_answer_files(&asked.thread.id, &files).unwrap();
    engine.delete_thread(&asked.thread.id, false).unwrap();
    assert!(!again["question_0"][0].exists() && file.exists());

    let other = engine.create_thread(&asked.thread.project_id, "Other", Isolation::ProjectRoot);
    let other = other.unwrap();
    let kept = engine.keep_answer_files(&other.id, &files).unwrap();
    engine.remove_project(&other.project_id).unwrap();
    assert!(!kept["question_0"][0].exists() && file.exists());
}

#[test]
fn a_fork_and_a_merge_keep_their_own_copies_of_answer_files() {
    let mut asked = ask("askone");
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("notes.txt");
    std::fs::write(&file, "limits").unwrap();
    let files: AnswerFiles = [("question_0".to_owned(), vec![file])].into();
    let engine = asked.fx.engine.clone();
    let kept = engine.keep_answer_files(&asked.thread.id, &files).unwrap();
    let answers: Answers = [typed("question_0", "see the notes")].into_iter().collect();
    asked
        .connection
        .respond_question(&asked.request, Some(&answers))
        .unwrap();
    let outcome = QuestionOutcome::Answered {
        answers: &answers,
        files: &kept,
    };
    asked.recorder.close_question(&asked.request, outcome);
    asked.finish();

    let question_of = |thread| {
        let item = engine
            .store()
            .list_items(thread)
            .unwrap()
            .into_iter()
            .rfind(|item| item.kind == ItemKind::Question)
            .unwrap();
        let path = QuestionRecord::of(&item).unwrap().entries[0].files[0].clone();
        assert!(item.text.contains(path.to_str().unwrap()), "{}", item.text);
        (item, path)
    };
    let fork = engine.fork_thread(&asked.thread.id, None, "Fork").unwrap();
    let (mut item, forked) = question_of(&fork.id);
    assert!(forked.to_str().unwrap().contains(&fork.id.to_string()));

    // The fork's own work: an item of one of its runs.
    let mut run = engine
        .store()
        .latest_run(&asked.thread.id)
        .unwrap()
        .unwrap();
    run.id = perihelion_core::RunId::generate();
    run.thread_id = fork.id.clone();
    run.ordinal = 99;
    engine.store().insert_run(&run).unwrap();
    item.id = perihelion_core::ItemId::generate();
    item.run_id = Some(run.id);
    item.run_ordinal = run.ordinal;
    engine.store().insert_item(&item).unwrap();
    engine.merge_back(&fork.id).unwrap();
    let (_, merged) = question_of(&asked.thread.id);
    assert_ne!(merged, forked);
    assert!(
        merged
            .to_str()
            .unwrap()
            .contains(&asked.thread.id.to_string())
    );

    engine.delete_thread(&fork.id, false).unwrap();
    assert!(!forked.exists());
    assert_eq!(std::fs::read_to_string(&merged).unwrap(), "limits");
}
