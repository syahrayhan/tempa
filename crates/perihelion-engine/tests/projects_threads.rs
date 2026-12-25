//! Projects, the demo project, thread creation, worktrees and fallbacks.

mod common;

use std::fs;

use common::{Fixture, git};
use perihelion_core::ThreadStatus;
use perihelion_engine::{Engine, Isolation};

#[test]
fn open_creates_the_data_dir_and_keeps_projects_across_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("nested").join("data");
    let project_dir = tmp.path().join("proj");
    fs::create_dir(&project_dir).unwrap();

    let engine = Engine::open(&data_dir).unwrap();
    assert!(data_dir.join("perihelion.db").is_file());
    let project = engine.add_project(&project_dir).unwrap();
    drop(engine);

    let reopened = Engine::open(&data_dir).unwrap();
    let projects = reopened.projects().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].id, project.id);
    assert_eq!(projects[0].name, "proj");
}

#[test]
fn engine_is_clone_send_and_sync() {
    fn check<T: Clone + Send + Sync>() {}
    check::<Engine>();
}

#[test]
fn demo_project_is_a_committed_rust_repo() {
    let fx = Fixture::new();
    let dir = &fx.project_dir;
    for file in ["Cargo.toml", "src/lib.rs", "AGENTS.md"] {
        assert!(dir.join(file).is_file(), "{file} is missing");
    }
    let lib = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert_eq!(lib.matches("\npub fn ").count(), 3, "{lib}");
    assert_eq!(git(dir, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(dir, &["status", "--porcelain"]), "");
    assert_eq!(
        git(dir, &["log", "-1", "--format=%an <%ae>"]),
        "Perihelion <perihelion@localhost>"
    );
    assert_eq!(git(dir, &["branch", "--show-current"]), "main");
    assert_eq!(fx.project.name, "demo");
}

#[test]
fn add_project_is_idempotent_on_the_canonical_path() {
    let fx = Fixture::new();
    let roundabout = fx.project_dir.join("src").join("..");
    let again = fx.engine.add_project(&roundabout).unwrap();
    assert_eq!(again.id, fx.project.id);
    assert_eq!(fx.engine.projects().unwrap().len(), 1);

    let missing = fx.project_dir.join("does-not-exist");
    assert!(fx.engine.add_project(&missing).is_err());
    let file = fx.project_dir.join("AGENTS.md");
    assert!(fx.engine.add_project(&file).is_err());
}

#[test]
fn agents_list_the_offline_demos_before_the_presets() {
    let engine = Engine::in_memory(tempfile::tempdir().unwrap().path()).unwrap();
    let agents = engine.agents();
    assert_eq!(agents[0].provider, "perihelion-demo");
    assert_eq!(agents[1].provider, "perihelion-demo-b");
    assert!(agents[..2].iter().all(|a| a.offline));
    assert_ne!(agents[0].provider, agents[1].provider);
    assert_eq!(agents[0].launch.name, perihelion_acp::mock_launch().name);
    let presets = perihelion_acp::presets();
    assert_eq!(agents.len(), 2 + presets.len());
    for (choice, preset) in agents[2..].iter().zip(&presets) {
        assert_eq!(choice.id, preset.id);
        // Built-in launches also drop credential and session env variables.
        let mut expected = preset.launch.clone();
        let default_account = perihelion_acp::Profile {
            dir: None,
            mode: perihelion_acp::AuthMode::OfficialCli,
        };
        perihelion_acp::isolate(&preset.id, &mut expected, &default_account);
        assert_eq!(choice.launch, expected);
        assert!(
            choice
                .launch
                .env_remove
                .iter()
                .any(|v| v == "ANTHROPIC_API_KEY")
        );
        assert!(!choice.offline);
        assert_eq!(
            choice.available,
            perihelion_acp::is_preset_available(preset)
        );
    }
}

#[test]
fn worktree_thread_gets_its_own_branch_and_directory() {
    let fx = Fixture::new();
    let thread = fx.thread("Fix the Login Bug!", Isolation::Worktree);

    let branch = thread.branch.clone().expect("branch");
    let leaf = branch
        .strip_prefix("perihelion/fix-the-login-bug-")
        .expect("branch prefix");
    assert_eq!(leaf.len(), 6, "{branch}");
    assert!(leaf.chars().all(|c| c.is_ascii_hexdigit()), "{branch}");

    let path = std::path::PathBuf::from(thread.worktree_path.clone().expect("worktree path"));
    let expected = fx
        .data_dir
        .join("worktrees")
        .join("demo")
        .join(branch.strip_prefix("perihelion/").unwrap());
    assert_eq!(
        path.canonicalize().unwrap(),
        expected.canonicalize().unwrap()
    );
    assert!(path.join("Cargo.toml").is_file());
    assert_eq!(git(&path, &["branch", "--show-current"]), branch);
    assert_eq!(fx.engine.workdir(&thread).unwrap(), path);
    // The main checkout stays on its branch.
    assert_eq!(git(&fx.project_dir, &["branch", "--show-current"]), "main");

    assert_eq!(thread.status, ThreadStatus::Idle);
    assert_eq!(
        fx.engine.threads(&fx.project.id).unwrap(),
        vec![thread.clone()]
    );
    let view = fx.engine.thread_view(&thread.id).unwrap();
    assert_eq!(view.project.id, fx.project.id);
    assert!(view.items.is_empty() && view.sessions.is_empty() && view.handoffs.is_empty());
    assert!(view.active_session.is_none());
}

#[test]
fn two_threads_with_the_same_title_do_not_collide() {
    let fx = Fixture::new();
    let first = fx.thread("same", Isolation::Worktree);
    let second = fx.thread("same", Isolation::Worktree);
    assert_ne!(first.branch, second.branch);
    assert_ne!(first.worktree_path, second.worktree_path);
}

#[test]
fn project_root_isolation_edits_the_main_checkout() {
    let fx = Fixture::new();
    let thread = fx.thread("Direct", Isolation::ProjectRoot);
    assert!(thread.worktree_path.is_none() && thread.branch.is_none());
    assert_eq!(
        fx.engine.workdir(&thread).unwrap(),
        fx.project_dir.canonicalize().unwrap()
    );
}

#[test]
fn worktree_falls_back_to_the_project_root_without_a_repository_or_commits() {
    let fx = Fixture::new();
    let plain = fx._tmp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let no_commits = fx._tmp.path().join("fresh");
    fs::create_dir(&no_commits).unwrap();
    git(&no_commits, &["init", "--quiet"]);

    for dir in [&plain, &no_commits] {
        let project = fx.engine.add_project(dir).unwrap();
        let thread = fx
            .engine
            .create_thread(&project.id, "Anything", Isolation::Worktree)
            .unwrap();
        assert!(thread.worktree_path.is_none(), "{}", dir.display());
        assert!(thread.branch.is_none());
        assert_eq!(
            fx.engine.workdir(&thread).unwrap(),
            dir.canonicalize().unwrap()
        );
        assert!(!fx.data_dir.join("worktrees").join(&project.name).exists());
    }

    // Review calls on a directory that is not a repository are empty, not errors.
    let project = fx.engine.add_project(&plain).unwrap();
    let thread = fx.engine.threads(&project.id).unwrap().remove(0);
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());
    assert_eq!(fx.engine.diff(&thread.id).unwrap(), "");
    assert!(fx.engine.checkpoints(&thread.id).unwrap().is_empty());
}

#[test]
fn rename_and_archive() {
    let fx = Fixture::new();
    let thread = fx.thread("Old title", Isolation::Worktree);
    fx.engine.rename_thread(&thread.id, "New title").unwrap();
    let stored = fx.engine.store().get_thread(&thread.id).unwrap().unwrap();
    assert_eq!(stored.title, "New title");
    assert_eq!(stored.branch, thread.branch, "the branch keeps its name");

    let path = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    assert!(path.exists());
    fx.engine.archive_thread(&thread.id, false).unwrap();
    assert!(path.exists(), "the worktree stays unless asked otherwise");
    assert!(fx.engine.threads(&fx.project.id).unwrap().is_empty());
    let stored = fx.engine.store().get_thread(&thread.id).unwrap().unwrap();
    assert_eq!(stored.status, ThreadStatus::Archived);

    let other = fx.thread("Remove me", Isolation::Worktree);
    let other_path = std::path::PathBuf::from(other.worktree_path.clone().unwrap());
    fx.engine.archive_thread(&other.id, true).unwrap();
    assert!(!other_path.exists());
    let branches = git(&fx.project_dir, &["branch", "--list", "perihelion/*"]);
    assert!(
        branches.contains(other.branch.as_deref().unwrap()),
        "the branch is kept"
    );
}

#[test]
fn unknown_ids_are_not_found() {
    let fx = Fixture::new();
    let missing = perihelion_core::ThreadId::generate();
    assert!(matches!(
        fx.engine.thread_view(&missing),
        Err(perihelion_engine::Error::NotFound { .. })
    ));
    assert!(
        fx.engine
            .create_thread(
                &perihelion_core::ProjectId::generate(),
                "x",
                Isolation::ProjectRoot
            )
            .is_err()
    );
}

#[test]
fn delete_thread_removes_row_and_worktree() {
    let fx = Fixture::new();
    let project = &fx.project;
    let thread = fx
        .engine
        .create_thread(&project.id, "ephemeral", Isolation::Worktree)
        .unwrap();
    let wt = std::path::PathBuf::from(thread.worktree_path.as_deref().unwrap());
    assert!(wt.exists());
    fx.engine.delete_thread(&thread.id, true).unwrap();
    assert!(!wt.exists());
    assert!(fx.engine.thread_view(&thread.id).is_err());
}

#[test]
fn custom_providers_appear_in_agents() {
    let fx = Fixture::new();
    let base_len = fx.engine.agents().len();
    fx.engine
        .upsert_custom_provider(perihelion_engine::CustomProviderConfig {
            id: "my-local-acp".into(),
            label: "My Local ACP".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            env: vec![],
            default_model: "local-1".into(),
            enabled: true,
            registry: None,
        })
        .unwrap();
    let agents = fx.engine.agents();
    assert_eq!(agents.len(), base_len + 1);
    let custom = agents.iter().find(|a| a.id == "my-local-acp").unwrap();
    assert_eq!(custom.model, "local-1");
    assert!(custom.available);
}

#[test]
fn branch_and_commit_through_engine() {
    let fx = Fixture::new();
    let project = &fx.project;
    let thread = fx
        .engine
        .create_thread(&project.id, "feature", Isolation::Worktree)
        .unwrap();
    let branches = fx.engine.branches(&thread.id).unwrap();
    assert!(!branches.is_empty());
    fx.engine
        .create_branch(&thread.id, "custom-feat", None)
        .unwrap();
    let view = fx.engine.thread_view(&thread.id).unwrap();
    assert_eq!(view.thread.branch.as_deref(), Some("custom-feat"));

    let workdir = fx.engine.workdir(&view.thread).unwrap();
    std::fs::write(workdir.join("hello.txt"), "hello world\n").unwrap();
    let sha = fx.engine.commit_all(&thread.id, "add hello").unwrap();
    assert!(!sha.is_empty());
    assert!(fx.engine.changes(&thread.id).unwrap().is_empty());
}

#[test]
fn search_memories_finds_saved_memory() {
    use perihelion_core::{Memory, MemoryFreshness, MemoryId, MemoryScope, now_ms};
    let fx = Fixture::new();
    let memory = Memory {
        id: MemoryId::generate(),
        project_id: Some(fx.project.id.clone()),
        scope: MemoryScope::Project,
        branch: None,
        text: "deploys use the blue pipeline".into(),
        anchor: None,
        freshness: MemoryFreshness::Unanchored,
        supersedes: None,
        source_thread_id: None,
        created_at: now_ms(),
        verified_at: None,
    };
    fx.engine.store().insert_memory(&memory).unwrap();
    let hits = fx.engine.search_memories("pipeline", None, 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, memory.id);
    assert!(
        fx.engine
            .search_memories("zzz", None, 5)
            .unwrap()
            .is_empty()
    );
}
