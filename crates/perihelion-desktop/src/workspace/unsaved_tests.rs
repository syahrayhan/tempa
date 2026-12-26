//! Typed text outlives the view it was typed in.

use super::*;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::diff::{DiffLineRange, DiffSide};
use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

pub(super) struct Chats {
    pub data: tempfile::TempDir,
    pub repo: tempfile::TempDir,
    pub engine: Engine,
    pub a: ThreadId,
    pub b: ThreadId,
}

/// Two chats in one project folder, with `a.txt` changed since the last commit.
pub(super) fn two_chats() -> Chats {
    let data = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q", "-b", "feature"]);
    git(&["config", "user.name", "T"]);
    git(&["config", "user.email", "t@e"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.path().join("a.txt"), "one\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);
    std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(repo.path()).unwrap();
    let [a, b] = ["A", "B"].map(|name| {
        engine
            .create_thread(&project.id, name, Isolation::ProjectRoot)
            .unwrap()
            .id
    });
    cache_agents_for_test(&engine);
    Chats {
        data,
        repo,
        engine,
        a,
        b,
    }
}

pub(super) fn open_workspace(
    chats: &Chats,
    cx: &mut TestAppContext,
) -> (gpui_kit::AnyWindowHandle, Entity<Workspace>) {
    cx.update(gpui_kit::init);
    let mut view = None;
    let frame = cx.open_window(size(px(1400.), px(900.)), |window, app| {
        let entity = app
            .new(|cx| Workspace::new(chats.engine.clone(), chats.data.path().into(), window, cx));
        view = Some(entity.clone());
        Root::new(entity, window, app)
    });
    cx.run_until_parked();
    (frame.into(), view.unwrap())
}

/// Draws the toast and lets it slide in.
fn land_toast(window: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, app| window.render_frame(app))
        .unwrap();
    cx.executor().advance_clock(Duration::from_millis(500));
}

#[gpui_kit::test]
fn a_conflicted_edit_survives_a_new_review_and_a_chat_switch(cx: &mut TestAppContext) {
    let chats = two_chats();
    let (window, ws) = open_workspace(&chats, cx);
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.open_thread(&chats.a, window, cx);
            ws.open_review(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let review = ws.read_with(cx, |ws, _| ws.review.as_ref().unwrap().0.clone());
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        review.update(app, |review, cx| review.edit_file("a.txt", window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.input("typed ", app);
    })
    .unwrap();
    std::fs::write(chats.repo.path().join("a.txt"), "theirs\n").unwrap();
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.click("review-edit-save", app);
    })
    .unwrap();
    cx.run_until_parked();
    let kept = review.entity_id();
    drop(review);

    // Opening the review again, as the end of a turn does, then leaving the chat and back.
    for switch in [false, true] {
        cx.update_window(window, |_, window, app| {
            ws.update(app, |ws, cx| {
                if switch {
                    ws.open_thread(&chats.b, window, cx);
                    assert!(ws.review.is_none());
                    ws.open_thread(&chats.a, window, cx);
                }
                ws.open_review(window, cx);
                let review = &ws.review.as_ref().unwrap().0;
                assert_eq!(review.entity_id(), kept);
                assert!(review.read(cx).holds_state(cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn typed_and_added_comments_stay_with_their_chat_and_survive_a_restart(cx: &mut TestAppContext) {
    let chats = two_chats();
    let settings = AppSettings {
        recover_composer_drafts: true,
        ..chats.engine.settings().unwrap()
    };
    chats.engine.save_settings(&settings).unwrap();
    let (window, ws) = open_workspace(&chats, cx);
    let range = || DiffLineRange::new("a.txt", DiffSide::Modified, 1, 1);
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.open_thread(&chats.a, window, cx);
            ws.open_review(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            let review = ws.review.as_ref().unwrap().0.clone();
            for _ in 0..2 {
                review.update(cx, |review, cx| review.start_comment(range(), window, cx));
                ws.diff_box.update(cx, |comment_box, cx| {
                    comment_box
                        .input
                        .update(cx, |input, cx| input.set_value("Half typed", window, cx));
                    cx.notify();
                });
            }
            ws.diff_box
                .update(cx, |comment_box, cx| comment_box.submit(cx));
            review.update(cx, |review, cx| review.start_comment(range(), window, cx));
            ws.diff_box.update(cx, |comment_box, cx| {
                comment_box
                    .input
                    .update(cx, |input, cx| input.set_value("Still typing", window, cx));
            });
            ws.open_thread(&chats.b, window, cx);
            assert!(ws.diff_box.read(cx).anchor.is_none(), "nothing leaks to B");
            assert!(ws.review_comments.read(cx).is_empty());
            ws.open_thread(&chats.a, window, cx);
            let draft = ws.current_draft(cx);
            assert_eq!(draft.comments[0].text, "Half typed");
            assert_eq!(draft.boxes[0].text, "Still typing");
            ws.flush_composer_draft(cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let (window, ws) = open_workspace(&chats, cx);
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.open_thread(&chats.a, window, cx);
            let draft = ws.current_draft(cx);
            assert_eq!(draft.comments[0].text, "Half typed");
            assert_eq!(draft.boxes[0].text, "Still typing");
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_workflow_leaves_pending_comments_alone(cx: &mut TestAppContext) {
    let chats = two_chats();
    let (window, ws) = open_workspace(&chats, cx);
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.open_thread(&chats.a, window, cx);
            let comment = crate::review_comment::ReviewComment::on_file("a.txt", "x", 1, 1, "Why");
            ws.review_comments
                .update(cx, |list, _| list.extend(comment));
            ws.run_workflow_here("Do the thing".into(), window, cx);
            assert_eq!(ws.review_comments.read(cx).len(), 1);
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_setting_is_not_saved_over_settings_that_cannot_be_read(cx: &mut TestAppContext) {
    let chats = two_chats();
    let (_, ws) = open_workspace(&chats, cx);
    chats
        .engine
        .store()
        .set_setting("app_settings", "{broken")
        .unwrap();
    ws.update(cx, |ws, cx| {
        ws.edit_settings(|settings| settings.show_git_actions = true, cx);
    });
    let stored = chats.engine.store().get_setting("app_settings").unwrap();
    assert_eq!(stored.as_deref(), Some("{broken"));
}

#[gpui_kit::test]
fn files_are_not_rewritten_while_git_works_in_the_folder(cx: &mut TestAppContext) {
    let chats = two_chats();
    let branch = || {
        let repo = perihelion_git::Repo::discover(chats.repo.path()).unwrap();
        repo.current_branch().unwrap().unwrap()
    };
    perihelion_git::create_branch(chats.repo.path(), "other", None).unwrap();
    perihelion_git::checkout_branch(chats.repo.path(), "feature").unwrap();
    let project = chats.engine.projects().unwrap().remove(0);
    let tree = chats
        .engine
        .create_thread(&project.id, "Tree", Isolation::Worktree)
        .unwrap()
        .id;
    let (window, ws) = open_workspace(&chats, cx);
    let busy = ws.read_with(cx, |ws, _| ws.git_busy.clone());
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            let refused = |ws: &mut Workspace, what: &str| {
                let notice = ws.notice.take().unwrap_or_default();
                assert_eq!(notice, ANOTHER_GIT_STEP, "{what}");
            };
            for (thread, step) in [(&tree, "update"), (&chats.a, "rewind and checkout")] {
                ws.open_thread(thread, window, cx);
                let workdir = ws.open.as_ref().unwrap().workdir.clone();
                busy.update(cx, |busy, _| busy.insert(workdir));
                if step == "update" {
                    ws.update_from_base(window, cx);
                    refused(ws, step);
                } else {
                    ws.rewind_to(&ItemId::generate(), true, window, cx);
                    refused(ws, "rewind");
                    ws.checkout("other".into(), cx);
                    refused(ws, "checkout");
                }
                busy.update(cx, |busy, _| busy.clear());
            }
            // A free folder is taken for as long as the checkout runs.
            ws.checkout("other".into(), cx);
            assert!(busy.read(cx).contains(&ws.open.as_ref().unwrap().workdir));
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(branch(), "other");
    busy.read_with(cx, |busy, _| assert!(busy.is_empty()));
}

#[gpui_kit::test]
fn closing_the_window_asks_about_text_typed_in_the_pull_request_panel(cx: &mut TestAppContext) {
    let chats = two_chats();
    let (window, ws) = open_workspace(&chats, cx);
    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.open_thread(&chats.a, window, cx);
            ws.ensure_prs(window, cx);
            let view = ws.pr_view.as_ref().unwrap().0.clone();
            view.update(cx, |view, cx| view.type_title("Half a title", window, cx));
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!gpui_kit::VisualTestContext::from_window(window, cx).simulate_close());
}

#[gpui_kit::test]
fn closing_the_window_asks_while_something_would_be_lost(cx: &mut TestAppContext) {
    let chats = two_chats();
    let (window, ws) = open_workspace(&chats, cx);
    let may_close = |cx: &mut TestAppContext| {
        gpui_kit::VisualTestContext::from_window(window, cx).simulate_close()
    };
    assert!(may_close(cx));

    let busy = ws.read_with(cx, |ws, _| ws.git_busy.clone());
    busy.update(cx, |busy, _| busy.insert(chats.repo.path().into()));
    assert!(!may_close(cx));
    // A window opened again sees the step that is still running.
    let (_, again) = open_workspace(&chats, cx);
    again.read_with(cx, |again, _| {
        assert_eq!(again.git_busy.entity_id(), busy.entity_id());
    });
    busy.update(cx, |busy, _| busy.clear());

    cx.update_window(window, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.open_thread(&chats.a, window, cx);
            ws.open_review(window, cx);
            let review = ws.review.as_ref().unwrap().0.clone();
            let message = review.read(cx).commit_message.clone();
            message.update(cx, |input, cx| {
                input.set_value("Half a message", window, cx)
            });
            // The menu and the title bar close this way.
            ws.close_window(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, app| {
        assert!(window.has_active_dialog(app));
    })
    .unwrap();
}

#[gpui_kit::test]
fn recovered_edits_of_a_missing_file_can_be_copied_and_deleted(cx: &mut TestAppContext) {
    let chats = two_chats();
    let entry = chats
        .data
        .path()
        .join("recovery/00000000000000000001-1-0.txt");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::fs::write(&entry, "{\"root\":\"/gone\",\"path\":\".env\"}\nSECRET=1").unwrap();
    chats
        .engine
        .store()
        .set_setting("app_settings", "{broken")
        .unwrap();
    let (window, ws) = open_workspace(&chats, cx);
    ws.read_with(cx, |ws, _| {
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("Settings could not be loaded"), "{notice}");
        assert!(notice.contains("kept unsaved text for 1 file."), "{notice}");
    });
    let click = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    };
    land_toast(window, cx);
    click("notice-recovered", cx);
    click("recovered-copy-00000000000000000001-1-0.txt", cx);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("SECRET=1"));
    assert!(entry.exists());
    click("recovered-delete-00000000000000000001-1-0.txt", cx);
    assert!(entry.exists(), "the first click only asks");
    click("recovered-delete-00000000000000000001-1-0.txt", cx);
    assert!(!entry.exists());
}

#[gpui_kit::test]
fn a_double_click_on_delete_removes_one_recovered_text(cx: &mut TestAppContext) {
    let chats = two_chats();
    let dir = chats.data.path().join("recovery");
    std::fs::create_dir_all(&dir).unwrap();
    let [first, second] = [1, 2].map(|n| {
        let file = dir.join(format!("0000000000000000000{n}-1-0.txt"));
        std::fs::write(&file, "{\"root\":\"/gone\",\"path\":\"a\"}\ntext").unwrap();
        file
    });
    // Left by a run that died while writing.
    let part = dir.join("00000000000000000003-1-0.part");
    std::fs::write(&part, "{\"root\":\"/gone\",\"path\":\".env\"}\nSEC").unwrap();
    let (window, _) = open_workspace(&chats, cx);
    let click = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    };
    land_toast(window, cx);
    click("notice-recovered", cx);
    for _ in 0..2 {
        click("recovered-delete-00000000000000000001-1-0.txt", cx);
    }
    assert!(!first.exists() && second.exists() && part.exists());
    // The next row is where the first was: one click there only asks.
    click("recovered-delete-00000000000000000002-1-0.txt", cx);
    assert!(second.exists());
    for _ in 0..2 {
        click("recovered-delete-00000000000000000003-1-0.part", cx);
    }
    assert!(!part.exists() && second.exists());
}

#[gpui_kit::test]
fn a_half_written_copy_on_its_own_can_still_be_deleted(cx: &mut TestAppContext) {
    let chats = two_chats();
    let part = chats
        .data
        .path()
        .join("recovery/00000000000000000001-1-0.part");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "SECRET=").unwrap();
    let (window, ws) = open_workspace(&chats, cx);
    ws.read_with(cx, |ws, _| {
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("did not finish keeping"), "{notice}");
    });
    land_toast(window, cx);
    for id in [
        "notice-recovered",
        "recovered-delete-00000000000000000001-1-0.part",
        "recovered-delete-00000000000000000001-1-0.part",
    ] {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    }
    assert!(!part.exists());
}
