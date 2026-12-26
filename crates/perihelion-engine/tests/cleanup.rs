//! Storage cleanup: what the rules remove, and everything they must not.

mod common;

use std::path::PathBuf;

use common::{Fixture, git};
use perihelion_core::now_ms;
use perihelion_engine::{
    CleanupOutcome, CleanupRules, CleanupScope, Isolation, KeepWhen, ProjectCleanup,
    ProjectDefaults,
};

const LATER: i64 = 2 * 60 * 60 * 1000;

fn rules(fx: &Fixture, rules: CleanupRules) {
    let mut settings = fx.engine.settings().unwrap();
    settings.cleanup = rules;
    fx.engine.save_settings(&settings).unwrap();
}

fn archived(fx: &Fixture, title: &str) -> PathBuf {
    let thread = fx.thread(title, Isolation::Worktree);
    fx.engine.archive_thread(&thread.id, false).unwrap();
    PathBuf::from(thread.worktree_path.unwrap())
}

#[test]
fn nothing_goes_unless_a_rule_asks_and_the_work_is_kept_elsewhere() {
    let fx = Fixture::new();
    let clean = archived(&fx, "Clean");
    let dirty = archived(&fx, "Dirty");
    std::fs::write(dirty.join("notes.txt"), "not committed").unwrap();
    let ahead = archived(&fx, "Ahead");
    std::fs::write(ahead.join("work.txt"), "committed only here").unwrap();
    git(&ahead, &["add", "work.txt"]);
    git(&ahead, &["commit", "-qm", "work"]);
    let held = archived(&fx, "Held");

    let report = fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert_eq!((report.removed, report.kept), (0, 0), "rules are off");
    assert!(!CleanupRules::default().any());

    rules(
        &fx,
        CleanupRules {
            worktree_settled_after_days: Some(0),
            ..Default::default()
        },
    );
    // Just used: nothing goes.
    let report = fx.engine.storage_cleanup(&[], now_ms()).unwrap();
    assert_eq!((report.removed, report.kept), (0, 4));

    let report = fx
        .engine
        .storage_cleanup(std::slice::from_ref(&held), now_ms() + LATER)
        .unwrap();
    assert_eq!((report.removed, report.kept, report.failed), (1, 3, 0));
    assert!(!clean.exists());
    assert!(dirty.exists() && ahead.exists() && held.exists());
    let reason = |dir: &PathBuf| {
        report
            .entries
            .iter()
            .find(|entry| entry.path.file_name() == dir.file_name())
            .map(|entry| (entry.outcome, entry.reason.clone()))
            .unwrap()
    };
    assert_eq!(reason(&clean).0, CleanupOutcome::Removed);
    assert_eq!(reason(&dirty).1, "It has uncommitted changes.");
    assert_eq!(reason(&ahead).1, "It has commits that are not pushed.");
    assert!(reason(&held).1.contains("is using it"));
    assert!(report.bytes_freed > 0);
    assert_eq!(fx.engine.last_cleanup().unwrap().unwrap(), report);

    // Once a remote holds its commits, the worktree may go; the branch stays.
    let remote = fx.data_dir.with_file_name("remote.git");
    git(
        &fx.project_dir,
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(
        &ahead,
        &[
            "push",
            "-q",
            remote.to_str().unwrap(),
            "HEAD:refs/heads/ahead",
        ],
    );
    git(
        &ahead,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&ahead, &["fetch", "-q", "origin"]);
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(!ahead.exists() && dirty.exists());
}

#[test]
fn ignored_files_keep_a_worktree_only_when_asked_and_live_chats_keep_theirs() {
    let fx = Fixture::new();
    std::fs::write(fx.project_dir.join(".gitignore"), ".env\n").unwrap();
    git(&fx.project_dir, &["add", ".gitignore"]);
    git(&fx.project_dir, &["commit", "-qm", "ignore"]);
    let env = archived(&fx, "Env");
    std::fs::write(env.join(".env"), "local").unwrap();
    let live = fx.thread("Live", Isolation::Worktree);

    let mut wanted = CleanupRules {
        worktree_on_delete: true,
        worktree_unchanged: true,
        worktree_after_days: Some(1),
        keep_when: KeepWhen::AnyLocalFiles,
        ..Default::default()
    };
    rules(&fx, wanted);
    let week = now_ms() + 7 * 86_400_000;
    let report = fx.engine.storage_cleanup(&[], week).unwrap();
    assert!(env.exists());
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.reason == "It has ignored files.")
    );
    assert!(
        !PathBuf::from(live.worktree_path.unwrap()).exists(),
        "inactive a week"
    );

    wanted.keep_when = KeepWhen::UncommittedChanges;
    rules(&fx, wanted);
    fx.engine.storage_cleanup(&[], week).unwrap();
    assert!(!env.exists(), "ignored files may go");
}

#[test]
fn old_captures_and_rotated_logs_go_and_current_ones_stay() {
    let fx = Fixture::new();
    let screenshots = fx.engine.data_dir().join("screenshots");
    std::fs::create_dir_all(&screenshots).unwrap();
    std::fs::write(screenshots.join("device-1.png"), "png").unwrap();
    std::fs::write(screenshots.join("browser-recording-1.mp4"), "mp4").unwrap();
    std::fs::write(fx.engine.data_dir().join("perihelion.log"), "now").unwrap();
    std::fs::write(fx.engine.data_dir().join("perihelion.log.1"), "old").unwrap();
    rules(
        &fx,
        CleanupRules {
            artifacts_after_days: Some(7),
            logs_after_days: Some(7),
            ..Default::default()
        },
    );
    assert_eq!(fx.engine.storage_cleanup(&[], now_ms()).unwrap().removed, 0);
    let report = fx
        .engine
        .storage_cleanup(&[], now_ms() + 8 * 86_400_000)
        .unwrap();
    assert_eq!(report.removed, 3);
    assert!(fx.engine.data_dir().join("perihelion.log").exists());
    assert!(!screenshots.join("device-1.png").exists());
    assert!(!screenshots.join("browser-recording-1.mp4").exists());
}

#[test]
fn a_cleanup_by_hand_deletes_only_the_old_files_it_showed() {
    let fx = Fixture::new();
    let data = fx.engine.data_dir().to_path_buf();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("perihelion.log.1"), "old").unwrap();
    rules(
        &fx,
        CleanupRules {
            logs_after_days: Some(7),
            ..Default::default()
        },
    );
    let later = now_ms() + 8 * 86_400_000;
    let (shown, _) = fx.engine.old_file_preview(&[], later).unwrap();
    assert_eq!(shown, [data.join("perihelion.log.1")]);
    // Expires while the question is open: it was never shown.
    std::fs::write(data.join("other.log.1"), "old").unwrap();
    let plan = fx
        .engine
        .plan_cleanup(CleanupScope::Rules, &[], later, &|_| Ok(None))
        .unwrap();
    let shown = shown.into_iter().collect();
    fx.engine
        .finish_cleanup(plan.report, &[], Some(&shown), later)
        .unwrap();
    assert!(!data.join("perihelion.log.1").exists());
    assert!(data.join("other.log.1").exists());
}

/// Rules that take any clean, pushed or merged worktree of an idle chat.
fn inactive(keep_when: KeepWhen) -> CleanupRules {
    CleanupRules {
        worktree_after_days: Some(0),
        keep_when,
        ..Default::default()
    }
}

fn sweep(fx: &Fixture) {
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
}

#[test]
fn edits_hidden_from_status_keep_their_worktree() {
    let fx = Fixture::new();
    let assumed = archived(&fx, "Assumed");
    git(
        &assumed,
        &["update-index", "--assume-unchanged", "AGENTS.md"],
    );
    std::fs::write(assumed.join("AGENTS.md"), "only here").unwrap();
    let skipped = archived(&fx, "Skipped");
    git(&skipped, &["update-index", "--skip-worktree", "AGENTS.md"]);
    std::fs::write(skipped.join("AGENTS.md"), "only here").unwrap();
    rules(&fx, inactive(KeepWhen::UncommittedChanges));
    sweep(&fx);
    assert!(assumed.exists(), "assume-unchanged");
    assert!(skipped.exists(), "skip-worktree");
}

#[test]
fn an_unfinished_rebase_keeps_its_worktree() {
    let fx = Fixture::new();
    std::fs::write(fx.project_dir.join("base.txt"), "base").unwrap();
    git(&fx.project_dir, &["add", "base.txt"]);
    git(&fx.project_dir, &["commit", "-qm", "base"]);
    let paused = archived(&fx, "Paused");
    std::fs::write(paused.join("base.txt"), "held by the autostash").unwrap();
    // Stops after the pick: `status` is clean, the edit is in the autostash.
    let _ = std::process::Command::new("git")
        .arg("-C")
        .arg(&paused)
        .args(["rebase", "--autostash", "--exec", "false", "HEAD~1"])
        .output()
        .unwrap();
    assert_eq!(git(&paused, &["status", "--porcelain"]).trim(), "");
    rules(&fx, inactive(KeepWhen::UncommittedChanges));
    sweep(&fx);
    assert!(paused.exists());
}

#[test]
fn settings_that_hide_untracked_files_hide_nothing_from_cleanup() {
    let fx = Fixture::new();
    std::fs::write(fx.project_dir.join(".gitignore"), ".env\n").unwrap();
    git(&fx.project_dir, &["add", ".gitignore"]);
    git(&fx.project_dir, &["commit", "-qm", "ignore"]);
    git(
        &fx.project_dir,
        &["config", "status.showUntrackedFiles", "no"],
    );
    let env = archived(&fx, "Env");
    std::fs::write(env.join(".env"), "local").unwrap();
    let new = archived(&fx, "New");
    std::fs::write(new.join("new.txt"), "not added").unwrap();
    rules(&fx, inactive(KeepWhen::AnyLocalFiles));
    sweep(&fx);
    assert!(env.exists(), "ignored file");
    assert!(new.exists(), "untracked file");
}

#[test]
fn a_worktree_that_holds_a_linked_repository_is_never_removed() {
    let fx = Fixture::new();
    std::fs::write(fx.project_dir.join(".gitignore"), "vendor/\n").unwrap();
    git(&fx.project_dir, &["add", ".gitignore"]);
    git(&fx.project_dir, &["commit", "-qm", "ignore"]);
    let outer = archived(&fx, "Outer");
    let inner = outer.join("vendor");
    std::fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    git(&inner, &["commit", "-qm", "only here", "--allow-empty"]);
    fx.engine.link_repo(&fx.project.id, &inner).unwrap();
    rules(&fx, inactive(KeepWhen::UncommittedChanges));
    sweep(&fx);
    assert!(inner.join(".git").exists());
}

#[test]
fn unchanged_worktrees_go_only_once_their_chat_is_settled_or_archived() {
    let fx = Fixture::new();
    let done = archived(&fx, "Done");
    let open = fx.thread("Open", Isolation::Worktree);
    let open = PathBuf::from(open.worktree_path.unwrap());
    rules(
        &fx,
        CleanupRules {
            worktree_unchanged: true,
            ..Default::default()
        },
    );
    sweep(&fx);
    assert!(!done.exists());
    assert!(open.exists(), "a chat that has not committed yet");
}

#[test]
fn captures_a_draft_or_queued_message_holds_are_kept() {
    let fx = Fixture::new();
    let thread = fx.thread("Draft", Isolation::ProjectRoot);
    let shots = fx.engine.data_dir().join("screenshots");
    std::fs::create_dir_all(&shots).unwrap();
    let (draft, queued, loose) = (
        shots.join("device-1.png"),
        shots.join("device-2.png"),
        shots.join("device-3.png"),
    );
    for shot in [&draft, &queued, &loose] {
        std::fs::write(shot, "png").unwrap();
    }
    rules(
        &fx,
        CleanupRules {
            artifacts_after_days: Some(7),
            ..Default::default()
        },
    );
    let mut settings = fx.engine.settings().unwrap();
    settings.recover_composer_drafts = true;
    fx.engine.save_settings(&settings).unwrap();
    fx.engine
        .store()
        .save_composer_draft(
            &thread.id,
            &perihelion_store::SavedComposerDraft {
                text: format!("look at @{}", draft.display()),
                ..Default::default()
            },
        )
        .unwrap();
    // The app names the files attached to unsent and queued messages.
    fx.engine
        .storage_cleanup(std::slice::from_ref(&queued), now_ms() + 8 * 86_400_000)
        .unwrap();
    assert!(draft.exists(), "an unsent draft holds it");
    assert!(queued.exists(), "an attachment holds it");
    assert!(!loose.exists());
}

#[test]
fn a_project_turns_cleanup_off_or_sets_its_own_rules() {
    let fx = Fixture::new();
    let clean = archived(&fx, "Clean");
    let own = |cleanup| {
        let defaults = ProjectDefaults {
            cleanup,
            ..Default::default()
        };
        let id = fx.project.id.clone();
        fx.engine.save_project_defaults(&id, &defaults).unwrap();
    };
    let unchanged = CleanupRules {
        worktree_unchanged: true,
        ..Default::default()
    };
    rules(&fx, unchanged);
    own(Some(ProjectCleanup::Off));
    let report = fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert_eq!(report.removed, 0);
    assert!(clean.exists());

    rules(&fx, CleanupRules::default());
    assert!(!fx.engine.cleanup_enabled());
    own(Some(ProjectCleanup::Custom(unchanged)));
    assert!(fx.engine.cleanup_enabled());
    let report = fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert_eq!(report.removed, 1);
    assert!(!clean.exists());
}

#[test]
fn a_repository_two_projects_share_takes_the_stricter_cleanup() {
    let fx = Fixture::new();
    let api = fx.data_dir.with_file_name("api");
    std::fs::create_dir_all(&api).unwrap();
    git(&api, &["init", "-q"]);
    git(
        &api,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "init",
            "--allow-empty",
        ],
    );
    let other = fx.engine.add_project(&api).unwrap();
    fx.engine.link_repo(&fx.project.id, &api).unwrap();
    rules(
        &fx,
        CleanupRules {
            worktree_unchanged: true,
            ..Default::default()
        },
    );
    let off = ProjectDefaults {
        cleanup: Some(ProjectCleanup::Off),
        ..Default::default()
    };
    fx.engine.save_project_defaults(&other.id, &off).unwrap();
    let clean = archived(&fx, "Clean");

    let report = fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert_eq!(report.removed, 0, "{:?}", report.entries);
    assert!(clean.exists());

    let inherited = ProjectDefaults::default();
    fx.engine
        .save_project_defaults(&other.id, &inherited)
        .unwrap();
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(!clean.exists());

    // Settings, which `fx.project` follows, are the stricter ones here.
    rules(&fx, CleanupRules::default());
    let custom = ProjectDefaults {
        cleanup: Some(ProjectCleanup::Custom(CleanupRules {
            worktree_unchanged: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    fx.engine
        .save_project_defaults(&fx.project.id, &custom)
        .unwrap();
    let clean = archived(&fx, "Clean too");
    let sweep = || {
        let report = fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
        report.removed
    };
    assert_eq!(sweep(), 0, "the linked project follows Settings");
    let own = |id| fx.engine.save_project_defaults(id, &custom).unwrap();
    own(&other.id);
    // So does a project in a folder of this one's repository.
    let sub = fx.project_dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let inside = fx.engine.add_project(&sub).unwrap();
    assert_eq!(sweep(), 0, "the project inside follows Settings");
    own(&inside.id);
    sweep();
    assert!(!clean.exists());
}

#[test]
fn no_project_of_a_repository_weakens_what_another_one_keeps() {
    let fx = Fixture::new();
    std::fs::write(fx.project_dir.join(".gitignore"), ".env\n").unwrap();
    git(&fx.project_dir, &["add", ".gitignore"]);
    git(&fx.project_dir, &["commit", "-qm", "ignore"]);
    let sub = fx.project_dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let inside = fx.engine.add_project(&sub).unwrap();
    let own = |id, cleanup| {
        let defaults = ProjectDefaults {
            cleanup: Some(cleanup),
            ..Default::default()
        };
        fx.engine.save_project_defaults(id, &defaults).unwrap();
    };
    let keep_all = CleanupRules {
        keep_when: KeepWhen::AnyLocalFiles,
        ..Default::default()
    };
    own(&fx.project.id, ProjectCleanup::Custom(keep_all));
    own(&inside.id, ProjectCleanup::Off);
    let env = archived(&fx, "Env");
    std::fs::write(env.join(".env"), "local").unwrap();

    let unused = || {
        let report = fx.engine.prune_unused_worktrees(&[], now_ms() + LATER);
        report.unwrap()
    };
    assert_eq!(unused().removed, 0);
    // The stricter one's folder is not on the branch that is checked out.
    own(&fx.project.id, ProjectCleanup::Off);
    own(&inside.id, ProjectCleanup::Custom(keep_all));
    std::fs::remove_dir_all(&sub).unwrap();
    assert_eq!(unused().removed, 0);
    assert!(env.join(".env").exists());
    own(&inside.id, ProjectCleanup::Off);
    // Nor is the one that is a worktree on a disk that isn't there.
    let disk = fx.project_dir.with_file_name("disk");
    let tree = disk.join("tree");
    let add = ["worktree", "add", "-q", "--detach", tree.to_str().unwrap()];
    git(&fx.project_dir, &add);
    let linked = fx.engine.add_project(&tree).unwrap();
    own(&linked.id, ProjectCleanup::Custom(keep_all));
    std::fs::rename(&disk, disk.with_file_name("away")).unwrap();
    assert_eq!(unused().removed, 0);
    assert!(env.join(".env").exists());
    own(&linked.id, ProjectCleanup::Off);
    assert_eq!(unused().removed, 1, "all keep what Settings keeps");
}

#[cfg(unix)]
#[test]
fn a_worktree_made_by_hand_where_perihelions_was_is_never_removed() {
    let fx = Fixture::new();
    let chosen = fx.data_dir.with_file_name("trees");
    std::fs::create_dir_all(&chosen).unwrap();
    let mut settings = fx.engine.settings().unwrap();
    settings.worktrees_dir = chosen.to_string_lossy().into_owned();
    fx.engine.save_settings(&settings).unwrap();
    rules(
        &fx,
        CleanupRules {
            worktree_settled_after_days: Some(0),
            ..Default::default()
        },
    );
    let by_hand = |args: &[&str]| git(&fx.project_dir, args);

    // Cleaned up: Perihelion forgets it, and can still make it again for the chat.
    let thread = fx.thread("Back", Isolation::Worktree);
    let path = PathBuf::from(thread.worktree_path.clone().unwrap());
    fx.engine.archive_thread(&thread.id, false).unwrap();
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(!path.exists());
    assert!(fx.engine.restorable_worktree(&thread.id));

    // Then the user makes their own there.
    by_hand(&["worktree", "add", "-q", "--detach", path.to_str().unwrap()]);
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(path.exists(), "a worktree the user made was removed");

    // A link at Perihelion's path, to a worktree of the user's.
    let linked = archived(&fx, "Link");
    let own = chosen.with_file_name("own");
    by_hand(&["worktree", "remove", linked.to_str().unwrap()]);
    by_hand(&["worktree", "add", "-q", "--detach", own.to_str().unwrap()]);
    std::os::unix::fs::symlink(&own, &linked).unwrap();
    fx.engine.storage_cleanup(&[], now_ms() + LATER).unwrap();
    assert!(own.exists(), "the worktree behind a link was removed");
}
