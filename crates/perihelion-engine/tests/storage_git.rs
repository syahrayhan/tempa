//! Storage stats, worktree pruning and the per-file git helpers.

mod common;

use common::{Fixture, git};
use perihelion_engine::Isolation;
use perihelion_git::ChangeKind;

#[test]
fn storage_stats_count_worktrees_and_pruning_keeps_live_and_dirty_ones() {
    let fx = Fixture::new();
    assert_eq!(fx.engine.data_dir(), fx.data_dir);
    assert_eq!(fx.engine.storage_stats().unwrap().worktree_count, 0);

    let live = fx.thread("Live", Isolation::Worktree);
    let gone = fx.thread("Gone", Isolation::Worktree);
    let dirty = fx.thread("Dirty", Isolation::Worktree);
    let gone_dir = std::path::PathBuf::from(gone.worktree_path.clone().unwrap());
    let dirty_dir = std::path::PathBuf::from(dirty.worktree_path.clone().unwrap());

    let stats = fx.engine.storage_stats().unwrap();
    assert_eq!(stats.worktree_count, 3);
    assert!(stats.worktrees_bytes > 0);
    assert_eq!(stats.data_dir, fx.data_dir);

    let later = perihelion_core::now_ms() + 2 * 60 * 60 * 1000;
    let prune = || {
        fx.engine
            .prune_unused_worktrees(&[], later)
            .unwrap()
            .removed
    };
    // Nothing is unused yet.
    assert_eq!(prune(), 0);

    // Archive without removing the worktrees; one of them also gets dirty.
    fx.engine.archive_thread(&gone.id, false).unwrap();
    fx.engine.archive_thread(&dirty.id, false).unwrap();
    std::fs::write(dirty_dir.join("scratch.txt"), "work in progress").unwrap();

    assert_eq!(prune(), 1);
    assert!(!gone_dir.exists());
    assert!(dirty_dir.exists());
    assert!(
        std::path::Path::new(live.worktree_path.as_deref().unwrap()).exists(),
        "live worktree stays"
    );
    assert_eq!(fx.engine.storage_stats().unwrap().worktree_count, 2);
}

#[test]
fn stage_unstage_discard_and_commit_staged() {
    let fx = Fixture::new();
    let thread = fx.thread("Git helpers", Isolation::Worktree);
    let dir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());

    std::fs::write(dir.join("a.txt"), "a").unwrap();
    std::fs::write(dir.join("b.txt"), "b").unwrap();

    fx.engine.stage_file(&thread.id, "a.txt").unwrap();
    assert!(git(&dir, &["status", "--porcelain"]).contains("A  a.txt"));
    fx.engine.unstage_file(&thread.id, "a.txt").unwrap();
    assert!(git(&dir, &["status", "--porcelain"]).contains("?? a.txt"));

    // Commit only what is staged: b.txt stays out of the commit.
    fx.engine.stage_file(&thread.id, "a.txt").unwrap();
    let sha = fx.engine.commit_staged(&thread.id, "add a").unwrap();
    assert!(!sha.is_empty());
    let changes = fx.engine.changes(&thread.id).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "b.txt");
    assert_eq!(changes[0].kind, ChangeKind::Untracked);

    fx.engine.discard_file(&thread.id, "b.txt").unwrap();
    assert!(!dir.join("b.txt").exists());
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());

    // Nothing staged: committing fails.
    assert!(fx.engine.commit_staged(&thread.id, "empty").is_err());
}

#[test]
fn fetch_origin_works_with_a_remote_and_fails_without() {
    let fx = Fixture::new();
    let thread = fx.thread("Fetch", Isolation::Worktree);
    let dir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    assert!(fx.engine.fetch_origin(&thread.id).is_err());

    let remote = fx._tmp.path().join("remote.git");
    git(
        fx._tmp.path(),
        &["init", "--bare", remote.to_str().unwrap()],
    );
    git(&dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
    fx.engine.fetch_origin(&thread.id).unwrap();
}

#[test]
fn publishing_commits_and_pushes_only_the_branch_it_was_asked_for() {
    let fx = Fixture::new();
    let thread = fx.thread("Publish", Isolation::Worktree);
    let dir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    let branch = thread.branch.clone().unwrap();
    let remote = fx._tmp.path().join("remote.git");
    git(
        fx._tmp.path(),
        &["init", "--bare", remote.to_str().unwrap()],
    );
    git(&dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
    let pushed = || {
        perihelion_git::list_branches(&remote)
            .unwrap_or_default()
            .len()
    };

    std::fs::write(dir.join("new.txt"), "work").unwrap();
    let publish = |branch: &str| fx.engine.publish(&thread.id, branch, Some("Work"), None);
    assert!(
        publish("main")
            .unwrap_err()
            .to_string()
            .contains("protected")
    );
    let err = publish("another").unwrap_err().to_string();
    assert!(err.contains("not on `another`"), "{err}");
    assert_eq!(pushed(), 0);
    assert_eq!(
        fx.engine.changes(&thread.id).unwrap().len(),
        1,
        "nothing committed"
    );

    assert_eq!(publish(&branch).unwrap(), None);
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());
    assert_eq!(pushed(), 1);
}

#[test]
fn commits_on_a_protected_branch_are_refused() {
    let fx = Fixture::new();
    let thread = fx.thread("Root", Isolation::ProjectRoot);
    std::fs::write(fx.project_dir.join("x.txt"), "x").unwrap();
    let err = fx.engine.commit_all(&thread.id, "nope").unwrap_err();
    assert!(err.to_string().contains("protected branch `main`"), "{err}");
    fx.engine.stage_file(&thread.id, "x.txt").unwrap();
    assert!(fx.engine.commit_staged(&thread.id, "nope").is_err());
}

#[test]
fn prune_checkpoints_and_screenshots() {
    let fx = Fixture::new();
    assert_eq!(fx.engine.prune_screenshots().unwrap(), 0);
    let shots = fx.data_dir.join("screenshots");
    std::fs::create_dir_all(&shots).unwrap();
    std::fs::write(shots.join("device-1.png"), "a").unwrap();
    std::fs::write(shots.join("device-2.png"), "b").unwrap();
    std::fs::write(shots.join("keep.txt"), "c").unwrap();
    assert_eq!(fx.engine.prune_screenshots().unwrap(), 2);
    assert!(shots.join("keep.txt").exists());

    let thread = fx.thread("Cp", Isolation::Worktree);
    let dir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    for n in 0..3 {
        std::fs::write(dir.join("f.txt"), n.to_string()).unwrap();
        perihelion_git::create_checkpoint(&dir, &format!("cp{n}")).unwrap();
    }
    assert_eq!(fx.engine.prune_checkpoints(&thread.id, 1).unwrap(), 2);
    assert_eq!(perihelion_git::list_checkpoints(&dir).unwrap().len(), 1);
}
