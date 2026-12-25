//! Update from base: the base branch merged into a worktree chat's branch.

mod common;

use common::{Fixture, git};
use perihelion_engine::{BaseUpdate, Isolation};

fn base_of(fx: &Fixture) -> String {
    git(&fx.project_dir, &["branch", "--show-current"])
}

#[test]
fn a_clean_base_merges_and_conflicts_go_to_the_agent() {
    let fx = Fixture::new();
    let shared = fx.thread("Shared", Isolation::ProjectRoot);
    let error = fx.engine.update_from_base(&shared.id).unwrap_err();
    assert!(error.to_string().contains("worktree"), "{error}");

    let thread = fx.thread("Feature", Isolation::Worktree);
    let base = base_of(&fx);
    let dir = fx.engine.workdir_of(&thread.id).unwrap();
    assert_eq!(
        fx.engine.update_from_base(&thread.id).unwrap(),
        BaseUpdate::UpToDate { base: base.clone() }
    );

    // The base moves on without touching the chat's files: a clean merge.
    std::fs::write(fx.project_dir.join("base-only.txt"), "base\n").unwrap();
    git(&fx.project_dir, &["add", "-A"]);
    git(&fx.project_dir, &["commit", "-q", "-m", "base work"]);
    assert_eq!(
        fx.engine.update_from_base(&thread.id).unwrap(),
        BaseUpdate::Merged { base: base.clone() }
    );
    assert!(dir.join("base-only.txt").exists());

    // Both sides change the same file: the merge stops for the agent.
    std::fs::write(dir.join("clash.txt"), "chat side\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "chat work"]);
    std::fs::write(fx.project_dir.join("clash.txt"), "base side\n").unwrap();
    git(&fx.project_dir, &["add", "-A"]);
    git(&fx.project_dir, &["commit", "-q", "-m", "more base work"]);
    match fx.engine.update_from_base(&thread.id).unwrap() {
        BaseUpdate::Conflicts {
            base: merged,
            files,
            prompt,
        } => {
            assert_eq!(merged, base);
            assert_eq!(files, ["clash.txt"]);
            assert!(prompt.contains("- clash.txt"), "{prompt}");
        }
        other => panic!("{other:?}"),
    }
    assert!(perihelion_git::merge_in_progress(&dir).unwrap());
}
