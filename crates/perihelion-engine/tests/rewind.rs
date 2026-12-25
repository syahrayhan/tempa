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
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    let thread = fx.thread("Half", Isolation::ProjectRoot);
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
