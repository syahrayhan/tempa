//! PR watch with CI auto-fix, and threads started from an issue.

mod common;

use common::Fixture;
use perihelion_engine::{CiWatch, Isolation};
use perihelion_git::{IssueInfo, PrHost};

#[test]
fn auto_fix_is_per_thread_and_needs_a_worktree() {
    let fx = Fixture::new();
    let owned = fx.thread("Owned", Isolation::Worktree);
    let shared = fx.thread("Shared", Isolation::ProjectRoot);
    assert!(owned.worktree_path.is_some());

    assert!(!fx.engine.ci_autofix_enabled(&owned.id).unwrap());
    assert_eq!(fx.engine.watch_ci(&owned.id).unwrap(), CiWatch::Off);

    fx.engine.set_ci_autofix(&owned.id, true).unwrap();
    assert!(fx.engine.ci_autofix_enabled(&owned.id).unwrap());
    assert!(!fx.engine.ci_autofix_enabled(&shared.id).unwrap());

    let error = fx.engine.set_ci_autofix(&shared.id, true).unwrap_err();
    assert!(error.to_string().contains("worktree"), "{error}");
    // Turning it off is always allowed.
    fx.engine.set_ci_autofix(&shared.id, false).unwrap();

    // The demo project has no GitHub remote, so there is no PR to watch.
    assert_eq!(
        fx.engine.watch_ci(&owned.id).unwrap(),
        CiWatch::NoPullRequest
    );
    assert_eq!(fx.engine.ci_fix_now(&owned.id).unwrap(), None);

    fx.engine.set_ci_autofix(&owned.id, false).unwrap();
    assert_eq!(fx.engine.watch_ci(&owned.id).unwrap(), CiWatch::Off);
}

#[test]
fn recording_a_sent_fix_is_idempotent() {
    let fx = Fixture::new();
    let thread = fx.thread("Owned", Isolation::Worktree);
    fx.engine.set_ci_autofix(&thread.id, true).unwrap();
    fx.engine
        .record_ci_fix_sent(&thread.id, "abc:test")
        .unwrap();
    fx.engine
        .record_ci_fix_sent(&thread.id, "abc:test")
        .unwrap();
    // Still on after recording; the record survives a toggle.
    assert!(fx.engine.ci_autofix_enabled(&thread.id).unwrap());
    fx.engine.set_ci_autofix(&thread.id, true).unwrap();
    assert!(fx.engine.ci_autofix_enabled(&thread.id).unwrap());
}

#[test]
fn an_issue_starts_a_titled_thread_with_its_prompt() {
    let fx = Fixture::new();
    let issue = IssueInfo {
        host: PrHost::GitHub,
        number: 12,
        title: "Crash on start ".into(),
        url: "https://github.com/o/r/issues/12".into(),
        body: "Open the app, it crashes.".into(),
        labels: vec!["bug".into()],
        closed: false,
        facts: Default::default(),
    };
    let (thread, prompt) = fx
        .engine
        .start_issue_thread(&fx.project.id, &issue)
        .unwrap();
    assert_eq!(thread.title, "#12 Crash on start");
    // Worktrees are the default for new threads.
    assert!(thread.worktree_path.is_some());
    assert!(prompt.contains("Open the app, it crashes."));
    assert!(prompt.contains("issue #12"));
    assert_eq!(fx.engine.threads(&fx.project.id).unwrap().len(), 1);
}
