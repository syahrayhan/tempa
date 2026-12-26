use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Modifiers, TestAppContext, WindowHandle, base::Root, px, size};
use perihelion_engine::{PrListState, TrackerIssue, TrackerKind};
use perihelion_git::{PrRow, PullRequestInfo};

use super::issues::{IssueEntry, IssueSource};
use super::*;

/// A page of no project, wide enough for both panes, and the directory that holds its engine.
fn open(
    kind: PageKind,
    cx: &mut TestAppContext,
) -> (Entity<ListPage>, WindowHandle<Root>, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let (page, window) = window_of(engine, kind, cx);
    (page, window, data)
}

fn window_of(
    engine: Engine,
    kind: PageKind,
    cx: &mut TestAppContext,
) -> (Entity<ListPage>, WindowHandle<Root>) {
    cx.update(|app| {
        gpui_kit::init(app);
        crate::workspace::init(app);
    });
    let mut page = None;
    let window = cx.open_window(size(px(1100.), px(800.)), |window, app| {
        let entity = app.new(|cx| ListPage::new(engine, kind, window, cx));
        page = Some(entity.clone());
        Root::new(entity, window, app)
    });
    (page.unwrap(), window)
}

fn source(name: &str, folder: &Path) -> PageSource {
    PageSource {
        project: ProjectId::from(name),
        project_name: name.to_string(),
        folder: folder.to_path_buf(),
    }
}

fn repo(path: &str) -> RepoId {
    perihelion_git::repo_of_remote(&format!("https://github.com/{path}")).unwrap()
}

fn entry(of: &str, number: u64, state: &str) -> PrEntry {
    PrEntry {
        source: source(of, Path::new("/none")),
        repo: repo(of),
        row: PrRow {
            info: PullRequestInfo {
                host: PrHost::GitHub,
                number,
                ended_at: String::new(),
                title: format!("Change {number}"),
                url: format!("https://github.com/{of}/pull/{number}"),
                state: state.to_string(),
                is_draft: false,
                head_branch: "topic".into(),
                base_branch: "main".into(),
                head_sha: String::new(),
            },
            author: "ana".into(),
            labels: Vec::new(),
            review: None,
            checks: None,
            conflicting: false,
            review_requests: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            additions: 0,
            deletions: 0,
        },
    }
}

fn numbers(page: &ListPage) -> Vec<(String, u64)> {
    let mut found: Vec<_> = page
        .prs
        .iter()
        .map(|entry| (entry.repo.path.clone(), entry.row.info.number))
        .collect();
    found.sort();
    found
}

/// A fake `gh` over several clones. `PATH` is the whole process's, so the test `name` starts
/// itself again with the fake first on it, and only that run gets the folder: the calls are in
/// `calls`, and `clone(dir, ..)` makes a repository whose `origin` the fake answers for.
#[cfg(unix)]
fn fake_hosts(name: &str) -> Option<PathBuf> {
    hosts_on(name, None)
}

/// As [`fake_hosts`]; `only` is the whole `PATH` of that run, for a machine without `gh`.
#[cfg(unix)]
fn hosts_on(name: &str, only: Option<&str>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    const DIR: &str = "PERIHELION_FAKE_HOSTS";
    if let Some(dir) = std::env::var_os(DIR) {
        let dir = PathBuf::from(dir);
        std::fs::write(dir.join("ran"), "").unwrap();
        return Some(dir);
    }
    let tmp = tempfile::tempdir().unwrap();
    let gh = tmp.path().join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
echo "$*" >> "$PERIHELION_FAKE_HOSTS/calls"
case "$*" in
  "repo view"*) case "$(git remote get-url origin)" in *locked*) echo 'not logged in' >&2; exit 1 ;; esac; printf '{"url":"%s"}' "$(git remote get-url origin | sed 's/\.git$//')" ;;
  "api --hostname github.com user") echo '{"login":"me"}' ;;
  "pr list"*github.com/o/broken*) echo 'Bad credentials' >&2; exit 1 ;;
  "pr list"*) echo '[{"number":7,"title":"Seven","url":"https://github.com/o/r/pull/7","state":"OPEN","isDraft":false,"headRefName":"a","baseRefName":"main","author":{"login":"me"}}]' ;;
  "issue list"*) echo '[{"number":3,"title":"Three","url":"https://github.com/o/r/issues/3","labels":[],"body":""}]' ;;
  *) echo '[]' ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var("PATH").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env(
            "PATH",
            only.map_or_else(
                || format!("{}:{path}", tmp.path().display()),
                str::to_string,
            ),
        )
        .env(DIR, tmp.path())
        .status()
        .unwrap();
    assert!(status.success() && tmp.path().join("ran").exists());
    None
}

#[cfg(unix)]
fn clone(engine: &Engine, at: &Path, repository: &str) -> (ProjectId, PathBuf) {
    std::fs::create_dir(at).unwrap();
    let origin = format!("https://github.com/{repository}.git");
    for args in [&["init", "-q"][..], &["remote", "add", "origin", &origin]] {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(at)
            .status()
            .unwrap();
        assert!(done.success());
    }
    (engine.add_project(at).unwrap().id, at.to_path_buf())
}

#[cfg(unix)]
#[gpui_kit::test]
fn every_project_is_read_once_and_one_that_fails_is_named(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::every_project_is_read_once_and_one_that_fails_is_named";
    let Some(fake) = fake_hosts(name) else { return };
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    for (folder, repository) in [
        ("first", "o/r"),
        ("again", "o/r"),
        ("other", "o/other"),
        ("broken", "o/broken"),
    ] {
        clone(&engine, &fake.join(folder), repository);
    }
    let (page, window) = window_of(engine, PageKind::PullRequests, cx);
    page.update(cx, |page, cx| page.reload(cx));
    cx.run_until_parked();
    page.update(cx, |page, _| {
        // The same number in two repositories is two pull requests.
        assert_eq!(
            numbers(page),
            [("o/other".into(), 7), ("o/r".into(), 7)],
            "{:?}",
            page.problems
        );
        assert_eq!(page.problems.keys().collect::<Vec<_>>(), ["o/broken"]);
        assert_eq!(page.pending, 0);
    });
    let calls = std::fs::read_to_string(fake.join("calls")).unwrap();
    let lists = |of: &str| {
        let of = format!("-R github.com/{of} ");
        calls
            .lines()
            .filter(|call| call.starts_with("pr list") && format!("{call} ").contains(&of))
            .count()
    };
    assert_eq!((lists("o/r"), lists("o/other")), (1, 1), "{calls}");

    // A row opens and closes in the repository and folder it names.
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            let at = page
                .prs
                .iter()
                .position(|entry| entry.repo.path == "o/other")
                .unwrap();
            page.pick(at, window, cx);
            let detail = page.detail.as_ref().unwrap();
            assert_eq!(detail.source.folder.file_name().unwrap(), "other");
            assert!(page.shows_pr(&repo("o/other"), 7));
            let target = page.target(at).unwrap();
            page.close_prs(vec![target], cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let calls = std::fs::read_to_string(fake.join("calls")).unwrap();
    let closed: Vec<&str> = calls
        .lines()
        .filter(|call| call.starts_with("pr close"))
        .collect();
    assert_eq!(closed.len(), 1, "{calls}");
    assert!(
        closed[0].contains("7") && closed[0].contains("-R github.com/o/other"),
        "{calls}"
    );
}

#[cfg(unix)]
#[gpui_kit::test]
fn the_repositorys_issues_do_not_wait_for_a_tracker(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::the_repositorys_issues_do_not_wait_for_a_tracker";
    let Some(fake) = fake_hosts(name) else { return };
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let (project, _) = clone(&engine, &fake.join("repo"), "o/r");
    engine
        .store()
        .set_setting(
            "issue_trackers",
            r#"{"accounts":[{"id":"a","kind":"jira","name":"Kim","user":"u",
                "site":"acme.atlassian.net","email":"kim@example.com","secret":[]}]}"#,
        )
        .unwrap();
    engine
        .bind_tracker(&project, "a", vec!["OPS".into()])
        .unwrap();
    let (page, _window) = window_of(engine, PageKind::Issues, cx);
    page.update(cx, |page, cx| {
        page.hold_trackers = true;
        page.reload(cx);
    });
    cx.run_until_parked();
    page.update(cx, |page, _| {
        assert_eq!(page.issues.len(), 1, "{:?}", page.problems);
        assert_eq!(page.pending, 1, "the tracker is still read");
    });
}

#[gpui_kit::test]
fn another_state_starts_without_the_rows_of_the_last(cx: &mut TestAppContext) {
    let (page, _window, _data) = open(PageKind::Issues, cx);
    page.update(cx, |page, cx| {
        page.issues = vec![IssueEntry {
            source: source("o/r", Path::new("/none")),
            of: IssueSource::Tracker(TrackerIssue {
                kind: TrackerKind::Linear,
                account: "a".into(),
                key: "ENG-1".into(),
                title: "Old".into(),
                url: String::new(),
                labels: Vec::new(),
                state: "Todo".into(),
                closed: false,
                facts: Default::default(),
            }),
        }];
        page.narrow_issues(cx, |filter| filter.state = PrListState::Closed);
        assert!(page.issues.is_empty());
        // Kept for the next start.
        let kept = page.engine.settings().unwrap().issue_filter;
        assert_eq!(kept.state, PrListState::Closed);
    });
}

#[test]
fn a_view_needs_a_name_of_its_own() {
    let saved = vec!["Mine".to_string()];
    let error = |name, rename| filters::name_error(name, &saved, rename);
    assert_eq!(error("", None), Some("Name the view."));
    assert!(error("mine", None).is_some());
    assert_eq!(error("Mine", Some("Mine")), None);
    assert_eq!(error("Theirs", None), None);
}

#[gpui_kit::test]
fn a_view_brings_its_filter_back(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            page.narrow_prs(cx, |filter| filter.query = "sync".into());
            page.name_view(None, window, cx);
            page.name
                .update(cx, |input, cx| input.set_value("Mine", window, cx));
            page.save_name(cx);
            assert_eq!(page.selected_view.as_deref(), Some("Mine"));
            page.narrow_prs(cx, |filter| *filter = PrListFilter::default());
            page.apply_view("Mine", window, cx);
            assert_eq!(page.pr_filter.query, "sync");
            assert_eq!(page.search.read(cx).value(), "sync");
            assert_eq!(page.engine.settings().unwrap().pull_request_views.len(), 1);
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_saved_view_is_changed_by_its_name_not_its_place(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            page.engine
                .update_settings(|settings| {
                    let named = |name: &str| SavedPrView {
                        name: name.into(),
                        ..SavedPrView::default()
                    };
                    settings.pull_request_views = ["a", "b", "c"].map(named).into();
                })
                .unwrap();
            page.saved_prs = page.engine.settings().unwrap().pull_request_views;
            page.name_view(Some("b".into()), window, cx);
            page.name
                .update(cx, |input, cx| input.set_value("mine", window, cx));
            // Another window removes the first one meanwhile.
            page.engine
                .update_settings(|settings| {
                    settings.pull_request_views.remove(0);
                })
                .unwrap();
            page.save_name(cx);
            let names: Vec<String> = page
                .engine
                .settings()
                .unwrap()
                .pull_request_views
                .into_iter()
                .map(|view| view.name)
                .collect();
            assert_eq!(names, ["mine", "c"]);
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_drag_takes_the_open_rows_and_escape_drops_it(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, cx| {
        page.prs = vec![
            entry("o/r", 1, "OPEN"),
            entry("o/r", 2, "MERGED"),
            entry("o/other", 1, "OPEN"),
        ];
        page.shown = vec![0, 1, 2];
        let pressed = page.target(2).unwrap();
        page.start_sweep(pressed, cx);
        page.drag_sweep(0, cx);
        assert!(page.swept(&repo("o/r"), 1));
        assert!(page.swept(&repo("o/other"), 1));
        assert!(!page.swept(&repo("o/r"), 2));
    });
    cx.update_window(window.into(), |_, window, app| {
        let escape = gpui_kit::Keystroke::parse("escape").unwrap();
        window.dispatch_keystroke(escape, app);
    })
    .unwrap();
    page.update(cx, |page, _| assert!(page.sweep.is_none()));
}

#[gpui_kit::test]
fn a_reload_during_a_press_changes_nothing_that_was_pressed(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            page.prs = vec![entry("o/r", 1, "OPEN"), entry("o/r", 3, "OPEN")];
            let pressed = page.target(1).unwrap();
            page.start_sweep(pressed.clone(), cx);
            page.prs.insert(0, entry("o/r", 9, "OPEN"));
            assert_eq!(page.sweep.as_ref().unwrap().rows, [pressed]);
            page.finish_sweep(window, cx);
            // Asked first; nothing is closed yet.
            assert!(!page.closing);
        });
        assert!(window.has_active_dialog(app));
    })
    .unwrap();
}

/// Draws the window as it is now.
fn draw(window: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(window.into(), |_, window, app| window.render_frame(app))
        .unwrap();
}

fn click(id: impl Into<gpui_kit::ElementId>, window: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(window.into(), |_, window, app| {
        window.render_frame(app);
        window.click(id, app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn calls(fake: &Path) -> String {
    std::fs::read_to_string(fake.join("calls")).unwrap_or_default()
}

fn forget_calls(fake: &Path) {
    std::fs::write(fake.join("calls"), "").unwrap();
}

/// How many `pr list` calls read `of`.
fn lists(fake: &Path, of: &str) -> usize {
    let of = format!("-R github.com/{of} ");
    calls(fake)
        .lines()
        .filter(|call| call.starts_with("pr list") && format!("{call} ").contains(&of))
        .count()
}

/// A page of `kind` over clones of each `(folder, repository)`, read once.
#[cfg(unix)]
fn read_page(
    fake: &Path,
    kind: PageKind,
    clones: &[(&str, &str)],
    cx: &mut TestAppContext,
) -> (Entity<ListPage>, WindowHandle<Root>, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    for (folder, repository) in clones {
        clone(&engine, &fake.join(folder), repository);
    }
    let (page, window) = window_of(engine, kind, cx);
    page.update(cx, |page, cx| page.reload(cx));
    cx.run_until_parked();
    (page, window, data)
}

#[gpui_kit::test]
fn new_issue_on_a_fresh_page_shows_the_form(cx: &mut TestAppContext) {
    let (page, window, data) = open(PageKind::Issues, cx);
    page.update(cx, |page, cx| {
        page.sources = vec![source("app", data.path())];
        cx.notify();
    });
    click("issue-new", window, cx);
    let view = page.update(cx, |page, _| {
        assert_eq!((page.tabs.len(), page.panel.get().shown), (1, true));
        page.detail.as_ref().unwrap().view.clone()
    });
    let filed = IssueKey::Repository(repo("o/r"), 4);
    let shown = |view: &PrView| view.new_issue.as_ref().is_some_and(|form| form.shown);
    view.update(cx, |view, cx| {
        assert!(shown(view));
        cx.emit(PrViewEvent::IssueFiled(filed.clone()));
    });
    // The form's tab goes on as the issue's.
    page.update(cx, |page, _| assert!(page.shows_issue(&filed)));
    click("issue-new", window, cx);
    page.update(cx, |page, _| assert_eq!(page.tabs.len(), 2));
    // Its "Cancel" closes the tab, and the issue is there again.
    view.update(cx, |_, cx| cx.emit(PrViewEvent::Close));
    page.update(cx, |page, _| {
        assert_eq!(page.tabs.len(), 1);
        assert!(page.shows_issue(&filed));
    });
}

#[gpui_kit::test]
fn what_is_opened_has_a_tab_until_it_is_closed(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    let state = |page: &ListPage| {
        let PanelState {
            any,
            shown,
            maximized,
        } = page.panel.get();
        (any, shown, maximized)
    };
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            page.prs = (1..=3).map(|n| entry("o/r", n, "OPEN")).collect();
            assert_eq!(state(page), (false, false, false));
            page.show_panel(true, cx);
            assert_eq!(state(page), (false, false, false), "nothing to show");
            for at in [0, 1, 2, 1] {
                page.pick(at, window, cx);
            }
            assert_eq!(page.tabs.len(), 3, "one tab each");
            assert!(page.shows_pr(&repo("o/r"), 2) && !page.shows_pr(&repo("o/r"), 1));
            // Hidden, the tabs stay and no row is marked.
            page.show_panel(false, cx);
            assert_eq!(state(page), (true, false, false));
            assert!(!page.shows_pr(&repo("o/r"), 2));
            page.toggle_panel_size(cx);
            assert_eq!(state(page), (true, true, true));
            page.close_active_tab(window, cx);
            assert!(
                page.shows_pr(&repo("o/r"), 3),
                "the next one takes its place"
            );
            page.close_active_tab(window, cx);
            assert!(page.shows_pr(&repo("o/r"), 1));
            page.close_active_tab(window, cx);
            assert_eq!(state(page), (false, false, false));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_followed_link_takes_its_tab_along(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            page.prs = (1..=3).map(|n| entry("o/r", n, "OPEN")).collect();
            for at in [0, 1, 2] {
                page.pick(at, window, cx);
            }
            // The panel over the whole width: the list is not drawn.
            page.toggle_panel_size(cx);
            let view = page.detail.as_ref().unwrap().view.clone();
            let follow = |page: &mut ListPage, number, cx: &mut Context<ListPage>| {
                view.update(cx, |view, cx| view.show_of(Some(repo("o/r")), number, cx));
                let _ = page.render_tabs(cx);
            };
            follow(page, 9, cx);
            assert!(page.shows_pr(&repo("o/r"), 9));
            assert_eq!(page.tabs.len(), 3);
            // One that is open already is not open twice.
            follow(page, 1, cx);
            assert!(page.shows_pr(&repo("o/r"), 1));
            assert_eq!(page.tabs.len(), 2);
        });
    })
    .unwrap();
}

#[test]
fn a_row_names_the_first_thing_it_waits_on() {
    use perihelion_git::{ChecksState, ReviewDecision};
    use rows::{Waits, waits_on};
    let row = |checks, review| PrRow {
        checks,
        review,
        ..entry("o/r", 1, "OPEN").row
    };
    let asked = |checks, review| waits_on(&row(checks, review), true);
    let waits = |checks, review| waits_on(&row(checks, review), false);
    let (failing, passing) = (Some(ChecksState::Failing), Some(ChecksState::Passing));
    let changes = Some(ReviewDecision::ChangesRequested);
    let approved = Some(ReviewDecision::Approved);
    assert_eq!(asked(failing, changes), Some(Waits::ChecksFailing));
    assert_eq!(asked(passing, changes), Some(Waits::ChangesRequested));
    assert_eq!(asked(passing, None), Some(Waits::YourReview));
    assert_eq!(waits(passing, approved), Some(Waits::ReadyToMerge));
    assert_eq!(waits(None, approved), Some(Waits::Approved));
    assert_eq!(waits(passing, None), Some(Waits::ChecksPassing));
    assert_eq!(waits(None, None), None);
    assert_eq!(waits_on(&entry("o/r", 1, "MERGED").row, true), None);
}

#[gpui_kit::test]
fn the_header_takes_the_search_once_the_bar_is_scrolled_away(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, cx| {
        page.prs = (1..=200).map(|n| entry("o/r", n, "OPEN")).collect();
        cx.notify();
    });
    draw(window, cx);
    page.update(cx, |page, cx| {
        assert!(!page.condensed);
        page.list.scroll_to(ListOffset {
            item_ix: 40,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    draw(window, cx);
    draw(window, cx);
    page.update(cx, |page, _| assert!(page.condensed));
    // The list has one search field, and it is the header's now.
    cx.update_window(window.into(), |_, window, _| {
        assert!(window.try_find("page-search").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_search_shows_only_rows_their_host_searched(cx: &mut TestAppContext) {
    let (page, _window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, _| {
        page.prs = vec![
            entry("o/r", 1, "OPEN"),
            entry("o/other", 2, "OPEN"),
            entry("o/other", 3, "OPEN"),
        ];
        // The host found this one by its body.
        page.pr_filter.query = "change 2".into();
        page.answered
            .insert("github.com/o/r".into(), "change 2".into());
        let shown: Vec<usize> = page.pr_groups().into_iter().flat_map(|g| g.rows).collect();
        assert_eq!(shown, [0, 1]);
        assert!(page.target(0).is_some());
        // Its host has not searched, so no button acts on it.
        assert!(page.target(1).is_none());
        // An answer for other words is none for these.
        page.answered
            .insert("github.com/o/other".into(), "change".into());
        assert!(page.target(1).is_none());
    });
}

#[gpui_kit::test]
fn a_search_adds_loaded_rows_that_hold_a_part_of_a_word(cx: &mut TestAppContext) {
    let (page, _window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, cx| {
        let read = |prs| Read {
            repo: repo("o/r"),
            prs,
            places: HashMap::new(),
        };
        let loaded = vec![entry("o/r", 1, "OPEN"), entry("o/r", 2, "OPEN")];
        page.took_prs(read(loaded), String::new(), 30, cx);
        page.pr_filter.query = "chang".into();
        page.took_prs(read(Vec::new()), "chang".into(), 30, cx);
        assert_eq!(
            numbers(page),
            [("o/r".into(), 1), ("o/r".into(), 2)],
            "the host matches whole words"
        );
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn folders_on_a_host_that_is_not_read_are_named(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let repositories = tempfile::tempdir().unwrap();
    let folder = repositories.path().join("elsewhere");
    let (_, folder) = clone(&engine, &folder, "o/r");
    let done = std::process::Command::new("git")
        .args([
            "remote",
            "set-url",
            "origin",
            "https://git.example.com/o/r.git",
        ])
        .current_dir(&folder)
        .status()
        .unwrap();
    assert!(done.success());
    let (page, _window) = window_of(engine, PageKind::PullRequests, cx);
    page.update(cx, |page, cx| page.reload(cx));
    cx.run_until_parked();
    page.update(cx, |page, _| {
        assert!(page.problems["elsewhere"].contains("a host Perihelion reads"));
        assert!(page.unreadable(), "not said to have no pull requests");
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_machine_without_gh_is_told_to_install_it(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::a_machine_without_gh_is_told_to_install_it";
    let Some(fake) = hosts_on(name, Some("/usr/bin:/bin")) else {
        return;
    };
    let (page, _window, _data) = read_page(&fake, PageKind::PullRequests, &[("app", "o/r")], cx);
    page.update(cx, |page, _| {
        assert!(
            page.problems["app"].contains("installed and signed in"),
            "{:?}",
            page.problems
        );
        assert!(page.unreadable());
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_folder_the_host_refuses_is_told_to_sign_in(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::a_folder_the_host_refuses_is_told_to_sign_in";
    let Some(fake) = fake_hosts(name) else { return };
    let (page, _window, _data) =
        read_page(&fake, PageKind::PullRequests, &[("app", "o/locked")], cx);
    page.update(cx, |page, _| {
        let why = &page.problems["app"];
        assert!(why.contains("installed and signed in"), "{why}");
        assert!(page.unreadable());
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn the_project_filter_finds_a_repository_two_projects_share(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::the_project_filter_finds_a_repository_two_projects_share";
    let Some(fake) = fake_hosts(name) else { return };
    let clones = [("first", "o/r"), ("second", "o/r")];
    let (page, _window, _data) = read_page(&fake, PageKind::PullRequests, &clones, cx);
    for _ in 0..2 {
        page.update(cx, |page, cx| {
            assert_eq!(page.sources.len(), 2);
            let ahead = page.sources[0].clone();
            assert_eq!(page.prs[0].source, ahead, "the first in the sidebar acts");
            for wanted in page.sources.clone() {
                let project = wanted.project.as_str().to_string();
                page.narrow_prs(cx, |filter| filter.project = Some(project));
                assert_eq!(page.pr_groups().len(), 1);
                assert_eq!(page.prs[0].source, wanted);
                assert_eq!(page.target(0).unwrap().folder, wanted.folder);
            }
            page.narrow_prs(cx, |filter| filter.project = None);
            page.reload(cx);
        });
        cx.run_until_parked();
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn hiding_one_project_keeps_the_others_issues(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::hiding_one_project_keeps_the_others_issues";
    let Some(fake) = fake_hosts(name) else { return };
    let clones = [("first", "o/r"), ("second", "o/r")];
    let (page, _window, _data) = read_page(&fake, PageKind::Issues, &clones, cx);
    page.update(cx, |page, cx| {
        for hidden in page.sources.clone() {
            let project = hidden.project.as_str().to_string();
            page.narrow_issues(cx, |filter| filter.hidden_projects = vec![project]);
            let rows: Vec<usize> = page.issue_groups().into_values().flatten().collect();
            assert_eq!(rows.len(), 1);
            assert_ne!(page.issues[rows[0]].source.project, hidden.project);
        }
    });
}

#[gpui_kit::test]
fn a_tracker_issue_two_projects_read_is_listed_once_and_hides_with_both(cx: &mut TestAppContext) {
    let (page, _window, _data) = open(PageKind::Issues, cx);
    page.update(cx, |page, cx| {
        page.sources = vec![source("a", Path::new("/a")), source("b", Path::new("/b"))];
        let issue = TrackerIssue {
            kind: TrackerKind::Linear,
            account: "x".into(),
            key: "ENG-1".into(),
            title: "Shared".into(),
            url: String::new(),
            labels: Vec::new(),
            state: "Todo".into(),
            closed: false,
            facts: Default::default(),
        };
        // The second project answers first.
        for at in [1, 0] {
            let entry = IssueEntry {
                source: page.sources[at].clone(),
                of: IssueSource::Tracker(issue.clone()),
            };
            page.took_issues(&format!("tracker x {at}"), vec![entry], cx);
        }
        let listed = |page: &ListPage| {
            page.issue_groups()
                .into_values()
                .flatten()
                .map(|at| page.issues[at].source.project.as_str().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(page), ["a"]);
        page.issue_filter.hidden_projects = vec!["a".into()];
        assert_eq!(listed(page), ["b"]);
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn rows_of_a_former_remote_go(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::rows_of_a_former_remote_go";
    let Some(fake) = fake_hosts(name) else { return };
    let (page, _window, _data) = read_page(&fake, PageKind::PullRequests, &[("app", "o/r")], cx);
    let done = std::process::Command::new("git")
        .args([
            "remote",
            "set-url",
            "origin",
            "https://github.com/o/other.git",
        ])
        .current_dir(fake.join("app"))
        .status()
        .unwrap();
    assert!(done.success());
    page.update(cx, |page, cx| page.reload(cx));
    cx.run_until_parked();
    page.update(cx, |page, _| {
        assert_eq!(numbers(page), [("o/other".into(), 7)]);
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_reload_waits_for_the_programs_still_running(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::a_reload_waits_for_the_programs_still_running";
    let Some(fake) = fake_hosts(name) else { return };
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    clone(&engine, &fake.join("app"), "o/r");
    let (page, _window) = window_of(engine, PageKind::PullRequests, cx);
    // As many calls as the host is allowed are still running, from a reload now dropped or
    // from the other page.
    let slots = host_slots("github.com");
    let running: Vec<Slot> = (0..LANES)
        .map(|_| {
            slots.take.try_send(()).unwrap();
            Slot(slots.free.clone())
        })
        .collect();
    page.update(cx, |page, cx| page.reload(cx));
    cx.run_until_parked();
    assert_eq!(calls(&fake), "");
    drop(running);
    cx.run_until_parked();
    assert_eq!(lists(&fake, "o/r"), 1, "{}", calls(&fake));
}

#[gpui_kit::test]
fn a_call_holds_its_permit_while_it_runs(cx: &mut TestAppContext) {
    let (page, _window, _data) = open(PageKind::PullRequests, cx);
    let lane = Lane {
        page: page.downgrade(),
        slots: Slots::new(),
    };
    let (held, after) = (lane.slots.free.clone(), lane.slots.free.clone());
    let seen = Rc::new(std::cell::Cell::new(0));
    let out = seen.clone();
    cx.update(|app| {
        app.spawn(async move |cx| out.set(lane.run(cx, move || held.len()).await))
            .detach();
    });
    cx.run_until_parked();
    assert_eq!((seen.get(), after.len()), (1, 0));
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_change_reads_only_its_repository(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::a_change_reads_only_its_repository";
    let Some(fake) = fake_hosts(name) else { return };
    let clones = [("first", "o/r"), ("other", "o/other")];
    let (page, window, _data) = read_page(&fake, PageKind::PullRequests, &clones, cx);
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| {
            let at = page
                .prs
                .iter()
                .position(|entry| entry.repo.path == "o/other")
                .unwrap();
            page.pick(at, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    forget_calls(&fake);
    let view = page.update(cx, |page, _| page.detail.as_ref().unwrap().view.clone());
    view.update(cx, |_, cx| cx.emit(PrViewEvent::Changed(7)));
    cx.run_until_parked();
    assert_eq!(
        (lists(&fake, "o/r"), lists(&fake, "o/other")),
        (0, 1),
        "{}",
        calls(&fake)
    );
    page.update(cx, |page, _| assert_eq!(page.prs.len(), 2));
}

#[cfg(unix)]
#[gpui_kit::test]
fn refresh_on_issues_reads_the_open_issue_again(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::refresh_on_issues_reads_the_open_issue_again";
    let Some(fake) = fake_hosts(name) else { return };
    let (page, window, _data) = read_page(&fake, PageKind::Issues, &[("app", "o/r")], cx);
    cx.update_window(window.into(), |_, window, app| {
        page.update(app, |page, cx| page.pick_issue(0, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    forget_calls(&fake);
    click("page-refresh", window, cx);
    let calls = calls(&fake);
    assert!(calls.contains("repos/o/r/issues/3\n"), "{calls}");
    assert!(!calls.contains("pr view"), "{calls}");
}

#[gpui_kit::test]
fn only_the_rows_near_the_viewport_are_built(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, cx| {
        page.prs = (1..=1500).map(|n| entry("o/r", n, "OPEN")).collect();
        page.drawn = 0;
        cx.notify();
    });
    draw(window, cx);
    page.update(cx, |page, _| {
        assert_eq!(page.shown.len(), 1500);
        assert!(page.drawn > 0 && page.drawn < 400, "{}", page.drawn);
    });
}

#[test]
fn a_row_offers_what_its_state_allows() {
    assert_eq!(quick_actions("OPEN", false), [Quick::Close, Quick::Merge]);
    assert_eq!(quick_actions("OPEN", true), [Quick::Close, Quick::Ready]);
    assert_eq!(quick_actions("CLOSED", false), [Quick::Reopen]);
    assert_eq!(quick_actions("MERGED", false), []);
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_row_button_asks_before_it_runs(cx: &mut TestAppContext) {
    let name = "pr_view::page::tests::a_row_button_asks_before_it_runs";
    let Some(fake) = fake_hosts(name) else { return };
    let (page, window, _data) = read_page(&fake, PageKind::PullRequests, &[("app", "o/r")], cx);
    page.update(cx, |page, cx| {
        page.prs[0].row.info.state = "CLOSED".into();
        page.speed = true;
        cx.notify();
    });
    forget_calls(&fake);
    // Shift stays held over the list.
    let press = |cx: &mut TestAppContext| {
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            window.click_with_modifiers(("pr-row-reopen", 0usize), Modifiers::shift(), app);
        })
        .unwrap();
        cx.run_until_parked();
    };
    press(cx);
    assert!(!calls(&fake).contains("pr reopen"), "asked first");
    press(cx);
    let calls = calls(&fake);
    assert!(calls.contains("pr reopen 7 -R github.com/o/r"), "{calls}");
}

#[gpui_kit::test]
fn authors_and_labels_are_counted_and_the_most_used_lead(cx: &mut TestAppContext) {
    let (page, _window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, _| {
        let by = |number, author: &str, state: &str, labels: &[&str]| {
            let mut entry = entry("o/r", number, state);
            entry.row.author = author.into();
            entry.row.labels = labels
                .iter()
                .map(|name| (name.to_string(), String::new()))
                .collect();
            entry
        };
        page.prs = vec![
            by(1, "ana", "OPEN", &["bug"]),
            by(2, "bo", "OPEN", &["ui"]),
            by(3, "bo", "OPEN", &["ui", "bug"]),
            by(4, "cy", "MERGED", &["ui"]),
        ];
        page.pr_filter.labels = vec!["gone".into()];
        let facets = page.facets();
        let of = |list: &[(&str, usize)]| -> Vec<(String, usize)> {
            list.iter().map(|(n, c)| (n.to_string(), *c)).collect()
        };
        assert_eq!(facets.authors, of(&[("cy", 1), ("bo", 2), ("ana", 1)]));
        assert_eq!(facets.labels, of(&[("ui", 3), ("bug", 2), ("gone", 0)]));
    });
}

/// Presses `keys`, then draws what they changed.
fn press(keys: &str, window: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.simulate_keystrokes(window.into(), keys);
    cx.run_until_parked();
    draw(window, cx);
}

fn listed(name: &str, window: WindowHandle<Root>, cx: &mut TestAppContext) -> bool {
    let mut listed = false;
    cx.update_window(window.into(), |_, window, _| {
        listed = gpui_kit::base::test_support::snapshots(window)
            .iter()
            .any(|element| element.label() == Some(name));
    })
    .unwrap();
    listed
}

#[gpui_kit::test]
fn the_author_and_labels_rows_open_a_search_that_narrows_the_list(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::PullRequests, cx);
    page.update(cx, |page, cx| {
        let mut first = entry("o/r", 1, "MERGED");
        first.row.author = "ana".into();
        first.row.labels = (0..1000)
            .map(|n| (format!("label-{n:04}"), String::new()))
            .collect();
        let mut second = entry("o/r", 2, "OPEN");
        second.row.author = "bo".into();
        page.prs = vec![first, second];
        cx.notify();
    });
    // "Filters", past State and Involvement to Author.
    click("pr-filters", window, cx);
    draw(window, cx);
    press("down down down enter", window, cx);
    draw(window, cx);
    page.update(cx, |page, _| {
        let picker = page.picker.as_ref().expect("the author picker is open");
        assert_eq!(picker.which, picker::Which::Author);
    });
    assert!(listed("Anyone, picked", window, cx));
    assert!(listed("ana", window, cx));
    cx.simulate_input(window.into(), "bo");
    cx.run_until_parked();
    draw(window, cx);
    assert!(!listed("ana", window, cx), "the search narrows");
    assert!(!listed("Anyone", window, cx));
    press("enter", window, cx);
    page.update(cx, |page, _| {
        assert_eq!(page.pr_filter.author.as_deref(), Some("bo"));
        assert!(page.picker.is_none(), "one author closes the picker");
    });

    page.update(cx, |page, cx| page.narrow_prs(cx, |f| f.author = None));
    click("pr-filters", window, cx);
    draw(window, cx);
    press("down down down down enter", window, cx);
    draw(window, cx);
    // Of a thousand labels only those in view are built.
    assert!(listed("label-0000", window, cx));
    assert!(!listed("label-0900", window, cx));
    cx.simulate_input(window.into(), "label-0900");
    cx.run_until_parked();
    draw(window, cx);
    press("enter", window, cx);
    page.update(cx, |page, _| {
        assert_eq!(page.pr_filter.labels, ["label-0900"]);
        assert!(page.picker.is_some(), "several labels can be picked");
    });
    draw(window, cx);
    assert!(listed("label-0900, picked", window, cx));
    press("escape", window, cx);
    page.update(cx, |page, _| {
        assert!(page.picker.is_none());
        assert_eq!(page.pr_filter.labels, ["label-0900"]);
        // As an older filter may have kept it.
        page.pr_filter.labels = vec!["LABEL-0900".into()];
    });

    click("pr-filters", window, cx);
    draw(window, cx);
    press("down down down down enter", window, cx);
    draw(window, cx);
    cx.simulate_input(window.into(), "label-0900");
    cx.run_until_parked();
    draw(window, cx);
    press("enter", window, cx);
    page.update(cx, |page, _| {
        assert!(page.pr_filter.labels.is_empty(), "case does not count");
    });
    // Only the window in front is told where the keys go.
    cx.update_window(window.into(), |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    draw(window, cx);
    press("tab", window, cx);
    draw(window, cx);
    page.update(cx, |page, _| {
        assert!(page.picker.is_none(), "Tab leaves it")
    });
}

#[gpui_kit::test]
fn the_issue_pickers_search_what_the_page_read(cx: &mut TestAppContext) {
    let (page, window, _data) = open(PageKind::Issues, cx);
    page.update(cx, |page, cx| {
        let people = ["ana", "bo"].map(|name| perihelion_git::Person {
            id: name.into(),
            name: name.into(),
        });
        let choices = IssueChoices {
            labels: vec!["bug".into(), "ui".into()],
            people: people.into(),
        };
        page.choices.insert("o/r".into(), choices);
        cx.notify();
    });
    // Past State and Involvement: Labels, then Assignee.
    click("issue-filters", window, cx);
    draw(window, cx);
    press("down down down down enter", window, cx);
    draw(window, cx);
    page.update(cx, |page, _| {
        let picker = page.picker.as_ref().expect("the assignee picker is open");
        assert_eq!(picker.which, picker::Which::Assignee);
    });
    cx.simulate_input(window.into(), "bo");
    cx.run_until_parked();
    draw(window, cx);
    press("enter", window, cx);
    page.update(cx, |page, _| {
        assert_eq!(page.issue_filter.assignee.as_deref(), Some("bo"));
        assert!(page.picker.is_none());
    });
}

#[test]
fn a_menu_row_says_what_is_picked_and_the_author_picked_leads() {
    use picker::Which;
    let one = ["bug".to_string()];
    let two = ["bug".to_string(), "ui".to_string()];
    assert_eq!(Which::Author.said(&[]), "Anyone");
    assert_eq!(Which::Labels.said(&[]), "Any");
    assert_eq!(Which::Labels.said(&one), "1 selected");
    assert_eq!(Which::IssueLabels.said(&one), "bug");
    assert_eq!(Which::IssueLabels.said(&two), "2 labels");
}
