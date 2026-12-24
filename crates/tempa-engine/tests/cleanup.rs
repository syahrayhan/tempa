//! Storage cleanup: what the rules remove, and everything they must not.

mod common;

use std::path::PathBuf;

use common::{Fixture, git};
use tempa_core::now_ms;
use tempa_engine::{CleanupOutcome, CleanupRules, Isolation, KeepWhen};

const LATER: i64 = 2 * 60 * 60 * 1000;

fn rules(fx: &Fixture, rules: CleanupRules) {
    let mut settings = fx.engine.settings().unwrap();
    settings.cleanup = rules;
    fx.engine.save_settings(&settings).unwrap();
}

fn archived(fx: &Fixture, title: &str) -> PathBuf {
    let thread = fx.thread(title, Isolation::Worktree);
    fx.engine.archive_thread(&thread.id, false).unwrap();
    PathBuf::from(thread.worktree_path.unwrap())
}

#[test]
fn nothing_goes_unless_a_rule_asks_and_the_work_is_kept_elsewhere() {
    let fx = Fixture::new();
    let clean = archived(&fx, "Clean");
    let dirty = archived(&fx, "Dirty");
    std::fs::write(dirty.join("notes.txt"), "not committed").unwrap();
    let ahead = archived(&fx, "Ahead");
    std::fs::write(ahead.join("work.txt"), "committed only here").unwrap();
    git(&ahead, &["add", "work.txt"]);
    git(&ahead, &["commit", "-qm", "work"]);
    let held = archived(&fx, "Held");

    let report = fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert_eq!((report.removed, report.kept), (0, 0), "rules are off");
    assert!(!CleanupRules::default().any());

    rules(
        &fx,
        CleanupRules {
            worktree_settled_after_days: Some(0),
            ..Default::default()
        },
    );
    // Just used: nothing goes.
    let report = fx.engine.storage_cleanup(&[], now_ms()).unwrap();
    assert_eq!((report.removed, report.kept), (0, 4));

    let report = fx
        .engine
        .storage_cleanup(std::slice::from_ref(&held), now_ms() + LATER)
        .unwrap();
    assert_eq!((report.removed, report.kept, report.failed), (1, 3, 0));
    assert!(!clean.exists());
    assert!(dirty.exists() && ahead.exists() && held.exists());
    let reason = |dir: &PathBuf| {
        report
            .entries
            .iter()
            .find(|entry| entry.path.file_name() == dir.file_name())
            .map(|entry| (entry.outcome, entry.reason.clone()))
            .unwrap()
    };
    assert_eq!(reason(&clean).0, CleanupOutcome::Removed);
    assert_eq!(reason(&dirty).1, "It has uncommitted changes.");
    assert_eq!(reason(&ahead).1, "It has commits that are not pushed.");
    assert!(reason(&held).1.contains("is using it"));
    assert!(report.bytes_freed > 0);
    assert_eq!(fx.engine.last_cleanup().unwrap().unwrap(), report);

    // Once a remote holds its commits, the worktree may go; the branch stays.
    let remote = fx.data_dir.with_file_name("remote.git");
    git(
        &fx.project_dir,
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(
        &ahead,
        &[
            "push",
            "-q",
            remote.to_str().unwrap(),
            "HEAD:refs/heads/ahead",
        ],
    );
    git(
        &ahead,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&ahead, &["fetch", "-q", "origin"]);
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(!ahead.exists() && dirty.exists());
}

#[test]
fn ignored_files_keep_a_worktree_only_when_asked_and_live_chats_keep_theirs() {
    let fx = Fixture::new();
    std::fs::write(fx.project_dir.join(".gitignore"), ".env\n").unwrap();
    git(&fx.project_dir, &["add", ".gitignore"]);
    git(&fx.project_dir, &["commit", "-qm", "ignore"]);
    let env = archived(&fx, "Env");
    std::fs::write(env.join(".env"), "local").unwrap();
    let live = fx.thread("Live", Isolation::Worktree);

    let mut wanted = CleanupRules {
        worktree_on_delete: true,
        worktree_unchanged: true,
        worktree_after_days: Some(1),
        keep_when: KeepWhen::AnyLocalFiles,
        ..Default::default()
    };
    rules(&fx, wanted);
    let week = now_ms() + 7 * 86_400_000;
    let report = fx.engine.storage_cleanup(&[], week).unwrap();
    assert!(env.exists());
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.reason == "It has ignored files.")
    );
    assert!(
        !PathBuf::from(live.worktree_path.unwrap()).exists(),
        "inactive a week"
    );

    wanted.keep_when = KeepWhen::UncommittedChanges;
    rules(&fx, wanted);
    fx.engine.storage_cleanup(&[], week).unwrap();
    assert!(!env.exists(), "ignored files may go");
}

#[test]
fn old_captures_and_rotated_logs_go_and_current_ones_stay() {
    let fx = Fixture::new();
    let screenshots = fx.engine.data_dir().join("screenshots");
    std::fs::create_dir_all(&screenshots).unwrap();
    std::fs::write(screenshots.join("device-1.png"), "png").unwrap();
    std::fs::write(fx.engine.data_dir().join("tempa.log"), "now").unwrap();
    std::fs::write(fx.engine.data_dir().join("tempa.log.1"), "old").unwrap();
    rules(
        &fx,
        CleanupRules {
            artifacts_after_days: Some(7),
            logs_after_days: Some(7),
            ..Default::default()
        },
    );
    assert_eq!(fx.engine.storage_cleanup(&[], now_ms()).unwrap().removed, 0);
    let report = fx
        .engine
        .storage_cleanup(&[], now_ms() + 8 * 86_400_000)
        .unwrap();
    assert_eq!(report.removed, 2);
    assert!(fx.engine.data_dir().join("tempa.log").exists());
    assert!(!screenshots.join("device-1.png").exists());
}
