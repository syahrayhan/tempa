//! Spotlighting a worktree chat in its project folder.

mod common;

use common::Fixture;
use perihelion_engine::Isolation;

#[test]
fn a_spotlight_shows_a_chat_in_the_project_folder_and_ends_cleanly() {
    let fx = Fixture::new();
    let a = fx.thread("A", Isolation::Worktree);
    let b = fx.thread("B", Isolation::Worktree);
    let a_dir = std::path::PathBuf::from(a.worktree_path.clone().unwrap());
    let b_dir = std::path::PathBuf::from(b.worktree_path.clone().unwrap());
    std::fs::write(a_dir.join("from-a.txt"), "a\n").unwrap();
    std::fs::write(b_dir.join("from-b.txt"), "b\n").unwrap();

    assert_eq!(fx.engine.spotlight(&fx.project.id).unwrap(), None);
    let spot = fx.engine.start_spotlight(&a.id).unwrap();
    assert_eq!(spot.thread_id, a.id);
    assert_eq!(spot.files, 1);
    assert!(fx.project_dir.join("from-a.txt").exists());

    // Spotlighting another chat takes the first one out.
    fx.engine.start_spotlight(&b.id).unwrap();
    assert!(!fx.project_dir.join("from-a.txt").exists());
    assert!(fx.project_dir.join("from-b.txt").exists());
    assert_eq!(
        fx.engine
            .spotlight(&fx.project.id)
            .unwrap()
            .map(|s| s.thread_id),
        Some(b.id.clone())
    );

    // Refresh picks up the chat's newer work.
    std::fs::write(b_dir.join("later.txt"), "later\n").unwrap();
    let refreshed = fx
        .engine
        .refresh_spotlight(&fx.project.id)
        .unwrap()
        .unwrap();
    assert_eq!(refreshed.files, 2);
    assert!(fx.project_dir.join("later.txt").exists());

    fx.engine.end_spotlight(&fx.project.id).unwrap();
    assert!(!fx.project_dir.join("from-b.txt").exists());
    assert!(!fx.project_dir.join("later.txt").exists());
    assert_eq!(fx.engine.spotlight(&fx.project.id).unwrap(), None);
    // Ending twice is harmless.
    fx.engine.end_spotlight(&fx.project.id).unwrap();
}

#[test]
fn project_root_chats_cannot_be_spotlit() {
    let fx = Fixture::new();
    let root = fx.thread("Root", Isolation::ProjectRoot);
    assert!(fx.engine.start_spotlight(&root.id).is_err());
}

#[test]
fn archiving_the_spotlit_chat_ends_its_spotlight() {
    let fx = Fixture::new();
    let a = fx.thread("A", Isolation::Worktree);
    let dir = std::path::PathBuf::from(a.worktree_path.clone().unwrap());
    std::fs::write(dir.join("shown.txt"), "x\n").unwrap();
    fx.engine.start_spotlight(&a.id).unwrap();
    assert!(fx.project_dir.join("shown.txt").exists());
    fx.engine.archive_thread(&a.id, false).unwrap();
    assert!(!fx.project_dir.join("shown.txt").exists());
    assert_eq!(fx.engine.spotlight(&fx.project.id).unwrap(), None);
}
