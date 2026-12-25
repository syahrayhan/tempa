use super::*;

fn demo() -> (tempfile::TempDir, Engine, Project) {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
    let project = engine
        .create_demo_project(&tmp.path().join("demo"))
        .unwrap();
    (tmp, engine, project)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit_file(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), name).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-qm", name]);
}

fn waiting(engine: &Engine, project: &Project) -> Thread {
    engine
        .create_unstarted_thread(&project.id, "New chat", Isolation::Worktree, false, None)
        .unwrap()
}

fn base_of(engine: &Engine, thread: &Thread) -> Option<String> {
    match engine.workspace_choice(&thread.id).unwrap() {
        WorkspaceChoice::NewWorktree { base, .. } => base,
        other => panic!("{other:?}"),
    }
}

fn make(engine: &Engine, thread: &Thread) -> Result<Option<MadeWorkspace>> {
    engine.make_workspace(&thread.id, &Arc::new(AtomicBool::new(false)))
}

/// Only the main checkout, and no branch of ours.
fn untouched(project: &Project) {
    let root = Path::new(&project.root_path);
    assert_eq!(git(root, &["worktree", "list"]).lines().count(), 1);
    assert_eq!(git(root, &["branch", "--list", "tempa/*"]), "");
}

#[test]
fn nothing_is_on_disk_until_the_first_message() {
    let (_tmp, engine, project) = demo();
    let thread = waiting(&engine, &project);
    assert_eq!(thread.worktree_path, None);
    assert!(base_of(&engine, &thread).is_some());
    engine.delete_thread(&thread.id, true).unwrap();
    untouched(&project);
}

#[test]
fn the_worktree_starts_from_the_chosen_base() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let main = git(&root, &["branch", "--show-current"]);
    git(&root, &["checkout", "-qb", "topic"]);
    commit_file(&root, "topic.txt");
    git(&root, &["checkout", "-q", &main]);

    let thread = waiting(&engine, &project);
    assert_eq!(base_of(&engine, &thread).as_deref(), Some(main.as_str()));
    let choice = WorkspaceChoice::NewWorktree {
        base: Some("topic".into()),
        from_origin: false,
    };
    engine.set_workspace_choice(&thread.id, choice).unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    let dir = PathBuf::from(made.thread.worktree_path.as_deref().unwrap());
    assert!(dir.join("topic.txt").exists());
    assert!(made.thread.branch.unwrap().starts_with("tempa/new-chat-"));
    assert_eq!(made.carried, None);
    // Made once.
    assert_eq!(make(&engine, &thread).unwrap(), None);

    // A second chat gets a worktree of its own.
    let other = waiting(&engine, &project);
    let other = make(&engine, &other).unwrap().unwrap();
    assert_ne!(other.thread.worktree_path.as_deref(), dir.to_str());
}

#[test]
fn start_from_origin_takes_the_remote_branch_as_it_is_now() {
    let (tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let main = git(&root, &["branch", "--show-current"]);
    let remote = tmp.path().join("origin.git");
    let elsewhere = tmp.path().join("elsewhere");
    git(
        &root,
        &["clone", "-q", "--bare", ".", remote.to_str().unwrap()],
    );
    git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&root, &["fetch", "-q", "origin"]);
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            elsewhere.to_str().unwrap(),
        ],
    );
    commit_file(&elsewhere, "upstream.txt");
    git(&elsewhere, &["push", "-q", "origin", &main]);

    let thread = waiting(&engine, &project);
    let choice = WorkspaceChoice::NewWorktree {
        base: Some(main),
        from_origin: true,
    };
    engine.set_workspace_choice(&thread.id, choice).unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    let dir = PathBuf::from(made.thread.worktree_path.unwrap());
    assert!(dir.join("upstream.txt").exists());
    assert!(!root.join("upstream.txt").exists());
}

#[test]
fn a_failure_or_a_stop_leaves_no_folder_and_no_branch() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    git(&root, &["branch", "gone"]);
    let thread = waiting(&engine, &project);
    let choice = WorkspaceChoice::NewWorktree {
        base: Some("gone".into()),
        from_origin: false,
    };
    engine.set_workspace_choice(&thread.id, choice).unwrap();
    git(&root, &["branch", "-D", "gone"]);
    let error = make(&engine, &thread).unwrap_err().to_string();
    assert!(error.contains("gone"), "{error}");
    untouched(&project);
    // It still waits, and can pick another.
    assert_eq!(base_of(&engine, &thread).as_deref(), Some("gone"));

    let choice = WorkspaceChoice::NewWorktree {
        base: None,
        from_origin: false,
    };
    engine.set_workspace_choice(&thread.id, choice).unwrap();
    let stop = Arc::new(AtomicBool::new(true));
    assert!(engine.make_workspace(&thread.id, &stop).is_err());
    untouched(&project);
    assert!(make(&engine, &thread).unwrap().is_some());
}

#[test]
fn what_a_crash_left_half_made_goes_at_the_next_step() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let leave = |thread: &Thread| {
        let (dir, branch) = engine
            .worktree_place(&project, &thread.id, &thread.title)
            .unwrap();
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "--lock",
                "-b",
                &branch,
                dir.to_str().unwrap(),
            ],
        );
        let mut pending = engine.pending(&thread.id).unwrap().unwrap();
        pending.making = Some(Making {
            dir: dir.clone(),
            branch,
            fresh: vec![project.root_path.clone()],
        });
        engine.save_pending(&thread.id, &pending).unwrap();
        dir
    };

    let thread = waiting(&engine, &project);
    let dir = leave(&thread);
    let made = make(&engine, &thread).unwrap().unwrap();
    let path = made.thread.worktree_path.unwrap();
    assert_eq!(
        Path::new(&path).canonicalize().unwrap(),
        dir.canonicalize().unwrap()
    );
    // A crash after the row was written keeps the thread's folder.
    let pending = Pending {
        base: None,
        from_origin: false,
        carry: false,
        making: Some(Making {
            dir: dir.clone(),
            branch: made.thread.branch.unwrap(),
            fresh: vec![project.root_path.clone()],
        }),
    };
    engine.save_pending(&thread.id, &pending).unwrap();
    assert_eq!(make(&engine, &thread).unwrap(), None);
    assert!(Path::new(&path).is_dir());

    let other = waiting(&engine, &project);
    let dir = leave(&other);
    engine.delete_thread(&other.id, true).unwrap();
    assert!(!dir.exists());
    assert_eq!(
        git(&root, &["branch", "--list", "tempa/*"]).lines().count(),
        1
    );
}

#[test]
fn a_folder_without_a_commit_or_without_git_has_no_worktree_to_wait_for() {
    let (tmp, engine, _) = demo();
    let plain = tmp.path().join("plain");
    let unborn = tmp.path().join("unborn");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(&unborn).unwrap();
    git(&unborn, &["init", "-q"]);
    for dir in [plain, unborn] {
        let project = engine.add_project(&dir).unwrap();
        let thread = waiting(&engine, &project);
        assert_eq!(
            engine.workspace_choice(&thread.id).unwrap(),
            WorkspaceChoice::Current
        );
        assert_eq!(make(&engine, &thread).unwrap(), None);
        let choice = WorkspaceChoice::NewWorktree {
            base: None,
            from_origin: false,
        };
        assert!(engine.set_workspace_choice(&thread.id, choice).is_err());
    }
}

#[test]
fn an_existing_worktree_can_be_chosen_and_left_again() {
    let (tmp, engine, project) = demo();
    let first = engine
        .create_thread(&project.id, "first", Isolation::Worktree)
        .unwrap();
    let dir = first.worktree_path.clone().unwrap();
    let thread = waiting(&engine, &project);
    assert_eq!(
        engine.previous_worktree(&project.id, None).unwrap(),
        Some((dir.clone(), first.branch.clone()))
    );
    let existing = WorkspaceChoice::Existing {
        path: dir.clone(),
        branch: None,
    };
    engine
        .set_workspace_choice(&thread.id, existing.clone())
        .unwrap();
    assert_eq!(
        engine.workspace_choice(&thread.id).unwrap(),
        WorkspaceChoice::Existing {
            path: dir,
            branch: first.branch
        }
    );
    assert_eq!(make(&engine, &thread).unwrap(), None);
    engine
        .set_workspace_choice(&thread.id, WorkspaceChoice::Current)
        .unwrap();
    assert_eq!(
        engine.thread_view(&thread.id).unwrap().thread.worktree_path,
        None
    );

    for path in [tmp.path().to_string_lossy().into_owned(), project.root_path] {
        let choice = WorkspaceChoice::Existing { path, branch: None };
        assert!(engine.set_workspace_choice(&thread.id, choice).is_err());
    }
    let option = WorkspaceChoice::NewWorktree {
        base: Some("--upload-pack=x".into()),
        from_origin: false,
    };
    assert!(engine.set_workspace_choice(&thread.id, option).is_err());
}

#[test]
fn changes_asked_for_come_along() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    std::fs::write(root.join("note.txt"), "mine").unwrap();
    let thread = engine
        .create_unstarted_thread(&project.id, "New chat", Isolation::Worktree, true, None)
        .unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    assert_eq!(made.carried, Some(1));
    let dir = PathBuf::from(made.thread.worktree_path.unwrap());
    assert!(dir.join("note.txt").exists());
}

#[test]
fn picking_a_branch_moves_an_unstarted_thread_to_the_checkout_that_has_it() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let main = git(&root, &["branch", "--show-current"]);
    git(&root, &["branch", "side"]);
    let first = engine
        .create_thread(&project.id, "first", Isolation::Worktree)
        .unwrap();
    let held = first.branch.clone().unwrap();
    let thread = engine
        .create_thread(&project.id, "second", Isolation::ProjectRoot)
        .unwrap();
    let (default, elsewhere) = engine.branch_marks(&thread.id).unwrap();
    assert_eq!(default.as_deref(), Some(main.as_str()));
    assert_eq!(elsewhere, std::slice::from_ref(&held));

    engine.pick_branch(&thread.id, &held).unwrap();
    assert!(matches!(
        engine.workspace_choice(&thread.id).unwrap(),
        WorkspaceChoice::Existing { .. }
    ));
    engine.pick_branch(&thread.id, &main).unwrap();
    assert_eq!(
        engine.workspace_choice(&thread.id).unwrap(),
        WorkspaceChoice::Current
    );
    engine.pick_branch(&thread.id, "side").unwrap();
    assert_eq!(git(&root, &["branch", "--show-current"]), "side");
}

#[test]
fn worktrees_for_several_models_start_from_the_picked_base() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    git(&root, &["checkout", "-q", "-b", "picked"]);
    commit_file(&root, "picked.txt");
    git(&root, &["checkout", "-q", "main"]);
    let source = waiting(&engine, &project);
    let choice = WorkspaceChoice::NewWorktree {
        base: Some("picked".into()),
        from_origin: false,
    };
    engine.set_workspace_choice(&source.id, choice).unwrap();

    let other = engine
        .create_worktree_thread(&project.id, "Fix · One", Some(&source.id))
        .unwrap();
    let dir = PathBuf::from(other.worktree_path.unwrap());
    assert!(dir.join("picked.txt").exists());
    // The chat they come from still waits.
    assert_eq!(base_of(&engine, &source).as_deref(), Some("picked"));
}
