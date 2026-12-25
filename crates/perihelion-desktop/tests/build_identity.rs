#[path = "../build_source.rs"]
mod build_source;

use build_source::{channel, metadata, short_revision};
use std::{path::Path, process::Command};

#[test]
fn revision_requires_a_complete_hexadecimal_commit_id() {
    assert_eq!(
        short_revision(&"ABCD".repeat(10)).as_deref(),
        Some("abcdabcdabcd")
    );
    assert_eq!(
        short_revision(&"F".repeat(64)).as_deref(),
        Some("ffffffffffff")
    );
    for invalid in ["main", "1234567", "token\nbranch-name", &"g".repeat(40)] {
        assert_eq!(short_revision(invalid), None);
    }
}

#[test]
fn release_channel_requires_the_release_workflow_and_a_tag() {
    assert_eq!(channel(false, Some("Release"), Some("tag")), "Local");
    assert_eq!(channel(true, Some("Release"), Some("branch")), "CI");
    assert_eq!(channel(true, Some("CI"), Some("tag")), "CI");
    assert_eq!(channel(true, Some("Release"), Some("tag")), "Release build");
}

#[test]
fn git_revision_is_the_checkout_head_but_an_archive_in_the_checkout_is_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let run = |dir: &Path, args: &[&str]| {
        let result = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git fixture failed: {:?}",
            result.status
        );
        String::from_utf8(result.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    };
    run(root, &["init", "-q", "-b", "fixture"]);
    run(root, &["commit", "--allow-empty", "-qm", "one"]);
    let expected = short_revision(&run(root, &["rev-parse", "HEAD"]));
    assert!(expected.is_some());
    let (actual, watch) = metadata(root);
    assert_eq!(actual, expected);
    assert!(watch.iter().any(|p| p.ends_with("HEAD")));
    assert!(watch.iter().any(|p| p.ends_with("refs/heads/fixture")));
    let archive = root.join("source");
    std::fs::create_dir(&archive).unwrap();
    assert_eq!(metadata(&archive), (None, vec![]));
    let worktree = root.join("detached");
    run(root, &["worktree", "add", "-q", "--detach", "detached"]);
    let (actual, watch) = metadata(&worktree);
    assert_eq!(actual, expected);
    assert!(watch.contains(&worktree.join(".git")));
}
