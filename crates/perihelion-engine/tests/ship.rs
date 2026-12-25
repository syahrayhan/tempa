//! Ship it: from a worktree chat to a merged pull request.

mod common;

use common::Fixture;
use perihelion_engine::{CiWatch, Isolation, ShipStep};

#[test]
fn shipping_needs_a_worktree_and_a_github_remote() {
    let fx = Fixture::new();
    let owned = fx.thread("Add a feature", Isolation::Worktree);
    let shared = fx.thread("Shared", Isolation::ProjectRoot);

    assert_eq!(fx.engine.ship_state(&owned.id).unwrap(), None);
    assert_eq!(fx.engine.ship_step(&owned.id).unwrap(), ShipStep::Off);

    let error = fx.engine.start_ship(&shared.id).unwrap_err();
    assert!(error.to_string().contains("worktree"), "{error}");
    assert!(!fx.engine.shipping(&shared.id).unwrap());

    fx.engine.start_ship(&owned.id).unwrap();
    assert!(fx.engine.shipping(&owned.id).unwrap());
    let state = fx.engine.ship_state(&owned.id).unwrap().unwrap();
    assert!(state.active);

    // The demo project has no GitHub remote, so shipping stops and says why.
    match fx.engine.ship_step(&owned.id).unwrap() {
        ShipStep::Stopped(why) => assert!(why.contains("GitHub"), "{why}"),
        other => panic!("{other:?}"),
    }
    let state = fx.engine.ship_state(&owned.id).unwrap().unwrap();
    assert!(!state.active);
    assert!(state.note.contains("GitHub"), "{}", state.note);
    assert_eq!(fx.engine.ship_step(&owned.id).unwrap(), ShipStep::Off);
}

#[test]
fn shipping_turns_the_ci_watch_off_and_can_be_stopped() {
    let fx = Fixture::new();
    let thread = fx.thread("Fix a bug", Isolation::Worktree);
    fx.engine.set_ci_autofix(&thread.id, true).unwrap();
    fx.engine.start_ship(&thread.id).unwrap();
    // Ship it sends its own CI fixes, so auto-fix stays quiet meanwhile.
    assert_eq!(fx.engine.watch_ci(&thread.id).unwrap(), CiWatch::Off);

    fx.engine
        .record_ship_fix_sent(&thread.id, "abc:test")
        .unwrap();
    fx.engine
        .record_ship_fix_sent(&thread.id, "abc:test")
        .unwrap();
    fx.engine.stop_ship(&thread.id).unwrap();
    assert!(!fx.engine.shipping(&thread.id).unwrap());
    assert_eq!(
        fx.engine.ship_state(&thread.id).unwrap().unwrap().note,
        "Stopped."
    );
    assert_eq!(
        fx.engine.watch_ci(&thread.id).unwrap(),
        CiWatch::NoPullRequest
    );
}
