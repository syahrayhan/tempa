//! Tests of the column: what a late answer may change, what keeps the view alive, and what is
//! drawn in each state. The worktree does not exist, so no load reaches `git` or a host CLI.

use gpui_kit::{TestAppContext, WindowHandle, base::Root, size, test::TestWindowExt as _};
use tempa_git::{CheckStatus, DetailCheck, RepoId};

use super::*;

const NUMBER: u64 = 7;

fn info(number: u64, head: &str) -> PullRequestInfo {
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
    }
}

/// A column 540 px wide, and the directory that holds its engine.
fn open(cx: &mut TestAppContext) -> (Entity<PrView>, WindowHandle<Root>, tempfile::TempDir) {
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
            view.press(("pr-merge", PrAction::Ready), cx);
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
    view.update(cx, |view, cx| view.checkout(7, cx));
    view.read_with(cx, |view, _| {
        let refused = (Some(7), true, ANOTHER_GIT_STEP.into());
        assert_eq!(view.status, Some(refused));
        assert_eq!(view.checking_out, None);
    });
    busy.update(cx, |busy, _| {
        assert!(busy.contains(&path), "the other step keeps it");
        busy.clear();
    });
    view.update(cx, |view, cx| view.checkout(7, cx));
    busy.read_with(cx, |busy, _| assert!(busy.contains(&path)));
    cx.run_until_parked();
    busy.read_with(cx, |busy, _| assert!(busy.is_empty()));
}

#[test]
fn a_refusal_reads_as_the_sentence_it_is() {
    let error = tempa_git::Error::InvalidInput("The branch moved.".into());
    assert_eq!(error_text(error), "The branch moved.");
    assert_eq!(age("not a time"), "");
    assert_eq!(age("2020-01-01T00:00:00Z").chars().last(), Some('o'));
}
