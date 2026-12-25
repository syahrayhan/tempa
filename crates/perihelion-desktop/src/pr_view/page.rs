//! The "Pull requests" and "Issues" pages over every project, as T3 Code has them: a list of
//! what belongs to all of them, and beside it the one picked, shown by a [`PrView`] of that
//! project's own folder.
//!
//! Repositories are read a few at a time for each host, so a slow host holds back only itself.
//! What was read is kept and shown at once on the next visit. Leaving the page drops the
//! reads not yet started.

mod filters;
mod issues;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, InputState},
    list::ListItem,
    resizable::{h_resizable, resizable_panel},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::{
    Engine, IssueListFilter, PageSource, PrEntry, PrGroup, PrListFilter, PrListSort,
    SavedIssueView, SavedPrView, Viewers, group_prs,
};
use perihelion_git::{
    IssueChoices, IssueInfo, PrAction, PrHost, PullRequestInfo, RepoId, StackPlace,
};

use super::{PrLayout, PrView, PrViewEvent, age, error_text, open_link};
use crate::motion::Button;
use crate::theme;

use issues::IssueEntry;
pub(crate) use issues::IssueKey;

/// How many pull requests each repository is first asked for; "Load more" adds as many.
const PR_PAGE: usize = 30;
/// The same for issues.
const ISSUE_PAGE: usize = 50;
/// Reads running at once on one host.
const LANES: usize = 3;

/// Which of the two pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageKind {
    PullRequests,
    Issues,
}

impl PageKind {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::PullRequests => "Pull requests",
            Self::Issues => "Issues",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::PullRequests => "pull requests",
            Self::Issues => "issues",
        }
    }
}

/// What a page asks of its owner. Each names the project it is about.
#[derive(Clone, Debug)]
pub enum PageEvent {
    /// The user asked to leave the page.
    Close,
    /// A pull request was checked out into `folder`.
    CheckedOut(PathBuf),
    /// Text for the composer of a chat of `project`, working in `folder`. Never sent.
    AddToChat {
        project: ProjectId,
        folder: PathBuf,
        text: String,
    },
    StartFromIssue {
        project: ProjectId,
        issue: Box<IssueInfo>,
    },
    StartFromTrackerIssue {
        project: ProjectId,
        account: String,
        key: String,
    },
    LinkToThread {
        project: ProjectId,
        url: String,
        title: String,
    },
    /// Something was changed on a host from the page.
    Changed,
}

/// One thing to read.
enum Job {
    Repository(PageSource, RepoId),
    Tracker(PageSource, String),
}

/// What a read of one repository gave.
struct Read {
    repo: RepoId,
    prs: Vec<PrEntry>,
    places: HashMap<u64, StackPlace>,
}

/// The view that shows what was picked, for the folder it works in.
struct Detail {
    source: PageSource,
    view: Entity<PrView>,
    _events: Subscription,
}

/// Rows being dragged over to close them.
struct Sweep {
    /// The row pressed.
    anchor: (RepoId, u64),
    /// What closes on release: the list may be read again meanwhile.
    rows: Vec<CloseTarget>,
    _escape: Subscription,
}

/// A pull request to close, named whole: a number alone names none.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CloseTarget {
    folder: PathBuf,
    repo: RepoId,
    number: u64,
}

/// The name being typed for a new view, or for the one at `rename`.
struct Naming {
    rename: Option<String>,
}

pub struct ListPage {
    engine: Engine,
    pub(crate) kind: PageKind,

    pr_filter: PrListFilter,
    issue_filter: IssueListFilter,
    search: Entity<InputState>,
    saved_prs: Vec<SavedPrView>,
    saved_issues: Vec<SavedIssueView>,
    name: Entity<InputState>,
    naming: Option<Naming>,
    selected_view: Option<String>,
    /// Why a save or a close did not work.
    notice: Option<SharedString>,

    sources: Vec<PageSource>,
    prs: Vec<PrEntry>,
    places: HashMap<(String, u64), StackPlace>,
    viewers: Viewers,
    issues: Vec<IssueEntry>,
    /// Labels and people of each place, read once.
    choices: BTreeMap<String, IssueChoices>,
    /// Why a folder or tracker could not be read, by what names it.
    problems: BTreeMap<String, String>,
    /// Repositories the last reads of which the host answered for this filter.
    answered: HashSet<String>,
    /// The repositories some folder is reading, so that each is read once.
    claimed: HashSet<String>,
    limit: usize,
    /// A host gave as many as it was asked for.
    more: bool,
    /// Reads still to come.
    pending: usize,
    revision: u64,
    _lanes: Vec<Task<()>>,

    /// Headings folded shut.
    folded: HashSet<String>,
    selected: Option<(RepoId, u64)>,
    selected_issue: Option<IssueKey>,
    detail: Option<Detail>,
    /// Views that were left with something typed or running.
    parked: Vec<Detail>,
    new_issue: bool,

    /// The rows on screen, in order.
    shown: Vec<usize>,
    /// Shift is held over the list, so rows offer "Close".
    speed: bool,
    sweep: Option<Sweep>,
    closing: bool,
    _search: Subscription,
    #[cfg(test)]
    pub(crate) hold_trackers: bool,
}

impl EventEmitter<PageEvent> for ListPage {}

fn key(repo: &RepoId) -> String {
    repo.slug().to_ascii_lowercase()
}

/// A source with where its folder's `origin` points, or why that cannot be told.
type Located = (PageSource, Result<Option<RepoId>, String>);

/// Looks up each source's `origin`. Blocking.
fn locate(sources: Vec<PageSource>) -> Vec<Located> {
    sources
        .into_iter()
        .map(|source| {
            let found = match perihelion_git::origin_repo(&source.folder) {
                Some(repo) => Ok(Some(repo)),
                None => match perihelion_git::origin_alias_refusal(&source.folder) {
                    Some(why) => Err(why),
                    None => Ok(None),
                },
            };
            (source, found)
        })
        .collect()
}

/// The pull requests of `repo`, with their places in stacks. Blocking.
fn read_prs(
    source: PageSource,
    repo: RepoId,
    filter: &PrListFilter,
    limit: usize,
) -> Result<Read, String> {
    let rows = perihelion_git::list_pr_rows(
        &source.folder,
        &repo,
        filter.state.as_str(),
        &filter.query,
        limit,
        filter.sort == PrListSort::Updated,
    )
    .map_err(error_text)?;
    let numbers: Vec<u64> = rows.iter().map(|row| row.info.number).collect();
    // The list reads without them.
    let places = perihelion_git::pr_stack_places(&source.folder, &repo, &numbers)
        .inspect_err(|error| log::warn!("could not read the stacks of the list: {error}"))
        .unwrap_or_default();
    let prs = rows
        .into_iter()
        .map(|row| PrEntry {
            source: source.clone(),
            repo: repo.clone(),
            row,
        })
        .collect();
    Ok(Read { repo, prs, places })
}

impl ListPage {
    pub fn new(
        engine: Engine,
        kind: PageKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(match kind {
                PageKind::PullRequests => "Search pull requests",
                PageKind::Issues => "Search issues",
            })
        });
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(match kind {
                PageKind::PullRequests => "PRs Requesting My Review",
                PageKind::Issues => "Issues Assigned to Me",
            })
        });
        let _search = cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let query = search.read(cx).value().trim().to_string();
                this.search_for(query, cx);
            }
        });
        let settings = engine.settings().unwrap_or_default();
        let pr_filter = settings.pull_request_filter;
        let issue_filter = settings.issue_filter;
        let query = match kind {
            PageKind::PullRequests => pr_filter.query.clone(),
            PageKind::Issues => issue_filter.query.clone(),
        };
        search.update(cx, |input, cx| input.set_value(query, window, cx));
        Self {
            engine,
            kind,
            pr_filter,
            issue_filter,
            search,
            saved_prs: settings.pull_request_views,
            saved_issues: settings.issue_views,
            name,
            naming: None,
            selected_view: None,
            notice: None,
            sources: Vec::new(),
            prs: Vec::new(),
            places: HashMap::new(),
            viewers: Viewers::new(),
            issues: Vec::new(),
            choices: BTreeMap::new(),
            problems: BTreeMap::new(),
            answered: HashSet::new(),
            claimed: HashSet::new(),
            limit: match kind {
                PageKind::PullRequests => PR_PAGE,
                PageKind::Issues => ISSUE_PAGE,
            },
            more: false,
            pending: 0,
            revision: 0,
            _lanes: Vec::new(),
            folded: HashSet::new(),
            selected: None,
            selected_issue: None,
            detail: None,
            parked: Vec::new(),
            new_issue: false,
            shown: Vec::new(),
            speed: false,
            sweep: None,
            closing: false,
            _search,
            #[cfg(test)]
            hold_trackers: false,
        }
    }

    /// Whether something typed in a column of the page would be lost with the window.
    pub(crate) fn has_unsaved_text(&self, cx: &App) -> bool {
        self.columns()
            .any(|detail| detail.view.read(cx).has_unsaved_text(cx))
    }

    fn columns(&self) -> impl Iterator<Item = &Detail> {
        self.detail.iter().chain(&self.parked)
    }

    /// The folders the columns work in.
    pub(crate) fn folders(&self) -> impl Iterator<Item = &Path> {
        self.columns().map(|detail| detail.source.folder.as_path())
    }

    /// Drops the reads not yet started; what was read stays.
    pub(crate) fn stop(&mut self) {
        if self.pending > 0 {
            self.revision += 1;
            self.pending = 0;
            self._lanes = Vec::new();
        }
    }

    /// Reads every listed project's repository again. Rows on screen stay until their
    /// repository answers.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        let revision = self.revision;
        self.answered.clear();
        self.claimed.clear();
        self.more = false;
        // One for the folders still being looked up.
        self.pending = 1;
        let engine = self.engine.clone();
        self._lanes = vec![cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let sources = engine.page_sources().map_err(|error| error.to_string())?;
                    Ok::<_, String>(locate(sources))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision {
                    this.start_lanes(found, cx);
                }
            });
        })];
        cx.notify();
    }

    /// Queues what there is to read by host, and reads each queue a few at a time.
    fn start_lanes(&mut self, found: Result<Vec<Located>, String>, cx: &mut Context<Self>) {
        self.pending = 0;
        self.problems.clear();
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                self.problems.insert("Projects".into(), error);
                Vec::new()
            }
        };
        self.sources = found.iter().map(|(source, _)| source.clone()).collect();
        // What belongs to a project no longer listed goes.
        let listed = |source: &PageSource| self.sources.contains(source);
        self.prs.retain(|entry| listed(&entry.source));
        self.issues.retain(|entry| listed(&entry.source));

        let mut queues: BTreeMap<String, VecDeque<Job>> = BTreeMap::new();
        let mut projects = HashSet::new();
        for (source, repo) in found {
            if self.kind == PageKind::Issues && projects.insert(source.project.clone()) {
                match self.engine.tracker_binding(&source.project) {
                    Ok(Some(binding)) => queues
                        .entry(format!("tracker {}", binding.account))
                        .or_default()
                        .push_back(Job::Tracker(source.clone(), binding.account)),
                    Ok(None) => {}
                    Err(error) => {
                        self.problems
                            .insert(source.project_name.clone(), error.to_string());
                    }
                }
            }
            match repo {
                Ok(Some(repo)) => queues
                    .entry(repo.domain.to_ascii_lowercase())
                    .or_default()
                    .push_back(Job::Repository(source, repo)),
                Ok(None) => {}
                Err(error) => {
                    self.problems.insert(source.project_name, error);
                }
            }
        }
        for queue in queues.into_values() {
            self.pending += queue.len();
            let lanes = LANES.min(queue.len());
            let queue = Rc::new(RefCell::new(queue));
            for _ in 0..lanes {
                let lane = self.lane(queue.clone(), cx);
                self._lanes.push(lane);
            }
        }
        cx.notify();
    }

    fn lane(&self, queue: Rc<RefCell<VecDeque<Job>>>, cx: &mut Context<Self>) -> Task<()> {
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            loop {
                let Some(job) = queue.borrow_mut().pop_front() else {
                    return;
                };
                let done = match job {
                    Job::Repository(source, origin) => {
                        Self::read_repository(&this, cx, source, origin).await
                    }
                    Job::Tracker(source, account) => {
                        Self::read_tracker(&this, cx, source, account).await
                    }
                };
                let counted = this.update(cx, |this, cx| {
                    if this.revision == revision {
                        this.pending = this.pending.saturating_sub(1);
                        cx.notify();
                    }
                });
                if done.is_none() || counted.is_err() {
                    return;
                }
            }
        })
    }

    /// Reads one folder's repository and takes in what came. `None` when the page is gone.
    async fn read_repository(
        this: &gpui_kit::WeakEntity<Self>,
        cx: &mut gpui_kit::AsyncApp,
        source: PageSource,
        origin: RepoId,
    ) -> Option<()> {
        let folder = source.folder.clone();
        // A fork's page is its parent's, which only the host says.
        let repo = cx
            .background_spawn(async move { perihelion_git::page_repo(&folder).map_err(error_text) })
            .await;
        let repo = match repo {
            Ok(Some(repo)) => repo,
            // The host's program is not installed.
            Ok(None) => return Some(()),
            Err(error) => {
                return this
                    .update(cx, |this, cx| this.failed(&origin.path, error, cx))
                    .ok();
            }
        };
        let asked = this
            .update(cx, |this, _| {
                this.claimed.insert(key(&repo)).then(|| {
                    let viewer = (this.kind == PageKind::PullRequests
                        && !this.viewers.contains_key(&repo.domain.to_ascii_lowercase()))
                    .then(|| (source.folder.clone(), repo.clone()));
                    let choices =
                        this.kind == PageKind::Issues && !this.choices.contains_key(&key(&repo));
                    (
                        viewer,
                        choices,
                        this.pr_filter.clone(),
                        this.issue_filter.clone(),
                        this.limit,
                    )
                })
            })
            .ok()?;
        // Another folder of the same repository reads it.
        let Some((viewer, choices, pr_filter, issue_filter, limit)) = asked else {
            return Some(());
        };
        if let Some((folder, of)) = viewer {
            let domain = of.domain.to_ascii_lowercase();
            let login = cx
                .background_spawn(async move { perihelion_git::viewer_login(&folder, &of) })
                .await;
            match login {
                Ok(login) => this
                    .update(cx, |this, _| {
                        this.viewers.insert(domain, login);
                    })
                    .ok()?,
                // The list reads without it; groups by the reader stay empty.
                Err(error) => log::warn!("couldn't read who is signed in: {error}"),
            }
        }
        match this.read_with(cx, |this, _| this.kind).ok()? {
            PageKind::PullRequests => {
                let name = repo.path.clone();
                let read = cx
                    .background_spawn(async move { read_prs(source, repo, &pr_filter, limit) })
                    .await;
                this.update(cx, |this, cx| match read {
                    Ok(read) => this.took_prs(read, limit, cx),
                    Err(error) => this.failed(&name, error, cx),
                })
                .ok()
            }
            PageKind::Issues => {
                Self::read_issues(this, cx, source, repo, issue_filter, choices, limit).await
            }
        }
    }

    /// Shows why something the owner was asked did not happen.
    pub(crate) fn say(&mut self, text: &'static str, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        cx.notify();
    }

    fn failed(&mut self, name: &str, error: String, cx: &mut Context<Self>) {
        self.problems.insert(name.to_string(), error);
        cx.notify();
    }

    fn took_prs(&mut self, read: Read, limit: usize, cx: &mut Context<Self>) {
        let of = key(&read.repo);
        self.problems.remove(&read.repo.path);
        self.more |= read.prs.len() >= limit;
        self.prs.retain(|entry| key(&entry.repo) != of);
        self.places.retain(|(repo, _), _| *repo != of);
        self.places.extend(
            read.places
                .into_iter()
                .map(|(number, place)| ((of.clone(), number), place)),
        );
        self.prs.extend(read.prs);
        self.answered.insert(of);
        cx.notify();
    }

    /// The reader asked: labels and people are read again too.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.choices.clear();
        self.viewers.clear();
        self.reload(cx);
        if let Some(detail) = &self.detail {
            detail.view.update(cx, |view, cx| view.refresh_all(cx));
        }
    }

    fn search_for(&mut self, query: String, cx: &mut Context<Self>) {
        match self.kind {
            PageKind::PullRequests => self.narrow_prs(cx, |filter| filter.query = query),
            PageKind::Issues => self.narrow_issues(cx, |filter| filter.query = query),
        }
    }

    /// Applies `change`, keeps the filter for the next start, and reads again what the
    /// hosts answer differently for.
    fn narrow_prs(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut PrListFilter)) {
        let before = self.pr_filter.clone();
        change(&mut self.pr_filter);
        let filter = self.pr_filter.clone();
        let saved = self
            .engine
            .update_settings(|settings| settings.pull_request_filter = filter);
        if let Err(error) = saved {
            log::warn!("couldn't keep the filter: {error}");
        }
        // Rows of another state would stay under a failed read.
        if before.state != self.pr_filter.state {
            self.prs.clear();
        }
        let asked = |filter: &PrListFilter| {
            (
                filter.state,
                filter.query.clone(),
                filter.sort == PrListSort::Updated,
            )
        };
        if asked(&before) != asked(&self.pr_filter) {
            self.reload(cx);
        }
        cx.notify();
    }

    fn set_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |input, cx| input.set_value(query, window, cx));
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        self.limit += match self.kind {
            PageKind::PullRequests => PR_PAGE,
            PageKind::Issues => ISSUE_PAGE,
        };
        self.reload(cx);
    }

    // --- the column ---

    /// The view of `source`'s folder, made at its first use.
    fn column(
        &mut self,
        source: &PageSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PrView> {
        self.new_issue = false;
        if let Some(detail) = &self.detail
            && detail.source.folder == source.folder
        {
            return detail.view.clone();
        }
        let detail = match self
            .parked
            .iter()
            .position(|parked| parked.source.folder == source.folder)
        {
            Some(at) => self.parked.remove(at),
            None => {
                let (engine, folder) = (self.engine.clone(), source.folder.clone());
                let view = cx.new(|cx| PrView::new(engine, folder, PrLayout::Page, window, cx));
                let _events = cx.subscribe(&view, Self::column_event);
                Detail {
                    source: source.clone(),
                    view,
                    _events,
                }
            }
        };
        let view = detail.view.clone();
        if let Some(left) = self.detail.replace(detail)
            && left.view.read(cx).holds_state(cx)
        {
            self.parked.push(left);
        }
        view
    }

    fn column_event(&mut self, view: Entity<PrView>, event: &PrViewEvent, cx: &mut Context<Self>) {
        let Some(source) = self
            .columns()
            .find(|detail| detail.view == view)
            .map(|detail| detail.source.clone())
        else {
            return;
        };
        let project = source.project;
        match event.clone() {
            PrViewEvent::CheckedOut(_) => cx.emit(PageEvent::CheckedOut(source.folder)),
            PrViewEvent::AddToChat(text) => cx.emit(PageEvent::AddToChat {
                project,
                folder: source.folder,
                text,
            }),
            PrViewEvent::StartFromIssue(issue) => cx.emit(PageEvent::StartFromIssue {
                project,
                issue: Box::new(issue),
            }),
            PrViewEvent::StartFromTrackerIssue { account, key } => {
                cx.emit(PageEvent::StartFromTrackerIssue {
                    project,
                    account,
                    key,
                })
            }
            PrViewEvent::LinkToThread { url, title } => cx.emit(PageEvent::LinkToThread {
                project,
                url,
                title,
            }),
            PrViewEvent::Changed(_) | PrViewEvent::IssuesChanged => {
                self.reload(cx);
                cx.emit(PageEvent::Changed);
            }
            PrViewEvent::Close => cx.emit(PageEvent::Close),
            // The page offers none of these: it has no chat of its own.
            PrViewEvent::SetAutoFix(_)
            | PrViewEvent::FixChecks
            | PrViewEvent::Ship(_)
            | PrViewEvent::SetAutoSendReview(_)
            | PrViewEvent::SendReview
            | PrViewEvent::UpdateBranch
            | PrViewEvent::OpenPage => {}
        }
    }

    /// Shows the pull request at `at` beside the list, in its own project's folder.
    fn pick(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.prs.get(at) else {
            return;
        };
        let (source, repo, number) = (
            entry.source.clone(),
            entry.repo.clone(),
            entry.row.info.number,
        );
        self.selected = Some((repo.clone(), number));
        self.column(&source, window, cx).update(cx, |view, cx| {
            view.show_of(Some(repo), number, cx);
        });
        cx.notify();
    }

    // --- closing several ---

    fn target(&self, at: usize) -> Option<CloseTarget> {
        let entry = self.prs.get(at)?;
        // T3 Code offers it in the GitHub list.
        (entry.repo.host == PrHost::GitHub && entry.row.info.state == "OPEN").then(|| CloseTarget {
            folder: entry.source.folder.clone(),
            repo: entry.repo.clone(),
            number: entry.row.info.number,
        })
    }

    fn swept(&self, repo: &RepoId, number: u64) -> bool {
        self.sweep.as_ref().is_some_and(|sweep| {
            sweep
                .rows
                .iter()
                .any(|row| row.number == number && row.repo.same(repo))
        })
    }

    fn start_sweep(&mut self, pressed: CloseTarget, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let owner = cx.entity().downgrade();
        let escape = cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.key == "escape" {
                let _ = owner.update(cx, |this, cx| {
                    this.sweep = None;
                    cx.notify();
                });
                cx.stop_propagation();
            }
        });
        self.sweep = Some(Sweep {
            anchor: (pressed.repo.clone(), pressed.number),
            rows: vec![pressed],
            _escape: escape,
        });
        cx.notify();
    }

    /// The pointer is on the row `line` places down the list as it is drawn now.
    fn drag_sweep(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(sweep) = self.sweep.as_ref() else {
            return;
        };
        let (repo, number) = sweep.anchor.clone();
        let anchor = self.shown.iter().position(|&at| {
            self.prs
                .get(at)
                .is_some_and(|entry| entry.is(&repo, number))
        });
        let Some(anchor) = anchor else { return };
        let rows: Vec<CloseTarget> = self
            .shown
            .iter()
            .enumerate()
            .filter(|(ix, _)| (anchor.min(line)..=anchor.max(line)).contains(ix))
            .filter_map(|(_, &at)| self.target(at))
            .collect();
        if let Some(sweep) = self.sweep.as_mut()
            && sweep.rows != rows
        {
            sweep.rows = rows;
            cx.notify();
        }
    }

    fn finish_sweep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sweep) = self.sweep.take() {
            self.ask_to_close(sweep.rows, window, cx);
            cx.notify();
        }
    }

    /// Asks once, naming each repository and number, before anything is closed.
    fn ask_to_close(
        &mut self,
        targets: Vec<CloseTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() || self.closing {
            return;
        }
        let owner = cx.entity().downgrade();
        let names: Vec<String> = targets
            .iter()
            .map(|target| format!("{}#{}", target.repo.path, target.number))
            .collect();
        let title = if targets.len() == 1 {
            "Close this pull request?"
        } else {
            "Close these pull requests?"
        };
        let description = format!("{} will be closed without merging.", names.join(", "));
        crate::motion::alert(window, cx, move |alert, _, _| {
            let (owner, targets) = (owner.clone(), targets.clone());
            alert
                .title(title)
                .description(description.clone())
                .confirm()
                .ok_text("Close")
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.close_prs(targets.clone(), cx));
                    true
                })
        });
    }

    fn close_prs(&mut self, targets: Vec<CloseTarget>, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.notice = None;
        cx.spawn(async move |this, cx| {
            let failed = cx
                .background_spawn(async move {
                    let mut failed = Vec::new();
                    for CloseTarget {
                        folder,
                        repo,
                        number,
                    } in targets
                    {
                        let closed =
                            perihelion_git::run_pr_change(&folder, &repo, number, &PrAction::Close);
                        if let Err(error) = closed {
                            failed.push(format!(
                                "Couldn't close {}#{number}: {}",
                                repo.path,
                                error_text(error)
                            ));
                        }
                    }
                    failed
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.closing = false;
                this.notice = (!failed.is_empty()).then(|| failed.join("\n").into());
                this.reload(cx);
                cx.emit(PageEvent::Changed);
            });
        })
        .detach();
        cx.notify();
    }

    // --- drawing ---

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        theme::layout::panel_header(cx)
            .child(
                Button::new("page-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to chat")
                    .tooltip("Back to chat")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PageEvent::Close))),
            )
            .child(div().text_sm().font_medium().child(self.kind.title()))
            .child(div().flex_1())
            .child(
                Button::new("page-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("Refresh")
                    .accessibility_label(format!("Refresh {}", self.kind.noun()))
                    .loading(self.pending > 0)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .into_any_element()
    }

    /// What could not be read, each by its name, above whatever could.
    fn render_problems(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.problems.is_empty() && self.notice.is_none() {
            return None;
        }
        let danger = cx.theme().danger;
        let lines = self
            .notice
            .clone()
            .into_iter()
            .chain(
                self.problems
                    .iter()
                    .map(|(name, error)| format!("{name}: {error}").into()),
            )
            .map(|line: SharedString| div().text_xs().text_color(danger).child(line));
        Some(
            v_flex()
                .id("page-problems")
                .flex_none()
                .max_h(px(96.))
                .overflow_y_scroll()
                .px_3()
                .py_1p5()
                .gap_1()
                .children(lines)
                .into_any_element(),
        )
    }

    /// A spinner while the first rows are read, else why the list is empty.
    fn render_empty(&self, narrowed: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let text: SharedString = if self.pending > 0 {
            format!("Loading {}\u{2026}", self.kind.noun()).into()
        } else if self.sources.is_empty() {
            format!(
                "No projects in this workspace. Add a project, and the {} from its repository \
                 appear here.",
                self.kind.noun()
            )
            .into()
        } else if narrowed {
            "Nothing under these filters".into()
        } else {
            format!(
                "No {noun}. The {noun} of every project in this workspace appear here.",
                noun = self.kind.noun()
            )
            .into()
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_4()
            .when(self.pending > 0, |this| this.child(Spinner::new()))
            .child(div().text_sm().text_center().text_color(muted).child(text))
            .into_any_element()
    }

    fn group_header(&self, label: String, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let folded = self.folded.contains(&label);
        let name = label.clone();
        ListItem::new(SharedString::from(format!("page-group:{label}")))
            .px_3()
            .py_1p5()
            .accessibility_label(format!("{label}, {count}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.folded.remove(&name) {
                    this.folded.insert(name.clone());
                }
                cx.notify();
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .text_xs()
                    .font_medium()
                    .text_color(cx.theme().muted_foreground)
                    .child(label)
                    .child(count.to_string())
                    .child(div().flex_1())
                    .child(if folded { "\u{203a}" } else { "\u{2304}" }),
            )
            .into_any_element()
    }

    fn more_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (self.more && self.pending == 0).then(|| {
            h_flex()
                .justify_center()
                .py_2()
                .child(
                    Button::new("page-more")
                        .outline()
                        .xsmall()
                        .label(format!("Load more {}", self.kind.noun()))
                        .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                )
                .into_any_element()
        })
    }

    /// The groups of the pull requests on screen.
    pub(super) fn pr_groups(&self) -> Vec<PrGroup> {
        // Rows their host has not searched yet are narrowed here meanwhile.
        let searching = !self.pr_filter.query.is_empty() && self.answered.is_empty();
        group_prs(&self.prs, &self.pr_filter, &self.viewers, searching)
    }

    fn render_pr_rows(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.pr_groups();
        self.shown = groups
            .iter()
            .filter(|group| !self.folded.contains(group.label))
            .flat_map(|group| group.rows.iter().copied())
            .collect();
        if groups.is_empty() {
            let narrowed = self.pr_filter
                != PrListFilter {
                    sort: self.pr_filter.sort,
                    ..PrListFilter::default()
                };
            return self.render_empty(narrowed, cx);
        }
        let mut rows = Vec::new();
        let mut line = 0;
        for group in groups {
            if !group.label.is_empty() {
                rows.push(self.group_header(group.label.to_string(), group.rows.len(), cx));
            }
            if self.folded.contains(group.label) {
                continue;
            }
            for at in group.rows {
                rows.push(self.pr_row(at, line, cx));
                line += 1;
            }
        }
        rows.extend(self.more_button(cx));
        v_flex()
            .id("page-list")
            .size_full()
            .overflow_y_scroll()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.speed != event.modifiers.shift {
                    this.speed = event.modifiers.shift;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.speed {
                    this.speed = false;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish_sweep(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish_sweep(window, cx)),
            )
            .children(rows)
            .into_any_element()
    }

    fn pr_row(&self, at: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.prs[at];
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let row = &entry.row;
        let number = row.info.number;
        let PullRequestInfo {
            title,
            state,
            head_branch,
            base_branch,
            ..
        } = &row.info;
        let open = state == "OPEN";
        let swept = self.swept(&entry.repo, number);
        let selected = swept
            || self
                .selected
                .as_ref()
                .is_some_and(|(repo, shown)| entry.is(repo, *shown));
        let close = self
            .target(at)
            .filter(|_| self.speed || swept)
            .map(|target| self.close_button(line, target, cx));
        let mut marks: Vec<String> = Vec::new();
        match state.as_str() {
            "MERGED" => marks.push("Merged".into()),
            "CLOSED" => marks.push("Closed".into()),
            _ => {}
        }
        if row.info.is_draft && open {
            marks.push("Draft".into());
        }
        if row.conflicting && open {
            marks.push("Conflicts".into());
        }
        marks.extend(match row.review {
            Some(perihelion_git::ReviewDecision::Approved) => Some("Approved".into()),
            Some(perihelion_git::ReviewDecision::ChangesRequested) => {
                Some("Changes requested".into())
            }
            Some(perihelion_git::ReviewDecision::ReviewRequired) => Some("Review required".into()),
            None => None,
        });
        marks.extend(match row.checks {
            Some(perihelion_git::ChecksState::Passing) => Some("Checks passing".into()),
            Some(perihelion_git::ChecksState::Failing) => Some("Checks failing".into()),
            Some(perihelion_git::ChecksState::Pending) => Some("Checks running".into()),
            None => None,
        });
        if let Some(place) = self.places.get(&(key(&entry.repo), number)) {
            marks.push(format!("Stack {}/{}", place.position, place.size));
        }
        marks.extend(row.labels.iter().map(|(name, _)| name.clone()));
        let when = age(&row.updated_at);
        let facts = [
            entry.source.project_name.as_str(),
            entry.repo.path.as_str(),
            row.author.as_str(),
            when.as_str(),
        ]
        .into_iter()
        .filter(|fact| !fact.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
        let item = ListItem::new(SharedString::from(format!(
            "pr-row:{}#{number}",
            key(&entry.repo)
        )))
        .selected(selected)
        .px_3p5()
        .py_2p5()
        .w_full()
        .min_w_0()
        .accessibility_label(format!("#{number} {title}, {}", entry.repo.path))
        .on_click(cx.listener(move |this, _, window, cx| this.pick(at, window, cx)))
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(format!("#{number}")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .truncate()
                                .child(title.clone()),
                        ),
                )
                .child(div().text_xs().truncate().text_color(muted).child(facts))
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .font_family(mono)
                        .text_color(muted)
                        .child(format!("{head_branch} \u{2192} {base_branch}")),
                )
                .when(!marks.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(marks.join(" \u{b7} ")),
                    )
                }),
        );
        h_flex()
            .id(("page-row-line", line))
            .w_full()
            .min_w_0()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .on_mouse_move(cx.listener(move |this, _, _, cx| this.drag_sweep(line, cx)))
            .child(div().flex_1().min_w_0().child(item))
            .children(close)
            .into_any_element()
    }

    /// The row's "Close", shown while Shift is held or the row is under the drag.
    fn close_button(&self, line: usize, target: CloseTarget, cx: &mut Context<Self>) -> AnyElement {
        let pressed = target.clone();
        let label = format!("Close #{}", target.number);
        div()
            .flex_none()
            .pr_2()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.start_sweep(pressed.clone(), cx)),
            )
            .child(
                Button::new(("pr-close", line))
                    .outline()
                    .danger()
                    .xsmall()
                    .label("Close")
                    .accessibility_label(label)
                    .tooltip("Close, or drag across rows to close several")
                    .disabled(self.closing)
                    // A pointer press is the drag's; this is the keyboard.
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if matches!(event, ClickEvent::Keyboard(_)) {
                            this.ask_to_close(vec![target.clone()], window, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn render_column(&self, cx: &mut Context<Self>) -> AnyElement {
        let picked = match self.kind {
            PageKind::PullRequests => self.selected.is_some(),
            PageKind::Issues => self.selected_issue.is_some() || self.new_issue,
        };
        match &self.detail {
            Some(detail) if picked => detail.view.clone().into_any_element(),
            _ => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(match self.kind {
                    PageKind::PullRequests => "Select a pull request",
                    PageKind::Issues => "Select an issue",
                })
                .into_any_element(),
        }
    }
}

/// Opens `url` in the browser.
fn open_in_browser(url: &str) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let url = url.to_string();
    move |_, _, cx| open_link(&url, cx)
}

impl Render for ListPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = match self.kind {
            PageKind::PullRequests => self.render_pr_rows(cx),
            PageKind::Issues => self.render_issue_rows(cx),
        };
        let filters = match self.kind {
            PageKind::PullRequests => self.pr_bar(cx),
            PageKind::Issues => self.issue_bar(cx),
        };
        let list = v_flex()
            .size_full()
            .min_h_0()
            .child(filters)
            .children(self.render_problems(cx))
            .child(div().flex_1().min_h_0().child(rows));
        let column = self.render_column(cx);
        v_flex()
            .id("list-page")
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("page-panes")
                        .child(
                            resizable_panel()
                                .size(px(360.))
                                .size_range(px(260.)..px(560.))
                                .child(list),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(360.)..px(4000.))
                                .child(column),
                        ),
                ),
            )
    }
}
