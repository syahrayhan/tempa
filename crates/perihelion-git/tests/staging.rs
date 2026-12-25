mod common;

use perihelion_git::{
    Error, commit_staged, commit_subjects_since, commits_ahead_of_upstream, discard_file,
    fetch_origin, push_branch, stage_file, unstage_file,
};

#[test]
fn stage_and_unstage_with_head() {
    let t = repo!(committed);
    t.write("a.txt", "a\n");
    t.write("b.txt", "b\n");
    stage_file(&t.root, "a.txt").unwrap();
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "a.txt");
    unstage_file(&t.root, "a.txt").unwrap();
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "");
    assert!(t.exists("a.txt"));

    // Staging a deletion works too.
    std::fs::remove_file(t.path("README.md")).unwrap();
    stage_file(&t.root, "README.md").unwrap();
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "README.md");
    assert!(matches!(
        stage_file(&t.root, ""),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn unstage_on_unborn_head() {
    let t = repo!();
    t.write("a.txt", "a\n");
    stage_file(&t.root, "a.txt").unwrap();
    unstage_file(&t.root, "a.txt").unwrap();
    assert_eq!(t.git(&["status", "--porcelain"]), "?? a.txt");
}

#[test]
fn discard_tracked_and_untracked() {
    let t = repo!(committed);
    t.write("README.md", "changed\n");
    discard_file(&t.root, "README.md").unwrap();
    assert_eq!(t.read("README.md"), "hello\n");

    std::fs::remove_file(t.path("README.md")).unwrap();
    discard_file(&t.root, "README.md").unwrap();
    assert_eq!(t.read("README.md"), "hello\n");

    t.write("new.txt", "x\n");
    t.write("dir/inner.txt", "y\n");
    discard_file(&t.root, "new.txt").unwrap();
    discard_file(&t.root, "dir").unwrap();
    assert!(!t.exists("new.txt") && !t.exists("dir/inner.txt"));
    assert_eq!(t.git(&["status", "--porcelain"]), "");
}

#[test]
fn discard_rejects_unsafe_paths() {
    let t = repo!(committed);
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();

    for bad in [
        "../victim.txt".to_string(),
        victim.to_string_lossy().into_owned(),
        ".git/config".to_string(),
        "".to_string(),
    ] {
        assert!(
            matches!(discard_file(&t.root, &bad), Err(Error::InvalidInput(_))),
            "{bad:?}"
        );
    }
    assert!(victim.exists());
    assert!(t.exists(".git/config"));
    assert!(matches!(
        discard_file(&t.root, "missing.txt"),
        Err(Error::InvalidInput(_))
    ));

    #[cfg(unix)]
    {
        // A symlink to an outside directory must not be followed.
        std::os::unix::fs::symlink(outside.path(), t.path("link")).unwrap();
        assert!(discard_file(&t.root, "link/victim.txt").is_err());
        assert!(victim.exists());
        // An untracked symlink itself is removed, its target is kept.
        discard_file(&t.root, "link").unwrap();
        assert!(!t.exists("link") && victim.exists());
    }
}

#[test]
fn commit_staged_only_commits_the_index() {
    let t = repo!(committed);
    t.write("a.txt", "a\n");
    t.write("b.txt", "b\n");
    assert!(matches!(
        commit_staged(&t.root, "m"),
        Err(Error::NothingToCommit)
    ));
    stage_file(&t.root, "a.txt").unwrap();
    assert!(matches!(
        commit_staged(&t.root, "  "),
        Err(Error::InvalidInput(_))
    ));
    let sha = commit_staged(&t.root, "add a").unwrap();
    assert_eq!(sha, t.git(&["rev-parse", "HEAD"]));
    assert_eq!(
        t.git(&["show", "--name-only", "--format=", "HEAD"]),
        "a.txt"
    );
    assert_eq!(t.git(&["status", "--porcelain"]), "?? b.txt");
}

#[test]
fn commit_staged_on_unborn_head() {
    let t = repo!();
    t.write("a.txt", "a\n");
    stage_file(&t.root, "a.txt").unwrap();
    let sha = commit_staged(&t.root, "first").unwrap();
    assert_eq!(sha, t.git(&["rev-parse", "HEAD"]));
}

fn with_bare_origin(t: &common::TestRepo) -> (tempfile::TempDir, std::path::PathBuf) {
    let bare = tempfile::tempdir().unwrap();
    let path = bare.path().canonicalize().unwrap();
    common::run_git(&path, &["init", "-q", "--bare", "-b", "main"]);
    t.git(&["remote", "add", "origin", path.to_str().unwrap()]);
    (bare, path)
}

#[test]
fn push_sets_upstream_then_pushes_plainly() {
    let t = repo!(committed);
    let (_keep, bare) = with_bare_origin(&t);
    t.git(&["checkout", "-q", "-b", "feature"]);

    let summary = push_branch(&t.root).unwrap();
    assert!(summary.contains("refs/heads/feature"), "{summary}");
    assert_eq!(t.git(&["config", "branch.feature.remote"]), "origin");
    assert_eq!(
        common::run_git(&bare, &["rev-parse", "feature"]),
        t.git(&["rev-parse", "HEAD"])
    );

    t.write("n.txt", "n\n");
    let sha = t.commit_all("more");
    push_branch(&t.root).unwrap();
    assert_eq!(common::run_git(&bare, &["rev-parse", "feature"]), sha);
}

#[test]
fn a_tag_of_the_branchs_name_does_not_rename_the_branch() {
    let t = repo!(committed);
    let remote = tempfile::tempdir().unwrap();
    common::run_git(remote.path(), &["init", "--bare", "-q"]);
    t.git(&["remote", "add", "origin", &remote.path().to_string_lossy()]);
    t.git(&["switch", "-q", "-c", "v2"]);
    t.git(&["tag", "v2"]);
    let repo = perihelion_git::Repo::discover(&t.root).unwrap();
    assert_eq!(repo.current_branch().unwrap().as_deref(), Some("v2"));
    push_branch(&t.root).unwrap();
    // What `pull_request_create` checks and pushes is the branch's name too.
    let on = perihelion_git::repo_of_remote("https://github.com/o/r.git").unwrap();
    let refused = perihelion_git::push_for_pull_request(&t.root, &on, &["v2"]).unwrap_err();
    assert!(
        refused.to_string().contains("`v2` is a protected"),
        "{refused}"
    );
}

#[test]
fn push_never_forces_and_rejects_detached_head() {
    let t = repo!(committed);
    let (_keep, bare) = with_bare_origin(&t);
    push_branch(&t.root).unwrap();
    let pushed = common::run_git(&bare, &["rev-parse", "main"]);

    // Rewrite local history so a plain push is a non-fast-forward.
    t.git(&["commit", "-q", "--amend", "-m", "rewritten"]);
    assert!(push_branch(&t.root).is_err());
    assert_eq!(common::run_git(&bare, &["rev-parse", "main"]), pushed);

    t.git(&["checkout", "-q", "--detach"]);
    assert!(matches!(push_branch(&t.root), Err(Error::InvalidInput(_))));
}

#[cfg(unix)]
#[test]
fn cancelling_a_push_stops_it_and_keeps_the_commit() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let t = repo!(committed);
    let (_keep, bare) = with_bare_origin(&t);
    let hook = t.root.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let head = t.git(&["rev-parse", "HEAD"]);

    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let start = Instant::now();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        flag.store(true, Ordering::Relaxed);
    });
    let error = perihelion_git::cancellable(cancel.clone(), || push_branch(&t.root)).unwrap_err();
    assert!(error.to_string().contains("cancelled"), "{error}");
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(t.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(common::run_git(&bare, &["for-each-ref"]), "");
    // Nothing else starts once cancelled.
    assert!(perihelion_git::cancellable(cancel, || push_branch(&t.root)).is_err());
}

#[test]
fn push_without_origin_fails_and_fetch_without_origin_fails() {
    let t = repo!(committed);
    assert!(push_branch(&t.root).is_err());
    assert!(fetch_origin(&t.root).is_err());
}

#[test]
fn commits_ahead_counts_unpushed_work() {
    let t = repo!(committed);
    let (_keep, _bare) = with_bare_origin(&t);
    t.git(&["checkout", "-q", "-b", "feature"]);
    // Never pushed: no upstream yet.
    assert_eq!(commits_ahead_of_upstream(&t.root).unwrap(), None);
    push_branch(&t.root).unwrap();
    assert_eq!(commits_ahead_of_upstream(&t.root).unwrap(), Some(0));
    t.write("a.txt", "a\n");
    t.commit_all("one");
    t.write("b.txt", "b\n");
    t.commit_all("two");
    assert_eq!(commits_ahead_of_upstream(&t.root).unwrap(), Some(2));
    push_branch(&t.root).unwrap();
    assert_eq!(commits_ahead_of_upstream(&t.root).unwrap(), Some(0));
}

#[test]
fn commit_subjects_since_the_base() {
    let t = repo!(committed);
    t.git(&["checkout", "-q", "-b", "feature"]);
    assert!(
        commit_subjects_since(&t.root, "main", 10)
            .unwrap()
            .is_empty()
    );
    for subject in ["one", "two", "three"] {
        t.write(&format!("{subject}.txt"), "x\n");
        t.commit_all(subject);
    }
    assert_eq!(
        commit_subjects_since(&t.root, "main", 10).unwrap(),
        ["one", "two", "three"]
    );
    // The newest are kept when there are more than asked for.
    assert_eq!(
        commit_subjects_since(&t.root, "main", 2).unwrap(),
        ["two", "three"]
    );
    assert!(commit_subjects_since(&t.root, "-x", 2).is_err());
}
