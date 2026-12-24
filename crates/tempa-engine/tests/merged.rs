//! Archiving a worktree chat once its pull request has merged.

mod common;

use common::Fixture;
use tempa_engine::{Isolation, MergedCleanup};
use tempa_git::{PrHost, PullRequestInfo};

fn pr(state: &str) -> PullRequestInfo {
    PullRequestInfo {
        host: PrHost::GitHub,
        number: 7,
        title: "Fix login".into(),
        url: "https://github.com/acme/app/pull/7".into(),
        state: state.into(),
        is_draft: false,
        head_branch: "fix-login".into(),
        base_branch: "main".into(),
        head_sha: String::new(),
    }
}

#[test]
fn a_clean_merged_chat_is_archived_with_its_worktree() {
    let fx = Fixture::new();
    let thread = fx.thread("Fix login", Isolation::Worktree);
    let dir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());

    assert_eq!(
        fx.engine
            .archive_merged_thread(&thread.id, &pr("OPEN"))
            .unwrap(),
        MergedCleanup::NotMerged
    );
    assert!(dir.exists());

    assert_eq!(
        fx.engine
            .archive_merged_thread(&thread.id, &pr("MERGED"))
            .unwrap(),
        MergedCleanup::Ready
    );
    assert!(!dir.exists());
    let archived = fx.engine.archived_threads(&fx.project.id).unwrap();
    assert!(archived.iter().any(|t| t.id == thread.id));
}

#[test]
fn uncommitted_work_and_project_root_chats_are_left_alone() {
    let fx = Fixture::new();
    let dirty = fx.thread("Dirty", Isolation::Worktree);
    let dir = std::path::PathBuf::from(dirty.worktree_path.clone().unwrap());
    std::fs::write(dir.join("notes.txt"), "keep me\n").unwrap();

    assert_eq!(
        fx.engine
            .archive_merged_thread(&dirty.id, &pr("MERGED"))
            .unwrap(),
        MergedCleanup::Uncommitted(1)
    );
    assert!(dir.join("notes.txt").exists());
    assert!(
        fx.engine
            .archived_threads(&fx.project.id)
            .unwrap()
            .is_empty()
    );

    let root = fx.thread("Root", Isolation::ProjectRoot);
    assert_eq!(
        fx.engine.merged_cleanup(&root.id, &pr("merged")).unwrap(),
        MergedCleanup::NoWorktree
    );
}
