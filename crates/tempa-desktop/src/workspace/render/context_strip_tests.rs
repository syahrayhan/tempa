use super::*;
use crate::workspace::shortcuts::tests::window_with_chats;
use gpui_kit::{TestAppContext, test::TestWindowExt as _};
use std::process::Command;

fn branch(name: &str, is_current: bool) -> BranchInfo {
    BranchInfo {
        name: name.into(),
        is_current,
        is_remote: false,
        ahead: 0,
        behind: 0,
        upstream: None,
    }
}

#[test]
fn labels_need_room_to_come_back() {
    assert!(!compact(false, 300., 300.));
    assert!(compact(false, 301., 300.));
    assert!(compact(true, 290., 300.), "not yet 16 px to spare");
    assert!(!compact(true, 284., 300.));
}

#[test]
fn the_branch_control_reads_as_the_choice() {
    let new = |base: &str, from_origin| WorkspaceChoice::NewWorktree {
        base: Some(base.into()),
        from_origin,
    };
    assert_eq!(branch_label(&new("main", false), Some("work")), "From main");
    assert_eq!(branch_label(&new("main", true), None), "From main (remote)");
    assert_eq!(
        branch_label(&new("origin/main", true), None),
        "From origin/main"
    );
    assert_eq!(
        branch_label(&WorkspaceChoice::Current, Some("work")),
        "work"
    );
    assert_eq!(branch_label(&WorkspaceChoice::Current, None), "Select ref");
    assert_eq!(locked_label(&WorkspaceChoice::Current), "Local checkout");
    let existing = WorkspaceChoice::Existing {
        path: "/tmp/worktrees/search".into(),
        branch: None,
    };
    assert_eq!(locked_label(&existing), "search");
}

#[test]
fn a_search_finds_refs_and_offers_the_missing_one() {
    let branches = [
        branch("alpha", false),
        branch("main", false),
        branch("work", true),
    ];
    let names = |rows: Vec<Row>| -> Vec<String> {
        rows.into_iter()
            .map(|row| match row {
                Row::Ref(found) => found.name,
                Row::Create(name) => format!("+{name}"),
                _ => String::new(),
            })
            .collect()
    };
    assert_eq!(
        names(refs(&branches, Some("main"), "", true)),
        ["work", "main", "alpha"]
    );
    assert_eq!(
        names(refs(&branches, Some("main"), "Fix Login", true)),
        ["+Fix-Login"]
    );
    assert_eq!(names(refs(&branches, None, "MAIN", true)), ["main"]);
    assert!(refs(&branches, None, "nothing", false).is_empty());
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "user.name=Test"])
        .args(["-c", "user.email=test@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A window on a chat not started that waits for a worktree of a repository
/// with the branches `main` and `base`.
fn waiting_chat(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    gpui_kit::AnyWindowHandle,
    ThreadId,
    [tempfile::TempDir; 2],
) {
    let (view, frame, ids, dirs) = window_with_chats(cx, &["One"]);
    let root = dirs[1].path().to_path_buf();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&root, &["branch", "base"]);
    let id = cx
        .update_window(frame, |_, window, app| {
            view.update(app, |ws, cx| {
                assert_eq!(ws.projects[0].threads[0].id, ids[0]);
                let project = ws.projects[0].project.id.clone();
                let thread = ws
                    .engine
                    .create_unstarted_thread(&project, "New chat", Isolation::Worktree, false, None)
                    .unwrap();
                ws.reload_projects();
                ws.open_thread(&thread.id, window, cx);
                thread.id
            })
        })
        .unwrap();
    cx.run_until_parked();
    (view, frame, id, dirs)
}

fn worktrees(root: &Path) -> usize {
    git(root, &["worktree", "list"]).lines().count()
}

#[gpui_kit::test]
fn a_chat_not_started_chooses_its_workspace_and_makes_nothing(cx: &mut TestAppContext) {
    let (view, frame, _, dirs) = waiting_chat(cx);
    cx.update_window(frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.try_find("context-strip").is_some());
        assert!(window.try_find("strip-workspace").is_some());
        assert!(window.try_find("strip-branch").is_some());
        view.update(app, |ws, cx| {
            ws.toggle_strip_menu(StripMenu::Workspace, window, cx)
        });
        window.render_frame(app);
        window.render_frame(app);
        assert!(window.try_find("workspace-menu").is_some());
        window.click("strip-row-0", app);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(frame, |_, _, app| {
        let ws = view.read(app);
        assert_eq!(
            ws.open.as_ref().unwrap().workspace,
            WorkspaceChoice::Current
        );
        assert!(ws.strip.menu.is_none());
    })
    .unwrap();
    assert_eq!(worktrees(dirs[1].path()), 1);
}

#[gpui_kit::test]
fn a_started_chat_keeps_the_line_only_when_asked(cx: &mut TestAppContext) {
    let (view, frame, id, _dirs) = waiting_chat(cx);
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, cx| {
            let open = ws.open.as_mut().unwrap();
            open.items.push(tempa_core::Item {
                id: tempa_core::ItemId::generate(),
                thread_id: id.clone(),
                kind: tempa_core::ItemKind::UserMessage,
                text: "started".into(),
                status: tempa_core::ItemStatus::Completed,
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                run_status: None,
                detail: None,
                created_at: 1,
            });
            open.transcript.changed(0);
            cx.notify();
        });
        window.render_frame(app);
        assert!(window.try_find("context-strip").is_none());
        view.update(app, |ws, cx| {
            ws.settings.composer_context = true;
            cx.notify();
        });
        window.render_frame(app);
        assert!(window.try_find("context-strip").is_some());
    })
    .unwrap();
}

/// Sends from a waiting chat whose base branch is gone, so no agent can start.
fn send_without_a_base(stop: bool, cx: &mut TestAppContext) {
    let (view, frame, id, dirs) = waiting_chat(cx);
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, cx| {
            ws.agents.truncate(1);
            ws.agents[0].available = true;
            ws.agent_ix = 0;
            ws.blocked_named_scope = None;
            ws.composer_scopes = HashSet::from([ws.agents[0].provider_scope()]);
            let choice = WorkspaceChoice::NewWorktree {
                base: Some("base".into()),
                from_origin: false,
            };
            ws.engine.set_workspace_choice(&id, choice).unwrap();
            git(dirs[1].path(), &["branch", "-D", "base"]);
            ws.composer
                .update(cx, |state, cx| state.set_value("Fix it", window, cx));
            assert!(ws.send(window, cx));
            assert!(ws.making_open());
            if stop {
                ws.stop(cx);
            }
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(frame, |_, _, app| {
        let ws = view.read(app);
        assert!(!ws.making_open());
        assert_eq!(ws.composer.read(app).value().as_str(), "Fix it");
        let notice = ws
            .notice
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert_eq!(notice.contains("Stopped"), stop, "{notice}");
    })
    .unwrap();
    assert_eq!(worktrees(dirs[1].path()), 1);
    assert!(!git(dirs[1].path(), &["branch"]).contains("tempa/"));
}

#[gpui_kit::test]
fn a_worktree_that_cannot_be_made_keeps_the_message(cx: &mut TestAppContext) {
    send_without_a_base(false, cx);
}

#[gpui_kit::test]
fn stopping_while_the_worktree_is_made_keeps_the_message(cx: &mut TestAppContext) {
    send_without_a_base(true, cx);
}
