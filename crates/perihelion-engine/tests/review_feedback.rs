//! Review comments on a chat's pull request going back to its agent.

mod common;

use common::Fixture;
use perihelion_engine::Isolation;

#[test]
fn auto_send_needs_a_worktree_and_stays_quiet_while_shipping() {
    let fx = Fixture::new();
    let owned = fx.thread("Add a feature", Isolation::Worktree);
    let shared = fx.thread("Shared", Isolation::ProjectRoot);

    assert!(!fx.engine.review_autosend_enabled(&owned.id).unwrap());
    let error = fx.engine.set_review_autosend(&shared.id, true).unwrap_err();
    assert!(error.to_string().contains("worktree"), "{error}");

    fx.engine.set_review_autosend(&owned.id, true).unwrap();
    assert!(fx.engine.review_autosend_enabled(&owned.id).unwrap());
    // The demo project has no pull request, so nothing is found.
    assert_eq!(fx.engine.watch_review(&owned.id).unwrap(), None);

    // Ship it sends review comments itself.
    fx.engine.start_ship(&owned.id).unwrap();
    assert_eq!(fx.engine.watch_review(&owned.id).unwrap(), None);

    fx.engine.set_review_autosend(&owned.id, false).unwrap();
    assert!(!fx.engine.review_autosend_enabled(&owned.id).unwrap());
}

#[test]
fn sent_comments_are_remembered() {
    let fx = Fixture::new();
    let thread = fx.thread("Fix a bug", Isolation::Worktree);
    assert!(!fx.engine.feedback_sent(&thread.id, "c1").unwrap());
    fx.engine
        .record_feedback_sent(&thread.id, &["c1".to_owned(), "c2".to_owned()])
        .unwrap();
    assert!(fx.engine.feedback_sent(&thread.id, "c1").unwrap());
    assert!(fx.engine.feedback_sent(&thread.id, "c2").unwrap());
    assert!(!fx.engine.feedback_sent(&thread.id, "c3").unwrap());
    // Sending again keeps one copy of each id.
    fx.engine
        .record_feedback_sent(&thread.id, &["c1".to_owned()])
        .unwrap();
    assert!(fx.engine.feedback_sent(&thread.id, "c1").unwrap());
}
