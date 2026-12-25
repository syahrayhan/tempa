//! What a cleanup looks at again before it removes, "Remove unused", making a
//! removed worktree again, and merged pull requests.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, git};
use perihelion_core::now_ms;
use perihelion_engine::{
    CleanupOutcome, CleanupReport, CleanupRules, CleanupScope, Isolation, LocalCommits,
};
use perihelion_git::{PrHost, PullRequestInfo};

const LATER: i64 = 2 * 60 * 60 * 1000;

fn rules(fx: &Fixture, rules: CleanupRules) {
    let mut settings = fx.engine.settings().unwrap();
    settings.cleanup = rules;
    fx.engine.save_settings(&settings).unwrap();
}

fn worktree(fx: &Fixture, title: &str) -> (perihelion_core::Thread, PathBuf) {
    let thread = fx.thread(title, Isolation::Worktree);
    let dir = PathBuf::from(thread.worktree_path.clone().unwrap());
    (thread, dir)
}

fn reason(report: &CleanupReport, dir: &Path) -> String {
    report
        .entries
        .iter()
        .find(|entry| entry.path.file_name() == dir.file_name())
        .map(|entry| entry.reason.clone())
        .unwrap()
}

#[test]
fn a_turn_or_terminal_that_starts_during_a_cleanup_keeps_its_folder() {
    let fx = Fixture::new();
    let (turn, turned) = worktree(&fx, "Turn");
    let (_, terminal) = worktree(&fx, "Terminal");
    rules(
        &fx,
        CleanupRules {
            worktree_after_days: Some(0),
            ..Default::default()
        },
    );
    let now = now_ms() + LATER;
    let plan = fx
        .engine
        .plan_cleanup(CleanupScope::Rules, &[], now, &|_| Ok(None))
        .unwrap();
    assert_eq!(plan.candidates.len(), 2);
    // Both start after the plan was made.
    fx.engine.begin_turn(&turn.id, &fx.a, "go", false).unwrap();
    let mut report = plan.report;
    for candidate in &plan.candidates {
        let claim = fx.engine.claim_removal(&candidate.dirs).unwrap();
        assert!(fx.engine.being_removed(&candidate.dirs[0]));
        assert!(fx.engine.claim_removal(&candidate.dirs).is_none());
        fx.engine
            .remove_candidate(candidate, std::slice::from_ref(&terminal), now, &mut report)
            .unwrap();
        drop(claim);
        assert!(!fx.engine.being_removed(&candidate.dirs[0]));
    }
    assert_eq!((report.removed, report.kept), (0, 2));
    assert!(turned.exists() && terminal.exists());
    assert_eq!(reason(&report, &turned), "Its chat is working.");
}

#[test]
fn remove_unused_waits_out_the_grace_period_and_says_what_it_kept() {
    let fx = Fixture::new();
    let (clean, clean_dir) = worktree(&fx, "Clean");
    let (hidden, hidden_dir) = worktree(&fx, "Hidden");
    let (ahead, ahead_dir) = worktree(&fx, "Ahead");
    git(
        &hidden_dir,
        &["update-index", "--assume-unchanged", "AGENTS.md"],
    );
    git(&ahead_dir, &["commit", "-qm", "only here", "--allow-empty"]);
    for thread in [clean, hidden, ahead] {
        fx.engine.archive_thread(&thread.id, false).unwrap();
    }

    let report = fx.engine.prune_unused_worktrees(&[], now_ms()).unwrap();
    assert_eq!((report.removed, report.kept), (0, 3), "just used");
    let report = fx
        .engine
        .prune_unused_worktrees(&[], now_ms() + LATER)
        .unwrap();
    assert_eq!((report.removed, report.kept), (1, 2));
    assert!(report.unused_only);
    assert!(!clean_dir.exists() && hidden_dir.exists() && ahead_dir.exists());
    assert_eq!(
        reason(&report, &ahead_dir),
        "It has commits that are not pushed."
    );
    assert_eq!(fx.engine.last_cleanup().unwrap().unwrap(), report);
}

#[test]
fn the_next_message_makes_a_removed_worktree_again_from_its_branch() {
    let fx = Fixture::new();
    let (thread, dir) = worktree(&fx, "Back");
    let branch = thread.branch.clone().unwrap();
    rules(
        &fx,
        CleanupRules {
            worktree_after_days: Some(0),
            ..Default::default()
        },
    );
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(!dir.exists());
    assert!(fx.engine.restorable_worktree(&thread.id));

    git(&fx.project_dir, &["checkout", "-q", &branch]);
    let error = fx.engine.restore_worktree(&thread.id).unwrap_err();
    assert!(error.to_string().contains("is checked out in"), "{error}");
    git(&fx.project_dir, &["checkout", "-q", "main"]);

    fx.engine.restore_worktree(&thread.id).unwrap();
    assert_eq!(git(&dir, &["branch", "--show-current"]).trim(), branch);
    assert!(!fx.engine.restorable_worktree(&thread.id));

    std::fs::remove_dir_all(&dir).unwrap();
    git(&fx.project_dir, &["worktree", "prune"]);
    git(&fx.project_dir, &["branch", "-qD", &branch]);
    let error = fx.engine.restore_worktree(&thread.id).unwrap_err();
    assert!(error.to_string().contains("is gone"), "{error}");
}

#[test]
fn a_squash_merged_pull_request_counts_when_it_ends_at_the_worktrees_commit() {
    let fx = Fixture::new();
    let (_, dir) = worktree(&fx, "Squashed");
    std::fs::write(dir.join("work.txt"), "work").unwrap();
    git(&dir, &["add", "work.txt"]);
    git(&dir, &["commit", "-qm", "work"]);
    rules(
        &fx,
        CleanupRules {
            worktree_on_merge: true,
            ..Default::default()
        },
    );
    let now = now_ms() + LATER;
    let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
    let candidates = |head_sha: &str| {
        let pr = |_: &Path| {
            Ok(Some(PullRequestInfo {
                host: PrHost::GitHub,
                number: 1,
                title: "Work".into(),
                url: String::new(),
                state: "MERGED".into(),
                is_draft: false,
                head_branch: "work".into(),
                base_branch: "main".into(),
                head_sha: head_sha.into(),
                ended_at: String::new(),
            }))
        };
        fx.engine
            .plan_cleanup(CleanupScope::Rules, &[], now, &pr)
            .unwrap()
            .candidates
    };
    assert!(candidates("0123").is_empty(), "merged at another commit");
    let candidates = candidates(&head);
    assert_eq!(candidates.len(), 1);
    let mut report = CleanupReport::default();
    fx.engine
        .remove_candidate(&candidates[0], &[], now, &mut report)
        .unwrap();
    assert_eq!(report.entries[0].outcome, CleanupOutcome::Removed);
    assert!(!dir.exists());
}

#[test]
fn a_removed_worktree_says_which_branch_alone_keeps_its_commits() {
    let fx = Fixture::new();
    let (thread, dir) = worktree(&fx, "Note");
    assert_eq!(fx.engine.local_only_commits(&thread.id).unwrap(), None);
    git(&dir, &["commit", "-qm", "only here", "--allow-empty"]);
    assert_eq!(
        fx.engine.local_only_commits(&thread.id).unwrap(),
        thread.branch.map(LocalCommits::OnBranch)
    );
    // Detached at a commit no ref holds: it goes with the worktree, so a
    // cleanup keeps that.
    git(&dir, &["checkout", "-q", "--detach"]);
    git(&dir, &["commit", "-qm", "nowhere", "--allow-empty"]);
    let head = git(&dir, &["rev-parse", "HEAD"])[..7].to_owned();
    assert_eq!(
        fx.engine.local_only_commits(&thread.id).unwrap(),
        Some(LocalCommits::Lost { count: 1, head })
    );
    rules(
        &fx,
        CleanupRules {
            worktree_after_days: Some(0),
            ..Default::default()
        },
    );
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(dir.is_dir());
}
