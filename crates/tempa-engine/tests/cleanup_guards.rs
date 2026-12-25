//! What keeps a folder whatever a rule says: other repositories inside it,
//! git locks, work running in it, and choices changed while a cleanup runs.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{Fixture, git};
use tempa_core::{Thread, now_ms};
use tempa_engine::{CleanupReport, CleanupRules, CleanupScope, Isolation};
use tempa_git::{PrHost, PullRequestInfo};

const LATER: i64 = 2 * 60 * 60 * 1000;

fn rules(fx: &Fixture, rules: CleanupRules) {
    let mut settings = fx.engine.settings().unwrap();
    settings.cleanup = rules;
    fx.engine.save_settings(&settings).unwrap();
}

fn inactive() -> CleanupRules {
    CleanupRules {
        worktree_after_days: Some(0),
        ..Default::default()
    }
}

fn worktree(fx: &Fixture, title: &str) -> (Thread, PathBuf) {
    let thread = fx.thread(title, Isolation::Worktree);
    let dir = PathBuf::from(thread.worktree_path.clone().unwrap());
    (thread, dir)
}

fn sweep(fx: &Fixture) -> CleanupReport {
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap()
}

/// Makes git ignore `pattern` in the project and all its worktrees.
fn ignore(fx: &Fixture, pattern: &str) {
    let exclude = fx.project_dir.join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(exclude, pattern).unwrap();
}

#[test]
fn a_repository_inside_an_ignored_folder_keeps_the_worktree() {
    let fx = Fixture::new();
    let (_, dir) = worktree(&fx, "Nested");
    ignore(&fx, "vendor/\n");
    let inner = dir.join("vendor/lib");
    std::fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    git(&inner, &["commit", "-qm", "only here", "--allow-empty"]);
    rules(&fx, inactive());

    let report = sweep(&fx);
    assert!(inner.join(".git").exists(), "{report:?}");
    assert_eq!((report.removed, report.kept), (0, 1));
    assert_eq!(report.entries[0].reason, "It holds another git repository.");
}
