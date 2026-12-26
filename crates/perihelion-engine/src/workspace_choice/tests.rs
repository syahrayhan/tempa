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
    assert_eq!(git(root, &["branch", "--list", "perihelion/*"]), "");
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
    engine
        .set_workspace_choice(&thread.id, choice, &[])
        .unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    let dir = PathBuf::from(made.thread.worktree_path.as_deref().unwrap());
    assert!(dir.join("topic.txt").exists());
    assert!(
        made.thread
            .branch
            .unwrap()
            .starts_with("perihelion/new-chat-")
    );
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
    engine
        .set_workspace_choice(&thread.id, choice, &[])
        .unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    let dir = PathBuf::from(made.thread.worktree_path.unwrap());
    assert!(dir.join("upstream.txt").exists());
    assert!(!root.join("upstream.txt").exists());
    let upstream = git(&dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]);
    assert!(upstream.starts_with("origin/"), "{upstream}");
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
    engine
        .set_workspace_choice(&thread.id, choice, &[])
        .unwrap();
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
    engine
        .set_workspace_choice(&thread.id, choice, &[])
        .unwrap();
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
            folders: vec![(project.root_path.clone(), dir.clone())],
            run: RUN.clone(),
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
            folders: vec![(project.root_path.clone(), dir.clone())],
            run: RUN.clone(),
        }),
        kept: Vec::new(),
    };
    engine.save_pending(&thread.id, &pending).unwrap();
    assert_eq!(make(&engine, &thread).unwrap(), None);
    assert!(Path::new(&path).is_dir());

    let other = waiting(&engine, &project);
    let dir = leave(&other);
    engine.delete_thread(&other.id, true).unwrap();
    assert!(!dir.exists());
    assert_eq!(
        git(&root, &["branch", "--list", "perihelion/*"])
            .lines()
            .count(),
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
        assert!(
            engine
                .set_workspace_choice(&thread.id, choice, &[])
                .is_err()
        );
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
        .set_workspace_choice(&thread.id, existing.clone(), &[])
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
        .set_workspace_choice(&thread.id, WorkspaceChoice::Current, &[])
        .unwrap();
    assert_eq!(
        engine.thread_view(&thread.id).unwrap().thread.worktree_path,
        None
    );

    for path in [tmp.path().to_string_lossy().into_owned(), project.root_path] {
        let choice = WorkspaceChoice::Existing { path, branch: None };
        assert!(
            engine
                .set_workspace_choice(&thread.id, choice, &[])
                .is_err()
        );
    }
    let option = WorkspaceChoice::NewWorktree {
        base: Some("--upload-pack=x".into()),
        from_origin: false,
    };
    assert!(
        engine
            .set_workspace_choice(&thread.id, option, &[])
            .is_err()
    );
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

    engine.pick_branch(&thread.id, &held, &[]).unwrap();
    assert!(matches!(
        engine.workspace_choice(&thread.id).unwrap(),
        WorkspaceChoice::Existing { .. }
    ));
    engine.pick_branch(&thread.id, &main, &[]).unwrap();
    assert_eq!(
        engine.workspace_choice(&thread.id).unwrap(),
        WorkspaceChoice::Current
    );
    engine.pick_branch(&thread.id, "side", &[]).unwrap();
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
    engine
        .set_workspace_choice(&source.id, choice, &[])
        .unwrap();

    let other = engine
        .create_worktree_thread(&project.id, "Fix · One", Some(&source.id))
        .unwrap();
    let dir = PathBuf::from(other.worktree_path.unwrap());
    assert!(dir.join("picked.txt").exists());
    // The chat they come from still waits.
    assert_eq!(base_of(&engine, &source).as_deref(), Some("picked"));
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    commit_file(dir, "readme");
}

fn new_worktree(base: Option<&str>) -> WorkspaceChoice {
    WorkspaceChoice::NewWorktree {
        base: base.map(str::to_owned),
        from_origin: false,
    }
}

fn folder_of(thread: &Thread) -> PathBuf {
    PathBuf::from(thread.worktree_path.as_deref().unwrap())
}

#[test]
fn a_worktree_the_user_made_is_never_removed() {
    let (tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let api = tmp.path().join("api");
    repo(&api);
    let linked = engine.link_repo(&project.id, &api).unwrap();
    let mine = tmp.path().join("mine");
    let beside = tmp.path().join("mine+api");
    for (repo, dir) in [(&root, &mine), (&api, &beside)] {
        let dir = dir.to_str().unwrap();
        git(repo, &["worktree", "add", "-q", "-b", "mine", dir]);
    }
    let chat = || {
        let thread = waiting(&engine, &project);
        let choice = WorkspaceChoice::Existing {
            path: mine.to_string_lossy().into_owned(),
            branch: None,
        };
        engine
            .set_workspace_choice(&thread.id, choice, &[])
            .unwrap();
        thread
    };
    let there = |step: &str| assert!(mine.is_dir() && beside.is_dir(), "{step}");

    let dropping = chat();
    engine
        .set_thread_repo(&dropping.id, &linked.root_path, false, &[])
        .unwrap();
    there("left out of the chat");
    engine.delete_thread(&dropping.id, true).unwrap();
    there("delete");
    let archived = chat();
    engine.archive_thread(&archived.id, true).unwrap();
    there("archive");
    let merged = chat();
    let pr = perihelion_git::PullRequestInfo {
        host: perihelion_git::PrHost::GitHub,
        number: 1,
        title: "t".into(),
        url: "u".into(),
        state: "MERGED".into(),
        is_draft: false,
        head_branch: "mine".into(),
        base_branch: "main".into(),
        head_sha: String::new(),
        ended_at: String::new(),
    };
    assert_eq!(
        engine.merged_cleanup(&merged.id, &pr).unwrap(),
        crate::MergedCleanup::NoWorktree
    );
    assert_eq!(
        engine.users_worktree(&merged.id).unwrap().map(canonical_of),
        Some(canonical_of(mine.clone()))
    );
}

fn canonical_of(dir: PathBuf) -> PathBuf {
    dir.canonicalize().unwrap()
}

#[test]
fn after_a_restart_what_holds_work_stays() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let leave = |work: &dyn Fn(&Path)| {
        let thread = waiting(&engine, &project);
        let (dir, branch) = engine
            .worktree_place(&project, &thread.id, &thread.title)
            .unwrap();
        let path = dir.to_str().unwrap();
        git(&root, &["worktree", "add", "-q", "-b", &branch, path]);
        work(&dir);
        let mut pending = engine.pending(&thread.id).unwrap().unwrap();
        pending.making = Some(Making {
            dir: dir.clone(),
            branch: branch.clone(),
            folders: vec![(project.root_path.clone(), dir.clone())],
            run: "an earlier start".into(),
        });
        engine.save_pending(&thread.id, &pending).unwrap();
        (thread, dir, branch)
    };
    let dirty: &dyn Fn(&Path) = &|dir| std::fs::write(dir.join("mine"), "mine").unwrap();
    let committed: &dyn Fn(&Path) = &|dir| commit_file(dir, "mine");
    for work in [dirty, committed] {
        let (thread, dir, branch) = leave(work);
        let made = make(&engine, &thread).unwrap().unwrap();
        assert!(dir.join("mine").exists());
        assert_eq!(made.kept.len(), 1, "{:?}", made.kept);
        assert_eq!(made.thread.branch, Some(format!("{branch}-2")));
        assert_ne!(folder_of(&made.thread), dir);
    }
    // Nothing in it: it goes, and the name is free again.
    let (thread, _, branch) = leave(&|_| {});
    let made = make(&engine, &thread).unwrap().unwrap();
    assert!(made.kept.is_empty());
    assert_eq!(made.thread.branch, Some(branch));
}

#[test]
fn a_folder_that_was_there_before_the_attempt_is_left_alone() {
    let (tmp, engine, project) = demo();
    let api = tmp.path().join("api");
    repo(&api);
    engine.link_repo(&project.id, &api).unwrap();
    let thread = waiting(&engine, &project);
    let (dir, branch) = engine
        .worktree_place(&project, &thread.id, &thread.title)
        .unwrap();
    let theirs = crate::repos::linked_worktree_dir(&dir, "api");
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(theirs.join("mine"), "mine").unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    assert_eq!(made.thread.branch, Some(format!("{branch}-2")));
    assert!(theirs.join("mine").exists());
}

#[test]
fn a_git_error_keeps_the_choice_and_a_lost_repository_is_told() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let thread = waiting(&engine, &project);
    let config = root.join(".git/config");
    let kept = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, "[broken").unwrap();
    let error = make(&engine, &thread).unwrap_err().to_string();
    assert!(!error.contains("no longer"), "{error}");
    std::fs::write(&config, kept).unwrap();
    assert!(base_of(&engine, &thread).is_some());

    std::fs::rename(root.join(".git"), root.join("git-gone")).unwrap();
    let error = make(&engine, &thread).unwrap_err().to_string();
    assert!(error.contains("Current checkout"), "{error}");
    assert!(base_of(&engine, &thread).is_some());
    engine
        .set_workspace_choice(&thread.id, WorkspaceChoice::Current, &[])
        .unwrap();
    assert_eq!(make(&engine, &thread).unwrap(), None);
}

#[test]
fn a_chat_that_had_a_worktree_gets_a_free_name_for_the_next() {
    let (_tmp, engine, project) = demo();
    // Changed away from: an empty one goes.
    let chat = engine
        .create_thread(&project.id, "New chat", Isolation::Worktree)
        .unwrap();
    let first = folder_of(&chat);
    let branch = chat.branch.clone().unwrap();
    engine
        .set_workspace_choice(&chat.id, new_worktree(None), &[])
        .unwrap();
    assert!(!first.exists());
    let second = make(&engine, &chat).unwrap().unwrap().thread;
    assert_eq!(second.branch, Some(format!("{branch}-2")));

    // One with work stays.
    let second_dir = folder_of(&second);
    std::fs::write(second_dir.join("mine"), "mine").unwrap();
    engine
        .set_workspace_choice(&chat.id, new_worktree(None), &[])
        .unwrap();
    assert!(second_dir.join("mine").exists());
    let third = make(&engine, &chat).unwrap().unwrap().thread;
    assert_eq!(third.branch, Some(format!("{branch}-3")));

    // A folder deleted by hand is still on git's list.
    let third_dir = folder_of(&third);
    // Its branch was renamed, so only git's list still has the folder's name.
    git(&third_dir, &["branch", "-qm", "perihelion/named"]);
    std::fs::remove_dir_all(&third_dir).unwrap();
    engine
        .set_workspace_choice(&chat.id, new_worktree(None), &[])
        .unwrap();
    let fourth = make(&engine, &chat).unwrap().unwrap().thread;
    assert_eq!(fourth.branch, Some(format!("{branch}-4")));

    // A terminal in it keeps it.
    let fourth_dir = folder_of(&fourth);
    let terminal = [fourth_dir.clone()];
    engine
        .set_workspace_choice(&chat.id, WorkspaceChoice::Current, &terminal)
        .unwrap();
    assert!(fourth_dir.is_dir());
}

#[test]
fn a_moved_chat_takes_the_new_project_s_default() {
    let (tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    git(&root, &["branch", "topic"]);
    let other = tmp.path().join("other");
    repo(&other);
    let other = engine.add_project(&other).unwrap();
    let thread = engine
        .create_unstarted_thread(&project.id, "New chat", Isolation::Worktree, true, None)
        .unwrap();
    engine
        .set_workspace_choice(&thread.id, new_worktree(Some("topic")), &[])
        .unwrap();
    engine.move_thread(&thread.id, Some(&other.id)).unwrap();
    assert_eq!(
        engine.workspace_choice(&thread.id).unwrap(),
        WorkspaceChoice::NewWorktree {
            base: Some("main".into()),
            from_origin: true,
        }
    );
    assert!(!engine.pending(&thread.id).unwrap().unwrap().carry);
}

#[test]
fn a_base_named_like_a_tag_is_the_branch() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    git(&root, &["tag", "v1"]);
    git(&root, &["checkout", "-qb", "v1"]);
    commit_file(&root, "branch.txt");
    git(&root, &["checkout", "-q", "main"]);
    let thread = waiting(&engine, &project);
    engine
        .set_workspace_choice(&thread.id, new_worktree(Some("v1")), &[])
        .unwrap();
    let made = make(&engine, &thread).unwrap().unwrap().thread;
    assert!(folder_of(&made).join("branch.txt").exists());
}

#[test]
fn every_model_gets_the_changes_asked_for() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    std::fs::write(root.join("note.txt"), "mine").unwrap();
    let source = engine
        .create_unstarted_thread(&project.id, "New chat", Isolation::Worktree, true, None)
        .unwrap();
    for title in ["Fix · One", "Fix · Two"] {
        let made = engine
            .create_worktree_thread(&project.id, title, Some(&source.id))
            .unwrap();
        assert!(folder_of(&made).join("note.txt").exists());
    }
}

#[test]
fn a_removed_project_leaves_no_note_and_nothing_half_made() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let thread = waiting(&engine, &project);
    let (dir, branch) = engine
        .worktree_place(&project, &thread.id, &thread.title)
        .unwrap();
    let path = dir.to_str().unwrap();
    git(&root, &["worktree", "add", "-q", "-b", &branch, path]);
    let mut pending = engine.pending(&thread.id).unwrap().unwrap();
    pending.making = Some(Making {
        dir: dir.clone(),
        branch,
        folders: vec![(project.root_path.clone(), dir.clone())],
        run: RUN.clone(),
    });
    engine.save_pending(&thread.id, &pending).unwrap();
    engine.remove_project(&project.id).unwrap();
    assert!(!dir.exists());
    let left = engine.inner.store.get_setting(&key(&thread.id)).unwrap();
    assert_eq!(left, None);
}

#[test]
fn a_chat_with_an_agent_s_session_stays_where_it_is() {
    let (_tmp, engine, project) = demo();
    let thread = engine
        .create_thread(&project.id, "New chat", Isolation::ProjectRoot)
        .unwrap();
    assert!(!engine.workspace_locked(&thread.id).unwrap());
    engine
        .inner
        .store
        .upsert_session(&perihelion_core::ProviderSession {
            id: perihelion_core::ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
            provider: "claude".into(),
            account_id: None,
            model: "m".into(),
            native_session_id: Some("native".into()),
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: now_ms(),
        })
        .unwrap();
    assert!(engine.workspace_locked(&thread.id).unwrap());
    assert!(
        engine
            .set_workspace_choice(&thread.id, new_worktree(None), &[])
            .is_err()
    );
}

/// Notes on a waiting thread that an attempt of the run `run` made `dir` and
/// `branch` and never finished.
fn noted(
    engine: &Engine,
    project: &Project,
    thread: &Thread,
    (dir, branch): (&Path, &str),
    run: &str,
) {
    let mut pending = engine.pending(&thread.id).unwrap().unwrap();
    pending.making = Some(Making {
        dir: dir.to_path_buf(),
        branch: branch.to_owned(),
        folders: vec![(project.root_path.clone(), dir.to_path_buf())],
        run: run.to_owned(),
    });
    engine.save_pending(&thread.id, &pending).unwrap();
}

const EARLIER: &str = "an earlier start";

#[test]
fn only_a_name_perihelion_gives_has_its_form() {
    for name in [
        "new-chat-0a1b2c",
        "fix-it-000002",
        "new-chat-0a1b2c-2",
        "new-chat-0a1b2c-99",
        "new-chat-0a1b2c+api",
        "new-chat-0a1b2c-3+api-2",
    ] {
        assert!(made_suffix(name).is_some(), "{name}");
    }
    for name in [
        "hotfix",
        "hot-fix",
        "0a1b2c",
        "-0a1b2c",
        "release-2026",
        "Fix-0a1b2c",
        "fix_it-0a1b2c",
        "new-chat-0a1b2c-1",
        "new-chat-0a1b2c-100",
        "new-chat-0a1b2c-02",
    ] {
        assert_eq!(made_suffix(name), None, "{name}");
    }
}

#[test]
fn a_worktree_put_among_perihelion_s_own_is_not_perihelion_s() {
    let (_tmp, engine, project) = demo();
    let ours = engine
        .create_thread(&project.id, "New chat", Isolation::Worktree)
        .unwrap();
    let ours = folder_of(&ours);
    git(
        &ours,
        &["worktree", "add", "-q", "-b", "hotfix", "../hotfix"],
    );
    let hotfix = ours.with_file_name("hotfix");
    let chat = waiting(&engine, &project);
    let choice = WorkspaceChoice::Existing {
        path: hotfix.to_string_lossy().into_owned(),
        branch: None,
    };
    engine.set_workspace_choice(&chat.id, choice, &[]).unwrap();
    assert!(engine.users_worktree(&chat.id).unwrap().is_some());
    assert!(
        !engine
            .made_worktrees()
            .iter()
            .any(|dir| dir.ends_with("hotfix"))
    );
    engine.archive_thread(&chat.id, true).unwrap();
    assert!(hotfix.is_dir(), "archive");
    engine.unarchive_thread(&chat.id).unwrap();
    engine.delete_thread(&chat.id, true).unwrap();
    assert!(hotfix.is_dir(), "delete");
}

/// `git worktree add` killed while it checks out: a filter stops it, so there
/// is nothing to race.
#[cfg(unix)]
fn killed_add(root: &Path, dir: &Path, branch: &str) {
    let script = root.join(".git/stop.sh");
    std::fs::write(
        &script,
        r#"p=$PPID
victims=
while :; do
  case "$(ps -o comm= -p $p)" in
    *git) victims="$victims $p" ;;
    *sh) ;;
    *) break ;;
  esac
  p=$(ps -o ppid= -p $p | tr -d ' ')
done
kill -9 $victims
"#,
    )
    .unwrap();
    let smudge = format!("sh '{}'", script.display());
    git(root, &["config", "filter.stop.smudge", &smudge]);
    let added = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["worktree", "add", "-q", "-b", branch])
        .arg(dir)
        .status()
        .unwrap();
    assert!(!added.success());
    git(root, &["config", "--unset", "filter.stop.smudge"]);
}

/// The demo project with a file, the last one checked out, that the filter of
/// [`killed_add`] is set on.
#[cfg(unix)]
fn demo_that_can_stop() -> (tempfile::TempDir, Engine, Project) {
    let (tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    std::fs::write(root.join(".gitattributes"), "zz filter=stop\n").unwrap();
    git(&root, &["add", ".gitattributes"]);
    commit_file(&root, "zz");
    (tmp, engine, project)
}

#[cfg(unix)]
fn half_made(engine: &Engine, project: &Project) -> (Thread, PathBuf, String) {
    let thread = waiting(engine, project);
    let (dir, branch) = engine
        .worktree_place(project, &thread.id, &thread.title)
        .unwrap();
    killed_add(Path::new(&project.root_path), &dir, &branch);
    assert!(!dir.join("zz").exists());
    let lock = perihelion_git::git_dir(&dir).unwrap().join("locked");
    assert_eq!(
        std::fs::read_to_string(lock).unwrap().trim(),
        "initializing"
    );
    noted(engine, project, &thread, (&dir, &branch), EARLIER);
    (thread, dir, branch)
}

#[cfg(unix)]
#[test]
fn a_checkout_killed_half_way_holds_nothing() {
    let (_tmp, engine, project) = demo_that_can_stop();
    let (thread, _, branch) = half_made(&engine, &project);
    let made = make(&engine, &thread).unwrap().unwrap();
    assert!(made.kept.is_empty(), "{:?}", made.kept);
    assert_eq!(made.thread.branch, Some(branch));
    assert!(folder_of(&made.thread).join("zz").exists());

    // Left by `--no-checkout`: no index, some files already written.
    let thread = waiting(&engine, &project);
    let (dir, branch) = engine
        .worktree_place(&project, &thread.id, &thread.title)
        .unwrap();
    let root = PathBuf::from(&project.root_path);
    let path = dir.to_str().unwrap();
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "--no-checkout",
            "-b",
            &branch,
            path,
        ],
    );
    std::fs::write(dir.join("zz"), "zz").unwrap();
    noted(&engine, &project, &thread, (&dir, &branch), EARLIER);
    let made = make(&engine, &thread).unwrap().unwrap();
    assert!(made.kept.is_empty(), "{:?}", made.kept);
    assert_eq!(made.thread.branch, Some(branch));
}

#[cfg(unix)]
#[test]
fn what_was_put_into_a_half_made_checkout_stays_and_can_be_removed() {
    let (tmp, engine, project) = demo_that_can_stop();
    let chosen = tmp.path().join("chosen");
    std::fs::create_dir(&chosen).unwrap();
    let mut settings = engine.settings().unwrap();
    settings.worktrees_dir = chosen.to_string_lossy().into_owned();
    engine.save_settings(&settings).unwrap();
    let added = |dir: &Path| std::fs::write(dir.join("mine"), "mine").unwrap();
    let changed = |dir: &Path| std::fs::write(dir.join(".gitattributes"), "x").unwrap();
    let ignored = |dir: &Path| {
        let exclude = Path::new(&project.root_path).join(".git/info/exclude");
        std::fs::write(exclude, ".env\n").unwrap();
        std::fs::write(dir.join(".env"), "KEY=1").unwrap();
    };
    let works: [&dyn Fn(&Path); 3] = [&added, &changed, &ignored];
    for work in works {
        let (thread, dir, _) = half_made(&engine, &project);
        work(&dir);
        let made = make(&engine, &thread).unwrap().unwrap();
        assert_eq!(made.kept, [dir.display().to_string()]);
        assert!(dir.is_dir());
        assert!(
            !perihelion_git::git_dir(&dir)
                .unwrap()
                .join("locked")
                .exists(),
            "git's own lock stayed"
        );
        assert!(
            engine
                .made_worktrees()
                .iter()
                .any(|made| canonical(made) == canonical(&dir))
        );
    }

    // The user's own lock is theirs.
    let (thread, dir, _) = half_made(&engine, &project);
    let root = PathBuf::from(&project.root_path);
    let path = dir.to_str().unwrap();
    git(&root, &["worktree", "unlock", path]);
    git(&root, &["worktree", "lock", "--reason", "mine", path]);
    let made = make(&engine, &thread).unwrap().unwrap();
    assert_eq!(made.kept.len(), 1);
    assert!(
        perihelion_git::git_dir(&dir)
            .unwrap()
            .join("locked")
            .exists()
    );
}

#[test]
fn a_half_made_branch_checked_out_elsewhere_does_not_hold_the_chat() {
    let (tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    for run in [EARLIER, RUN.as_str()] {
        for moved in [true, false] {
            let thread = waiting(&engine, &project);
            let (dir, branch) = engine
                .worktree_place(&project, &thread.id, &thread.title)
                .unwrap();
            let path = dir.to_str().unwrap();
            git(&root, &["worktree", "add", "-q", "-b", &branch, path]);
            noted(&engine, &project, &thread, (&dir, &branch), run);
            if moved {
                let elsewhere = tmp.path().join(format!("moved-{}", thread.id));
                let elsewhere = elsewhere.to_str().unwrap();
                git(&root, &["worktree", "move", path, elsewhere]);
            } else {
                git(&dir, &["checkout", "-q", "--detach"]);
                git(&root, &["checkout", "-q", &branch]);
            }
            let made = make(&engine, &thread).unwrap().unwrap();
            assert_eq!(
                made.kept,
                [format!("the branch {branch} of {}", root.display())]
            );
            assert_eq!(made.thread.branch, Some(format!("{branch}-2")));
            git(&root, &["checkout", "-q", "main"]);
        }
    }
}

#[test]
fn what_was_kept_is_told_even_when_the_send_or_the_choice_changes() {
    let (_tmp, engine, project) = demo();
    let root = PathBuf::from(&project.root_path);
    let leave = || {
        let thread = waiting(&engine, &project);
        let (dir, branch) = engine
            .worktree_place(&project, &thread.id, &thread.title)
            .unwrap();
        let path = dir.to_str().unwrap();
        git(&root, &["worktree", "add", "-q", "-b", &branch, path]);
        std::fs::write(dir.join("mine"), "mine").unwrap();
        noted(&engine, &project, &thread, (&dir, &branch), EARLIER);
        (thread, dir.display().to_string())
    };
    let (thread, dir) = leave();
    let told = engine
        .set_workspace_choice(&thread.id, WorkspaceChoice::Current, &[])
        .unwrap();
    assert_eq!(told, [dir]);

    // The attempt after the clearing fails; the next one tells it.
    let (thread, dir) = leave();
    git(&root, &["branch", "gone"]);
    let gone = new_worktree(Some("gone"));
    assert!(
        engine
            .set_workspace_choice(&thread.id, gone, &[])
            .unwrap()
            .is_empty()
    );
    git(&root, &["branch", "-D", "gone"]);
    assert!(make(&engine, &thread).is_err());
    let again = new_worktree(Some("main"));
    engine.set_workspace_choice(&thread.id, again, &[]).unwrap();
    let made = make(&engine, &thread).unwrap().unwrap();
    assert_eq!(made.kept, [dir]);
}

#[test]
fn a_new_chat_that_cannot_be_made_leaves_none() {
    let (_tmp, engine, project) = demo();
    let config = Path::new(&project.root_path).join(".git/config");
    std::fs::write(&config, "[broken").unwrap();
    let chats = || engine.threads(&project.id).unwrap().len();
    let before = chats();
    let made =
        engine.create_unstarted_thread(&project.id, "New chat", Isolation::Worktree, false, None);
    assert!(made.is_err());
    assert_eq!(chats(), before);
    // Nor one whose worktree is made at once, as a scheduled run's is.
    assert!(
        engine
            .create_thread(&project.id, "Run", Isolation::Worktree)
            .is_err()
    );
    assert_eq!(chats(), before);

    // A linked worktree whose repository is on a disk that is away.
    let away = tempfile::tempdir().unwrap();
    std::fs::write(
        away.path().join(".git"),
        "gitdir: /nowhere/.git/worktrees/x\n",
    )
    .unwrap();
    let away = engine.add_project(away.path()).unwrap();
    assert!(
        engine
            .create_thread(&away.id, "Run", Isolation::Worktree)
            .is_err()
    );
}

#[test]
fn a_chat_made_beside_another_works_in_its_folder() {
    let (tmp, engine, project) = demo();
    let root = Path::new(&project.root_path);
    let path = tmp.path().join("side");
    git(
        root,
        &["worktree", "add", "-b", "side", path.to_str().unwrap()],
    );
    let path = path.canonicalize().unwrap().display().to_string();
    let in_folder = engine
        .create_unstarted_thread(&project.id, "Folder", Isolation::ProjectRoot, false, None)
        .unwrap();
    let in_worktree = engine
        .create_unstarted_thread(&project.id, "Side", Isolation::ProjectRoot, false, None)
        .unwrap();
    let choice = WorkspaceChoice::Existing {
        path: path.clone(),
        branch: Some("side".into()),
    };
    engine
        .set_workspace_choice(&in_worktree.id, choice, &[])
        .unwrap();
    let beside = |from: &Thread| engine.create_thread_beside(&from.id, "New chat").unwrap();
    let thread = beside(&in_worktree);
    assert_eq!(thread.worktree_path, Some(path));
    assert_eq!(thread.branch.as_deref(), Some("side"));
    let thread = beside(&in_folder);
    assert_eq!(engine.workdir(&thread).unwrap(), root);
    // A folder the user chose for that chat only.
    let own = tmp.path().join("clone");
    std::fs::create_dir(&own).unwrap();
    engine.choose_chat_folder(&in_folder.id, &own).unwrap();
    let thread = beside(&in_folder);
    let works_in = |thread: &Thread| engine.workdir(thread).unwrap();
    assert_eq!(works_in(&thread), works_in(&in_folder));
    assert_ne!(works_in(&thread), root);
    // A chat without a project: no second, empty folder stays behind.
    let scratch = engine.scratch_project().unwrap();
    let alone = engine
        .create_unstarted_thread(&scratch.id, "Alone", Isolation::ProjectRoot, false, None)
        .unwrap();
    let folders = || {
        let made = works_in(&alone).parent().unwrap().read_dir().unwrap();
        made.count()
    };
    let before = folders();
    assert_eq!(works_in(&beside(&alone)), works_in(&alone));
    assert_eq!(folders(), before);
}
