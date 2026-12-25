//! Best-of-N comparisons: one task, several agents, one worktree each.

mod common;

use std::path::PathBuf;

use common::Fixture;
use perihelion_core::ThreadStatus;

#[test]
fn a_comparison_gives_every_agent_its_own_worktree() {
    let fx = Fixture::new();
    let comparison = fx
        .engine
        .start_comparison(
            &fx.project.id,
            "Add a greeting\nwith details",
            &[fx.a.clone(), fx.b.clone()],
            None,
        )
        .unwrap();
    assert_eq!(comparison.prompt, "Add a greeting\nwith details");
    assert_eq!(comparison.candidates.len(), 2);
    assert!(comparison.winner.is_none());

    let threads: Vec<_> = comparison
        .candidates
        .iter()
        .map(|c| fx.engine.store().get_thread(&c.thread_id).unwrap().unwrap())
        .collect();
    let dirs: Vec<PathBuf> = threads
        .iter()
        .map(|t| fx.engine.workdir(t).unwrap())
        .collect();
    assert_ne!(dirs[0], dirs[1], "candidates never share a checkout");
    for (thread, candidate) in threads.iter().zip(&comparison.candidates) {
        assert!(thread.worktree_path.is_some());
        assert!(thread.title.starts_with("Add a greeting \u{b7} "));
        assert!(thread.title.ends_with(&candidate.agent_label));
        let found = fx.engine.comparison_for_thread(&thread.id).unwrap();
        assert_eq!(found.as_ref(), Some(&comparison));
    }
    assert_eq!(fx.engine.threads(&fx.project.id).unwrap().len(), 2);

    // Work in one worktree shows up in its status only.
    std::fs::write(dirs[0].join("greeting.txt"), "hello\nworld\n").unwrap();
    let status = fx.engine.comparison_status(&comparison).unwrap();
    assert_eq!(status.len(), 2);
    assert_eq!(status[0].files_changed, 1);
    assert_eq!(status[0].additions, 2);
    assert_eq!(status[1].files_changed, 0);
}

#[test]
fn picking_a_winner_archives_the_others_and_keeps_their_work() {
    let fx = Fixture::new();
    let comparison = fx
        .engine
        .start_comparison(&fx.project.id, "Task", &[fx.a.clone(), fx.b.clone()], None)
        .unwrap();
    let winner = comparison.candidates[0].thread_id.clone();
    let loser = comparison.candidates[1].thread_id.clone();
    let loser_thread = fx.engine.store().get_thread(&loser).unwrap().unwrap();
    let loser_dir = fx.engine.workdir(&loser_thread).unwrap();
    std::fs::write(loser_dir.join("attempt.txt"), "kept\n").unwrap();

    // A candidate still at work blocks the pick.
    let mut busy = loser_thread.clone();
    busy.status = ThreadStatus::Running;
    fx.engine.store().update_thread(&busy).unwrap();
    assert!(
        fx.engine
            .pick_comparison_winner(&comparison.id, &winner)
            .is_err()
    );
    fx.engine.store().update_thread(&loser_thread).unwrap();

    // A thread from outside the comparison can't win it.
    let outsider = fx.thread("Outsider", perihelion_engine::Isolation::ProjectRoot);
    assert!(
        fx.engine
            .pick_comparison_winner(&comparison.id, &outsider.id)
            .is_err()
    );

    let pick = fx
        .engine
        .pick_comparison_winner(&comparison.id, &winner)
        .unwrap();
    assert_eq!(pick.archived, vec![loser.clone()]);
    assert_eq!(pick.comparison.winner.as_ref(), Some(&winner));
    let stored = fx.engine.comparison(&comparison.id).unwrap().unwrap();
    assert_eq!(stored.winner.as_ref(), Some(&winner));

    let live: Vec<_> = fx
        .engine
        .threads(&fx.project.id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert!(live.contains(&winner));
    assert!(!live.contains(&loser));
    assert_eq!(
        std::fs::read_to_string(loser_dir.join("attempt.txt")).unwrap(),
        "kept\n",
        "the archived candidate's worktree stays on disk"
    );
}

#[test]
fn bad_comparisons_leave_nothing_behind() {
    let fx = Fixture::new();
    let engine = &fx.engine;

    assert!(
        engine
            .start_comparison(&fx.project.id, "Task", std::slice::from_ref(&fx.a), None)
            .is_err()
    );
    assert!(
        engine
            .start_comparison(&fx.project.id, "Task", &[fx.a.clone(), fx.a.clone()], None)
            .is_err()
    );
    assert!(
        engine
            .start_comparison(&fx.project.id, "   ", &[fx.a.clone(), fx.b.clone()], None)
            .is_err()
    );
    assert!(engine.threads(&fx.project.id).unwrap().is_empty());

    // A folder that isn't a git repository can't give each agent a worktree.
    let plain = fx._tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let project = engine.add_project(&plain).unwrap();
    let error = engine
        .start_comparison(&project.id, "Task", &[fx.a.clone(), fx.b.clone()], None)
        .unwrap_err();
    assert!(error.to_string().contains("git repository"), "{error}");
    assert!(engine.threads(&project.id).unwrap().is_empty());
}
