//! Code-anchored memory and the context preamble.

mod common;

use std::fs;

use common::Fixture;
use tempa_core::{MemoryFreshness, MemoryScope};
use tempa_engine::Isolation;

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

    // A change to the code does, and the new freshness is saved.
    edit_lib(&root, "a  +  b", "a.wrapping_add(b)");
    let listed = fx.engine.memories(&fx.project.id, &root).unwrap();
    assert_eq!(listed[1].freshness, MemoryFreshness::Stale);
    assert_eq!(listed[0].freshness, MemoryFreshness::Unanchored);
    let raw = fx
        .engine
        .store()
        .list_memories(Some(&fx.project.id))
        .unwrap();
    assert_eq!(raw[1].freshness, MemoryFreshness::Stale, "persisted");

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
    fx.engine
        .add_memory(
            &fx.project.id,
            "add must not overflow",
            Some(("src/lib.rs", Some("add"))),
            MemoryScope::Project,
            None,
        )
        .unwrap();
    fx.engine
        .add_memory(
            &fx.project.id,
            "greet should stay friendly",
            Some(("src/lib.rs", Some("greet"))),
            MemoryScope::Project,
            None,
        )
        .unwrap();
    fx.engine
        .add_memory(
            &fx.project.id,
            "unrelated note about colours",
            None,
            MemoryScope::Project,
            None,
        )
        .unwrap();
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
    assert_eq!(preamble.memories_included, 2);
    assert_eq!(preamble.stale_memories, 1);
    assert!(preamble.text.contains(&format!(
        "add must not overflow [src/lib.rs::add] {STALE_LABEL}"
    )));
    assert!(
        preamble
            .text
            .contains("greet should stay friendly [src/lib.rs::greet]")
    );
    assert_eq!(
        preamble.text.matches(STALE_LABEL).count(),
        1,
        "only the stale one is labelled"
    );
    assert!(
        !preamble.text.contains("colours"),
        "memories that do not match the query stay out"
    );
    let stale_pos = preamble.text.find("add must not overflow").unwrap();
    let fresh_pos = preamble.text.find("greet should stay friendly").unwrap();
    assert!(
        fresh_pos < stale_pos,
        "fresh memories rank above stale ones"
    );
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
