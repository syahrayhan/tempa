//! What keeps a folder whatever a rule says: other repositories inside it,
//! git locks, work running in it, and choices changed while a cleanup runs.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{Fixture, git};
use perihelion_core::{Thread, now_ms};
use perihelion_engine::{CleanupReport, CleanupRules, CleanupScope, Isolation};
use perihelion_git::{PrHost, PullRequestInfo};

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

#[test]
fn deleting_a_chat_keeps_a_repository_inside_an_ignored_folder() {
    let fx = Fixture::new();
    let (thread, dir) = worktree(&fx, "Nested");
    ignore(&fx, "vendor/\n");
    let inner = dir.join("vendor/lib");
    std::fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    git(&inner, &["commit", "-qm", "only here", "--allow-empty"]);
    fx.engine.delete_thread(&thread.id, true).unwrap();
    assert!(inner.join(".git").exists());
}

#[test]
fn a_locked_worktree_keeps_its_linked_ones_too() {
    let fx = Fixture::new();
    let api = fx.project_dir.parent().unwrap().join("api");
    std::fs::create_dir_all(&api).unwrap();
    git(&api, &["init", "-q"]);
    git(&api, &["commit", "-qm", "init", "--allow-empty"]);
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    let (_, dir) = worktree(&fx, "Locked");
    let linked = dir.with_file_name(format!(
        "{}+api",
        dir.file_name().unwrap().to_str().unwrap()
    ));
    assert!(linked.is_dir());
    git(
        &fx.project_dir,
        &["worktree", "lock", dir.to_str().unwrap()],
    );
    rules(&fx, inactive());

    let report = sweep(&fx);
    assert!(dir.is_dir() && linked.is_dir(), "{report:?}");
    assert_eq!((report.removed, report.kept, report.failed), (0, 1, 0));
    assert_eq!(report.entries[0].reason, "Git has it locked.");
}

#[test]
fn a_running_check_keeps_its_folder() {
    let fx = Fixture::new();
    let (thread, dir) = worktree(&fx, "Checked");
    let started = fx.data_dir.join("check-started");
    std::fs::write(
        fx.project_dir.join("perihelion.json"),
        format!(
            r#"{{"scripts":{{"check":"touch '{}' && sleep 3"}}}}"#,
            started.display()
        ),
    )
    .unwrap();
    let scripts = fx.engine.worktree_scripts(&thread).unwrap();
    fx.engine
        .trust_project_scripts(&thread.project_id, &scripts.fingerprint)
        .unwrap();
    rules(&fx, inactive());
    let engine = fx.engine.clone();
    let id = thread.id.clone();
    let check = std::thread::spawn(move || engine.check_after_turn(&id, true).unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !started.exists() {
        assert!(Instant::now() < deadline, "the check starts");
        std::thread::sleep(Duration::from_millis(20));
    }

    let report = sweep(&fx);
    assert!(dir.is_dir(), "{report:?}");
    assert!(
        fx.engine
            .claim_removal(std::slice::from_ref(&dir))
            .is_none()
    );
    check.join().unwrap();
    assert!(
        fx.engine
            .claim_removal(std::slice::from_ref(&dir))
            .is_some()
    );
}

#[test]
fn no_git_step_starts_in_a_folder_being_removed() {
    let fx = Fixture::new();
    let (thread, dir) = worktree(&fx, "Held");
    let claim = fx.engine.claim_removal(std::slice::from_ref(&dir)).unwrap();
    for refused in [
        fx.engine.create_branch(&thread.id, "other", None).err(),
        fx.engine.commit_all(&thread.id, "message").err(),
        fx.engine.push_branch(&thread.id).err(),
        fx.engine.update_from_base(&thread.id).err(),
    ] {
        let error = refused.expect("refused").to_string();
        assert!(error.contains("cleaning up"), "{error}");
    }
    drop(claim);
    fx.engine.create_branch(&thread.id, "other", None).unwrap();
}

#[test]
fn turning_the_merge_rule_off_during_a_cleanup_stops_it() {
    let fx = Fixture::new();
    let (_, dir) = worktree(&fx, "Merged");
    rules(
        &fx,
        CleanupRules {
            worktree_on_merge: true,
            ..Default::default()
        },
    );
    let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
    let pr = |_: &std::path::Path| {
        Ok(Some(PullRequestInfo {
            host: PrHost::GitHub,
            number: 1,
            url: "https://example.invalid/pr/1".into(),
            title: "Done".into(),
            state: "MERGED".into(),
            is_draft: false,
            head_branch: "work".into(),
            base_branch: "main".into(),
            head_sha: head.clone(),
            ended_at: String::new(),
        }))
    };
    let now = now_ms() + LATER;
    let plan = fx
        .engine
        .plan_cleanup(CleanupScope::Rules, &[], now, &pr)
        .unwrap();
    assert_eq!(plan.candidates.len(), 1);

    rules(&fx, CleanupRules::default());
    let mut report = plan.report;
    fx.engine
        .remove_candidate(&plan.candidates[0], &[], now, &mut report)
        .unwrap();
    assert!(dir.is_dir(), "{report:?}");
}

#[test]
fn what_was_removed_is_saved_before_the_cleanup_ends() {
    let fx = Fixture::new();
    worktree(&fx, "One");
    worktree(&fx, "Two");
    rules(&fx, inactive());
    let now = now_ms() + LATER;
    let plan = fx
        .engine
        .plan_cleanup(CleanupScope::Rules, &[], now, &|_| Ok(None))
        .unwrap();
    let mut report = plan.report;
    fx.engine
        .remove_candidate(&plan.candidates[0], &[], now, &mut report)
        .unwrap();
    // The window closes here: nothing calls `finish_cleanup`.
    assert_eq!(fx.engine.last_cleanup().unwrap(), Some(report));
}
