//! Rewinding a thread to before one of the user's messages.

mod common;

use common::{Fixture, of_kind};
use perihelion_core::{HandoffStrategy, ItemKind};
use perihelion_engine::Isolation;

#[test]
fn rewind_drops_later_turns_and_starts_the_agent_afresh() {
    let fx = Fixture::new();
    let thread = fx.thread("Rewind", Isolation::Worktree);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "first request");
    driver.turn(&thread, &fx.a, "second request");
    driver.turn(&thread, &fx.a, "third request");

    let view = fx.engine.thread_view(&thread.id).unwrap();
    let users = of_kind(&view.items, ItemKind::UserMessage);
    assert_eq!(users.len(), 3);
    let second = users[1].clone();

    let rewind = fx
        .engine
        .rewind_thread(&thread.id, &second.id, false)
        .unwrap();
    assert_eq!(rewind.text, "second request");
    assert_eq!(rewind.runs_removed, 2);
    assert!(!rewind.files_restored);

    // Only the first turn is left, and no session remembers the rest.
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let texts: Vec<_> = of_kind(&view.items, ItemKind::UserMessage)
        .into_iter()
        .map(|item| item.text.clone())
        .collect();
    assert_eq!(texts, ["first request"]);
    assert!(view.items.iter().all(|item| item.run_ordinal == 1));
    for session in &view.sessions {
        assert!(session.native_session_id.is_none());
        assert!(session.last_completed_run_ordinal <= 1);
    }

    // The same message can't be rewound to twice.
    assert!(
        fx.engine
            .rewind_thread(&thread.id, &second.id, false)
            .is_err()
    );

    // The desktop app drops the agent; the next turn hands over only what is left.
    driver.kill(&fx.a);
    let next = driver.turn(&thread, &fx.a, "second request, reworded");
    assert!(next.plan.needs_new_native_session);
    assert!(!next.plan.prompt_text.contains("third request"));
    assert!(!next.plan.prompt_text.contains("second request\n"));
    if let Some(handoff) = &next.plan.handoff {
        assert_eq!(handoff.strategy, HandoffStrategy::FullThreadSummary);
    }
    let texts: Vec<_> = of_kind(
        &fx.engine.thread_view(&thread.id).unwrap().items,
        ItemKind::UserMessage,
    )
    .into_iter()
    .map(|item| item.text.clone())
    .collect();
    assert_eq!(texts, ["first request", "second request, reworded"]);
}

#[test]
fn rewind_can_put_the_files_back() {
    let fx = Fixture::new();
    let thread = fx.thread("Rewind files", Isolation::Worktree);
    let workdir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "first request");
    // The mock agent writes PERIHELION_MOCK.md when asked to edit.
    driver.turn(&thread, &fx.a, "please edit the readme");
    assert!(workdir.join("PERIHELION_MOCK.md").exists());
    std::fs::write(workdir.join("notes.txt"), "made after the edit").unwrap();

    let view = fx.engine.thread_view(&thread.id).unwrap();
    let edit = of_kind(&view.items, ItemKind::UserMessage)[1].clone();
    let rewind = fx.engine.rewind_thread(&thread.id, &edit.id, true).unwrap();
    assert!(rewind.files_restored);
    assert_eq!(rewind.runs_removed, 1);
    assert!(!workdir.join("PERIHELION_MOCK.md").exists());
    assert!(!workdir.join("notes.txt").exists());
}

#[test]
fn rewind_refuses_what_is_not_a_sent_message() {
    let fx = Fixture::new();
    let thread = fx.thread("Refuse", Isolation::ProjectRoot);
    let other = fx.thread("Other", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "only request");
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let user = of_kind(&view.items, ItemKind::UserMessage)[0].clone();
    let reply = of_kind(&view.items, ItemKind::AssistantMessage)[0].clone();

    assert!(
        fx.engine
            .rewind_thread(&thread.id, &reply.id, false)
            .is_err()
    );
    assert!(fx.engine.rewind_thread(&other.id, &user.id, false).is_err());
    assert_eq!(fx.engine.thread_view(&thread.id).unwrap().items, view.items);
}

#[test]
fn deleting_a_chat_drops_only_its_own_checkpoints() {
    let fx = Fixture::new();
    let first = fx.thread("First", Isolation::Worktree);
    let second = fx.thread("Second", Isolation::Worktree);
    let mut driver = fx.driver();
    driver.turn(&first, &fx.a, "hello from the first chat");
    driver.turn(&second, &fx.a, "hello from the second chat");
    let workdir = std::path::PathBuf::from(second.worktree_path.clone().unwrap());
    let labels = || -> Vec<String> {
        perihelion_git::list_checkpoints(&workdir)
            .unwrap()
            .into_iter()
            .map(|c| c.label)
            .collect()
    };
    assert_eq!(labels().len(), 2, "{:?}", labels());

    fx.engine.delete_thread(&first.id, true).unwrap();
    let left = labels();
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].ends_with(&second.id.to_string()), "{left:?}");
}

#[test]
fn a_turn_counts_as_changed_only_when_it_touched_files() {
    let fx = Fixture::new();
    let thread = fx.thread("Changes", Isolation::Worktree);
    assert!(!fx.engine.last_turn_changed(&thread.id, 1).unwrap());
    let mut driver = fx.driver();
    // The mock agent writes PERIHELION_MOCK.md when asked to edit.
    driver.turn(&thread, &fx.a, "please edit the readme");
    assert!(fx.engine.last_turn_changed(&thread.id, 1).unwrap());
    driver.turn(&thread, &fx.a, "only talk");
    assert!(!fx.engine.last_turn_changed(&thread.id, 2).unwrap());
}

#[cfg(unix)]
#[test]
fn a_repository_that_cannot_be_restored_is_told_apart() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new();
    let api = fx._tmp.path().join("api");
    std::fs::create_dir_all(api.join("locked")).unwrap();
    common::git(&api, &["init", "-q"]);
    std::fs::write(api.join("locked/a.txt"), "before").unwrap();
    common::git(&api, &["add", "."]);
    common::git(&api, &["commit", "-qm", "init"]);
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    let thread = fx.thread("Half", Isolation::Worktree);
    let api = fx.engine.thread_repos(&thread).unwrap()[0].path.clone();
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "first request");
    std::fs::write(api.join("locked/a.txt"), "after").unwrap();

    let view = fx.engine.thread_view(&thread.id).unwrap();
    let first = of_kind(&view.items, ItemKind::UserMessage)[0].clone();
    let mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(api.join("locked"), mode).unwrap();
    };
    mode(0o555);
    let rewind = fx.engine.rewind_thread(&thread.id, &first.id, true);
    mode(0o755);
    let rewind = rewind.unwrap();
    assert!(rewind.left_alone.is_empty(), "{:?}", rewind.left_alone);
    let [(name, error)] = rewind.failed.as_slice() else {
        panic!("{:?}", rewind.failed);
    };
    assert_eq!(name, "api");
    assert!(error.contains("could not restore"), "{error}");
}

#[test]
fn a_rewind_leaves_shared_checkouts_and_worktrees_others_use() {
    let fx = Fixture::new();
    let repo = |name: &str| {
        let dir = fx._tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        common::git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "before").unwrap();
        common::git(&dir, &["add", "."]);
        common::git(&dir, &["commit", "-qm", "init"]);
        fx.engine.link_repo(&fx.project.id, &dir).unwrap();
        dir
    };
    repo("api");
    let docs = repo("docs").canonicalize().unwrap();
    let thread = fx.thread("Two", Isolation::Worktree);
    // Linked later, so the chat works in the user's own checkout of it.
    let web = repo("web");
    fx.driver().turn(&thread, &fx.a, "first request");
    let api = &fx.engine.thread_repos(&thread).unwrap()[0].path;
    std::fs::write(api.join("a.txt"), "after").unwrap();
    std::fs::write(web.join("a.txt"), "mine").unwrap();
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let sent = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();

    let theirs = fx.engine.add_project(api).unwrap();
    let other = fx
        .engine
        .create_thread(&theirs.id, "In api", Isolation::ProjectRoot)
        .unwrap();
    let refused = fx.engine.rewind_thread(&thread.id, &sent, true);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("another chat"), "{refused}");
    fx.engine.delete_thread(&other.id, false).unwrap();

    // Unlinked since, so its worktree is not looked at.
    let docs = docs.to_string_lossy();
    fx.engine.unlink_repo(&fx.project.id, &docs).unwrap();
    let rewind = fx.engine.rewind_thread(&thread.id, &sent, true).unwrap();
    assert_eq!(rewind.left_alone, ["docs", "web"]);
    let read = |dir: &std::path::Path| std::fs::read_to_string(dir.join("a.txt")).unwrap();
    assert_eq!(
        (read(api).as_str(), read(&web).as_str()),
        ("before", "mine")
    );
}

#[test]
fn files_are_only_reverted_in_a_worktree_no_other_chat_uses() {
    let fx = Fixture::new();
    let mut driver = fx.driver();
    let own = fx.thread("Own worktree", Isolation::Worktree);
    driver.turn(&own, &fx.a, "only request");
    let sent = |thread: &perihelion_core::Thread| {
        let view = fx.engine.thread_view(&thread.id).unwrap();
        of_kind(&view.items, ItemKind::UserMessage)[0].id.clone()
    };
    let blocker = |thread: &perihelion_core::Thread| {
        fx.engine
            .file_rewind_blocker(&thread.id, &sent(thread))
            .unwrap()
    };
    assert_eq!(blocker(&own), None);

    let local = fx.thread("Project folder", Isolation::ProjectRoot);
    driver.turn(&local, &fx.a, "only request");
    assert!(blocker(&local).unwrap().contains("worktree of its own"));

    // A fork works in the same folder as the chat it came from.
    let fork = fx.engine.fork_thread(&own.id, None, "Fork").unwrap();
    assert_eq!(fork.worktree_path, own.worktree_path);
    assert!(blocker(&own).unwrap().contains("another chat"));
}

#[test]
fn a_chat_of_another_project_or_folder_keeps_the_files_from_being_reverted() {
    let fx = Fixture::new();
    let own = fx.thread("Own worktree", Isolation::Worktree);
    let workdir = std::path::PathBuf::from(own.worktree_path.clone().unwrap());
    fx.driver().turn(&own, &fx.a, "only request");
    let view = fx.engine.thread_view(&own.id).unwrap();
    let sent = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();
    let blocker = || fx.engine.file_rewind_blocker(&own.id, &sent).unwrap();
    let refused = |what: &str| {
        assert!(
            blocker().is_some_and(|why| why.contains("another chat")),
            "{what}"
        );
        std::fs::write(workdir.join("theirs.txt"), "not ours").unwrap();
        let error = fx.engine.rewind_thread(&own.id, &sent, true).unwrap_err();
        assert!(
            error.to_string().contains("another chat"),
            "{what}: {error}"
        );
        assert!(workdir.join("theirs.txt").exists(), "{what}");
        // Nothing is half done: the chat is not rewound either.
        let now = fx.engine.thread_view(&own.id).unwrap();
        assert_eq!(now.items, view.items, "{what}");
    };
    assert_eq!(blocker(), None);

    // Another project whose folder is this worktree, or a folder in it.
    std::fs::create_dir(workdir.join("sub")).unwrap();
    for (dir, what) in [
        (workdir.clone(), "same folder"),
        (workdir.join("sub"), "subfolder"),
    ] {
        let project = fx.engine.add_project(&dir).unwrap();
        let other = fx
            .engine
            .create_thread(&project.id, what, Isolation::ProjectRoot)
            .unwrap();
        refused(what);
        // What it left is still there once it is archived.
        fx.engine.archive_thread(&other.id, false).unwrap();
        refused("archived");
        fx.engine.delete_thread(&other.id, false).unwrap();
        fx.engine.remove_project(&project.id).unwrap();
        assert_eq!(blocker(), None, "{what}");
    }

    // A chat that has the worktree as a linked repository.
    let dir = tempfile::tempdir().unwrap();
    let project = fx.engine.add_project(dir.path()).unwrap();
    fx.engine.link_repo(&project.id, &workdir).unwrap();
    fx.engine
        .create_thread(&project.id, "linked", Isolation::ProjectRoot)
        .unwrap();
    refused("linked repository");
}

#[test]
fn a_rewind_without_a_checkpoint_changes_nothing() {
    let fx = Fixture::new();
    let thread = fx.thread("Pruned", Isolation::Worktree);
    fx.driver().turn(&thread, &fx.a, "only request");
    let view = fx.engine.thread_view(&thread.id).unwrap();
    let sent = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();
    let workdir = std::path::PathBuf::from(thread.worktree_path.clone().unwrap());
    perihelion_git::prune_checkpoints_where(&workdir, 0, |_| true).unwrap();

    let error = fx
        .engine
        .rewind_thread(&thread.id, &sent, true)
        .unwrap_err();
    assert!(error.to_string().contains("no checkpoint"), "{error}");
    assert_eq!(fx.engine.thread_view(&thread.id).unwrap().items, view.items);
}
