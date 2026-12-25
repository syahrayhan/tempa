mod common;

use perihelion_git::{Error, Repo, is_git_available, sanitize_branch_name, worktree_safety};

use common::run_git;

#[test]
fn discover_from_root_and_subdirectory() {
    let t = repo!(committed);
    t.write("deep/er/file.txt", "x\n");
    let from_root = Repo::discover(&t.root).unwrap();
    assert_eq!(from_root.root(), t.root);
    let from_sub = Repo::discover(t.path("deep/er")).unwrap();
    assert_eq!(from_sub.root(), t.root);
}

#[test]
fn discover_rejects_non_repositories_and_missing_paths() {
    if !is_git_available() {
        eprintln!("skipping: `git` is not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    match Repo::discover(tmp.path()) {
        Err(Error::NotARepository(p)) => assert_eq!(p, tmp.path()),
        other => panic!("expected NotARepository, got {other:?}"),
    }
    let missing = tmp.path().join("nope");
    assert!(matches!(
        Repo::discover(&missing),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn branch_and_head_detection() {
    let t = repo!();
    let repo = Repo::discover(&t.root).unwrap();
    // Unborn branch: named, but no commit yet.
    assert_eq!(repo.current_branch().unwrap().as_deref(), Some("main"));
    assert_eq!(repo.head_commit().unwrap(), None);

    t.write("a.txt", "a\n");
    let sha = t.commit_all("first");
    assert_eq!(repo.head_commit().unwrap().as_deref(), Some(sha.as_str()));
    assert_eq!(sha.len(), 40);

    t.git(&["checkout", "-q", "-b", "feature/x"]);
    assert_eq!(repo.current_branch().unwrap().as_deref(), Some("feature/x"));

    t.git(&["checkout", "-q", "--detach"]);
    assert_eq!(repo.current_branch().unwrap(), None);
    assert_eq!(repo.head_commit().unwrap().as_deref(), Some(sha.as_str()));
}

#[test]
fn default_branch_resolution() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    assert_eq!(repo.default_branch().unwrap(), "main");

    // origin/HEAD wins over local candidates.
    t.git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    t.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/develop",
    ]);
    assert_eq!(repo.default_branch().unwrap(), "develop");
}

#[test]
fn default_branch_falls_back_to_master_then_current() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    t.git(&["branch", "-m", "main", "master"]);
    assert_eq!(repo.default_branch().unwrap(), "master");

    t.git(&["branch", "-m", "master", "work"]);
    assert_eq!(repo.default_branch().unwrap(), "work");

    t.git(&["checkout", "-q", "--detach"]);
    t.git(&["branch", "-D", "work"]);
    assert!(matches!(repo.default_branch(), Err(Error::NoDefaultBranch)));
}

#[test]
fn create_list_and_remove_worktree() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let wt_dir = parent.path().join("agent thread 1");

    let wt = repo.create_worktree(&wt_dir, "agent/one", None).unwrap();
    assert_eq!(wt.branch.as_deref(), Some("agent/one"));
    assert!(!wt.is_main && !wt.locked);
    assert_eq!(wt.head, repo.head_commit().unwrap().unwrap());
    assert_eq!(
        wt.path.canonicalize().unwrap(),
        wt_dir.canonicalize().unwrap()
    );
    assert!(wt_dir.join("README.md").is_file());

    let all = repo.list_worktrees().unwrap();
    assert_eq!(all.len(), 2);
    assert!(all[0].is_main);
    assert_eq!(all[0].path.canonicalize().unwrap(), t.root);
    assert_eq!(all[0].branch.as_deref(), Some("main"));
    assert_eq!(all[1], wt);

    // The linked worktree is itself discoverable and reports its own branch.
    let linked = Repo::discover(&wt_dir).unwrap();
    assert_eq!(
        linked.current_branch().unwrap().as_deref(),
        Some("agent/one")
    );

    repo.remove_worktree(&wt_dir, false).unwrap();
    assert!(!wt_dir.exists());
    assert_eq!(repo.list_worktrees().unwrap().len(), 1);
    // The branch survives removal.
    t.git(&["rev-parse", "--verify", "refs/heads/agent/one"]);
}

#[test]
fn create_worktree_uses_base_ref_and_existing_branches() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let first = repo.head_commit().unwrap().unwrap();
    t.write("more.txt", "more\n");
    t.commit_all("second");
    t.git(&["tag", "v1", &first]);
    let parent = tempfile::tempdir().unwrap();

    let from_tag = repo
        .create_worktree(&parent.path().join("a"), "from-tag", Some("v1"))
        .unwrap();
    assert_eq!(from_tag.head, first);

    t.git(&["branch", "existing"]);
    let existing = repo
        .create_worktree(&parent.path().join("b"), "existing", Some("v1"))
        .unwrap();
    assert_eq!(existing.branch.as_deref(), Some("existing"));
    assert_eq!(existing.head, repo.head_commit().unwrap().unwrap());

    // A branch cannot be checked out in two worktrees.
    assert!(matches!(
        repo.create_worktree(&parent.path().join("c"), "existing", None),
        Err(Error::Git { .. })
    ));
}

#[test]
fn create_worktree_rejects_bad_names() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("w");
    for bad in ["has space", "-leading", "", "a..b", "x.lock"] {
        assert!(
            matches!(
                repo.create_worktree(&dir, bad, None),
                Err(Error::InvalidInput(_))
            ),
            "{bad:?} should be rejected"
        );
    }
    assert!(matches!(
        repo.create_worktree(&dir, "ok", Some("--evil")),
        Err(Error::InvalidInput(_))
    ));
    assert!(!dir.exists());
}

#[test]
fn remove_worktree_requires_force_when_dirty() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("w");
    repo.create_worktree(&dir, "dirty", None).unwrap();
    std::fs::write(dir.join("scratch.txt"), "wip\n").unwrap();

    let err = repo.remove_worktree(&dir, false).unwrap_err();
    assert!(matches!(err, Error::Git { .. }), "{err:?}");
    assert!(dir.exists());
    repo.remove_worktree(&dir, true).unwrap();
    assert!(!dir.exists());
}

#[test]
fn locked_worktrees_are_reported() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("w");
    repo.create_worktree(&dir, "locked-one", None).unwrap();
    run_git(
        &t.root,
        &[
            "worktree",
            "lock",
            "--reason",
            "in use",
            dir.to_str().unwrap(),
        ],
    );
    let wts = repo.list_worktrees().unwrap();
    assert!(wts[1].locked);
    assert!(!wts[0].locked);
}

#[test]
fn detached_worktree_has_no_branch() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("d");
    run_git(
        &t.root,
        &["worktree", "add", "--detach", dir.to_str().unwrap()],
    );
    let wts = repo.list_worktrees().unwrap();
    assert_eq!(wts[1].branch, None);
    assert_eq!(wts[1].head, repo.head_commit().unwrap().unwrap());
}

#[test]
fn sanitized_names_are_valid_refs() {
    if !is_git_available() {
        eprintln!("skipping: `git` is not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let inputs = [
        "Fix the login bug",
        "",
        "   ",
        "///",
        "../../etc/passwd",
        "feature/ünïcode 日本語 ☕",
        "@{",
        "a..b",
        "x.lock",
        "-rf",
        "HEAD",
        "refs/heads/main",
        &"long title ".repeat(30),
        "tab\tand\nnewline",
        "~^:?*[\\",
    ];
    for input in inputs {
        let name = sanitize_branch_name(input);
        assert!(
            !name.is_empty() && name.len() <= 48,
            "{input:?} -> {name:?}"
        );
        assert!(name.is_ascii());
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(tmp.path())
            .args(["check-ref-format", "--branch", &name])
            .output()
            .unwrap();
        // `git check-ref-format --branch` does not need a repository for plain names.
        assert!(
            out.status.success(),
            "{input:?} -> {name:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn carry_changes_brings_edits_and_untracked_files_into_a_new_worktree() {
    let t = repo!(committed);
    t.write("src/lib.rs", "fn a() {}\n");
    t.write("gone.txt", "bye\n");
    t.commit_all("more");
    // Unstaged edit, staged new file, deletion, untracked file, ignored file.
    t.write("README.md", "hello\nworld\n");
    t.write("staged.txt", "staged\n");
    t.git(&["add", "staged.txt"]);
    std::fs::remove_file(t.path("gone.txt")).unwrap();
    t.write("notes/todo.md", "- carry me\n");
    t.write("debug.log", "ignored\n");

    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("wt");
    let wt = repo.create_worktree(&dir, "carry", None).unwrap();

    let carried = perihelion_git::carry_changes(&t.root, &wt.path).unwrap();
    assert_eq!(carried.patched, 3);
    assert_eq!(carried.copied, 1);
    assert_eq!(carried.files(), 4);

    let read = |rel: &str| std::fs::read_to_string(wt.path.join(rel)).unwrap();
    assert_eq!(read("README.md"), "hello\nworld\n");
    assert_eq!(read("staged.txt"), "staged\n");
    assert_eq!(read("notes/todo.md"), "- carry me\n");
    assert!(!wt.path.join("gone.txt").exists());
    assert!(!wt.path.join("debug.log").exists());
    // The original checkout keeps its changes.
    assert_eq!(t.read("README.md"), "hello\nworld\n");
    assert!(t.exists("notes/todo.md"));
    assert!(!t.git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn carry_changes_with_a_clean_checkout_brings_nothing() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let wt = repo
        .create_worktree(&parent.path().join("wt"), "clean", None)
        .unwrap();
    let carried = perihelion_git::carry_changes(&t.root, &wt.path).unwrap();
    assert_eq!(carried.files(), 0);
    assert!(perihelion_git::carry_changes(&t.root, &t.root).is_err());
}

#[test]
fn spotlight_shows_a_worktree_in_the_checkout_and_takes_it_back_out() {
    let t = repo!(committed);
    t.write("src/lib.rs", "fn a() {}\n");
    t.commit_all("more");
    let before_status = t.git(&["status", "--porcelain"]);
    let readme = t.read("README.md");

    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let wt = repo
        .create_worktree(&parent.path().join("wt"), "spot", None)
        .unwrap();
    // A commit on the worktree branch, an uncommitted edit and a new file.
    std::fs::write(wt.path.join("src/lib.rs"), "fn a() { b() }\n").unwrap();
    run_git(&wt.path, &["commit", "-am", "call b"]);
    std::fs::write(wt.path.join("README.md"), "spotlit\n").unwrap();
    std::fs::create_dir_all(wt.path.join("new/deep")).unwrap();
    std::fs::write(wt.path.join("new/deep/file.txt"), "fresh\n").unwrap();

    let record = perihelion_git::spotlight_on(&wt.path, &t.root).unwrap();
    assert_eq!(record.patched, 2);
    assert_eq!(record.copied, vec!["new/deep/file.txt".to_owned()]);
    assert_eq!(record.files(), 3);
    assert_eq!(t.read("src/lib.rs"), "fn a() { b() }\n");
    assert_eq!(t.read("README.md"), "spotlit\n");
    assert_eq!(t.read("new/deep/file.txt"), "fresh\n");

    assert!(
        perihelion_git::spotlight_off(&t.root, &record)
            .unwrap()
            .is_empty()
    );
    assert_eq!(t.read("src/lib.rs"), "fn a() {}\n");
    assert_eq!(t.read("README.md"), readme);
    assert!(!t.exists("new"));
    assert_eq!(t.git(&["status", "--porcelain"]), before_status);
    // The worktree keeps its work.
    assert_eq!(
        std::fs::read_to_string(wt.path.join("README.md")).unwrap(),
        "spotlit\n"
    );
}

#[test]
fn ending_a_spotlight_keeps_a_copied_file_edited_in_the_checkout() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let wt = repo
        .create_worktree(&parent.path().join("wt"), "spot", None)
        .unwrap();
    std::fs::write(wt.path.join("notes.txt"), "from the agent\n").unwrap();
    std::fs::write(wt.path.join("other.txt"), "untouched\n").unwrap();
    let record = perihelion_git::spotlight_on(&wt.path, &t.root).unwrap();
    assert_eq!(record.copied_fingerprints.len(), 2);

    std::fs::write(t.root.join("notes.txt"), "from the agent\nand my edit\n").unwrap();
    let kept = perihelion_git::spotlight_off(&t.root, &record).unwrap();
    assert_eq!(kept, vec!["notes.txt".to_owned()]);
    assert_eq!(t.read("notes.txt"), "from the agent\nand my edit\n");
    assert!(!t.exists("other.txt"));
}

#[test]
fn spotlight_needs_a_clean_checkout() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let wt = repo
        .create_worktree(&parent.path().join("wt"), "spot", None)
        .unwrap();
    std::fs::write(wt.path.join("README.md"), "spotlit\n").unwrap();
    t.write("mine.txt", "user work\n");
    let error = perihelion_git::spotlight_on(&wt.path, &t.root).unwrap_err();
    assert!(error.to_string().contains("uncommitted"), "{error}");
    assert!(t.read("README.md") != "spotlit\n");
    assert!(perihelion_git::spotlight_on(&t.root, &t.root).is_err());
}

#[test]
fn a_removal_sees_new_files_whatever_the_user_hides_from_status() {
    let t = repo!(committed);
    let repo = Repo::discover(&t.root).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("wt");
    repo.create_worktree(&dir, "side", None).unwrap();
    t.git(&["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(dir.join("late.txt"), "written after the last check").unwrap();
    assert!(repo.remove_worktree(&dir, false).is_err());
    assert!(dir.join("late.txt").exists());
}

#[test]
fn a_folder_merely_named_like_node_modules_counts_as_ignored_files() {
    let t = repo!(committed);
    t.write(".gitignore", "node_modules/\nmy_node_modules/\n");
    t.commit_all("ignore");
    t.write("node_modules/a.js", "x\n");
    assert!(!worktree_safety(&t.root, "main").unwrap().ignored);
    t.write("my_node_modules/notes.txt", "x\n");
    assert!(worktree_safety(&t.root, "main").unwrap().ignored);
}

#[cfg(unix)]
#[test]
fn a_mode_change_counts_even_when_the_user_hides_it() {
    use std::os::unix::fs::PermissionsExt;
    let t = repo!(committed);
    t.write("run.sh", "#!/bin/sh\n");
    t.commit_all("script");
    t.git(&["config", "core.fileMode", "false"]);
    std::fs::set_permissions(
        t.root.join("run.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(worktree_safety(&t.root, "main").unwrap().uncommitted, 1);
}
