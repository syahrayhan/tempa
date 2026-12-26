//! `/multitask`: one subagent chat per part, each on its own worktree.

mod common;

use common::Fixture;
use perihelion_engine::{Isolation, Subtask};

fn parts(n: usize) -> Vec<Subtask> {
    (0..n)
        .map(|ix| Subtask {
            title: format!("Part {ix}"),
            task: format!("Do part {ix}"),
        })
        .collect()
}

#[test]
fn every_part_gets_a_child_chat_with_its_own_worktree() {
    let fx = Fixture::new();
    let parent = fx.thread("Big task", Isolation::ProjectRoot);
    let children = fx.engine.start_subtasks(&parent.id, &parts(3)).unwrap();
    assert_eq!(children.len(), 3);
    let mut dirs = Vec::new();
    for (ix, child) in children.iter().enumerate() {
        assert_eq!(child.parent_thread_id.as_ref(), Some(&parent.id));
        assert_eq!(child.project_id, parent.project_id);
        assert_eq!(child.title, format!("Subtask: Part {ix}"));
        assert!(child.worktree_path.is_some());
        assert!(child.branch.is_some());
        dirs.push(fx.engine.workdir(child).unwrap());
    }
    dirs.sort();
    dirs.dedup();
    assert_eq!(dirs.len(), 3, "parts never share a checkout");
    // Parent plus three children.
    assert_eq!(fx.engine.threads(&fx.project.id).unwrap().len(), 4);
}

#[test]
fn a_part_starts_at_its_parents_commit() {
    let fx = Fixture::new();
    // With a remote, where an ordinary new worktree would start.
    let head = common::git(&fx.project_dir, &["rev-parse", "HEAD"]);
    let name = common::git(&fx.project_dir, &["branch", "--show-current"]);
    let remote = format!("refs/remotes/origin/{}", name.trim());
    common::git(&fx.project_dir, &["update-ref", &remote, head.trim()]);
    let parent = fx.thread("Big task", Isolation::Worktree);
    let dir = fx.engine.workdir(&parent).unwrap();
    std::fs::write(dir.join("parent.txt"), "from the parent").unwrap();
    common::git(&dir, &["add", "parent.txt"]);
    common::git(&dir, &["commit", "-qm", "parent work"]);
    for child in fx.engine.start_subtasks(&parent.id, &parts(2)).unwrap() {
        assert!(
            fx.engine
                .workdir(&child)
                .unwrap()
                .join("parent.txt")
                .is_file()
        );
    }
}

#[test]
fn too_few_or_too_many_parts_make_nothing() {
    let fx = Fixture::new();
    let parent = fx.thread("Big task", Isolation::ProjectRoot);
    assert!(fx.engine.start_subtasks(&parent.id, &parts(1)).is_err());
    assert!(fx.engine.start_subtasks(&parent.id, &parts(7)).is_err());
    assert_eq!(fx.engine.threads(&fx.project.id).unwrap().len(), 1);
}

#[test]
fn a_project_without_commits_makes_nothing() {
    let fx = Fixture::new();
    let dir = fx.project_dir.parent().unwrap().join("bare");
    std::fs::create_dir_all(&dir).unwrap();
    common::git(&dir, &["init", "-q"]);
    let project = fx.engine.add_project(&dir).unwrap();
    let parent = fx
        .engine
        .create_thread(&project.id, "Task", Isolation::ProjectRoot)
        .unwrap();
    let error = fx.engine.start_subtasks(&parent.id, &parts(2)).unwrap_err();
    assert!(error.to_string().contains("worktree"), "{error}");
    assert_eq!(fx.engine.threads(&project.id).unwrap().len(), 1);
}
