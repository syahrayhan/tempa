//! Multi-repo projects: linked repositories get a worktree per chat.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, git};
use perihelion_engine::Isolation;

/// A second repository with one commit, next to the demo project.
fn other_repo(fx: &Fixture, name: &str) -> PathBuf {
    let dir = fx.project_dir.parent().unwrap().join(name);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn api() {}\n").unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(
        &dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    );
    dir
}

#[test]
fn linking_is_kept_and_deduplicated() {
    let fx = Fixture::new();
    assert!(fx.engine.linked_repos(&fx.project.id).unwrap().is_empty());
    let api = other_repo(&fx, "api");
    let linked = fx
        .engine
        .link_repo(&fx.project.id, &api.join("src"))
        .unwrap();
    assert_eq!(linked.name, "api");
    assert_eq!(
        Path::new(&linked.root_path),
        api.canonicalize().unwrap().as_path()
    );
    // Linking it again, or the project's own repository, adds nothing.
    assert_eq!(fx.engine.link_repo(&fx.project.id, &api).unwrap(), linked);
    assert!(
        fx.engine
            .link_repo(&fx.project.id, &fx.project_dir)
            .is_err()
    );
    let plain = fx.project_dir.parent().unwrap().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(fx.engine.link_repo(&fx.project.id, &plain).is_err());
    assert_eq!(
        fx.engine.linked_repos(&fx.project.id).unwrap(),
        vec![linked.clone()]
    );

    fx.engine
        .unlink_repo(&fx.project.id, &linked.root_path)
        .unwrap();
    assert!(fx.engine.linked_repos(&fx.project.id).unwrap().is_empty());
    assert!(
        fx.engine
            .unlink_repo(&fx.project.id, &linked.root_path)
            .is_err()
    );
}

#[test]
fn a_worktree_chat_gets_a_worktree_of_every_linked_repo() {
    let fx = Fixture::new();
    let api = other_repo(&fx, "api");
    fx.engine.link_repo(&fx.project.id, &api).unwrap();

    let thread = fx.thread("Add login", Isolation::Worktree);
    let repos = fx.engine.thread_repos(&thread).unwrap();
    assert_eq!(repos.len(), 1);
    let dir = &repos[0].path;
    assert_ne!(dir, &api.canonicalize().unwrap(), "not the main checkout");
    assert!(dir.join("src/lib.rs").is_file());
    assert_eq!(
        git(dir, &["branch", "--show-current"]),
        thread.branch.clone().unwrap(),
        "same branch name as the main worktree"
    );

    // A chat on the project root works in the main checkouts.
    let root = fx.thread("Look around", Isolation::ProjectRoot);
    let repos = fx.engine.thread_repos(&root).unwrap();
    assert_eq!(repos[0].path, api.canonicalize().unwrap());

    // Archiving removes the linked worktree with the main one.
    fx.engine.archive_thread(&thread.id, true).unwrap();
    assert!(!dir.exists());
}

#[test]
fn deleting_keeps_a_linked_worktree_with_changes() {
    let fx = Fixture::new();
    let api = other_repo(&fx, "api");
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    let thread = fx.thread("Change api", Isolation::Worktree);
    let dir = fx.engine.thread_repos(&thread).unwrap()[0].path.clone();
    std::fs::write(dir.join("src/lib.rs"), "pub fn api2() {}\n").unwrap();
    fx.engine.delete_thread(&thread.id, true).unwrap();
    assert!(dir.join("src/lib.rs").is_file(), "edited worktree kept");
}

#[test]
fn deleting_keeps_a_linked_worktree_with_commits_on_no_branch() {
    let fx = Fixture::new();
    let api = other_repo(&fx, "api");
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    let thread = fx.thread("Detached api", Isolation::Worktree);
    let dir = fx.engine.thread_repos(&thread).unwrap()[0].path.clone();
    git(&dir, &["checkout", "-q", "--detach"]);
    git(&dir, &["commit", "-qm", "nowhere else", "--allow-empty"]);
    let head = git(&dir, &["rev-parse", "HEAD"]);
    fx.engine.delete_thread(&thread.id, true).unwrap();
    assert!(dir.is_dir(), "the only copy of the commit is kept");
    assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_worktree_chat_is_not_given_a_discovered_main_checkout() {
    let fx = Fixture::new();
    let thread = fx.thread("Before", Isolation::Worktree);
    let nested = other_repo(&fx, "nested").canonicalize().unwrap();
    fx.engine
        .apply_discovered(&fx.project.id, std::slice::from_ref(&nested))
        .unwrap();
    assert!(fx.engine.thread_repos(&thread).unwrap().is_empty());
    let root = fx.thread("Root", Isolation::ProjectRoot);
    assert_eq!(fx.engine.thread_repos(&root).unwrap()[0].path, nested);
}
