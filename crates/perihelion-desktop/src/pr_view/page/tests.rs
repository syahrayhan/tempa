use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext, WindowHandle, base::Root, px, size};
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
  "repo view"*) printf '{"url":"%s"}' "$(git remote get-url origin | sed 's/\.git$//')" ;;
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
        .env("PATH", format!("{}:{path}", tmp.path().display()))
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
            assert_eq!(page.selected, Some((repo("o/other"), 7)));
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
