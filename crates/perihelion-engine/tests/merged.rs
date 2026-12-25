//! Archiving a worktree chat once its pull request has merged.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, git};
use perihelion_engine::{Isolation, MergedCleanup};
use perihelion_git::{PrHost, PullRequestInfo};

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
        ended_at: String::new(),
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

fn commit(dir: &Path, message: &str) {
    let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let args = ["commit", "-qm", message, "--allow-empty"];
    git(dir, &[&who[..], &args[..]].concat());
}

/// Work only the worktree holds, the chat of which stays with every file.
#[test]
fn what_exists_only_in_the_worktree_keeps_the_chat() {
    let fx = Fixture::new();
    // The worktree and one of a linked repository beside it.
    let api = fx.project_dir.parent().unwrap().join("api");
    std::fs::create_dir_all(&api).unwrap();
    git(&api, &["init", "-q"]);
    commit(&api, "init");
    fx.engine.link_repo(&fx.project.id, &api).unwrap();

    type Work = fn(&Path, &Path);
    let cases: [(&str, Work, MergedCleanup); 6] = [
        (
            "Locked",
            |dir, _| {
                git(dir, &["worktree", "lock", "."]);
            },
            MergedCleanup::OnlyHere,
        ),
        (
            "Detached",
            |dir, _| {
                git(dir, &["checkout", "-q", "--detach"]);
                commit(dir, "nowhere else");
            },
            MergedCleanup::OnlyHere,
        ),
        (
            "Nested",
            |dir, _| {
                // Ignored, so `status` says nothing about it.
                let exclude = git(dir, &["rev-parse", "--git-path", "info/exclude"]);
                std::fs::write(dir.join(exclude), "nested\n").unwrap();
                std::fs::create_dir(dir.join("nested")).unwrap();
                git(&dir.join("nested"), &["init", "-q"]);
            },
            MergedCleanup::OnlyHere,
        ),
        (
            "Hidden",
            |dir, _| {
                git(dir, &["update-index", "--assume-unchanged", "AGENTS.md"]);
                std::fs::write(dir.join("AGENTS.md"), "changed\n").unwrap();
            },
            MergedCleanup::OnlyHere,
        ),
        (
            "Linked",
            |_, linked| std::fs::write(linked.join("notes.txt"), "keep me\n").unwrap(),
            MergedCleanup::Uncommitted(1),
        ),
        (
            "Linked detached",
            |_, linked| {
                git(linked, &["checkout", "-q", "--detach"]);
                commit(linked, "nowhere else");
            },
            MergedCleanup::OnlyHere,
        ),
    ];
    for (title, work, verdict) in cases {
        let thread = fx.thread(title, Isolation::Worktree);
        let dirs = fx.engine.thread_worktrees(&thread).unwrap();
        assert_eq!(dirs.len(), 2, "{title}");
        work(&dirs[0], &dirs[1]);
        let heads = |dirs: &[PathBuf]| -> Vec<String> {
            dirs.iter()
                .map(|dir| git(dir, &["rev-parse", "HEAD"]))
                .collect()
        };
        let before = heads(&dirs);
        assert_eq!(
            fx.engine
                .archive_merged_thread(&thread.id, &pr("MERGED"))
                .unwrap(),
            verdict,
            "{title}"
        );
        assert_eq!(heads(&dirs), before, "{title}: both worktrees are left");
        // Nor does a direct archive take them.
        if verdict == MergedCleanup::OnlyHere && title != "Linked detached" {
            assert!(fx.engine.archive_thread(&thread.id, true).is_err());
            assert_eq!(heads(&dirs), before, "{title}");
        }
        assert!(
            fx.engine
                .threads(&fx.project.id)
                .unwrap()
                .iter()
                .any(|t| t.id == thread.id),
            "{title}: the chat stays"
        );
    }

    // A linked one that git cannot read counts as work.
    let broken = fx.thread("Broken", Isolation::Worktree);
    let dirs = fx.engine.thread_worktrees(&broken).unwrap();
    std::fs::write(dirs[1].join(".git"), "gitdir: /no/such/folder\n").unwrap();
    assert_eq!(
        fx.engine
            .archive_merged_thread(&broken.id, &pr("MERGED"))
            .unwrap(),
        MergedCleanup::OnlyHere
    );
    assert!(dirs.iter().all(|dir| dir.is_dir()));

    // With nothing of the kind both go.
    let clean = fx.thread("Clean", Isolation::Worktree);
    let dirs = fx.engine.thread_worktrees(&clean).unwrap();
    assert_eq!(
        fx.engine
            .archive_merged_thread(&clean.id, &pr("MERGED"))
            .unwrap(),
        MergedCleanup::Ready
    );
    assert!(dirs.iter().all(|dir| !dir.exists()));
}

#[test]
fn deleting_keeps_a_worktree_with_commits_on_no_branch() {
    let fx = Fixture::new();
    let thread = fx.thread("Detached", Isolation::Worktree);
    let dir = PathBuf::from(thread.worktree_path.clone().unwrap());
    git(&dir, &["checkout", "-q", "--detach"]);
    commit(&dir, "nowhere else");
    fx.engine.delete_thread(&thread.id, true).unwrap();
    assert!(dir.is_dir(), "the only copy of the commit is kept");
}

#[test]
fn deleting_removes_the_clean_worktrees_beside_one_that_stays() {
    let fx = Fixture::new();
    let api = fx.project_dir.parent().unwrap().join("api");
    std::fs::create_dir_all(&api).unwrap();
    git(&api, &["init", "-q"]);
    commit(&api, "init");
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    let thread = fx.thread("Locked", Isolation::Worktree);
    let dirs = fx.engine.thread_worktrees(&thread).unwrap();
    git(&dirs[0], &["worktree", "lock", "."]);
    let kept = fx.engine.delete_thread(&thread.id, true).unwrap();
    assert_eq!(kept, dirs[..1]);
    assert!(dirs[0].is_dir());
    assert!(!dirs[1].exists());
}

#[test]
fn a_worktree_another_chat_was_given_stays() {
    let fx = Fixture::new();
    let thread = fx.thread("Merged", Isolation::Worktree);
    let dir = PathBuf::from(thread.worktree_path.clone().unwrap());
    let other = fx.thread("Beside", Isolation::ProjectRoot);
    assert!(!fx.engine.shares_worktree(&thread).unwrap());
    fx.engine.choose_chat_folder(&other.id, &dir).unwrap();
    assert!(fx.engine.shares_worktree(&thread).unwrap());
    let kept = fx.engine.delete_thread(&thread.id, true).unwrap();
    assert!(kept.is_empty(), "nothing in it holds it back");
    assert!(dir.is_dir());
}
