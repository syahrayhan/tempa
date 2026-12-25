mod common;

use perihelion_git::{
    DiffRange, Error, create_checkpoint, diff_range, diff_since_checkpoint, list_checkpoints,
    prune_checkpoints_where, prune_old_checkpoints, restore_checkpoint,
};

struct Snapshot {
    index: Vec<u8>,
    head: String,
    branch: String,
    branches: String,
    porcelain: String,
}

fn snapshot(t: &common::TestRepo) -> Snapshot {
    Snapshot {
        index: std::fs::read(t.path(".git/index")).unwrap(),
        head: t.git(&["rev-parse", "HEAD"]),
        branch: t.git(&["symbolic-ref", "HEAD"]),
        branches: t.git(&["for-each-ref", "refs/heads", "refs/tags"]),
        porcelain: t.git(&["status", "--porcelain=v1", "-uall"]),
    }
}

fn assert_untouched(before: &Snapshot, after: &Snapshot) {
    assert!(
        before.index == after.index,
        "the real index must be byte-identical"
    );
    assert_eq!(before.head, after.head, "HEAD moved");
    assert_eq!(before.branch, after.branch, "current branch changed");
    assert_eq!(before.branches, after.branches, "branch refs changed");
    assert_eq!(before.porcelain, after.porcelain, "git status changed");
}

fn messy_repo() -> Option<common::TestRepo> {
    let t = common::init_with_commit()?;
    t.write("a.txt", "one\ntwo\n");
    t.commit_all("a");
    t.write("a.txt", "one\nTWO\nthree\n"); // unstaged modification
    t.write("staged.txt", "staged\n");
    t.git(&["add", "staged.txt"]); // staged addition
    t.write("untracked dir/ü.txt", "untracked\n");
    Some(t)
}

#[test]
fn create_and_list_checkpoints_without_touching_repository_state() {
    let Some(t) = messy_repo() else { return };
    let before = snapshot(&t);

    let first = create_checkpoint(&t.root, "before refactor").unwrap();
    let second = create_checkpoint(&t.root, "multi\nline label").unwrap();

    assert_untouched(&before, &snapshot(&t));
    assert_eq!(first.id.len(), 40);
    assert_ne!(first.id, before.head);
    assert_eq!(first.reference, "refs/perihelion/checkpoints/1");
    assert_eq!(second.reference, "refs/perihelion/checkpoints/2");
    assert_eq!(first.label, "before refactor");
    assert_eq!(second.label, "multi line label");
    assert!(first.created_at_ms > 1_600_000_000_000);

    let listed = list_checkpoints(&t.root).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, first.id);
    assert_eq!(listed[1].id, second.id);
    assert_eq!(listed[0].label, "before refactor");
    assert_eq!(listed[1].reference, second.reference);
    assert_eq!(listed[0].created_at_ms, first.created_at_ms);

    // The commit has HEAD as parent, a fixed identity and captures the whole work tree.
    assert_eq!(
        t.git(&["rev-parse", &format!("{}^", first.id)]),
        before.head
    );
    assert_eq!(
        t.git(&["log", "-1", "--format=%an <%ae>|%cn <%ce>", &first.id]),
        "Perihelion <perihelion@localhost>|Perihelion <perihelion@localhost>"
    );
    let files = t.git(&[
        "-c",
        "core.quotepath=off",
        "ls-tree",
        "-r",
        "--name-only",
        &first.id,
    ]);
    for expected in ["a.txt", "staged.txt", "untracked dir/ü.txt", "README.md"] {
        assert!(files.contains(expected), "{expected} missing from {files}");
    }
    assert_eq!(
        t.git(&["show", &format!("{}:a.txt", first.id)]),
        "one\nTWO\nthree"
    );

    // The refs keep the commits reachable and no temporary index is left behind.
    assert_eq!(
        t.git(&["for-each-ref", "--format=%(refname)", "refs/perihelion/"])
            .lines()
            .count(),
        2
    );
    let leftovers = std::fs::read_dir(t.path(".git"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("perihelion-index")
        })
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn restore_rolls_the_work_tree_back_and_removes_later_files() {
    let Some(t) = messy_repo() else { return };
    let cp = create_checkpoint(&t.root, "baseline").unwrap();
    let before = snapshot(&t);

    // Changes made after the checkpoint.
    t.write("later.txt", "created later\n");
    t.write("nested/deeper/later.txt", "also later\n");
    t.write("a.txt", "completely different\n");
    std::fs::remove_file(t.path("untracked dir/ü.txt")).unwrap();
    std::fs::remove_file(t.path("README.md")).unwrap();
    t.write("build.log", "ignored output\n");

    restore_checkpoint(&t.root, &cp.id).unwrap();

    assert!(
        !t.exists("later.txt"),
        "file created after the checkpoint must be removed"
    );
    assert!(
        !t.exists("nested"),
        "directories emptied by the restore must be removed"
    );
    assert_eq!(t.read("a.txt"), "one\nTWO\nthree\n");
    assert_eq!(t.read("untracked dir/ü.txt"), "untracked\n");
    assert_eq!(t.read("README.md"), "hello\n");
    assert_eq!(t.read("staged.txt"), "staged\n");
    assert!(
        t.exists("build.log"),
        "ignored files are not managed by checkpoints"
    );

    // HEAD, branch, refs and index are exactly as before; the tree matches the checkpoint again.
    assert_untouched(&before, &snapshot(&t));
    assert_eq!(diff_since_checkpoint(&t.root, &cp.id).unwrap(), "");
}

#[test]
fn restore_accepts_unique_prefixes_and_rejects_unknown_ids() {
    let Some(t) = messy_repo() else { return };
    let cp = create_checkpoint(&t.root, "x").unwrap();
    t.write("a.txt", "changed\n");
    restore_checkpoint(&t.root, &cp.id[..10]).unwrap();
    assert_eq!(t.read("a.txt"), "one\nTWO\nthree\n");

    for bad in ["", "abc", "deadbeefdeadbeef", "HEAD", "--help"] {
        assert!(
            matches!(
                restore_checkpoint(&t.root, bad),
                Err(Error::CheckpointNotFound(_))
            ),
            "{bad:?}"
        );
        assert!(matches!(
            diff_since_checkpoint(&t.root, bad),
            Err(Error::CheckpointNotFound(_))
        ));
    }
}

#[test]
fn restore_handles_files_turning_into_directories_and_back() {
    let t = repo!(committed);
    t.write("thing", "i am a file\n");
    let as_file = create_checkpoint(&t.root, "file").unwrap();
    std::fs::remove_file(t.path("thing")).unwrap();
    t.write("thing/inner.txt", "i am inside a dir\n");
    let as_dir = create_checkpoint(&t.root, "dir").unwrap();

    restore_checkpoint(&t.root, &as_file.id).unwrap();
    assert_eq!(t.read("thing"), "i am a file\n");
    restore_checkpoint(&t.root, &as_dir.id).unwrap();
    assert_eq!(t.read("thing/inner.txt"), "i am inside a dir\n");
}

#[cfg(unix)]
#[test]
fn restore_preserves_executable_bits_and_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let t = repo!(committed);
    t.write("run.sh", "#!/bin/sh\n");
    std::fs::set_permissions(t.path("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink("README.md", t.path("link")).unwrap();
    let cp = create_checkpoint(&t.root, "modes").unwrap();

    std::fs::remove_file(t.path("run.sh")).unwrap();
    std::fs::remove_file(t.path("link")).unwrap();
    t.write("run.sh", "different\n");
    restore_checkpoint(&t.root, &cp.id).unwrap();

    assert_eq!(t.read("run.sh"), "#!/bin/sh\n");
    assert_eq!(
        std::fs::metadata(t.path("run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0o111
    );
    assert_eq!(
        std::fs::read_link(t.path("link")).unwrap().to_str(),
        Some("README.md")
    );
}

#[test]
fn diff_since_checkpoint_shows_only_later_changes() {
    let Some(t) = messy_repo() else { return };
    let cp = create_checkpoint(&t.root, "base").unwrap();
    assert_eq!(diff_since_checkpoint(&t.root, &cp.id).unwrap(), "");

    t.write("a.txt", "one\nTWO\nthree\nfour\n");
    t.write("new.txt", "brand new\n");
    std::fs::remove_file(t.path("staged.txt")).unwrap();
    let patch = diff_since_checkpoint(&t.root, &cp.id).unwrap();
    assert!(patch.contains("+four"), "{patch}");
    assert!(patch.contains("diff --git a/new.txt b/new.txt"), "{patch}");
    assert!(patch.contains("deleted file mode"), "{patch}");
    assert!(
        !patch.contains("README.md") && !patch.contains("untracked"),
        "{patch}"
    );
}

#[test]
fn a_diff_between_checkpoints_leaves_later_work_out() {
    let Some(t) = messy_repo() else { return };
    let from = create_checkpoint(&t.root, "run-1 t").unwrap();
    t.write("a.txt", "one\nTWO\nthree\nfour\n");
    let to = create_checkpoint(&t.root, "run-2 t").unwrap();
    t.write("later.txt", "later\n");
    let patch = diff_range(&t.root, DiffRange::Checkpoints(&from.id, &to.id), false).unwrap();
    assert!(patch.contains("+four"), "{patch}");
    assert_eq!(patch.matches("diff --git ").count(), 1, "{patch}");
}

#[test]
fn checkpoints_work_in_a_repository_without_commits() {
    let t = repo!();
    t.write("first.txt", "1\n");
    let cp = create_checkpoint(&t.root, "unborn").unwrap();
    assert_eq!(
        t.git(&["rev-list", "--parents", "-n1", &cp.id]),
        cp.id,
        "no parent expected"
    );
    // Still no HEAD commit afterwards.
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&t.root)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .status()
            .unwrap()
            .code()
            .is_some_and(|c| c != 0)
    );

    t.write("second.txt", "2\n");
    std::fs::remove_file(t.path("first.txt")).unwrap();
    restore_checkpoint(&t.root, &cp.id).unwrap();
    assert_eq!(t.read("first.txt"), "1\n");
    assert!(!t.exists("second.txt"));
}

#[test]
fn checkpoints_are_shared_between_linked_worktrees_and_restore_stays_in_place() {
    let t = repo!(committed);
    let repo = perihelion_git::Repo::discover(&t.root).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let wt_dir = parent.path().join("wt");
    repo.create_worktree(&wt_dir, "agent/cp", None).unwrap();
    std::fs::write(wt_dir.join("w.txt"), "in worktree\n").unwrap();

    let cp = create_checkpoint(&wt_dir, "wt").unwrap();
    assert_eq!(list_checkpoints(&t.root).unwrap().len(), 1);

    std::fs::write(wt_dir.join("w.txt"), "edited\n").unwrap();
    std::fs::write(wt_dir.join("extra.txt"), "x\n").unwrap();
    restore_checkpoint(&wt_dir, &cp.id).unwrap();
    assert_eq!(
        std::fs::read_to_string(wt_dir.join("w.txt")).unwrap(),
        "in worktree\n"
    );
    assert!(!wt_dir.join("extra.txt").exists());
    // The main worktree was not affected.
    assert!(!t.exists("w.txt"));
}

#[test]
fn prune_keeps_only_the_newest_checkpoints() {
    let Some(t) = common::init_with_commit() else {
        return;
    };
    let made: Vec<_> = (1..=5)
        .map(|i| {
            t.write("f.txt", &format!("v{i}\n"));
            create_checkpoint(&t.root, &format!("cp{i}")).unwrap()
        })
        .collect();

    assert_eq!(prune_old_checkpoints(&t.root, 2).unwrap(), 3);
    assert_eq!(list_checkpoints(&t.root).unwrap(), made[3..]);
    for old in &made[..3] {
        assert!(!t.git(&["for-each-ref", &old.reference]).contains("commit"));
    }
    t.git(&["cat-file", "-e", &made[4].id]);
    assert_eq!(prune_old_checkpoints(&t.root, 2).unwrap(), 0);
    assert_eq!(prune_old_checkpoints(&t.root, 0).unwrap(), 2);
    assert!(list_checkpoints(&t.root).unwrap().is_empty());
}

#[test]
fn prune_where_leaves_other_checkpoints_alone() {
    let Some(t) = common::init_with_commit() else {
        return;
    };
    let mut made = Vec::new();
    for i in 1..=4 {
        t.write("f.txt", &format!("v{i}\n"));
        made.push(create_checkpoint(&t.root, &format!("run-{i} a")).unwrap());
        made.push(create_checkpoint(&t.root, &format!("run-{i} b")).unwrap());
    }
    let is_a = |c: &perihelion_git::Checkpoint| c.label.ends_with(" a");
    assert_eq!(prune_checkpoints_where(&t.root, 1, is_a).unwrap(), 3);
    let left: Vec<String> = list_checkpoints(&t.root)
        .unwrap()
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert_eq!(
        left,
        ["run-1 b", "run-2 b", "run-3 b", "run-4 a", "run-4 b"]
    );
}

#[test]
fn checkpoints_from_when_the_app_was_called_tempa_go_on_with_the_new_ones() {
    let Some(t) = common::init_with_commit() else {
        return;
    };
    t.write("f.txt", "old\n");
    let made = create_checkpoint(&t.root, "old").unwrap();
    // As the older version wrote it.
    let body = t.git(&["log", "-1", "--format=%B", &made.id]);
    let old = t.git(&[
        "commit-tree",
        &format!("{}^{{tree}}", made.id),
        "-m",
        &body.replace("Perihelion-Folder", "Tempa-Folder"),
    ]);
    t.git(&["update-ref", "refs/tempa/checkpoints/7", old.trim()]);
    t.git(&["update-ref", "-d", &made.reference]);

    t.write("f.txt", "new\n");
    let new = create_checkpoint(&t.root, "new").unwrap();
    assert_eq!(new.reference, "refs/perihelion/checkpoints/8");
    let all = list_checkpoints(&t.root).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].taken_in(&t.root), Some(true));
    restore_checkpoint(&t.root, old.trim()).unwrap();
    assert_eq!(std::fs::read_to_string(t.path("f.txt")).unwrap(), "old\n");
    assert_eq!(prune_old_checkpoints(&t.root, 1).unwrap(), 1);
    assert_eq!(list_checkpoints(&t.root).unwrap(), [new]);

    let made_later = |reference: &str, seconds: i64| {
        let time = t.git(&["log", "-1", "--format=%ct", old.trim()]);
        let later = time.trim().parse::<i64>().unwrap() + seconds;
        let commit = t.git(&["cat-file", "commit", old.trim()]);
        t.write("commit", &commit.replace(time.trim(), &later.to_string()));
        let id = t.git(&["hash-object", "-w", "-t", "commit", "commit"]);
        t.git(&["update-ref", reference, id.trim()]);
    };
    let last = || list_checkpoints(&t.root).unwrap().pop().unwrap().reference;
    // The number decides, also after the clock was set back.
    made_later("refs/perihelion/checkpoints/9", -3600);
    assert_eq!(last(), "refs/perihelion/checkpoints/9");
    // Tempa, still in use, counts on from its own ones: a lower number, but the newest.
    made_later("refs/tempa/checkpoints/3", 3600);
    assert_eq!(prune_old_checkpoints(&t.root, 1).unwrap(), 2);
    assert_eq!(last(), "refs/tempa/checkpoints/3");
}

#[cfg(unix)]
#[test]
fn a_restore_that_cannot_write_deletes_nothing() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(t) = common::init_with_commit() else {
        return;
    };
    t.write("locked/a.txt", "before\n");
    let id = create_checkpoint(&t.root, "c").unwrap().id;
    t.write("locked/a.txt", "after\n");
    t.write("new.txt", "made since\n");
    t.write("né.txt", "made since\n");
    let locked = t.path("locked");
    let mode = |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode));
    mode(0o555).unwrap();
    let failed = restore_checkpoint(&t.root, &id);
    mode(0o755).unwrap();
    assert!(failed.is_err());
    assert!(t.path("new.txt").exists(), "nothing is deleted");
    assert!(t.path("né.txt").exists(), "nor what is not ASCII");

    restore_checkpoint(&t.root, &id).unwrap();
    assert!(!t.path("new.txt").exists());
    let restored = std::fs::read_to_string(t.path("locked/a.txt")).unwrap();
    assert_eq!(restored, "before\n");
}

#[test]
fn a_restore_turns_files_into_folders_and_back() {
    let Some(t) = common::init_with_commit() else {
        return;
    };
    t.write("file", "a file\n");
    t.write("folder/inside.txt", "inside\n");
    t.write("Case.txt", "case\n");
    t.write("Été.txt", "summer\n");
    let id = create_checkpoint(&t.root, "c").unwrap().id;
    std::fs::remove_file(t.path("file")).unwrap();
    std::fs::remove_dir_all(t.path("folder")).unwrap();
    std::fs::remove_file(t.path("Case.txt")).unwrap();
    t.write("file/now.txt", "a folder\n");
    t.write("folder", "a file\n");
    t.write("case.txt", "other case\n");
    std::fs::remove_file(t.path("Été.txt")).unwrap();
    t.write("été.txt", "other summer\n");
    restore_checkpoint(&t.root, &id).unwrap();
    let read = |path: &str| std::fs::read_to_string(t.path(path)).unwrap();
    assert_eq!(read("file"), "a file\n");
    assert_eq!(read("folder/inside.txt"), "inside\n");
    assert_eq!(read("Case.txt"), "case\n");
    assert_eq!(read("Été.txt"), "summer\n");
}
