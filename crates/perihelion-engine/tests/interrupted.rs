//! A turn that Perihelion's closing cut off can be continued instead of retyped.

mod common;

use common::Fixture;
use perihelion_engine::{Isolation, continue_prompt};

#[test]
fn a_cut_off_turn_is_remembered_until_a_new_turn_or_a_dismissal() {
    let fx = Fixture::new();
    let thread = fx.thread("Docs", Isolation::Worktree);
    let idle = fx.thread("Idle", Isolation::ProjectRoot);
    assert!(fx.engine.interrupted_turns().unwrap().is_empty());

    // A turn begins and Perihelion dies before it ends.
    fx.engine
        .begin_turn(&thread.id, &fx.a, "write the docs\nfor the parser", false)
        .unwrap();
    assert_eq!(fx.engine.recover_interrupted_runs().unwrap(), 1);
    let turns = fx.engine.interrupted_turns().unwrap();
    assert_eq!(turns.len(), 1);
    let turn = &turns[0];
    assert_eq!(turn.thread_id, thread.id);
    assert_eq!(turn.request, "write the docs\nfor the parser");
    assert_eq!(turn.provider, fx.a.provider);
    assert_eq!(turn.model, fx.a.model);
    assert!(fx.engine.interrupted_turn(&idle.id).unwrap().is_none());

    let prompt = continue_prompt(turn);
    assert!(prompt.contains("Continue where you left off"), "{prompt}");
    assert!(
        prompt.contains("> write the docs\n> for the parser\n"),
        "{prompt}"
    );

    // A new turn in the chat supersedes it.
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, &prompt);
    assert!(fx.engine.interrupted_turn(&thread.id).unwrap().is_none());

    // Dismissing forgets it too, and a chat archived since drops out.
    fx.engine
        .begin_turn(&idle.id, &fx.b, "tidy up", false)
        .unwrap();
    fx.engine.recover_interrupted_runs().unwrap();
    assert!(fx.engine.interrupted_turn(&idle.id).unwrap().is_some());
    fx.engine.forget_interrupted_turn(&idle.id).unwrap();
    assert!(fx.engine.interrupted_turns().unwrap().is_empty());

    fx.engine
        .begin_turn(&idle.id, &fx.b, "tidy up again", false)
        .unwrap();
    fx.engine.recover_interrupted_runs().unwrap();
    fx.engine.archive_thread(&idle.id, false).unwrap();
    assert!(fx.engine.interrupted_turns().unwrap().is_empty());
}

#[test]
fn a_long_request_is_cut_in_the_prompt() {
    let turn = perihelion_engine::InterruptedTurn {
        thread_id: "t".to_owned().into(),
        run_id: "r".to_owned().into(),
        request: "x".repeat(5_000),
        provider: "claude-code".into(),
        model: String::new(),
        interrupted_at: 0,
        recoveries: 1,
        awaiting_approval: false,
    };
    let prompt = continue_prompt(&turn);
    assert!(prompt.contains("(cut; the full request is earlier in this chat)"));
    assert!(prompt.len() < 4_600, "{}", prompt.len());
    let empty = perihelion_engine::InterruptedTurn {
        request: "  ".into(),
        ..turn
    };
    assert!(!continue_prompt(&empty).contains("My request was"));
}

#[test]
fn a_chat_that_keeps_crashing_waits_for_the_user() {
    let fx = Fixture::new();
    let thread = fx.thread("Docs", Isolation::ProjectRoot);
    let crash = |text: &str| {
        fx.engine
            .begin_turn(&thread.id, &fx.a, text, false)
            .unwrap();
        fx.engine.recover_interrupted_runs().unwrap();
        fx.engine.interrupted_turn(&thread.id).unwrap().unwrap()
    };

    let mut turn = crash("write the docs");
    for restart in 2..=4 {
        assert!(fx.engine.resumes_by_itself(&turn), "{turn:?}");
        // Continuing crashes again.
        turn = crash(&continue_prompt(&turn));
        assert_eq!(turn.recoveries, restart);
    }
    assert!(!fx.engine.resumes_by_itself(&turn));

    // A new request starts over, and so does a turn that ends.
    assert_eq!(crash("do something else").recoveries, 1);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "and finish");
    assert_eq!(crash("again").recoveries, 1);
}
