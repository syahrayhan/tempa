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
                ws.settings.recover_composer_drafts = true;
                ws.engine
                    .update_settings(|s| s.recover_composer_drafts = true)
                    .unwrap();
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
            open.items.push(perihelion_core::Item {
                id: perihelion_core::ItemId::generate(),
                thread_id: id.clone(),
                kind: perihelion_core::ItemKind::UserMessage,
                text: "started".into(),
                status: perihelion_core::ItemStatus::Completed,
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
            ws.engine.set_workspace_choice(&id, choice, &[]).unwrap();
            git(dirs[1].path(), &["branch", "-D", "base"]);
            ws.composer
                .update(cx, |state, cx| state.set_value("Fix it", window, cx));
            assert!(ws.send(window, cx));
            assert!(ws.making_open());
            // Quitting now warns, and the message is still on disk.
            assert_eq!(ws.composer.read(cx).value().as_str(), "");
            assert_eq!(saved_text(ws, &id), "Fix it");
            let warning = ws.unsent_warning("quit").unwrap_or_default();
            assert!(warning.contains("still being sent"), "{warning}");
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
        assert_eq!(ws.unsent_warning("quit"), None);
        assert_eq!(saved_text(ws, &id), "Fix it");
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
    assert!(!git(dirs[1].path(), &["branch"]).contains("perihelion/"));
}

#[gpui_kit::test]
fn a_worktree_that_cannot_be_made_keeps_the_message(cx: &mut TestAppContext) {
    send_without_a_base(false, cx);
}

#[gpui_kit::test]
fn stopping_while_the_worktree_is_made_keeps_the_message(cx: &mut TestAppContext) {
    send_without_a_base(true, cx);
}

fn saved_text(ws: &Workspace, id: &ThreadId) -> String {
    ws.engine
        .store()
        .saved_composer_draft(id)
        .unwrap()
        .map(|draft| draft.text)
        .unwrap_or_default()
}

/// A message that quotes another chat: `launch_turn` refuses it, so no test
/// here ever starts an agent.
fn misquoted() -> TurnMessage {
    TurnMessage::Composer(ComposerDraft {
        text: "Fix it".into(),
        reply: Some(reply::ReplyDraft {
            thread: ThreadId::generate(),
            source: perihelion_core::ReplyContext {
                source_id: perihelion_core::ItemId::generate(),
                source_created_at: 1,
                author: perihelion_core::Role::User,
                excerpt: "other".into(),
                truncated: false,
            },
        }),
        ..Default::default()
    })
}

/// Hands `misquoted` to the open chat with `send` and lets it finish.
fn send_misquoted(
    view: &Entity<Workspace>,
    frame: gpui_kit::AnyWindowHandle,
    stop: bool,
    cx: &mut TestAppContext,
) -> String {
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, cx| {
            let open = ws.open.as_ref().unwrap();
            let target = TurnTarget {
                thread_id: open.thread.id.clone(),
                workdir: open.workdir.clone(),
                model: None,
                options: Vec::new(),
            };
            ws.agents.truncate(1);
            ws.agents[0].available = true;
            ws.agents[0].enabled = true;
            ws.agents[0].needs_account = false;
            let choice = ws.agents[0].clone();
            if stop {
                ws.make_then_launch(target, choice, misquoted(), Vec::new(), window, cx);
                ws.stop(cx);
            } else {
                ws.launch_turn(target, choice, misquoted(), Vec::new(), window, cx);
            }
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|app| {
        let notice = view.read(app).notice.as_ref();
        notice.map(ToString::to_string).unwrap_or_default()
    })
}

#[gpui_kit::test]
fn the_worktree_of_a_message_that_did_not_go_is_used_again(cx: &mut TestAppContext) {
    let (view, frame, _, dirs) = waiting_chat(cx);
    for _ in 0..2 {
        let notice = send_misquoted(&view, frame, false, cx);
        assert!(notice.contains("different chat"), "{notice}");
        assert_eq!(worktrees(dirs[1].path()), 2);
    }
}

#[gpui_kit::test]
fn stop_after_the_worktree_is_made_still_holds_the_message(cx: &mut TestAppContext) {
    let (view, frame, id, _dirs) = waiting_chat(cx);
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, cx| {
            ws.choose_workspace(WorkspaceChoice::Current, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    let notice = send_misquoted(&view, frame, true, cx);
    assert!(notice.contains("Stopped"), "{notice}");
    cx.read(|app| assert_eq!(saved_text(view.read(app), &id), "Fix it"));
}

#[gpui_kit::test]
fn a_workspace_that_cannot_be_read_sends_nowhere(cx: &mut TestAppContext) {
    let (view, frame, id, dirs) = waiting_chat(cx);
    cx.read(|app| {
        let store = view.read(app).engine.store();
        store.set_setting(&format!("workspace:{id}"), "{").unwrap();
    });
    let notice = send_misquoted(&view, frame, false, cx);
    assert!(notice.contains("where the chat works"), "{notice}");
    assert_eq!(worktrees(dirs[1].path()), 1);
}

#[gpui_kit::test]
fn a_chat_with_a_session_or_the_user_s_worktree_says_so(cx: &mut TestAppContext) {
    let (view, frame, id, dirs) = waiting_chat(cx);
    let outside = tempfile::tempdir().unwrap();
    let mine = outside.path().join("mine");
    let path = mine.to_str().unwrap();
    git(
        dirs[1].path(),
        &["worktree", "add", "-q", "-b", "mine", path],
    );
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, cx| {
            let choice = WorkspaceChoice::Existing {
                path: path.to_owned(),
                branch: None,
            };
            ws.engine.set_workspace_choice(&id, choice, &[]).unwrap();
            let note = sidebar::local_only_note(&ws.engine, &id).unwrap();
            assert!(note.text.contains("did not make"), "{}", note.text);

            ws.engine
                .store()
                .upsert_session(&perihelion_core::ProviderSession {
                    id: perihelion_core::ProviderSessionId::generate(),
                    thread_id: id.clone(),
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
                    created_at: 1,
                })
                .unwrap();
            ws.open_thread(&id, window, cx);
            assert!(!ws.workspace_open_to_change(ws.open.as_ref().unwrap()));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn changing_the_workspace_tells_what_was_kept(cx: &mut TestAppContext) {
    let (view, frame, id, _dirs) = waiting_chat(cx);
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, cx| {
            let note = r#"{"base":null,"from_origin":false,"carry":false,"kept":["/left"]}"#;
            let store = ws.engine.store();
            store.set_setting(&format!("workspace:{id}"), note).unwrap();
            ws.choose_workspace(WorkspaceChoice::Current, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|app| {
        let notice = view.read(app).notice.as_ref();
        let notice = notice.map(ToString::to_string).unwrap_or_default();
        assert!(notice.starts_with("Kept /left"), "{notice}");
    });
}

#[gpui_kit::test]
fn the_previous_worktree_shortcut_takes_the_one_used_last(cx: &mut TestAppContext) {
    let (view, frame, id, dirs) = waiting_chat(cx);
    let outside = tempfile::tempdir().unwrap();
    let mine = outside.path().join("mine");
    let path = mine.to_str().unwrap().to_owned();
    git(
        dirs[1].path(),
        &["worktree", "add", "-q", "-b", "mine", &path],
    );
    cx.update(crate::workspace::init);
    cx.update_window(frame, |_, window, app| {
        view.update(app, |ws, _| {
            let other = ws.projects[0]
                .threads
                .iter()
                .find(|thread| thread.id != id)
                .unwrap()
                .id
                .clone();
            let choice = WorkspaceChoice::Existing {
                path: path.clone(),
                branch: Some("mine".into()),
            };
            ws.engine.set_workspace_choice(&other, choice, &[]).unwrap();
        });
        window.render_frame(app);
        window.dispatch_action(Box::new(PreviousWorktree), app);
    })
    .unwrap();
    cx.run_until_parked();
    let used = cx.read(|app| view.read(app).engine.store().get_thread(&id).unwrap());
    let used = used.unwrap().worktree_path.unwrap();
    assert!(used.ends_with("mine"), "{used}");
}

#[gpui_kit::test]
fn a_right_click_on_a_ref_copies_its_name(cx: &mut TestAppContext) {
    let (view, frame, _, _dirs) = waiting_chat(cx);
    cx.update_window(frame, |_, window, app| {
        window.render_frame(app);
        view.update(app, |ws, cx| {
            ws.toggle_strip_menu(StripMenu::Branch, window, cx)
        });
        window.render_frame(app);
        window.render_frame(app);
        window.right_click("strip-row-0", app);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(frame, |_, window, app| {
        window.render_frame(app);
        window.within("popup-menu").click(0usize, app);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("main".into())
    );
}
