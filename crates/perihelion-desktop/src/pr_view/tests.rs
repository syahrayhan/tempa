//! Tests of the column: what a late answer may change, what keeps the view alive, and what is
//! drawn in each state. The worktree does not exist, so no load reaches `git` or a host CLI.

use std::sync::Arc;

use gpui_kit::component::diff::{DiffLineRange, DiffSide};

use gpui_kit::{
    TestAppContext, WindowHandle,
    base::Root,
    size,
    test::{TestEventExt as _, TestWindowExt as _},
};
use perihelion_git::{
    CheckStatus, DetailCheck, DraftComment, PrDiff, PrNote, PrThread, RepoId, Verdict,
};

use super::*;
use gpui_kit::component::WindowExt as _;
use perihelion_git::{LayerState, PrStack, StackLayer};

const NUMBER: u64 = 7;

pub(super) fn info(number: u64, head: &str) -> PullRequestInfo {
    PullRequestInfo {
        host: PrHost::GitHub,
        number,
        title: "Sync offline edits on reconnect".into(),
        url: format!("https://github.com/o/r/pull/{number}"),
        state: "OPEN".into(),
        is_draft: false,
        head_branch: "feat/offline-sync".into(),
        base_branch: "main".into(),
        head_sha: head.into(),
        ended_at: String::new(),
    }
}

fn detail(number: u64, head: &str) -> PrDetail {
    PrDetail {
        info: info(number, head),
        state: PrState::Open,
        repository: RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap(),
        is_private: true,
        body: "Queues edits while offline.".into(),
        author: "ana".into(),
        viewer: "ben".into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-02T00:00:00Z".into(),
        merged_at: None,
        closed_at: None,
        is_fork: false,
        additions: 12,
        deletions: 3,
        changed_files: 2,
        labels: Vec::new(),
        reviewers: Vec::new(),
        decision: None,
        mergeable: Mergeability::Mergeable,
        behind_base: false,
        workflows_waiting: 0,
        checks: vec![DetailCheck {
            name: "build".into(),
            status: CheckStatus::Success,
            link: String::new(),
        }],
        checks_truncated: false,
        commits: Vec::new(),
        commits_truncated: false,
        auto_merge: None,
        can_auto_merge: false,
        merge_methods: vec![MergeMethod::Squash],
        can_write: true,
    }
}

fn loaded(detail: Load<PrDetail>, branch: Option<PullRequestInfo>) -> Loaded {
    Loaded {
        host: PrHost::GitHub,
        branch,
        detail,
        pick: None,
        form_repo: None,
        guides: false,
        stack: Ok(None),
    }
}

/// A column 540 px wide, and the directory that holds its engine.
pub(super) fn open(
    cx: &mut TestAppContext,
) -> (Entity<PrView>, WindowHandle<Root>, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    cx.update(|app| {
        gpui_kit::init(app);
        crate::workspace::init(app);
    });
    let missing = data.path().join("no-worktree");
    let mut view = None;
    let window = cx.open_window(size(px(540.), px(800.)), |window, app| {
        let entity = app.new(|cx| PrView::new(engine, missing, PrLayout::Panel, window, cx));
        view = Some(entity.clone());
        Root::new(entity, window, app)
    });
    (view.unwrap(), window, data)
}

/// Delivers `loaded` as the answer of a load asked just now.
fn deliver(view: &Entity<PrView>, loaded: Loaded, cx: &mut App) {
    view.update(cx, |view, cx| {
        view.revision += 1;
        view.apply(view.revision, loaded, cx);
    });
}

fn update(
    window: WindowHandle<Root>,
    cx: &mut TestAppContext,
    run: impl FnOnce(&mut Window, &mut App),
) {
    cx.update_window(window.into(), |_, window, app| run(window, app))
        .unwrap();
}

#[gpui_kit::test]
fn a_late_answer_never_replaces_what_is_on_screen(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        view.update(app, |view, cx| {
            view.show(PrTarget::Number(2), cx);
            let current = view.revision;
            // The answer of an older load.
            view.apply(current - 1, loaded(Load::Ready(detail(2, "a")), None), cx);
            assert_eq!(view.shown_number(), None);
            // The answer about another pull request.
            view.apply(current, loaded(Load::Ready(detail(1, "a")), None), cx);
            assert_eq!(view.shown_number(), None);
            view.apply(current, loaded(Load::Ready(detail(2, "a")), None), cx);
            assert_eq!(view.shown_number(), Some(2));
        });
    });
}

#[gpui_kit::test]
fn each_state_draws_its_controls(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        window.render_frame(app);
        assert!(window.try_find("pr-refresh-bare").is_some());
        assert!(window.try_find("pr-more").is_none());

        deliver(
            &view,
            loaded(Load::Ready(detail(NUMBER, "a")), Some(info(NUMBER, "a"))),
            app,
        );
        window.render_frame(app);
        for id in [
            "pr-more",
            "pr-merge",
            "pr-approve",
            "pr-compose",
            "pr-close",
        ] {
            assert!(window.try_find(id).is_some(), "{id}");
        }
        assert!(window.try_find("pr-section-description").is_some());

        deliver(&view, loaded(Load::Missing, None), app);
        window.render_frame(app);
        assert!(window.try_find("pr-create").is_some());
        assert!(window.try_find("pr-open-page").is_some());

        deliver(&view, loaded(Load::Failed("boom".into()), None), app);
        window.render_frame(app);
        assert!(window.try_find("pr-retry").is_some());
        assert!(window.try_find("pr-create").is_none());
    });
}

/// Azure DevOps takes no comment or approval from here, so neither is offered.
#[gpui_kit::test]
fn a_host_that_takes_no_comments_offers_none(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        let mut azure = detail(NUMBER, "a");
        azure.repository =
            RepoId::from_pr_url("https://dev.azure.com/o/p/_git/r/pullrequest/1").unwrap();
        deliver(&view, loaded(Load::Ready(azure), None), app);
        window.render_frame(app);
        for id in ["pr-approve", "pr-compose", "pr-add-label"] {
            assert!(window.try_find(id).is_none(), "{id}");
        }
        assert!(window.try_find("pr-merge").is_some());
    });
}

#[gpui_kit::test]
fn a_stacked_pull_request_merges_as_a_stack_only(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let layer = |number, draft| StackLayer {
        number,
        title: format!("Layer {number}"),
        branch: format!("layer-{number}"),
        head: "a".repeat(40),
        state: LayerState::Open,
        draft,
    };
    let found = |draft| PrStack {
        number: 4,
        base: "main".into(),
        layers: vec![layer(NUMBER - 1, draft), layer(NUMBER, false)],
    };
    let answer = |stack| {
        let mut answer = loaded(Load::Ready(detail(NUMBER, "a")), Some(info(NUMBER, "a")));
        answer.stack = stack;
        answer
    };
    let ask = |window: &mut Window, app: &mut App| {
        view.update(app, |view, cx| {
            view.ask_stack(NUMBER, super::stack::Act::Merge, window, cx)
        });
        window.render_frame(app);
        window.has_active_dialog(app)
    };
    update(window, cx, |window, app| {
        deliver(&view, answer(Ok(Some(found(true)))), app);
        window.render_frame(app);
        assert!(window.try_find("pr-stack").is_some());
        assert!(window.try_find("pr-stack-merge").is_some());
        assert!(window.try_find("pr-merge").is_none());
        // A draft below: nothing to ask about.
        assert!(!ask(window, app));

        deliver(&view, answer(Ok(Some(found(false)))), app);
        window.render_frame(app);
        assert!(ask(window, app));
        // Asking sends nothing.
        assert!(!view.read(app).busy(app));
        window.close_dialog(app);

        // The stack could not be read again: what was found stays, and nothing merges.
        deliver(&view, answer(Err("boom".into())), app);
        window.render_frame(app);
        assert!(window.try_find("pr-stack").is_some());
        assert!(window.try_find("pr-merge").is_none());
        assert!(!ask(window, app));

        deliver(&view, answer(Ok(None)), app);
        window.render_frame(app);
        assert!(window.try_find("pr-stack").is_none());
        assert!(window.try_find("pr-merge").is_some());
    });
}

#[gpui_kit::test]
fn the_branchs_controls_stay_off_another_pull_request(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            view.set_ship(Some((false, "".into())), cx);
            view.set_auto_fix(Some(false), cx);
            view.reading.checks_open = true;
        });
        for (branch, ours) in [(NUMBER, true), (NUMBER + 1, false)] {
            deliver(
                &view,
                loaded(Load::Ready(detail(NUMBER, "a")), Some(info(branch, "a"))),
                app,
            );
            view.update(app, |view, _| view.reading.checks_open = true);
            window.render_frame(app);
            assert_eq!(window.try_find("pr-ship").is_some(), ours);
            assert_eq!(window.try_find("pr-autofix").is_some(), ours);
        }
    });
}

#[gpui_kit::test]
fn one_press_arms_the_merge_and_new_commits_keep_the_seen_head(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(
            &view,
            loaded(Load::Ready(detail(NUMBER, "1111111111")), None),
            app,
        );
        window.render_frame(app);
        window.click("pr-merge", app);
        window.render_frame(app);
        assert!(view.read(app).confirm.any());
        assert!(view.read(app).pending.is_none());

        // A press anywhere else disarms, so the next one only arms again.
        window.click("pr-section-checks", app);
        window.render_frame(app);
        assert!(!view.read(app).confirm.any());
        window.click("pr-merge", app);
        window.render_frame(app);
        assert!(view.read(app).confirm.any());
        assert!(view.read(app).pending.is_none());
        // So does Escape.
        window.press("escape", app);
        window.render_frame(app);
        assert!(!view.read(app).confirm.any());
        window.click("pr-merge", app);
        window.render_frame(app);
        // The second press on the armed button merges.
        window.click("pr-merge", app);
        assert!(view.read(app).pending.is_some());
        view.update(app, |view, cx| {
            view.pending = None;
            view.press(("pr-merge", Some(PrAction::Ready)), cx);
        });

        deliver(
            &view,
            loaded(Load::Ready(detail(NUMBER, "2222222222")), None),
            app,
        );
        window.render_frame(app);
        let head = view.read(app).seen_head.clone().unwrap().1;
        assert_eq!(head, "1111111111");
        window.click("pr-load-commits", app);
        assert_eq!(view.read(app).seen_head.clone().unwrap().1, "2222222222");
        assert!(!view.read(app).confirm.any());
    });
}

#[gpui_kit::test]
fn an_accepted_merge_is_not_called_merged_until_the_host_says_so(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            let merge = PrAction::Merge {
                method: MergeMethod::Squash,
                head: "a".into(),
            };
            view.finish(NUMBER, vec![merge], None, cx);
        });
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let (_, is_error, text) = view.read(app).status.clone().unwrap();
        assert!(
            !is_error && text.contains("has not merged this yet"),
            "{text}"
        );
    });
}

#[gpui_kit::test]
fn an_unknown_merge_state_is_read_again_a_few_times_only(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        let mut unknown = detail(NUMBER, "a");
        unknown.mergeable = Mergeability::Unknown;
        for _ in 0..MAX_RETRIES + 2 {
            deliver(&view, loaded(Load::Ready(unknown.clone()), None), app);
        }
        assert_eq!(view.read(app).unknown_reads, MAX_RETRIES);
    });
}

#[gpui_kit::test]
fn typed_text_keeps_the_view_and_stays_with_its_pull_request(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        assert!(!view.read(app).holds_state(app));
        view.update(app, |view, cx| {
            let first = view.composer(1, window, cx);
            first.update(cx, |state, cx| state.set_value("Looks good", window, cx));
            let second = view.composer(2, window, cx);
            assert!(second.read(cx).value().is_empty());
        });
        assert!(view.read(app).holds_state(app));
    });
}

#[gpui_kit::test]
fn a_checkout_waits_for_the_git_step_in_its_folder(cx: &mut TestAppContext) {
    let (view, _window, _data) = open(cx);
    let busy = cx.update(git_busy);
    let path = view.read_with(cx, |view, _| view.worktree.clone());
    busy.update(cx, |busy, _| busy.insert(path.clone()));
    view.update(cx, |view, cx| {
        view.checkout(detail(7, "a").repository, 7, cx)
    });
    view.read_with(cx, |view, _| {
        let refused = (Some(7), true, ANOTHER_GIT_STEP.into());
        assert_eq!(view.status, Some(refused));
        assert_eq!(view.checking_out, None);
    });
    busy.update(cx, |busy, _| {
        assert!(busy.contains(&path), "the other step keeps it");
        busy.clear();
    });
    view.update(cx, |view, cx| {
        view.checkout(detail(7, "a").repository, 7, cx)
    });
    busy.read_with(cx, |busy, _| assert!(busy.contains(&path)));
    cx.run_until_parked();
    busy.read_with(cx, |busy, _| assert!(busy.is_empty()));
}

/// Delivers the branch's own pull request `detail`.
fn deliver_own(view: &Entity<PrView>, detail: PrDetail, cx: &mut App) {
    let branch = info(detail.info.number, "a");
    deliver(view, loaded(Load::Ready(detail), Some(branch)), cx);
}

/// Everything the view asks of its owner from here on.
fn events(
    view: &Entity<PrView>,
    cx: &mut TestAppContext,
) -> Rc<std::cell::RefCell<Vec<PrViewEvent>>> {
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|app| {
        app.subscribe(view, move |_, event: &PrViewEvent, _| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });
    seen
}

fn timeout() -> perihelion_git::Error {
    std::io::Error::from(std::io::ErrorKind::TimedOut).into()
}

/// The host's answer that `action` failed.
fn fail(view: &mut PrView, action: PrAction, cx: &mut Context<PrView>) {
    view.finish(NUMBER, Vec::new(), Some((action, timeout())), cx);
}

fn editor_text(view: &PrView, number: u64, title: bool, cx: &App) -> Option<String> {
    let editor = view.editors.get(&(number, title))?;
    Some(editor.state.read(cx).value().to_string())
}

fn set_editor(view: &PrView, title: bool, text: &str, window: &mut Window, cx: &mut App) {
    let state = view.editors[&(NUMBER, title)].state.clone();
    let text = text.to_string();
    state.update(cx, |state, cx| state.set_value(text, window, cx));
}

/// Types into the focused `input` and answers what it holds then.
fn type_into(input: &Entity<TextareaState>, window: &mut Window, cx: &mut App) -> String {
    input.update(cx, |state, cx| state.focus(window, cx));
    window.render_frame(cx);
    window.input("x", cx);
    input.read(cx).value().to_string()
}

#[gpui_kit::test]
fn a_comment_is_locked_while_it_is_posted(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let input = view.update(app, |view, cx| {
            view.reading.composer_open = true;
            view.composer(NUMBER, window, cx)
        });
        window.render_frame(app);
        assert_eq!(type_into(&input, window, app), "x");
        view.update(app, |view, cx| {
            view.pending = Some((NUMBER, PrAction::Comment("x".into())));
            cx.notify();
        });
        window.render_frame(app);
        assert_eq!(type_into(&input, window, app), "x");
    });
}

#[gpui_kit::test]
fn a_new_pull_request_is_locked_while_it_is_created(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Missing, None), app);
        window.render_frame(app);
        let body = view.read(app).body_input.clone();
        assert_eq!(type_into(&body, window, app), "x");
        view.update(app, |view, cx| {
            view.creating = true;
            cx.notify();
        });
        window.render_frame(app);
        assert_eq!(type_into(&body, window, app), "x");
        let title = view.read(app).title_input.clone();
        title.update(app, |state, cx| state.focus(window, cx));
        window.render_frame(app);
        window.input("x", app);
        assert_eq!(title.read(app).value(), "");
    });
}

#[gpui_kit::test]
fn the_create_form_offers_generate_and_create_stops_it(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        let writer = crate::writer::Writer::new(&view.read(app).engine, &"chat".into());
        view.update(app, |view, cx| view.set_writer(writer, cx));
        deliver(&view, loaded(Load::Missing, None), app);
        window.render_frame(app);
        assert!(window.try_find("pr-write").is_some());
        let cancel: Arc<AtomicBool> = Arc::default();
        view.update(app, |view, cx| {
            view.generating = Some(cancel.clone());
            view.type_title("Add a line", window, cx);
        });
        window.render_frame(app);
        window.click("pr-create", app);
        assert!(cancel.load(Ordering::Relaxed));
    });
}

#[gpui_kit::test]
fn only_the_comment_that_was_sent_is_cleared(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            let input = view.composer(NUMBER, window, cx);
            input.update(cx, |state, cx| {
                state.set_value("Looks good, and more", window, cx)
            });
            let sent = PrAction::Comment("Looks good".into());
            view.finish(NUMBER, vec![sent], None, cx);
            assert!(view.composers.contains_key(&NUMBER));
            let sent = PrAction::Comment("Looks good, and more".into());
            view.finish(NUMBER, vec![sent], None, cx);
            assert!(!view.composers.contains_key(&NUMBER));
        });
    });
}

#[gpui_kit::test]
fn a_new_pull_request_clears_only_what_was_sent(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            view.type_title("Sent, then more", window, cx);
            view.body_input
                .update(cx, |state, cx| state.set_value("Body", window, cx));
            // A timeout keeps both and says the host may have it.
            view.creating = true;
            view.created(("Sent, then more", "Body"), Err(timeout()), window, cx);
            let (_, is_error, text) = view.status.clone().unwrap();
            assert!(is_error && text.contains("may have been created"), "{text}");
            assert!(!view.creating && view.loading);
            assert_eq!(view.body_input.read(cx).value(), "Body");

            let url = "https://github.com/o/r/pull/9".to_string();
            view.created(("Sent", "Body"), Ok(url), window, cx);
            assert_eq!(view.title_input.read(cx).value(), "Sent, then more");
            assert_eq!(view.body_input.read(cx).value(), "");
        });
    });
}

#[gpui_kit::test]
fn editors_of_other_fields_and_pull_requests_stay_open(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            view.edit(NUMBER, false, "Half a description".into(), window, cx);
            view.edit(NUMBER, true, "Half a title".into(), window, cx);
        });
        deliver(&view, loaded(Load::Ready(detail(8, "a")), None), app);
        view.update(app, |view, cx| {
            view.edit(8, true, "Another".into(), window, cx)
        });
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        window.render_frame(app);
        let view = view.read(app);
        let text = |number, title| editor_text(view, number, title, app);
        assert_eq!(text(NUMBER, false).as_deref(), Some("Half a description"));
        assert_eq!(text(NUMBER, true).as_deref(), Some("Half a title"));
        assert_eq!(text(8, true).as_deref(), Some("Another"));
    });
}

#[gpui_kit::test]
fn a_save_closes_only_the_editor_that_was_saved(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            view.edit(NUMBER, true, "New title".into(), window, cx);
            let open = |view: &PrView, cx: &App| editor_text(view, NUMBER, true, cx).is_some();
            view.finish(8, vec![PrAction::SetTitle("New title".into())], None, cx);
            assert!(open(view, cx), "another pull request");
            view.finish(
                NUMBER,
                vec![PrAction::SetBody("New title".into())],
                None,
                cx,
            );
            assert!(open(view, cx), "another field");
            set_editor(view, true, "New title, more", window, cx);
            view.finish(
                NUMBER,
                vec![PrAction::SetTitle("New title".into())],
                None,
                cx,
            );
            assert!(open(view, cx), "changed since it was sent");
            let sent = PrAction::SetTitle("New title, more".into());
            view.finish(NUMBER, vec![sent], None, cx);
            assert!(!open(view, cx));
        });
    });
}

#[gpui_kit::test]
fn a_press_aimed_at_the_merge_button_never_updates_the_branch(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let seen = events(&view, cx);
    let mut conflicting = detail(NUMBER, "a");
    conflicting.mergeable = Mergeability::Conflicting;
    update(window, cx, |window, app| {
        view.update(app, |view, cx| view.set_ship(Some((false, "".into())), cx));
        deliver_own(&view, detail(NUMBER, "a"), app);
        window.render_frame(app);
        window.click("pr-merge", app);
        assert!(view.read(app).confirm.any());
        deliver_own(&view, conflicting.clone(), app);
        window.render_frame(app);
        assert!(!view.read(app).confirm.any());
        // The second press of a merge, landing on the new button.
        window.click("pr-resolve-conflicts", app);
        window.render_frame(app);
        assert!(!view.read(app).confirm.any());
    });
    assert!(seen.borrow().is_empty());
    cx.executor().advance_clock(SETTLE_FOR);
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("pr-resolve-conflicts", app);
        window.render_frame(app);
        assert!(view.read(app).confirm.any());
    });
    assert!(seen.borrow().is_empty());
    update(window, cx, |window, app| {
        window.click("pr-resolve-conflicts", app);
    });
    assert!(matches!(seen.borrow()[..], [PrViewEvent::UpdateBranch]));
}

#[gpui_kit::test]
fn a_ready_button_takes_two_presses_and_none_right_after_a_change(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let mut draft = detail(NUMBER, "a");
    draft.state = PrState::Draft;
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        deliver(&view, loaded(Load::Ready(draft.clone()), None), app);
        window.render_frame(app);
        window.click("pr-ready", app);
        assert!(view.read(app).pending.is_none());
    });
    cx.executor().advance_clock(SETTLE_FOR);
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("pr-ready", app);
        window.render_frame(app);
        assert!(view.read(app).pending.is_none());
        window.click("pr-ready", app);
        assert!(view.read(app).pending.is_some());
    });
}

#[gpui_kit::test]
fn a_press_aimed_at_close_never_reopens(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let mut closed = detail(NUMBER, "a");
    closed.state = PrState::Closed;
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            let input = view.composer(NUMBER, window, cx);
            input.update(cx, |state, cx| state.set_value("Bye", window, cx));
            view.reading.composer_open = true;
            cx.notify();
        });
        window.render_frame(app);
        window.click("pr-comment-close", app);
        assert!(view.read(app).confirm.any());
        // Someone else closed it before the second press.
        deliver(&view, loaded(Load::Ready(closed.clone()), None), app);
        window.render_frame(app);
        window.click("pr-comment-reopen", app);
        assert!(view.read(app).pending.is_none());
        assert!(!view.read(app).confirm.any());
    });
    cx.executor().advance_clock(SETTLE_FOR);
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("pr-comment-reopen", app);
        assert!(view.read(app).pending.is_none());
        view.update(app, |view, cx| {
            view.confirm.disarm();
            view.reading.composer_open = false;
            view.reading.menu_open = true;
            cx.notify();
        });
        window.render_frame(app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("pr-menu-reopen", app);
        window.render_frame(app);
        assert!(view.read(app).pending.is_none());
        window.click("pr-menu-reopen", app);
        assert!(matches!(
            view.read(app).pending,
            Some((NUMBER, PrAction::Reopen))
        ));
    });
}

/// Presses `aimed`, refreshes to `now`, then presses `hit`, which took its place.
fn press_through_a_refresh(
    cx: &mut TestAppContext,
    was: PrDetail,
    aimed: &'static str,
    now: PrDetail,
    hit: &'static str,
) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(was), None), app);
        view.update(app, |view, cx| {
            view.reading.menu_open = true;
            cx.notify();
        });
        window.render_frame(app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click(aimed, app);
        assert!(view.read(app).confirm.any());
        deliver(&view, loaded(Load::Ready(now), None), app);
        window.render_frame(app);
        window.click(hit, app);
        assert!(view.read(app).pending.is_none());
    });
    // Once the refresh has settled the row works, with two presses of its own.
    cx.executor().advance_clock(SETTLE_FOR);
    cx.run_until_parked();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| view.disarm(cx));
        window.render_frame(app);
        window.click(hit, app);
        assert!(view.read(app).pending.is_none());
        window.render_frame(app);
        window.click(hit, app);
        assert!(view.read(app).pending.is_some());
    });
}

#[gpui_kit::test]
fn a_press_aimed_at_auto_merge_never_changes_the_draft_state(cx: &mut TestAppContext) {
    let mut draft = detail(NUMBER, "a");
    draft.state = PrState::Draft;
    draft.can_auto_merge = true;
    let ready = detail(NUMBER, "a");
    press_through_a_refresh(cx, draft, "pr-menu-auto-on", ready, "pr-menu-draft");
}

#[gpui_kit::test]
fn a_press_aimed_at_auto_merge_never_disables_it(cx: &mut TestAppContext) {
    let mut draft = detail(NUMBER, "a");
    draft.state = PrState::Draft;
    draft.can_auto_merge = true;
    let mut armed = draft.clone();
    armed.auto_merge = Some(MergeMethod::Squash);
    press_through_a_refresh(cx, draft, "pr-menu-auto-on", armed, "pr-menu-auto-off");
}

#[gpui_kit::test]
fn a_press_aimed_at_a_resolved_conversation_never_resolves_the_next(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let thread = |id: &str, resolved| PrThread {
        id: id.into(),
        path: "src/a.rs".into(),
        line: Some(3),
        old_side: false,
        resolved,
        outdated: false,
        notes: vec![PrNote {
            id: format!("note-{id}"),
            author: "ana".into(),
            is_bot: false,
            trusted: true,
            body: "Rename this".into(),
            url: String::new(),
            at: "2026-01-02T00:00:00Z".into(),
        }],
    };
    let activity = |first| {
        Load::Ready(PrActivity {
            threads: vec![thread("A", first), thread("B", false)],
            ..Default::default()
        })
    };
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        // Someone else resolves the first one: its card folds and the second moves up.
        for first in [false, true] {
            view.update(app, |view, cx| view.show_activity(activity(first), cx));
        }
        window.render_frame(app);
        window.click("pr-resolve-B", app);
        assert!(view.read(app).pending.is_none());
    });
    // The read of its own that this view started fails: show the conversations again.
    cx.run_until_parked();
    update(window, cx, |_, app| {
        view.update(app, |view, cx| view.show_activity(activity(true), cx));
    });
    cx.executor().advance_clock(SETTLE_FOR);
    cx.run_until_parked();
    update(window, cx, |window, app| {
        // Reading the same again moves nothing.
        view.update(app, |view, cx| view.show_activity(activity(true), cx));
        window.render_frame(app);
        window.click("pr-resolve-B", app);
        assert!(matches!(
            &view.read(app).pending,
            Some((NUMBER, PrAction::ResolveThread { id, resolved: true })) if id == "B"
        ));
    });
}

#[gpui_kit::test]
fn draft_and_ready_never_trade_places_under_a_press(cx: &mut TestAppContext) {
    let mut open = detail(NUMBER, "a");
    open.mergeable = Mergeability::Conflicting;
    let mut draft = open.clone();
    draft.state = PrState::Draft;
    press_through_a_refresh(cx, open, "pr-menu-draft", draft, "pr-menu-ready");
}

#[gpui_kit::test]
fn updating_a_branch_that_is_behind_takes_two_presses(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let seen = events(&view, cx);
    let mut behind = detail(NUMBER, "a");
    behind.behind_base = true;
    update(window, cx, |window, app| {
        view.update(app, |view, cx| view.set_ship(Some((false, "".into())), cx));
        deliver_own(&view, behind.clone(), app);
        window.render_frame(app);
        window.click("pr-behind-button", app);
        window.render_frame(app);
        window.click("pr-update", app);
        window.render_frame(app);
    });
    assert!(seen.borrow().is_empty());
    update(window, cx, |window, app| {
        window.click("pr-update", app);
    });
    assert!(matches!(seen.borrow()[..], [PrViewEvent::UpdateBranch]));
}

#[gpui_kit::test]
fn fix_findings_says_when_comments_are_not_in_it(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let seen = events(&view, cx);
    for (activity, why) in [
        (Load::Loading, "were still loading"),
        (Load::Failed("boom".into()), "could not be read"),
    ] {
        seen.borrow_mut().clear();
        update(window, cx, |window, app| {
            deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
            view.update(app, |view, cx| {
                view.activity = activity;
                view.reading.menu_open = true;
                cx.notify();
            });
            window.render_frame(app);
            window.click("pr-menu-fix", app);
        });
        assert!(
            matches!(&seen.borrow()[..], [PrViewEvent::AddToChat(text)] if text.contains(why)),
            "{why}: {:?}",
            seen.borrow()
        );
    }
}

#[gpui_kit::test]
fn an_answer_about_another_pull_request_stops_the_spinner(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        view.update(app, |view, cx| {
            view.show(PrTarget::Number(2), cx);
            view.apply(view.revision, loaded(Load::Ready(detail(1, "a")), None), cx);
            assert!(!view.loading);
            assert_eq!(view.shown_number(), None);
        });
    });
}

#[gpui_kit::test]
fn a_load_never_undoes_a_merge_method_picked_meanwhile(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let mut both = detail(NUMBER, "a");
    both.merge_methods = vec![MergeMethod::Squash, MergeMethod::Merge];
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(both.clone()), None), app);
        view.update(app, |view, cx| {
            view.load(cx);
            view.pick_method(MergeMethod::Merge, cx);
            // The load read the preference before the pick.
            let mut late = loaded(Load::Ready(both.clone()), None);
            late.pick = Some(MergeMethod::Squash);
            view.apply(view.revision, late, cx);
            assert_eq!(view.merge_method(&both), Some(MergeMethod::Merge));
        });
    });
}

#[gpui_kit::test]
fn a_timed_out_write_may_have_happened_and_keeps_the_text(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            let input = view.composer(NUMBER, window, cx);
            input.update(cx, |state, cx| state.set_value("Looks good", window, cx));
            for (action, what) in [
                (
                    PrAction::Comment("Looks good".into()),
                    "may have been posted",
                ),
                (
                    PrAction::Approve { head: "a".into() },
                    "may have been submitted",
                ),
                (
                    PrAction::Merge {
                        method: MergeMethod::Squash,
                        head: "a".into(),
                    },
                    "may have been merged",
                ),
            ] {
                view.loading = false;
                fail(view, action, cx);
                let (_, is_error, text) = view.status.clone().unwrap();
                assert!(is_error && text.contains(what), "{text}");
                // Read again, and nothing sent by itself.
                assert!(view.loading && view.pending.is_none());
                assert_eq!(input.read(cx).value(), "Looks good");
            }
        });
    });
}

#[test]
fn a_refusal_reads_as_the_sentence_it_is() {
    let error = perihelion_git::Error::InvalidInput("The branch moved.".into());
    assert_eq!(error_text(error), "The branch moved.");
    assert_eq!(age("not a time"), "");
    assert_eq!(age("2020-01-01T00:00:00Z").chars().last(), Some('o'));
}

const PATCH: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                     @@ -1 +1 @@\n-a\n+b\n";

fn line_comment(line: u32) -> DraftComment {
    DraftComment {
        id: 0,
        path: "src/a.rs".into(),
        old_path: None,
        line,
        old_side: false,
        start_line: None,
        start_old_side: false,
        other_line: None,
        body: "Rename this.".into(),
        ..DraftComment::default()
    }
}

fn shared_of(view: &Entity<PrView>, cx: &App) -> Entity<drafts::Shared> {
    view.read(cx).shared[&NUMBER].0.clone()
}

/// Waiting line comments turn Approve into Finish review, keep the commit each was written on,
/// and are there again after another pull request was looked at.
#[gpui_kit::test]
fn line_comments_wait_for_their_review(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        shared_of(&view, app).update(app, |shared, cx| {
            shared.add_comment(line_comment(1), "a", cx).unwrap();
        });
        window.render_frame(app);
        assert!(window.try_find("pr-finish-review").is_some());
        assert!(window.try_find("pr-approve").is_none());
        // Not on disk yet.
        assert!(view.read(app).has_unsaved_text(app));

        let other = detail(NUMBER + 1, "c");
        deliver(&view, loaded(Load::Ready(other), None), app);
        window.render_frame(app);
        assert!(window.try_find("pr-finish-review").is_none());
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        assert_eq!(shared_of(&view, app).read(app).drafts.comments.len(), 1);
        assert_eq!(shared_of(&view, app).read(app).drafts.comments[0].head, "a");
    });
}

#[gpui_kit::test]
fn the_code_and_timeline_tabs_draw(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, _| view.reading.tab = DetailTab::Timeline);
        window.render_frame(app);
        assert!(window.try_find("pr-timeline-order").is_some());
        view.update(app, |view, cx| {
            view.reading.tab = DetailTab::Code;
            view.ensure_diff(cx);
        });
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        // There is no worktree to read it from, which is said and can be tried again.
        window.render_frame(app);
        assert!(window.try_find("pr-diff-retry").is_some());
        view.update(app, |view, cx| {
            view.code.load = Load::Ready(Arc::new(PrDiff {
                patch: PATCH.into(),
                head: "a".into(),
                partial: false,
                omitted: Vec::new(),
            }));
            let prepared = code::prepare(PATCH, false, false, &HashSet::new());
            view.install_diff(prepared, cx);
        });
        // A comment on a line the diff does not have is listed apart.
        shared_of(&view, app).update(app, |shared, cx| {
            shared.add_comment(line_comment(40), "a", cx).unwrap();
        });
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        assert!(window.try_find("pr-diff-fold").is_some());
        assert!(window.try_find("pr-off-diff").is_some());
    });
}

#[gpui_kit::test]
fn nothing_is_sent_while_something_else_is(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let (engine, dir) = (
            view.read(app).engine.clone(),
            view.read(app).worktree.clone(),
        );
        // A second view of the same pull request holds the same drafts.
        let second = app.new(|cx| PrView::new(engine, dir, PrLayout::Panel, window, cx));
        deliver(&second, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let shared = shared_of(&view, app);
        assert_eq!(shared, shared_of(&second, app));
        shared.update(app, |shared, _| {
            shared.drafts.summary = "Fine.".into();
            shared.drafts.comment = "Looks good".into();
            shared.drafts.replies.insert("T1".into(), "Yes".into());
            shared.sending = Some(drafts::Sending::Review);
        });
        second.update(app, |view, cx| {
            view.composer(NUMBER, window, cx);
            view.press_submit(NUMBER, cx);
            view.submit_reply(NUMBER, "T1".into(), cx);
            view.post(NUMBER, None, cx);
            assert!(view.pending.is_none() && view.status.is_none());
        });
        assert_eq!(shared.read(app).sending, Some(drafts::Sending::Review));
    });
}

#[gpui_kit::test]
fn a_late_diff_never_shows_on_another_pull_request(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            view.reading.tab = DetailTab::Code;
            view.ensure_diff(cx);
        });
        let other = detail(NUMBER + 1, "c");
        deliver(&view, loaded(Load::Ready(other), None), app);
    });
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(matches!(view.code.load, Load::Loading));
    });
}

/// The box of the composer, which is opened for it, with `text` typed in it.
fn composer_input(
    view: &Entity<PrView>,
    review: bool,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TextareaState> {
    view.update(cx, |view, cx| {
        view.reading.composer_open = true;
        view.reading.review_mode = review;
        cx.notify();
    });
    window.render_frame(cx);
    let field = if review {
        drafts::Field::Summary
    } else {
        drafts::Field::Comment
    };
    let input = shared_of(view, cx).read(cx).existing(&field).unwrap();
    input.update(cx, |state, cx| {
        state.set_value(text.to_string(), window, cx)
    });
    input
}

/// Presses Cmd/Ctrl+Enter in `input`, held down or not, and lets everything that follows from
/// it happen. The box takes the focus in the same step: the popover takes it back otherwise.
fn submit_key(
    window: WindowHandle<Root>,
    cx: &mut TestAppContext,
    input: &Entity<TextareaState>,
    is_held: bool,
) {
    update(window, cx, |window, app| {
        input.update(app, |state, cx| state.focus(window, cx));
        window.render_frame(app);
        window.key_down("secondary-enter", is_held, app);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_held_submit_key_neither_approves_nor_posts(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let mut input = None;
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        shared_of(&view, app).update(app, |shared, _| shared.verdict = Verdict::Approve);
        input = Some(composer_input(&view, true, "", window, app));
    });
    let summary = input.take().unwrap();
    submit_key(window, cx, &summary, false);
    view.read_with(cx, |view, _| assert!(view.confirm.any()));
    submit_key(window, cx, &summary, true);
    view.read_with(cx, |view, _| {
        // Still waiting for the second press, and nothing was asked of the host.
        assert!(view.confirm.any());
        assert!(view.status.is_none());
    });
    // A comment is not sent by a repeat either.
    update(window, cx, |window, app| {
        input = Some(composer_input(&view, false, "Looks good", window, app));
    });
    let comment = input.take().unwrap();
    submit_key(window, cx, &comment, true);
    view.read_with(cx, |view, _| assert!(view.status.is_none()));
    submit_key(window, cx, &comment, false);
    // There is no worktree to run it in, which the failure says.
    view.read_with(cx, |view, _| assert!(view.status.is_some()));
}

/// A Code tab showing `PATCH` at head "a", of one commit or of the whole change.
fn show_diff(view: &mut PrView, commit: bool, cx: &mut Context<PrView>) {
    view.reading.tab = DetailTab::Code;
    view.code.commit = commit.then(|| "a".to_string());
    view.code.asked = Some(code::wanted(NUMBER, "a", commit));
    view.code.load = Load::Ready(Arc::new(PrDiff {
        patch: PATCH.into(),
        head: "a".into(),
        partial: false,
        omitted: Vec::new(),
    }));
    let prepared = code::prepare(PATCH, false, false, &HashSet::new());
    view.install_diff(prepared, cx);
}

#[gpui_kit::test]
fn a_box_opened_on_one_commit_never_goes_into_the_review(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            show_diff(view, true, cx);
            // A removed line, which "All commits" numbers against another base.
            let range = DiffLineRange::new("src/a.rs", DiffSide::Original, 1, 1);
            view.open_line_box(range, window, cx);
            let input = view.line_boxes[&NUMBER].input.clone();
            input.update(cx, |state, cx| state.set_value("Why?", window, cx));
            // The reader picks "All commits", and then presses "Add to review".
            view.show_commit(None, cx);
            view.add_to_review(NUMBER, cx);
            // The whole change arrives.
            show_diff(view, false, cx);
            assert_eq!(input.read(cx).value(), "Why?");
        });
        window.render_frame(app);
        assert!(shared_of(&view, app).read(app).drafts.comments.is_empty());
        assert!(view.read(app).line_boxes.contains_key(&NUMBER));
        assert!(window.try_find("pr-line-review").is_none());
        assert!(window.try_find("pr-line-agent").is_some());
    });
}

#[gpui_kit::test]
fn a_viewed_file_reads_as_changed_once_its_diff_moves(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            show_diff(view, false, cx);
            view.toggle_viewed("src/a.rs", cx);
            assert!(!view.changed_since_viewed(NUMBER, "src/a.rs", cx));
            // A push rewrites the file.
            let pushed = PATCH.replace("+b", "+c");
            let prepared = code::prepare(&pushed, false, false, &HashSet::new());
            view.install_diff(prepared, cx);
            assert!(view.changed_since_viewed(NUMBER, "src/a.rs", cx));
        });
    });
}

/// After new commits, what still has its line moves to the new head; the rest stays behind, and
/// an approval goes with the head on screen.
#[gpui_kit::test]
fn line_comments_follow_their_lines_to_a_new_head(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let hunks = perihelion_git::parse_patch(PATCH).remove(0).hunks;
        let on_the_new_line = DraftComment {
            path: "src/a.rs".into(),
            body: "Why b?".into(),
            ..perihelion_git::line_draft(&hunks, (false, 1), (false, 1)).unwrap()
        };
        shared_of(&view, app).update(app, |shared, cx| {
            shared.add_comment(on_the_new_line, "a", cx).unwrap();
            shared.add_comment(line_comment(40), "a", cx).unwrap();
        });
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "b")), None), app);
        window.render_frame(app);
        window.click("pr-load-commits", app);
    });
    // There is no worktree to read the new diff from, so nothing moves yet.
    cx.executor().advance_clock(SETTLE_FOR);
    cx.run_until_parked();
    update(window, cx, |window, app| {
        let shared = shared_of(&view, app);
        assert_eq!(
            shared.read(app).check,
            Some(("b".into(), drafts::Check::Failed))
        );
        shared.update(app, |shared, cx| {
            let looked_for = shared.drafts.comments.clone();
            let moved = perihelion_git::moved_drafts(PATCH, &looked_for, "b");
            let revision = shared.start_check("b".into(), cx);
            shared.checked("b".into(), revision, &looked_for, Ok(moved), cx);
        });
        let heads: Vec<String> = shared
            .read(app)
            .drafts
            .comments
            .iter()
            .map(|c| c.head.clone())
            .collect();
        assert_eq!(heads, ["b", "a"]);
        view.update(app, |view, cx| {
            view.reading.composer_open = true;
            view.reading.review_mode = true;
            cx.notify();
        });
        window.render_frame(app);
        // One that followed its line is pointed out before it is sent.
        assert!(window.try_find("pr-moved").is_none());
        shared.update(app, |shared, cx| {
            shared.drafts.comments[0].moved_from = Some(7);
            cx.notify();
        });
        window.render_frame(app);
        assert!(window.try_find("pr-moved").is_some());
        assert!(window.try_find(("pr-stale-copy", 2usize)).is_some());
        assert!(window.try_find(("pr-stale-discard", 2usize)).is_some());
        assert!(window.try_find(("pr-stale-discard", 1usize)).is_none());
        window.click(("pr-stale-discard", 2usize), app);
        assert_eq!(shared.read(app).drafts.comments.len(), 1);

        // Comments that stay behind are no review by themselves.
        shared.update(app, |shared, cx| {
            shared.drafts.comments[0].head = "a".into();
            cx.notify();
        });
        view.update(app, |view, cx| {
            view.press_submit(NUMBER, cx);
            assert_eq!(view.sending(NUMBER, cx), None);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |view, _| assert!(view.status.is_none()));
}

/// A review that was on its way when the app quit is not sent again until the reader says so.
#[gpui_kit::test]
fn a_review_cut_off_by_a_quit_waits_for_a_decision(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let repository = detail(NUMBER, "a").repository;
    let key = PrDrafts::key(&repository, NUMBER);
    let engine = view.read_with(cx, |view, _| view.engine.clone());
    let left = PrDrafts {
        in_flight: true,
        summary: "Fine.".into(),
        comments: vec![DraftComment {
            id: 1,
            head: "a".into(),
            ..line_comment(1)
        }],
        ..PrDrafts::default()
    };
    engine.save_pr_drafts(&key, &left).unwrap();
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            view.press_submit(NUMBER, cx);
            assert_eq!(view.sending(NUMBER, cx), None);
        });
        window.render_frame(app);
        window.click("pr-sent-false", app);
        let shared = shared_of(&view, app);
        assert!(!shared.read(app).drafts.in_flight);
        assert_eq!(shared.read(app).drafts.comments.len(), 1);

        // GitLab's parts are saved as gone one by one.
        shared.update(app, |shared, cx| {
            shared.sending = Some(drafts::Sending::Review);
            shared.mark_in_flight(cx);
            shared.posted(perihelion_git::Posted::Comment(1), "Fine.", cx);
        });
    });
    cx.run_until_parked();
    let saved = engine.pr_drafts(&key).unwrap();
    assert!(saved.in_flight && saved.comments.is_empty(), "{saved:?}");
    update(window, cx, |window, app| {
        let shared = shared_of(&view, app);
        // No sure answer keeps the question, a refusal does not.
        for unsure in [false, true] {
            let result = perihelion_git::ReviewResult {
                error: Some(perihelion_git::ReviewError {
                    message: "HTTP 502".into(),
                    unsure,
                }),
                ..Default::default()
            };
            shared.update(app, |shared, cx| shared.finish_review(&result, "Fine.", cx));
            assert_eq!(shared.read(app).interrupted(), unsure);
        }
        window.render_frame(app);
        window.click("pr-sent-true", app);
        // Dropping it asks first.
        assert!(shared.read(app).has_text());
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("ok", app);
    });
    cx.run_until_parked();
    assert_eq!(engine.pr_drafts(&key).unwrap(), PrDrafts::default());
}

/// "Hide test files" pressed while the diff is read holds once it arrives.
#[gpui_kit::test]
fn a_toggle_pressed_while_the_diff_loads_is_kept(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let patch = format!(
        "{PATCH}diff --git a/tests/a.rs b/tests/a.rs\n--- a/tests/a.rs\n+++ b/tests/a.rs\n\
         @@ -1 +1 @@\n-a\n+b\n"
    );
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let prepared = code::prepare(&patch, false, false, &HashSet::new());
        let diff = PrDiff {
            patch: patch.clone(),
            head: "a".into(),
            partial: false,
            omitted: Vec::new(),
        };
        view.update(app, |view, cx| {
            view.code.load = Load::Loading;
            view.code.press_hide_tests();
            view.diff_landed((false, false), Ok((diff, prepared)), cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert_eq!(view.code.diff.read(cx).files().len(), 1);
    });
}

#[gpui_kit::test]
fn discarding_every_line_comment_asks_first(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        shared_of(&view, app).update(app, |shared, cx| {
            shared.add_comment(line_comment(1), "a", cx).unwrap();
        });
        view.update(app, |view, cx| {
            view.reading.composer_open = true;
            view.reading.review_mode = true;
            cx.notify();
        });
        window.render_frame(app);
        window.click("pr-review-discard", app);
        assert_eq!(shared_of(&view, app).read(app).drafts.comments.len(), 1);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("ok", app);
    });
    cx.run_until_parked();
    cx.update(|app| assert!(shared_of(&view, app).read(app).drafts.comments.is_empty()));
}

/// Running a fork's code is asked about first, and only offered while runs wait.
#[gpui_kit::test]
fn waiting_workflows_are_approved_only_after_a_question(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        let mut waiting = detail(NUMBER, "a");
        waiting.workflows_waiting = 2;
        deliver(&view, loaded(Load::Ready(waiting), None), app);
        window.render_frame(app);
        window.click("pr-approve-workflows", app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("cancel", app);
    });
    cx.run_until_parked();
    cx.update(|app| assert!(view.read(app).pending.is_none()));
}

#[gpui_kit::test]
fn an_edited_comment_keeps_its_text_when_the_host_refuses(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
    });
    cx.run_until_parked();
    let note = |id: &str| perihelion_git::PrNote {
        id: id.into(),
        author: "me".into(),
        is_bot: false,
        trusted: true,
        body: "As it was".into(),
        url: String::new(),
        at: String::new(),
    };
    let edit = PrAction::EditComment {
        id: "IC_1".into(),
        line: false,
        body: "As it is".into(),
    };
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            let read = perihelion_git::IssueReactions {
                comments: [("IC_1", true), ("IC_2", false)]
                    .map(|(id, editable)| {
                        let on = perihelion_git::Reactable {
                            id: id.into(),
                            editable,
                            ..Default::default()
                        };
                        (id.to_string(), on)
                    })
                    .into(),
                ..Default::default()
            };
            view.reactions = (detail(NUMBER, "a").info.url, read);
            let activity = perihelion_git::PrActivity {
                comments: vec![note("IC_1"), note("IC_2")],
                ..Default::default()
            };
            view.show_activity(Load::Ready(activity), cx);
        });
        window.render_frame(app);
        // Only the reader's own.
        assert!(window.try_find("pr-edit-note-IC_2").is_none());
        window.click("pr-edit-note-IC_1", app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            let state = view.note_editors["IC_1"].state.clone();
            state.update(cx, |state, cx| state.set_value("As it is", window, cx));
            assert!(view.has_unsaved_text(cx));
            fail(view, edit.clone(), cx);
            assert_eq!(state.read(cx).value(), "As it is");
            assert!(view.note_editors.contains_key("IC_1"));
            assert!(matches!(view.status, Some((_, true, _))));
            view.finish(NUMBER, vec![edit.clone()], None, cx);
            assert!(view.note_editors.is_empty());
        });
    });
}

/// The tab comes only with artifacts, and HTML is drawn only when asked.
#[gpui_kit::test]
fn an_html_artifact_opens_as_source_and_is_drawn_when_asked(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            assert!(view.artifacts_of(&detail(NUMBER, "a")).is_none());
            let read = perihelion_git::PrArtifacts {
                items: vec![perihelion_git::PrArtifact {
                    number: 1,
                    name: "report".into(),
                    author: "ci".into(),
                    commit: "abc1234".into(),
                    content: perihelion_git::ArtifactContent::Html(
                        "<p>ok</p><script>alert(1)</script>".into(),
                    ),
                }],
                has_next: false,
            };
            view.show_artifacts(1, Ok(read), cx);
            assert!(view.artifacts_of(&detail(NUMBER, "a")).is_some());
            // Another head has artifacts of its own.
            assert!(view.artifacts_of(&detail(NUMBER, "b")).is_none());
            view.reading.tab = DetailTab::Artifacts;
            cx.notify();
        });
        window.render_frame(app);
        window.click("pr-artifact-1", app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        window.click("pr-artifact-preview", app);
    });
    update(window, cx, |_, app| {
        // Hostile HTML takes seconds, so it is not read on the UI thread.
        assert!(view.read(app).artifacts.preview.is_none());
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        assert!(view.read(app).artifacts.preview.is_some());
        window.render_frame(app);
        window.click("pr-artifact-source", app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        assert!(view.read(app).artifacts.preview.is_none());
        // One that is closed meanwhile is not drawn.
        window.render_frame(app);
        window.click("pr-artifact-preview", app);
    });
    update(window, cx, |_, app| {
        view.update(app, |view, cx| view.toggle_artifact(1, cx));
    });
    cx.run_until_parked();
    update(window, cx, |_, app| {
        assert!(view.read(app).artifacts.preview.is_none());
    });
}

#[gpui_kit::test]
fn a_review_that_ends_late_leaves_the_next_composer_open(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(
            &view,
            loaded(Load::Ready(detail(NUMBER + 1, "c")), None),
            app,
        );
        view.update(app, |view, cx| {
            view.reading.composer_open = true;
            view.review_done(NUMBER, &perihelion_git::ReviewResult::default(), 0, cx);
            assert!(view.reading.composer_open);
        });
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            view.reading.composer_open = true;
            view.review_done(NUMBER, &perihelion_git::ReviewResult::default(), 0, cx);
            assert!(!view.reading.composer_open);
        });
    });
}

#[gpui_kit::test]
fn closing_only_warns_about_text_that_is_not_saved(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        shared_of(&view, app).update(app, |shared, cx| {
            shared.drafts.comment = "Looks good".to_string();
            shared.save(cx);
        });
        // Not on disk yet.
        assert!(view.read(app).has_unsaved_text(app));
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        assert!(!view.read(app).has_unsaved_text(app));
        // A line comment box is not saved before it is added.
        view.update(app, |view, cx| {
            show_diff(view, false, cx);
            let range = DiffLineRange::new("src/a.rs", DiffSide::Modified, 1, 1);
            view.open_line_box(range, window, cx);
            let input = view.line_boxes[&NUMBER].input.clone();
            input.update(cx, |state, cx| state.set_value("Why?", window, cx));
        });
        assert!(view.read(app).has_unsaved_text(app));
    });
}

#[gpui_kit::test]
fn every_box_says_when_its_text_is_not_saved(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        shared_of(&view, app).update(app, |shared, cx| {
            shared.save_error = Some("This draft could not be saved.".into());
            cx.notify();
        });
        composer_input(&view, false, "", window, app);
        window.render_frame(app);
        assert!(window.try_find("pr-save-error-comment").is_some());
        view.update(app, |view, cx| {
            view.reading.composer_open = false;
            show_diff(view, false, cx);
            let range = DiffLineRange::new("src/a.rs", DiffSide::Modified, 1, 1);
            view.open_line_box(range, window, cx);
        });
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        assert!(window.try_find("pr-save-error-line").is_some());
    });
}

/// A check that started before its draft was discarded lands after another one was written.
#[gpui_kit::test]
fn a_late_check_leaves_a_newer_comment_alone(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        shared_of(&view, app).update(app, |shared, cx| {
            shared.add_comment(line_comment(1), "a", cx).unwrap();
            let moved = DraftComment {
                head: "b".into(),
                ..shared.drafts.comments[0].clone()
            };
            let looked_for = shared.drafts.comments.clone();
            let id = moved.id;
            let early = shared.start_check("b".into(), cx);
            shared.remove_comments(&[id], cx);
            shared.add_comment(line_comment(2), "a", cx).unwrap();
            // Never an id twice.
            assert_ne!(shared.drafts.comments[0].id, id);
            let late = shared.start_check("b".into(), cx);
            let answer = Ok(vec![moved]);
            shared.checked("b".into(), early, &looked_for, answer.clone(), cx);
            // The early answer does not end the later check.
            assert_eq!(shared.check, Some(("b".into(), drafts::Check::Running)));
            shared.checked("b".into(), late, &looked_for, answer, cx);
            assert_eq!(shared.drafts.comments.len(), 1);
            assert_eq!(shared.drafts.comments[0].line, 2);
            assert_eq!(shared.drafts.comments[0].head, "a");
        });
    });
}

#[gpui_kit::test]
fn a_comment_typed_on_an_issue_counts_as_unsaved_text(cx: &mut TestAppContext) {
    let (view, window, _dir) = open(cx);
    cx.update_window(window.into(), |_, window, app| {
        view.update(app, |view, cx| view.show_issue(None, 3, window, cx));
        assert!(!view.read(app).has_unsaved_text(app));
        let comment = view.read(app).issue.as_ref().unwrap().comment.clone();
        // Only the page draws the box, so the text is set rather than typed.
        comment.update(app, |state, cx| state.set_value("x", window, cx));
        assert!(view.read(app).has_unsaved_text(app));
        assert!(view.read(app).holds_state(app));
    })
    .unwrap();
}

/// A fork clone (`origin` o/r, `upstream` up/r) with a fake `gh` that resolves the parent, as
/// `gh` does. `PATH` is the whole process's, so the test `name` starts itself again with the
/// fake first on it, and only that run gets the folder: the clone is `repo`, the log `calls`.
#[cfg(unix)]
pub(crate) fn fork_clone(name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    const DIR: &str = "PERIHELION_FAKE_FORK";
    if let Some(dir) = std::env::var_os(DIR) {
        let dir = std::path::PathBuf::from(dir);
        std::fs::write(dir.join("ran"), "").unwrap();
        return Some(dir);
    }
    let tmp = tempfile::tempdir().unwrap();
    let gh = tmp.path().join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
echo "$*" >> "$PERIHELION_FAKE_FORK/calls"
case "$*" in
  "repo view"*)
    if [ -f "$PERIHELION_FAKE_FORK/moved" ]; then echo '{"url":"https://github.com/o/r"}'
    else echo '{"url":"https://github.com/up/r"}'; fi ;;
  "pr view"*) echo 'no pull requests found' >&2; exit 1 ;;
  "api"*PATCH*) echo '{}' ;;
  "api"*comments*) echo '[]' ;;
  "api"*) echo '{"number":5,"title":"Slow","state":"open","html_url":"https://github.com/up/r/issues/5","user":{"login":"bob"}}' ;;
  *) echo '[]' ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "https://github.com/o/r.git"],
        &["remote", "add", "upstream", "https://github.com/up/r.git"],
    ] {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(done.success());
    }
    let path = std::env::var("PATH").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env("PATH", format!("{}:{path}", tmp.path().display()))
        .env(DIR, tmp.path())
        .status()
        .unwrap();
    assert!(status.success() && tmp.path().join("ran").exists());
    None
}

#[cfg(unix)]
#[gpui_kit::test]
fn every_call_of_a_fork_clones_page_names_one_repository(cx: &mut TestAppContext) {
    let name = "pr_view::tests::every_call_of_a_fork_clones_page_names_one_repository";
    let Some(fake) = fork_clone(name) else { return };
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    cx.update(|app| {
        gpui_kit::init(app);
        crate::workspace::init(app);
    });
    let repo = fake.join("repo");
    let mut view = None;
    let window = cx.open_window(size(px(540.), px(800.)), |window, app| {
        let worktree = repo.clone();
        let entity = app.new(|cx| PrView::new(engine, worktree, PrLayout::Panel, window, cx));
        view = Some(entity.clone());
        Root::new(entity, window, app)
    });
    let view = view.unwrap();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| view.show_issue(None, 5, window, cx));
    });
    cx.run_until_parked();
    update(window, cx, |_, app| {
        view.update(app, |view, cx| {
            view.change_issue(Some(perihelion_git::IssueAction::Close), cx);
            view.show(PrTarget::Number(3), cx);
            view.checkout(
                perihelion_git::repo_of_remote("https://github.com/up/r").unwrap(),
                3,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let parent = perihelion_git::page_repo(&repo).unwrap().unwrap();
    perihelion_git::list_issues_in(
        &repo,
        &parent,
        perihelion_git::IssueState::Open,
        "",
        &Default::default(),
        5,
    )
    .unwrap();
    for query in ["", "slow"] {
        perihelion_git::list_pr_rows(&repo, &parent, "open", query, 5, false).unwrap();
    }

    let calls = std::fs::read_to_string(fake.join("calls")).unwrap();
    assert!(!calls.contains("o/r/"), "{calls}");
    assert!(calls.contains("PATCH repos/up/r/issues/5"), "{calls}");
    for start in ["issue list", "pr view 3", "pr checkout 3", "pr list"] {
        let named: Vec<&str> = calls.lines().filter(|c| c.starts_with(start)).collect();
        assert!(!named.is_empty(), "no `{start}`: {calls}");
        assert!(
            named.iter().all(|c| c.contains("-R github.com/up/r")),
            "{calls}"
        );
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn what_was_opened_is_written_to_its_repository_after_the_default_moves(cx: &mut TestAppContext) {
    let name =
        "pr_view::tests::what_was_opened_is_written_to_its_repository_after_the_default_moves";
    let Some(fake) = fork_clone(name) else { return };
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    cx.update(|app| {
        gpui_kit::init(app);
        crate::workspace::init(app);
    });
    let repo = fake.join("repo");
    let mut view = None;
    let window = cx.open_window(size(px(540.), px(800.)), |window, app| {
        let worktree = repo.clone();
        let entity = app.new(|cx| PrView::new(engine, worktree, PrLayout::Panel, window, cx));
        view = Some(entity.clone());
        Root::new(entity, window, app)
    });
    let view = view.unwrap();
    let up = perihelion_git::repo_of_remote("https://github.com/up/r").unwrap();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| view.show_issue(None, 5, window, cx));
    });
    cx.run_until_parked();
    update(window, cx, |_, app| {
        view.update(app, |view, cx| view.show_of(Some(up.clone()), 3, cx));
    });
    cx.run_until_parked();
    // What `gh repo set-default o/r` does, from the agent or a terminal.
    std::fs::write(fake.join("moved"), "").unwrap();
    let done = std::process::Command::new("git")
        .args(["config", "remote.origin.gh-resolved", "base"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(done.success());
    assert_eq!(
        perihelion_git::page_repo(&repo).unwrap().unwrap().path,
        "o/r"
    );
    std::fs::remove_file(fake.join("calls")).unwrap();

    update(window, cx, |_, app| {
        view.update(app, |view, cx| {
            view.change_issue(Some(perihelion_git::IssueAction::Close), cx);
            view.refresh(cx);
            view.checkout(up.clone(), 3, cx);
        });
    });
    cx.run_until_parked();
    let calls = std::fs::read_to_string(fake.join("calls")).unwrap();
    // The list may follow the new default; nothing about an opened item does.
    let moved: Vec<&str> = calls
        .lines()
        .filter(|call| !call.starts_with("issue list") && !call.starts_with("pr list"))
        .filter(|call| call.contains("o/r/") || call.ends_with("/o/r"))
        .collect();
    assert!(moved.is_empty(), "{calls}");
    for named in [
        "PATCH repos/up/r/issues/5",
        "pr view 3",
        "pr checkout 3 -R github.com/up/r",
    ] {
        assert!(calls.contains(named), "no `{named}`: {calls}");
    }
}

#[gpui_kit::test]
fn a_box_written_for_one_repository_is_not_shown_for_another(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |window, app| {
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        view.update(app, |view, cx| {
            let comment = view.composer(NUMBER, window, cx);
            comment.update(cx, |state, cx| state.set_value("for o/r", window, cx));
            view.edit(NUMBER, true, "Half a title".into(), window, cx);
            show_diff(view, false, cx);
            let range = DiffLineRange::new("src/a.rs", DiffSide::Original, 1, 1);
            view.open_line_box(range, window, cx);
            let input = view.line_boxes[&NUMBER].input.clone();
            input.update(cx, |state, cx| state.set_value("Why?", window, cx));
        });
        let mut other = detail(NUMBER, "b");
        other.repository = RepoId::from_pr_url("https://github.com/up/r/pull/1").unwrap();
        deliver(&view, loaded(Load::Ready(other), None), app);
        view.update(app, |view, cx| {
            let comment = view.composer(NUMBER, window, cx);
            assert_eq!(*comment.read(cx).value(), *"");
            assert_eq!(view.seen_head, Some((NUMBER, "b".into())));
            assert_eq!(editor_text(view, NUMBER, true, cx), None);
            assert!(!view.line_boxes.contains_key(&NUMBER));
            // It waits, and closing the window would still lose it.
            assert!(view.has_unsaved_text(cx) && view.holds_state(cx));
        });
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "a")), None), app);
        let view = view.read(app);
        assert_eq!(
            editor_text(view, NUMBER, true, app).as_deref(),
            Some("Half a title")
        );
        assert_eq!(view.line_boxes[&NUMBER].input.read(app).value(), "Why?");
    });
}

#[gpui_kit::test]
fn the_branchs_pull_request_replaces_another_repositorys_of_its_number(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    update(window, cx, |_, app| {
        deliver(
            &view,
            loaded(Load::Ready(detail(NUMBER, "a")), Some(info(NUMBER, "a"))),
            app,
        );
        let mut other = detail(NUMBER, "b");
        other.repository = RepoId::from_pr_url("https://github.com/up/r/pull/1").unwrap();
        view.update(app, |view, cx| {
            view.show_of(Some(other.repository.clone()), NUMBER, cx);
        });
        deliver(
            &view,
            loaded(Load::Ready(other), Some(info(NUMBER, "a"))),
            app,
        );
        view.update(app, |view, cx| {
            view.show(PrTarget::Branch, cx);
            assert!(matches!(view.detail, Load::Loading));
        });
    });
}

fn guide_of(head: &str) -> perihelion_engine::ReviewGuide {
    let stop = |title: &str, excerpts, files| perihelion_engine::GuideStop {
        title: title.into(),
        summary: "Read `a` first.".into(),
        attention: None,
        excerpts,
        files,
        notes: vec![perihelion_engine::GuideNote {
            path: "src/a.rs".into(),
            line: 1,
            title: "Name".into(),
            body: "It changed.".into(),
        }],
        questions: vec!["Why b?".into()],
    };
    perihelion_engine::ReviewGuide {
        head: head.into(),
        written_at: 1,
        writer: "Claude".into(),
        stops: vec![
            stop(
                "The change",
                vec![perihelion_engine::Excerpt {
                    path: "src/a.rs".into(),
                    old_side: false,
                    start: 1,
                    end: 1,
                    caption: String::new(),
                }],
                Vec::new(),
            ),
            stop(
                "Other files",
                Vec::new(),
                vec![perihelion_engine::GuideFile {
                    path: "src/a.rs".into(),
                    note: String::new(),
                }],
            ),
        ],
    }
}

#[gpui_kit::test]
fn the_guide_tab_walks_the_stops_and_keeps_line_comments(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    let on = |head: &str| {
        let mut on = loaded(Load::Ready(detail(NUMBER, head)), None);
        on.guides = true;
        on
    };
    update(window, cx, |_, app| deliver(&view, on("a"), app));
    cx.run_until_parked();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            show_diff(view, false, cx);
            view.reading.tab = DetailTab::Guide;
            view.guide.focus.focus(window, cx);
        });
        window.render_frame(app);
        // None is saved yet.
        assert!(window.try_find("pr-guide-write").is_some());
        view.update(app, |view, cx| {
            view.guide.take(Some(guide_of("a")), None);
            cx.notify();
        });
        window.render_frame(app);
    });
    // The lines of the first stop are cut out of the diff.
    cx.run_until_parked();
    update(window, cx, |window, app| {
        window.render_frame(app);
        let rows = view.read(app).guide.excerpts[0].as_ref().map(|cut| cut.1);
        assert_eq!(rows, Some(3));
        assert!(window.try_find("pr-guide-rewrite").is_none());
        view.update(app, |view, cx| {
            let range = DiffLineRange::new("src/a.rs", DiffSide::Modified, 1, 1);
            view.open_line_box(range, window, cx);
            let input = view.line_boxes[&NUMBER].input.clone();
            input.update(cx, |state, cx| state.set_value("Why?", window, cx));
            view.guide.focus.focus(window, cx);
        });
        window.render_frame(app);
        window.click("pr-line-review", app);
        window.render_frame(app);
        assert_eq!(shared_of(&view, app).read(app).drafts.comments.len(), 1);
        view.update(app, |view, cx| view.guide.focus.focus(window, cx));
        window.render_frame(app);
        window.press("j", app);
        assert_eq!(view.read(app).guide.stop, 1);
        assert!(view.read(app).guide.seen.contains(&0));
        window.render_frame(app);
        window.press("k", app);
        assert_eq!(view.read(app).guide.stop, 0);
        // A push since it was written.
        deliver(&view, on("b"), app);
    });
    cx.run_until_parked();
    update(window, cx, |window, app| {
        view.update(app, |view, cx| {
            view.guide.take(Some(guide_of("a")), None);
            cx.notify();
        });
        window.render_frame(app);
        assert!(window.try_find("pr-guide-rewrite").is_some());
        // Turned off in Settings, the tab goes.
        deliver(&view, loaded(Load::Ready(detail(NUMBER, "b")), None), app);
        assert_eq!(view.read(app).reading.tab, DetailTab::Summary);
    });
}

#[gpui_kit::test]
fn a_pages_column_offers_only_what_it_can_do(cx: &mut TestAppContext) {
    let (view, window, _data) = open(cx);
    cx.run_until_parked();
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = asked.clone();
    let _events = cx.update(|app| {
        app.subscribe(&view, move |_, event: &PrViewEvent, _| {
            seen.borrow_mut().push(format!("{event:?}"));
        })
    });
    update(window, cx, |window, app| {
        view.update(app, |view, cx| view.set_layout(PrLayout::Page, cx));
        let mut failing = detail(4, "abc");
        failing.checks[0].status = CheckStatus::Failure;
        deliver(
            &view,
            loaded(Load::Ready(failing), Some(info(4, "abc"))),
            app,
        );
        view.update(app, |view, _| view.reading.checks_open = true);
        window.render_frame(app);
        window.click("pr-fix-checks", app);
    });
    cx.run_until_parked();
    let asked = asked.borrow();
    assert!(
        asked.iter().any(|event| event.starts_with("AddToChat")),
        "{asked:?}"
    );
    assert!(!asked.iter().any(|event| event == "FixChecks"), "{asked:?}");
}
