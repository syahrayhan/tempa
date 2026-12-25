//! The permission flow and change review: changes, diff, checkpoints.

mod common;

use common::{Answer, Fixture, git, of_kind};
use perihelion_acp::AgentEvent;
use perihelion_core::{ItemKind, ItemStatus, ThreadStatus};
use perihelion_engine::Isolation;
use perihelion_git::ChangeKind;

#[test]
fn an_approved_edit_becomes_a_file_change_that_review_and_restore_can_see() {
    let fx = Fixture::new();
    let thread = fx.thread("Edit flow", Isolation::Worktree);
    let workdir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    let mut driver = fx.driver();

    let result = driver.turn(&thread, &fx.a, "please edit the readme");

    // The permission request paused the thread, and the turn resumed after it.
    assert_eq!(result.status_at_permission, [ThreadStatus::NeedsApproval]);
    let asked = result
        .events
        .iter()
        .find_map(|e| match e {
            AgentEvent::PermissionRequest { options, .. } => Some(options.len()),
            _ => None,
        })
        .expect("permission request");
    assert_eq!(asked, 2);
    let stored = fx.engine.store().get_thread(&thread.id).unwrap().unwrap();
    assert_eq!(stored.status, ThreadStatus::Idle);

    // The FileChange item.
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let file_changes = of_kind(&view.items, ItemKind::FileChange);
    assert_eq!(file_changes.len(), 1);
    let item = file_changes[0];
    assert_eq!(item.status, ItemStatus::Completed);
    assert_eq!(item.text, "PERIHELION_MOCK.md (+3 -0)");
    let detail = item.detail.as_ref().unwrap();
    assert_eq!(detail["path"], "PERIHELION_MOCK.md");
    assert!(detail["old_text"].is_null());
    assert!(
        detail["new_text"]
            .as_str()
            .unwrap()
            .starts_with("# Perihelion mock agent")
    );
    let in_ui = result
        .changes
        .iter()
        .filter(|c| c.item.id == item.id)
        .collect::<Vec<_>>();
    assert!(in_ui[0].created);
    assert_eq!(in_ui[0].item.status, ItemStatus::InProgress);

    // It is in the thread's worktree, not in the main checkout.
    assert!(workdir.join("PERIHELION_MOCK.md").is_file());
    assert!(!fx.project_dir.join("PERIHELION_MOCK.md").exists());

    // Review.
    let changes = fx.engine.changes(&thread.id).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "PERIHELION_MOCK.md");
    assert_eq!(changes[0].kind, ChangeKind::Untracked);
    assert_eq!(changes[0].additions, 3);
    let diff = fx.engine.diff(&thread.id).unwrap();
    assert!(diff.contains("+++ b/PERIHELION_MOCK.md"), "{diff}");
    assert!(diff.contains("+# Perihelion mock agent"));

    // Restoring the checkpoint taken before the turn removes the file again.
    let checkpoints = fx.engine.checkpoints(&thread.id).unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].label, format!("run-1 {}", thread.id));
    fx.engine
        .restore_checkpoint(&thread.id, &checkpoints[0].id)
        .unwrap();
    assert!(!workdir.join("PERIHELION_MOCK.md").exists());
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());
    assert_eq!(fx.engine.diff(&thread.id).unwrap(), "");
    assert_eq!(git(&workdir, &["status", "--porcelain"]), "");
}

#[test]
fn a_rejected_edit_leaves_the_tree_alone() {
    let fx = Fixture::new();
    let thread = fx.thread("Reject", Isolation::Worktree);
    let mut driver = fx.driver();
    let result = driver.turn_with(&thread, &fx.a, "please edit the readme", Answer::Reject);
    assert_eq!(result.status_at_permission, [ThreadStatus::NeedsApproval]);

    let view = fx.engine.thread_view(&thread.id).unwrap();
    let file_changes = of_kind(&view.items, ItemKind::FileChange);
    assert_eq!(file_changes.len(), 1);
    assert_eq!(file_changes[0].status, ItemStatus::Failed);
    assert_eq!(file_changes[0].text, "PERIHELION_MOCK.md");
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());
    assert_eq!(view.thread.status, ThreadStatus::Idle);
}

#[test]
fn restoring_an_unknown_checkpoint_fails() {
    let fx = Fixture::new();
    let thread = fx.thread("Unknown", Isolation::Worktree);
    assert!(
        fx.engine
            .restore_checkpoint(&thread.id, "deadbeefdeadbeef")
            .is_err()
    );
}

#[test]
fn manual_edits_show_up_in_changes_too() {
    let fx = Fixture::new();
    let thread = fx.thread("Manual", Isolation::ProjectRoot);
    std::fs::write(fx.project_dir.join("AGENTS.md"), "# Changed\n").unwrap();
    let changes = fx.engine.changes(&thread.id).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, ChangeKind::Modified);
    assert!(
        fx.engine
            .diff(&thread.id)
            .unwrap()
            .contains("-# Demo project")
    );
}
