//! Forking a thread and merging the fork back into its parent.

mod common;

use common::Fixture;
use perihelion_core::{HandoffStrategy, ItemKind, RunStatus};
use perihelion_engine::Isolation;

#[test]
fn fork_copies_history_and_shares_the_workdir() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "parent request one");
    driver.turn(&parent, &fx.a, "parent request two");
    let parent_view = fx.engine.thread_view(&parent.id).unwrap();

    let child = fx
        .engine
        .fork_thread(&parent.id, None, "Experiment")
        .unwrap();
    assert_eq!(child.parent_thread_id.as_ref(), Some(&parent.id));
    assert_eq!(
        child.forked_from_item_id.as_ref(),
        parent_view.items.last().map(|i| &i.id)
    );
    assert_eq!(child.worktree_path, parent.worktree_path);
    assert_eq!(child.branch, parent.branch);
    assert_eq!(
        fx.engine.workdir(&child).unwrap(),
        fx.engine.workdir(&parent).unwrap()
    );
    assert_eq!(fx.engine.threads(&fx.project.id).unwrap().len(), 2);

    let child_view = fx.engine.thread_view(&child.id).unwrap();
    assert_eq!(child_view.items.len(), parent_view.items.len());
    for (copy, original) in child_view.items.iter().zip(&parent_view.items) {
        assert_ne!(copy.id, original.id, "copies get fresh ids");
        assert_eq!(
            (copy.kind, &copy.text, copy.run_ordinal),
            (original.kind, &original.text, original.run_ordinal)
        );
        assert_eq!(copy.thread_id, child.id);
        assert!(copy.run_id.is_none());
    }
    assert!(child_view.sessions.is_empty());

    // A fork from an earlier item only inherits what came before it.
    let first_user = &parent_view.items[0];
    let early = fx
        .engine
        .fork_thread(&parent.id, Some(&first_user.id), "Early")
        .unwrap();
    assert_eq!(early.forked_from_item_id.as_ref(), Some(&first_user.id));
    let early_items = fx.engine.thread_view(&early.id).unwrap().items;
    assert_eq!(early_items.len(), 1);
    assert_eq!(early_items[0].text, "parent request one");

    // An item of another thread is refused and leaves no half-made fork behind.
    let stranger = fx.thread("Stranger", Isolation::ProjectRoot);
    let before = fx.engine.threads(&fx.project.id).unwrap().len();
    assert!(
        fx.engine
            .fork_thread(&stranger.id, Some(&first_user.id), "Bad")
            .is_err()
    );
    assert_eq!(fx.engine.threads(&fx.project.id).unwrap().len(), before);

    // Forking an empty thread gives an empty fork.
    let empty = fx
        .engine
        .fork_thread(&stranger.id, None, "From nothing")
        .unwrap();
    assert!(empty.forked_from_item_id.is_none());
    assert!(fx.engine.thread_view(&empty.id).unwrap().items.is_empty());
}

#[test]
fn merge_back_appends_the_forks_work_and_triggers_a_full_handoff() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "parent request one");
    driver.turn(&parent, &fx.a, "parent request two");
    let child = fx
        .engine
        .fork_thread(&parent.id, None, "Experiment")
        .unwrap();

    // The fork's first turn: a new provider session, so the copied history is handed over.
    let child_turn = driver.turn(&child, &fx.a, "child experiment request");
    assert_eq!(
        child_turn.plan.run.ordinal, 3,
        "after the ordinals the copied history carries"
    );
    let handoff = child_turn.plan.handoff.as_ref().expect("fork handoff");
    assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
    assert_eq!((handoff.covered_run_from, handoff.covered_run_to), (1, 2));
    assert!(child_turn.plan.prompt_text.contains("parent request one"));

    let parent_before = fx.engine.thread_view(&parent.id).unwrap();
    let child_view = fx.engine.thread_view(&child.id).unwrap();
    let produced: Vec<_> = child_view
        .items
        .iter()
        .filter(|i| i.run_id.is_some() && i.kind != ItemKind::HandoffMarker)
        .collect();
    assert!(produced.len() >= 5);

    let merged = fx.engine.merge_back(&child.id).unwrap();
    assert_eq!(merged.parent_thread_id, parent.id);
    assert_eq!(merged.items_added, produced.len());

    let parent_after = fx.engine.thread_view(&parent.id).unwrap();
    assert_eq!(
        parent_after.items.len(),
        parent_before.items.len() + produced.len() + 1
    );
    let appended = &parent_after.items[parent_before.items.len()..];
    let texts: Vec<_> = appended[..produced.len()]
        .iter()
        .map(|i| (&i.kind, &i.text))
        .collect();
    let expected: Vec<_> = produced.iter().map(|i| (&i.kind, &i.text)).collect();
    assert_eq!(texts, expected);
    let marker = appended.last().unwrap();
    assert_eq!(marker.kind, ItemKind::HandoffMarker);
    assert!(
        marker.text.contains("Merged") && marker.text.contains("Experiment"),
        "{}",
        marker.text
    );
    assert_eq!(marker.detail.as_ref().unwrap()["kind"], "merge_back");
    assert_eq!(
        marker.detail.as_ref().unwrap()["child_thread_id"],
        child.id.as_str()
    );

    // One new completed run in the parent.
    let runs = fx.engine.store().list_runs(&parent.id).unwrap();
    assert_eq!(runs.len(), 3);
    let merge_run = runs.last().unwrap();
    assert_eq!(
        (merge_run.ordinal, merge_run.status),
        (3, RunStatus::Completed)
    );
    assert!(
        appended
            .iter()
            .all(|i| i.run_id.as_ref() == Some(&merge_run.id) && i.run_ordinal == 3)
    );
    // The child is untouched.
    assert_eq!(
        fx.engine.thread_view(&child.id).unwrap().items.len(),
        child_view.items.len()
    );

    // The parent's next turn is not a delta, although its native session is alive.
    let next = driver.turn(&parent, &fx.a, "parent continues");
    assert!(!next.plan.needs_new_native_session);
    let handoff = next.plan.handoff.as_ref().expect("merge-back handoff");
    assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
    assert_eq!((handoff.covered_run_from, handoff.covered_run_to), (1, 3));
    assert!(next.plan.prompt_text.contains("child experiment request"));
    assert!(
        next.plan
            .prompt_text
            .ends_with("User message:\nparent continues")
    );
    assert_eq!(next.plan.run.ordinal, 4);

    // The flag is cleared once the turn finished.
    let after = driver.turn(&parent, &fx.a, "and on");
    assert!(after.plan.handoff.is_none());
}

#[test]
fn merging_a_fork_that_did_nothing_changes_nothing() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "parent request");
    let child = fx
        .engine
        .fork_thread(&parent.id, None, "Idle fork")
        .unwrap();
    let before = fx.engine.thread_view(&parent.id).unwrap().items.len();

    let merged = fx.engine.merge_back(&child.id).unwrap();
    assert_eq!(merged.items_added, 0);
    assert_eq!(
        fx.engine.thread_view(&parent.id).unwrap().items.len(),
        before
    );
    let next = driver.turn(&parent, &fx.a, "go on");
    assert!(
        next.plan.handoff.is_none(),
        "nothing was merged, so nothing to hand over"
    );
}

#[test]
fn only_forks_can_be_merged() {
    let fx = Fixture::new();
    let thread = fx.thread("Plain", Isolation::ProjectRoot);
    assert!(matches!(
        fx.engine.merge_back(&thread.id),
        Err(perihelion_engine::Error::Invalid(_))
    ));
}

#[test]
fn a_busy_parent_refuses_the_merge() {
    let fx = Fixture::new();
    let parent = fx.thread("Busy", Isolation::ProjectRoot);
    let child = fx.engine.fork_thread(&parent.id, None, "Fork").unwrap();
    let mut driver = fx.driver();
    driver.turn(&child, &fx.a, "work in the fork");
    // A turn that is planned but not finished leaves the parent running.
    let _plan = fx
        .engine
        .begin_turn(&parent.id, &fx.b, "busy", false)
        .unwrap();
    assert!(fx.engine.merge_back(&child.id).is_err());
}

#[test]
fn archiving_a_fork_keeps_the_shared_worktree_until_the_last_thread_goes() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    let child = fx.engine.fork_thread(&parent.id, None, "Fork").unwrap();
    let path = std::path::PathBuf::from(parent.worktree_path.clone().unwrap());

    fx.engine.archive_thread(&child.id, true).unwrap();
    assert!(path.exists(), "the parent still uses the worktree");
    fx.engine.archive_thread(&parent.id, true).unwrap();
    assert!(!path.exists());
}
