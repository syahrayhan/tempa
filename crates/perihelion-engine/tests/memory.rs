//! Code-anchored memory and the context preamble.

mod common;

use std::fs;

use common::Fixture;
use perihelion_core::{MemoryFreshness, MemoryScope};
use perihelion_engine::Isolation;

const STALE_LABEL: &str = "(needs verification: code changed)";

/// Replaces `from` with `to` in the demo project's `src/lib.rs` under `dir`.
fn edit_lib(dir: &std::path::Path, from: &str, to: &str) {
    let path = dir.join("src/lib.rs");
    let source = fs::read_to_string(&path).unwrap();
    assert!(source.contains(from));
    fs::write(&path, source.replace(from, to)).unwrap();
}

#[test]
fn memory_goes_stale_when_the_anchored_function_changes_and_verify_fixes_it() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    let anchored = fx
        .engine
        .add_memory(
            &fx.project.id,
            "add must not overflow; use checked arithmetic",
            Some(("src/lib.rs", Some("add"))),
            MemoryScope::Project,
            None,
        )
        .unwrap();
    assert_eq!(anchored.freshness, MemoryFreshness::Fresh);
    let anchor = anchored.anchor.clone().unwrap();
    assert_eq!(
        (anchor.path.as_str(), anchor.symbol.as_deref()),
        ("src/lib.rs", Some("add"))
    );
    let plain = fx
        .engine
        .add_memory(
            &fx.project.id,
            "prefer small functions",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    assert_eq!(plain.freshness, MemoryFreshness::Unanchored);

    // Newest first, nothing changed yet.
    let listed = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(
        listed.iter().map(|m| &m.id).collect::<Vec<_>>(),
        [&plain.id, &anchored.id]
    );
    assert_eq!(listed[1].freshness, MemoryFreshness::Fresh);

    // A change to formatting or comments does not make it stale.
    edit_lib(&root, "    a + b\n", "    // sum\n    a  +  b\n");
    let listed = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(listed[1].freshness, MemoryFreshness::Fresh);

    // A change to the code does; the result is computed on read, not saved.
    edit_lib(&root, "a  +  b", "a.wrapping_add(b)");
    let listed = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(listed[1].freshness, MemoryFreshness::Stale);
    assert_eq!(listed[0].freshness, MemoryFreshness::Unanchored);
    let raw = fx
        .engine
        .store()
        .list_memories(Some(&fx.project.id))
        .unwrap();
    assert_eq!(
        raw[1].freshness,
        MemoryFreshness::Fresh,
        "reads do not write freshness"
    );

    // Verifying re-anchors it to the current code.
    let verified = fx.engine.verify_memory(&anchored.id, &root).unwrap();
    assert_eq!(verified.freshness, MemoryFreshness::Fresh);
    assert!(verified.verified_at.is_some());
    assert_ne!(verified.anchor.as_ref().unwrap().ast_hash, anchor.ast_hash);
    let listed = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(listed[1].freshness, MemoryFreshness::Fresh);

    // Removing the function orphans it, and verify then fails.
    edit_lib(
        &root,
        "pub fn add(a: i32, b: i32) -> i32 {\n    // sum\n    a.wrapping_add(b)\n}\n",
        "",
    );
    let listed = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(listed[1].freshness, MemoryFreshness::Orphaned);
    assert!(fx.engine.verify_memory(&anchored.id, &root).is_err());

    // Forgetting removes it.
    fx.engine.forget_memory(&anchored.id).unwrap();
    assert_eq!(fx.engine.memories(&fx.project.id, &root).unwrap().len(), 1);
    assert!(fx.engine.forget_memory(&anchored.id).is_err());
}

#[test]
fn freshness_is_checked_against_the_given_workdir() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    let thread = fx.thread("Branch work", Isolation::Worktree);
    let worktree = fx.engine.workdir(&thread).unwrap();
    let memory = fx
        .engine
        .add_memory(
            &fx.project.id,
            "greet formats the name",
            Some(("src/lib.rs", Some("greet"))),
            MemoryScope::Branch,
            Some(&thread.id),
        )
        .unwrap();
    assert_eq!(
        memory.branch, thread.branch,
        "a branch memory records the thread's branch"
    );
    assert_eq!(memory.source_thread_id.as_ref(), Some(&thread.id));

    edit_lib(&worktree, "Hello, {name}!", "Hi, {name}!");
    let in_worktree = fx.engine.memories(&fx.project.id, &worktree).unwrap();
    assert_eq!(in_worktree[0].freshness, MemoryFreshness::Stale);
    let in_root = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(
        in_root[0].freshness,
        MemoryFreshness::Fresh,
        "the main checkout is unchanged"
    );
}

#[test]
fn memory_scopes_and_bad_anchors() {
    let fx = Fixture::new();
    let user = fx
        .engine
        .add_memory(
            &fx.project.id,
            "always answer in English",
            None,
            MemoryScope::User,
            None,
        )
        .unwrap();
    assert!(user.project_id.is_none());
    let project = fx
        .engine
        .add_memory(
            &fx.project.id,
            "tests live next to code",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    assert_eq!(project.project_id.as_ref(), Some(&fx.project.id));
    let branch = fx
        .engine
        .add_memory(
            &fx.project.id,
            "work in progress",
            None,
            MemoryScope::Branch,
            None,
        )
        .unwrap();
    assert_eq!(branch.branch.as_deref(), Some("main"));

    let root = fx.project_dir.canonicalize().unwrap();
    let all = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(all.len(), 3, "user memories apply to every project");

    assert!(
        fx.engine
            .add_memory(
                &fx.project.id,
                "x",
                Some(("src/lib.rs", Some("missing_fn"))),
                MemoryScope::Project,
                None
            )
            .is_err()
    );
    assert!(
        fx.engine
            .add_memory(
                &fx.project.id,
                "x",
                Some(("../outside.rs", None)),
                MemoryScope::Project,
                None
            )
            .is_err()
    );
    assert!(
        fx.engine
            .add_memory(
                &fx.project.id,
                "x",
                Some(("nope.rs", None)),
                MemoryScope::Project,
                None
            )
            .is_err()
    );
}

#[test]
fn context_preamble_has_rules_a_repo_map_and_labelled_memories() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    for (text, symbol) in [
        ("add must not overflow", Some("add")),
        ("greet should stay friendly", Some("greet")),
        ("unrelated note about colours", None),
    ] {
        fx.engine
            .add_memory(
                &fx.project.id,
                text,
                symbol.map(|s| ("src/lib.rs", Some(s))),
                MemoryScope::Project,
                None,
            )
            .unwrap();
    }
    edit_lib(&root, "a + b", "a.saturating_add(b)");

    let preamble = fx
        .engine
        .context_preamble(
            &fx.project.id,
            &root,
            "does add overflow? is greet friendly?",
        )
        .unwrap();
    assert_eq!(preamble.rule_files, ["AGENTS.md"]);
    assert!(
        preamble.text.contains("Keep functions small"),
        "{}",
        preamble.text
    );
    assert!(preamble.text.contains("### Repository map"));
    assert!(preamble.text.contains("src/lib.rs"));
    assert!(preamble.text.contains("pub fn greet"), "{}", preamble.text);
    assert!(preamble.repo_map_tokens > 0 && preamble.repo_map_tokens <= 1_000);
    // Up to 8 memories are all loaded; the query only ranks beyond that.
    assert_eq!(preamble.memories_included, 3);
    assert_eq!(preamble.stale_memories, 1);
    assert_eq!(preamble.memories.len(), 3);
    assert!(preamble.text.contains(&format!(
        "- [src/lib.rs::add] add must not overflow {STALE_LABEL}"
    )));
    assert!(
        preamble
            .text
            .contains("- [src/lib.rs::greet] greet should stay friendly\n")
    );
    assert!(preamble.text.contains("- unrelated note about colours"));
    assert_eq!(
        preamble.text.matches(STALE_LABEL).count(),
        1,
        "only the stale one is labelled"
    );
    let stale = preamble
        .memories
        .iter()
        .find(|m| m.stale)
        .expect("a stale memory");
    assert_eq!(stale.anchor_path.as_deref(), Some("src/lib.rs"));
    let stale_pos = preamble.text.find("add must not overflow").unwrap();
    let fresh_pos = preamble.text.find("greet should stay friendly").unwrap();
    assert!(
        fresh_pos < stale_pos,
        "fresh memories come before stale ones"
    );
}

#[test]
fn freshness_does_not_ping_pong_between_worktrees() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    let thread = fx.thread("Branch work", Isolation::Worktree);
    let worktree = fx.engine.workdir(&thread).unwrap();
    fx.engine
        .add_memory(
            &fx.project.id,
            "greet formats the name",
            Some(("src/lib.rs", Some("greet"))),
            MemoryScope::Project,
            None,
        )
        .unwrap();
    edit_lib(&worktree, "Hello, {name}!", "Hi, {name}!");

    for _ in 0..3 {
        let in_worktree = fx.engine.memories(&fx.project.id, &worktree).unwrap();
        assert_eq!(in_worktree[0].freshness, MemoryFreshness::Stale);
        let in_root = fx.engine.memories(&fx.project.id, &root).unwrap();
        assert_eq!(in_root[0].freshness, MemoryFreshness::Fresh);
        let raw = fx
            .engine
            .store()
            .list_memories(Some(&fx.project.id))
            .unwrap();
        assert_eq!(raw[0].freshness, MemoryFreshness::Fresh, "never written");
    }
}

#[test]
fn more_than_eight_memories_rank_by_overlap() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    // The oldest note is the only one about the query, so recency alone
    // would drop it.
    for text in [
        "deploys need the zebrafish flag",
        "note one",
        "note two",
        "note three",
        "note four",
        "note five",
        "note six",
        "note seven",
        "note eight",
        "note nine",
    ] {
        fx.engine
            .add_memory(&fx.project.id, text, None, MemoryScope::Project, None)
            .unwrap();
    }
    let preamble = fx
        .engine
        .context_preamble(&fx.project.id, &root, "what does zebrafish do?")
        .unwrap();
    assert_eq!(preamble.memories_included, 8);
    assert_eq!(preamble.memories.len(), 8);
    assert!(
        preamble.text.contains("deploys need the zebrafish flag"),
        "{}",
        preamble.text
    );
}

#[test]
fn update_memory_edits_text_reanchors_and_is_searchable() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    let plain = fx
        .engine
        .add_memory(
            &fx.project.id,
            "prefer small functions",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    assert!(plain.anchor.is_none());

    // A mentioned path anchors the edited memory.
    let edited = fx
        .engine
        .update_memory(
            &plain.id,
            "  add in src/lib.rs::add must stay pure  ",
            &root,
        )
        .unwrap();
    assert_eq!(edited.id, plain.id);
    assert_eq!(edited.text, "add in src/lib.rs::add must stay pure");
    assert_eq!(edited.freshness, MemoryFreshness::Fresh);
    let anchor = edited.anchor.clone().unwrap();
    assert_eq!(
        (anchor.path.as_str(), anchor.symbol.as_deref()),
        ("src/lib.rs", Some("add"))
    );
    assert!(edited.verified_at.is_some());

    // The search index follows the edit.
    let hits = fx
        .engine
        .search_memories("pure", Some(&fx.project.id), 5)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, plain.id);
    assert!(
        fx.engine
            .search_memories("small", Some(&fx.project.id), 5)
            .unwrap()
            .is_empty()
    );

    // With no path in the text, the existing anchor and its hash are preserved
    // so a wording fix does not silently clear `Stale`.
    edit_lib(&root, "    a + b\n", "    a.wrapping_add(b)\n");
    assert_eq!(
        fx.engine.memories(&fx.project.id, &root).unwrap()[0].freshness,
        MemoryFreshness::Stale
    );
    let reworded = fx
        .engine
        .update_memory(&plain.id, "keep it side-effect free", &root)
        .unwrap();
    assert_eq!(reworded.freshness, MemoryFreshness::Stale);
    let kept_anchor = reworded.anchor.unwrap();
    assert_eq!(kept_anchor.symbol.as_deref(), Some("add"));
    assert_eq!(kept_anchor.ast_hash, anchor.ast_hash);

    // Rewording a Stale memory that still mentions its own path preserves Stale
    // and keeps the existing anchor hash until explicitly re-anchored.
    let reworded_same_path = fx
        .engine
        .update_memory(&plain.id, "add in src/lib.rs::add stays pure", &root)
        .unwrap();
    assert_eq!(reworded_same_path.freshness, MemoryFreshness::Stale);
    assert_eq!(
        reworded_same_path.anchor.as_ref().unwrap().ast_hash,
        anchor.ast_hash
    );

    // Unchanged text is a no-op.
    let noop = fx
        .engine
        .update_memory(&plain.id, "  add in src/lib.rs::add stays pure  ", &root)
        .unwrap();
    assert_eq!(noop.text, "add in src/lib.rs::add stays pure");
    assert_eq!(noop.freshness, MemoryFreshness::Stale);

    // Blank text and unknown ids are refused.
    assert!(fx.engine.update_memory(&plain.id, "   ", &root).is_err());
    let missing = perihelion_core::MemoryId::generate();
    assert!(fx.engine.update_memory(&missing, "x", &root).is_err());
}

#[test]
fn add_memory_auto_anchors_a_mentioned_path() {
    let fx = Fixture::new();
    let mentioned = fx
        .engine
        .add_memory(
            &fx.project.id,
            "see src/lib.rs::greet for the wording",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    assert_eq!(mentioned.freshness, MemoryFreshness::Fresh);
    let anchor = mentioned.anchor.unwrap();
    assert_eq!(
        (anchor.path.as_str(), anchor.symbol.as_deref()),
        ("src/lib.rs", Some("greet"))
    );
    let none = fx
        .engine
        .add_memory(
            &fx.project.id,
            "mentions nothing.real/at/all",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    assert_eq!(none.freshness, MemoryFreshness::Unanchored);
    assert!(none.anchor.is_none());
}

const DELTA_HEADER: &str = "[Project memory updated]";

#[test]
fn live_session_gets_new_memory_as_delta_once() {
    let fx = Fixture::new();
    let thread = fx.thread("Live", Isolation::Worktree);
    let mut driver = fx.driver();
    fx.engine
        .add_memory(
            &fx.project.id,
            "first note about logging",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();

    // Turn 1 opens the native session; the preamble carries the note.
    let first = driver.turn(&thread, &fx.a, "hello").plan;
    assert!(first.needs_new_native_session);
    assert_eq!(first.memories_used.len(), 1);
    assert_eq!(first.memories_used[0].text, "first note about logging");
    assert_eq!(
        first.user_item.detail.as_ref().unwrap()["memories_used"][0]["text"],
        "first note about logging"
    );
    assert_eq!(first.new_items[0], first.user_item);
    let stored = fx.engine.store().get_item(&first.user_item.id).unwrap();
    assert_eq!(stored.unwrap().detail, first.user_item.detail);

    // A note added meanwhile reaches the live session once, and only it.
    let added = fx
        .engine
        .add_memory(
            &fx.project.id,
            "second note about caching",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    let second = driver.turn(&thread, &fx.a, "continue").plan;
    assert!(!second.needs_new_native_session);
    assert!(
        second.prompt_text.starts_with(&format!(
            "{DELTA_HEADER}\n- second note about caching\n\ncontinue"
        )),
        "{}",
        second.prompt_text
    );
    assert!(!second.prompt_text.contains("first note"));
    assert_eq!(second.memories_used.len(), 1);
    assert_eq!(second.memories_used[0].id, added.id);
    assert_eq!(
        second.user_item.detail.as_ref().unwrap()["memories_used"][0]["id"],
        added.id.as_str()
    );
    assert_eq!(second.new_items[0], second.user_item);
    let stored = fx.engine.store().get_item(&second.user_item.id).unwrap();
    assert_eq!(stored.unwrap().detail, second.user_item.detail);

    // Nothing new: no delta and no detail.
    let third = driver.turn(&thread, &fx.a, "and again").plan;
    assert_eq!(third.prompt_text, "and again");
    assert!(third.memories_used.is_empty());
    assert!(third.user_item.detail.is_none());
}

#[test]
fn edited_memory_is_reinjected() {
    let fx = Fixture::new();
    let root = fx.project_dir.canonicalize().unwrap();
    let thread = fx.thread("Live", Isolation::Worktree);
    let mut driver = fx.driver();
    let note = fx
        .engine
        .add_memory(&fx.project.id, "use tabs", None, MemoryScope::Project, None)
        .unwrap();
    driver.turn(&thread, &fx.a, "hello");
    let quiet = driver.turn(&thread, &fx.a, "go on").plan;
    assert!(quiet.memories_used.is_empty());

    fx.engine
        .update_memory(&note.id, "use spaces", &root)
        .unwrap();
    let edited = driver.turn(&thread, &fx.a, "again").plan;
    assert!(
        edited
            .prompt_text
            .starts_with(&format!("{DELTA_HEADER}\n- use spaces\n\nagain")),
        "{}",
        edited.prompt_text
    );
    assert_eq!(edited.memories_used.len(), 1);
    assert_eq!(edited.memories_used[0].id, note.id);

    // A deleted memory is not sent and its record is dropped.
    fx.engine.forget_memory(&note.id).unwrap();
    let after = driver.turn(&thread, &fx.a, "bye").plan;
    assert_eq!(after.prompt_text, "bye");
}

#[test]
fn live_session_with_more_than_eight_memories_sends_no_spurious_delta() {
    let fx = Fixture::new();
    let thread = fx.thread("Many", Isolation::Worktree);
    let mut driver = fx.driver();
    for i in 1..=12 {
        fx.engine
            .add_memory(
                &fx.project.id,
                &format!("existing project rule number {i}"),
                None,
                MemoryScope::Project,
                None,
            )
            .unwrap();
    }

    // Turn 1 sends the top 8 in the preamble and snapshots all 12.
    let first = driver.turn(&thread, &fx.a, "start work").plan;
    assert!(first.needs_new_native_session);
    assert_eq!(first.memories_used.len(), 8);

    // Turn 2 must NOT drip-feed the remaining 4 old memories as "updated".
    let second = driver.turn(&thread, &fx.a, "keep going").plan;
    assert!(!second.needs_new_native_session);
    assert_eq!(second.prompt_text, "keep going");
    assert!(second.memories_used.is_empty());
    assert!(second.user_item.detail.is_none());

    // A genuinely new 13th memory DOES arrive once as a delta.
    let added = fx
        .engine
        .add_memory(
            &fx.project.id,
            "newly added rule thirteen",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
    let third = driver.turn(&thread, &fx.a, "check again").plan;
    assert!(
        third.prompt_text.starts_with(&format!(
            "{DELTA_HEADER}\n- newly added rule thirteen\n\ncheck again"
        )),
        "{}",
        third.prompt_text
    );
    assert_eq!(third.memories_used.len(), 1);
    assert_eq!(third.memories_used[0].id, added.id);

    // Turn 4 is quiet again.
    let fourth = driver.turn(&thread, &fx.a, "done").plan;
    assert_eq!(fourth.prompt_text, "done");
    assert!(fourth.memories_used.is_empty());
}
#[test]
fn an_empty_directory_has_an_empty_preamble() {
    let fx = Fixture::new();
    let empty = fx._tmp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let project = fx.engine.add_project(&empty).unwrap();
    let preamble = fx
        .engine
        .context_preamble(&project.id, &empty, "anything")
        .unwrap();
    assert_eq!(preamble.text, "");
    assert!(preamble.rule_files.is_empty());
    assert_eq!(
        (preamble.memories_included, preamble.stale_memories),
        (0, 0)
    );
}

#[test]
fn a_memory_added_from_a_worktree_is_anchored_to_that_worktrees_code() {
    let fx = Fixture::new();
    let thread = fx.thread("Diverged", Isolation::Worktree);
    let worktree = fx.engine.workdir(&thread).unwrap();
    // The thread's checkout already differs from the project folder.
    edit_lib(&worktree, "Hello, {name}!", "Hi, {name}!");

    let memory = fx
        .engine
        .add_memory_in(
            &fx.project.id,
            &worktree,
            "greet says hi",
            Some(("src/lib.rs", Some("greet"))),
            MemoryScope::Project,
            Some(&thread.id),
        )
        .unwrap();
    assert_eq!(memory.freshness, MemoryFreshness::Fresh);

    let listed = fx.engine.memories(&fx.project.id, &worktree).unwrap();
    assert_eq!(
        listed[0].freshness,
        MemoryFreshness::Fresh,
        "it describes the code it was written against"
    );
}
