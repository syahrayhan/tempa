//! Changing the folder a chat works in.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, git, of_kind};
use perihelion_core::{ItemKind, Thread, ThreadStatus};
use perihelion_engine::Isolation;

/// Moves the project's folder aside, as a user renaming it would.
fn rename_project(fx: &Fixture) -> PathBuf {
    let moved = fx.project_dir.with_extension("moved");
    std::fs::rename(&fx.project_dir, &moved).unwrap();
    moved
}

/// Rewinds `thread` to its first message, files included.
fn rewind_to_first(fx: &Fixture, thread: &Thread) -> bool {
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let first = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();
    let rewind = fx.engine.rewind_thread(&thread.id, &first, true).unwrap();
    rewind.files_restored
}

/// A checkpoint as made before its folder was recorded.
fn old_checkpoint(dir: &Path, thread: &Thread) {
    let tree = git(dir, &["rev-parse", "HEAD^{tree}"]);
    let label = format!("run-1 {}", thread.id);
    let commit = git(
        dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit-tree",
            &tree,
            "-m",
            &label,
        ],
    );
    for reference in git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/perihelion/checkpoints/",
        ],
    )
    .lines()
    {
        git(dir, &["update-ref", "-d", reference]);
    }
    git(
        dir,
        &["update-ref", "refs/perihelion/checkpoints/1", &commit],
    );
}

#[test]
fn a_rewind_keeps_the_files_of_a_folder_the_checkpoint_is_not_of() {
    let fx = Fixture::new();
    let thread = fx.thread("Fix", Isolation::ProjectRoot);
    fx.driver().turn(&thread, &fx.a, "first request");
    let moved = rename_project(&fx);
    fx.engine
        .change_project_folder(&fx.project.id, &moved)
        .unwrap();
    std::fs::write(moved.join("uncommitted.txt"), "mine").unwrap();

    assert!(!rewind_to_first(&fx, &thread));
    assert!(moved.join("uncommitted.txt").exists());
}

#[test]
fn an_unrecorded_checkpoint_counts_only_while_the_folder_never_changed() {
    let fx = Fixture::new();
    let stayed = fx.thread("Stayed", Isolation::ProjectRoot);
    fx.driver().turn(&stayed, &fx.a, "first request");
    old_checkpoint(&fx.project_dir, &stayed);
    assert!(rewind_to_first(&fx, &stayed));

    let thread = fx.thread("Moved", Isolation::ProjectRoot);
    fx.driver().turn(&thread, &fx.a, "first request");
    old_checkpoint(&fx.project_dir, &thread);
    let moved = rename_project(&fx);
    fx.engine
        .change_project_folder(&fx.project.id, &moved)
        .unwrap();
    assert!(!rewind_to_first(&fx, &thread));
}

#[test]
fn leaving_a_worktree_that_is_gone_drops_its_checkpoints() {
    for leave in [true, false] {
        let fx = Fixture::new();
        let thread = fx.thread("Gone", Isolation::Worktree);
        fx.driver().turn(&thread, &fx.a, "first request");
        std::fs::remove_dir_all(thread.worktree_path.as_ref().unwrap()).unwrap();
        let count = || {
            perihelion_git::list_checkpoints(&fx.project_dir)
                .unwrap()
                .len()
        };
        assert_eq!(count(), 1);
        if leave {
            let other = tempfile::tempdir().unwrap();
            let other = fx.engine.add_project(other.path()).unwrap();
            fx.engine.move_thread(&thread.id, Some(&other.id)).unwrap();
        } else {
            fx.engine
                .choose_chat_folder(&thread.id, &fx.project_dir)
                .unwrap();
        }
        assert_eq!(count(), 0, "leave: {leave}");
    }
}

#[test]
fn a_project_folder_changes_only_when_all_its_chats_are_idle() {
    let fx = Fixture::new();
    let one = fx.thread("One", Isolation::ProjectRoot);
    let two = fx.thread("Two", Isolation::ProjectRoot);
    for thread in [&one, &two] {
        fx.driver().turn(thread, &fx.a, "hello");
    }
    let native = |thread: &Thread| {
        let view = fx.engine.thread_view(&thread.id).unwrap();
        view.sessions.iter().any(|s| s.native_session_id.is_some())
    };
    assert!(native(&one) && native(&two));
    let new = tempfile::tempdir().unwrap();
    let mut running = fx.engine.thread_view(&two.id).unwrap().thread;
    running.status = ThreadStatus::Running;
    fx.engine.store().update_thread(&running).unwrap();
    assert!(
        fx.engine
            .change_project_folder(&fx.project.id, new.path())
            .is_err()
    );
    assert!(native(&one));

    running.status = ThreadStatus::Idle;
    fx.engine.store().update_thread(&running).unwrap();
    fx.engine
        .change_project_folder(&fx.project.id, new.path())
        .unwrap();
    assert!(!native(&one) && !native(&two));
}

#[test]
fn a_moved_repository_keeps_its_worktrees_working() {
    let fx = Fixture::new();
    let thread = fx.thread("Worktree", Isolation::Worktree);
    let worktree = PathBuf::from(thread.worktree_path.clone().unwrap());
    let moved = rename_project(&fx);
    let warning = fx
        .engine
        .change_project_folder(&fx.project.id, &moved)
        .unwrap();
    assert_eq!(warning, None);
    git(&worktree, &["status"]);

    let unrelated = tempfile::tempdir().unwrap();
    git(unrelated.path(), &["init", "-q"]);
    std::fs::remove_dir_all(&moved).unwrap();
    let warning = fx
        .engine
        .change_project_folder(&fx.project.id, unrelated.path())
        .unwrap();
    assert!(warning.unwrap().contains("could not be repaired"));
}
