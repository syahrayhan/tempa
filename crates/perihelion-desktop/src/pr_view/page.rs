//! The "Pull requests" and "Issues" pages over every project, as T3 Code has them: a list of
//! what belongs to all of them, and beside it the one picked, shown by a [`PrView`] of that
//! project's own folder.
//!
//! Repositories are read a few at a time for each host, so a slow host holds back only itself.
//! What was read is kept and shown at once on the next visit. Leaving the page drops the
//! reads not yet started. Only the lines of the list near the viewport are drawn.

mod filters;
mod issues;
mod panel;
mod picker;
mod rows;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Icon, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, MouseButton,
    MouseMoveEvent, ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::{
    Engine, IssueListFilter, PageSource, PrEntry, PrGroup, PrListFilter, PrListSort,
    SavedIssueView, SavedPrView, Viewers, choose_merge_method, group_prs, partial_matches,
};
use perihelion_git::{IssueChoices, IssueInfo, PrAction, PrHost, RepoId, StackPlace};

use super::confirm::{ARMED_FOR, Confirm};
use super::create::CLI_HINT;
use super::{PrLayout, PrView, PrViewEvent, error_text, open_link};
use crate::motion::Button;
use crate::theme;

pub(crate) use issues::IssueKey;
use issues::{IssueEntry, IssueSource};
pub(crate) use panel::PanelState;
use panel::{Opened, Tab};
pub(crate) use rows::link_entries;

/// How many pull requests each repository is first asked for; "Load more" adds as many.
const PR_PAGE: usize = 30;
/// The same for issues.
const ISSUE_PAGE: usize = 50;
/// Programs running at once for one host.
const LANES: usize = 3;
/// A search is sent when nothing was typed for this long.
const TYPING_RESTS: Duration = Duration::from_millis(400);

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
    Repository(PageSource),
    Tracker(PageSource, String),
}

/// Where a folder's `origin` points.
enum Origin {
    Repository(RepoId),
    /// No `origin`.
    Nothing,
    /// A host that is not read here.
    Unsupported,
    /// Why it cannot be told.
    Refused(String),
}

/// The running-program permits of one host. A permit is held by the call itself, so a reload
/// that drops its tasks does not free it while the program still runs.
#[derive(Clone)]
struct Slots {
    take: async_channel::Sender<()>,
    free: async_channel::Receiver<()>,
}

struct Slot(async_channel::Receiver<()>);

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = self.0.try_recv();
    }
}

impl Slots {
    fn new() -> Self {
        let (take, free) = async_channel::bounded(LANES);
        Self { take, free }
    }

    async fn hold(&self) -> Slot {
        // Never closed: this holds both ends.
        let _ = self.take.send(()).await;
        Slot(self.free.clone())
    }
}

/// The permits of `host`, one set for every page.
fn host_slots(host: &str) -> Slots {
    static HOSTS: LazyLock<Mutex<HashMap<String, Slots>>> = LazyLock::new(Mutex::default);
    HOSTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(host.to_string())
        .or_insert_with(Slots::new)
        .clone()
}

/// What a lane reads for, and the permits of the host it reads.
struct Lane {
    page: gpui_kit::WeakEntity<ListPage>,
    slots: Slots,
}

impl Lane {
    /// Runs `call` off the UI thread under one of the host's permits.
    async fn run<T: Send + 'static>(
        &self,
        cx: &mut gpui_kit::AsyncApp,
        call: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let slot = self.slots.hold().await;
        cx.background_spawn(async move {
            let _slot = slot;
            call()
        })
        .await
    }
}

/// One line of the list, by what it shows: a change here is what has to be measured again.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    /// The search, sorts and filters, which scroll with the rows.
    Bar,
    Problems,
    Group(String, usize),
    PullRequest {
        of: String,
        number: u64,
    },
    Issue {
        name: String,
    },
    /// Rows still being read, when there are none yet.
    Ghosts,
    Empty {
        narrowed: bool,
    },
    More,
    /// The room under the last line.
    End,
}

/// A line and the place of its row: in the rows read, and among the rows of the list.
#[derive(Clone, Debug)]
struct Placed {
    line: Line,
    at: usize,
    row: usize,
}

impl Placed {
    fn other(line: Line) -> Self {
        Self {
            line,
            at: 0,
            row: 0,
        }
    }
}

/// The buttons a row offers while Shift is held, as in T3 Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quick {
    Close,
    Merge,
    Ready,
    Reopen,
}

/// Those that fit the pull request's state.
fn quick_actions(state: &str, draft: bool) -> &'static [Quick] {
    match state {
        "MERGED" => &[],
        "CLOSED" => &[Quick::Reopen],
        _ if draft => &[Quick::Close, Quick::Ready],
        _ => &[Quick::Close, Quick::Merge],
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Spans {
    hosts: bool,
    places: bool,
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
    /// Repositories the host answered, each with the search it answered for.
    answered: HashMap<String, String>,
    /// The folders each repository was found in, in the sidebar's order.
    found_in: HashMap<String, Vec<PageSource>>,
    /// The rows of each repository as last read without a search.
    loaded: HashMap<String, Vec<PrEntry>>,
    /// Something was read since the last reload began.
    read_any: bool,
    /// Repositories and trackers being read again after a change.
    rereads: HashMap<String, Task<()>>,
    /// The repositories some folder is reading, so that each is read once.
    claimed: HashSet<String>,
    limit: usize,
    /// A host gave as many as it was asked for.
    more: bool,
    /// Reads still to come.
    pending: usize,
    revision: u64,
    _lanes: Vec<Task<()>>,

    /// The search picker open under "Filters".
    picker: Option<picker::FilterPicker>,
    /// Headings folded shut.
    folded: HashSet<String>,
    /// What was opened from the list, in order, and which of them is on show.
    tabs: Vec<Tab>,
    active: Option<usize>,
    strip: ScrollHandle,
    /// Read by the workspace, which draws the panel.
    pub(crate) panel: Rc<Cell<PanelState>>,
    detail: Option<Detail>,
    /// Views that were left with something typed or running.
    parked: Vec<Detail>,
    /// The list's own width, as last drawn.
    width: Pixels,
    /// The bar is scrolled away, so the header has the search and the filters used most.
    condensed: bool,
    /// Whether the rows come from several hosts or places, so that each says its own.
    spans: Spans,
    /// The search typed last, sent once the typing rests.
    typing: Task<()>,

    /// The rows of the list, in order.
    shown: Vec<usize>,
    lines: Vec<Placed>,
    list: ListState,
    /// The row button pressed once, and the pull request and head commit it was pressed for.
    confirm: Confirm,
    confirming: Option<(RepoId, u64, String)>,
    /// Shift is held over the list, so rows offer "Close".
    speed: bool,
    sweep: Option<Sweep>,
    closing: bool,
    _search: Subscription,
    #[cfg(test)]
    pub(crate) hold_trackers: bool,
    /// Lines built since the last reset.
    #[cfg(test)]
    drawn: usize,
}

impl EventEmitter<PageEvent> for ListPage {}

fn key(repo: &RepoId) -> String {
    repo.slug().to_ascii_lowercase()
}

/// Looks up each source's `origin`. Blocking.
fn locate(sources: Vec<PageSource>) -> Vec<(PageSource, Origin)> {
    sources
        .into_iter()
        .map(|source| {
            let folder = &source.folder;
            let found = if let Some(repo) = perihelion_git::origin_repo(folder) {
                Origin::Repository(repo)
            } else if let Some(why) = perihelion_git::origin_alias_refusal(folder) {
                Origin::Refused(why)
            } else if perihelion_git::origin_unsupported(folder) {
                Origin::Unsupported
            } else {
                Origin::Nothing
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
            InputState::new(window, cx)
                .clean_on_escape()
                .placeholder(match kind {
                    PageKind::PullRequests => "Search pull requests, or label:bug",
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
            let query = search.read(cx).value().trim().to_string();
            match event {
                InputEvent::PressEnter { .. } => this.search_for(query, cx),
                InputEvent::Change => {
                    this.typing = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(TYPING_RESTS).await;
                        let _ = this.update(cx, |this, cx| this.search_for(query, cx));
                    });
                }
                // The search in the header closes when it is left.
                InputEvent::Blur | InputEvent::Focus => cx.notify(),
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
            answered: HashMap::new(),
            found_in: HashMap::new(),
            loaded: HashMap::new(),
            read_any: false,
            rereads: HashMap::new(),
            claimed: HashSet::new(),
            limit: match kind {
                PageKind::PullRequests => PR_PAGE,
                PageKind::Issues => ISSUE_PAGE,
            },
            more: false,
            pending: 0,
            revision: 0,
            _lanes: Vec::new(),
            picker: None,
            folded: HashSet::new(),
            tabs: Vec::new(),
            active: None,
            strip: ScrollHandle::new(),
            panel: Rc::default(),
            detail: None,
            parked: Vec::new(),
            width: px(0.),
            condensed: false,
            spans: Spans::default(),
            typing: Task::ready(()),
            shown: Vec::new(),
            lines: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            confirm: Confirm::default(),
            confirming: None,
            speed: false,
            sweep: None,
            closing: false,
            _search,
            #[cfg(test)]
            hold_trackers: false,
            #[cfg(test)]
            drawn: 0,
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
        self.rereads.clear();
        self.read_any = false;
        self.claimed.clear();
        self.more = false;
        // One for the folders still being looked up.
        self.pending = 1;
        let engine = self.engine.clone();
        self._lanes = vec![cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let mut sources = engine.page_sources().map_err(|error| error.to_string())?;
                    crate::workspace::sidebar_order(&engine, &mut sources);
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
    fn start_lanes(
        &mut self,
        found: Result<Vec<(PageSource, Origin)>, String>,
        cx: &mut Context<Self>,
    ) {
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
        for sources in self.found_in.values_mut() {
            sources.retain(|source| self.sources.contains(source));
            sources.sort_by_key(|source| self.sources.iter().position(|each| each == source));
        }
        self.drop_former();
        let listed = |source: &PageSource| self.sources.contains(source);
        self.prs.retain(|entry| listed(&entry.source));
        self.issues.retain(|entry| listed(&entry.source));

        let mut queues: BTreeMap<String, VecDeque<Job>> = BTreeMap::new();
        let mut projects = HashSet::new();
        let mut tracked = HashSet::new();
        for (source, origin) in found {
            if self.kind == PageKind::Issues && projects.insert(source.project.clone()) {
                match self.engine.tracker_binding(&source.project) {
                    Ok(Some(binding)) => {
                        tracked.insert(source.project.clone());
                        queues
                            .entry(format!("tracker {}", binding.account))
                            .or_default()
                            .push_back(Job::Tracker(source.clone(), binding.account));
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.problems
                            .insert(source.project_name.clone(), error.to_string());
                    }
                }
            }
            match origin {
                Origin::Repository(repo) => queues
                    .entry(repo.domain.to_ascii_lowercase())
                    .or_default()
                    .push_back(Job::Repository(source)),
                Origin::Nothing => self.found_at(&source, None),
                Origin::Unsupported => {
                    self.found_at(&source, None);
                    // Its tracker lists its issues anyway.
                    if !tracked.contains(&source.project) {
                        self.problems.insert(
                            source.project_name,
                            "Not read. Its `origin` isn't on a host Perihelion \
                             reads."
                                .into(),
                        );
                    }
                }
                Origin::Refused(why) => {
                    self.problems.insert(source.project_name, why);
                }
            }
        }
        for (host, queue) in queues {
            self.pending += queue.len();
            let lanes = LANES.min(queue.len());
            let queue = Rc::new(RefCell::new(queue));
            for _ in 0..lanes {
                let lane = self.lane(&host, queue.clone(), cx);
                self._lanes.push(lane);
            }
        }
        cx.notify();
    }

    fn lane(
        &mut self,
        host: &str,
        queue: Rc<RefCell<VecDeque<Job>>>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let revision = self.revision;
        let slots = host_slots(host);
        cx.spawn(async move |page, cx| {
            let lane = Lane { page, slots };
            loop {
                let Some(job) = queue.borrow_mut().pop_front() else {
                    return;
                };
                let done = match job {
                    Job::Repository(source) => Self::read_repository(&lane, cx, source).await,
                    Job::Tracker(source, account) => {
                        Self::read_tracker(&lane, cx, source, account).await
                    }
                };
                let counted = lane.page.update(cx, |this, cx| {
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

    /// Records that `source`'s folder shows the repository `of`, or none that is read here.
    fn found_at(&mut self, source: &PageSource, of: Option<&str>) {
        for (repo, sources) in &mut self.found_in {
            if Some(repo.as_str()) != of {
                sources.retain(|each| each != source);
            }
        }
        if let Some(of) = of {
            let sources = self.found_in.entry(of.to_string()).or_default();
            if !sources.contains(source) {
                sources.push(source.clone());
                sources.sort_by_key(|source| self.sources.iter().position(|each| each == source));
            }
        }
        self.drop_former();
    }

    /// Drops the rows of repositories no folder shows any more, such as a former remote's.
    /// A folder that could not be read keeps what it had.
    fn drop_former(&mut self) {
        let gone: HashSet<String> = self
            .found_in
            .iter()
            .filter(|(_, sources)| sources.is_empty())
            .map(|(repo, _)| repo.clone())
            .collect();
        if !gone.is_empty() {
            self.found_in.retain(|repo, _| !gone.contains(repo));
            self.loaded.retain(|repo, _| !gone.contains(repo));
            self.prs.retain(|entry| !gone.contains(&key(&entry.repo)));
            self.issues.retain(|entry| {
                !matches!(&entry.of, IssueSource::Repository(repo, _) if gone.contains(&key(repo)))
            });
        }
        self.act();
    }

    /// Names the folder each row acts in: the filtered project's when it has the repository,
    /// else the first in the sidebar's order.
    fn act(&mut self) {
        let found_in = &self.found_in;
        let acting = |repo: &RepoId, wanted: &dyn Fn(&PageSource) -> bool| {
            let sources = found_in.get(&key(repo))?;
            sources
                .iter()
                .find(|source| wanted(source))
                .or_else(|| sources.first())
        };
        let picked = self.pr_filter.project.as_deref();
        for entry in &mut self.prs {
            if let Some(source) = acting(&entry.repo, &|source| {
                picked == Some(source.project.as_str())
            }) && entry.source != *source
            {
                entry.source = source.clone();
            }
        }
        let hidden = &self.issue_filter.hidden_projects;
        for entry in &mut self.issues {
            if let IssueSource::Repository(repo, _) = &entry.of
                && let Some(source) = acting(repo, &|source| {
                    !hidden.iter().any(|each| source.project.as_str() == each)
                })
                && entry.source != *source
            {
                entry.source = source.clone();
            }
        }
    }

    /// Reads one folder's repository and takes in what came. `None` when the page is gone.
    async fn read_repository(
        lane: &Lane,
        cx: &mut gpui_kit::AsyncApp,
        source: PageSource,
    ) -> Option<()> {
        let folder = source.folder.clone();
        // A fork's page is its parent's, which only the host says.
        let repo = lane
            .run(cx, move || {
                perihelion_git::page_repo(&folder).map_err(error_text)
            })
            .await;
        let repo = match repo {
            Ok(Some(repo)) => repo,
            other => {
                let why = match other {
                    Err(error) => format!("{} {CLI_HINT}", error.trim()),
                    // The host's program is not installed.
                    _ => format!("Not read. {CLI_HINT}"),
                };
                return lane
                    .page
                    .update(cx, |this, cx| this.failed(&source.project_name, why, cx))
                    .ok();
            }
        };
        let this = &lane.page;
        let asked = this
            .update(cx, |this, cx| {
                this.found_at(&source, Some(&key(&repo)));
                cx.notify();
                this.claimed.insert(key(&repo)).then(|| {
                    let viewer = (this.kind == PageKind::PullRequests
                        && !this
                            .viewers
                            .contains_key(&perihelion_git::gh_account_key(&repo)))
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
            let account = perihelion_git::gh_account_key(&of);
            let login = lane
                .run(cx, move || perihelion_git::viewer_login(&folder, &of))
                .await;
            match login {
                Ok(login) => this
                    .update(cx, |this, _| {
                        this.viewers.insert(account, login);
                    })
                    .ok()?,
                // The list reads without it; groups by the reader stay empty.
                Err(error) => log::warn!("couldn't read who is signed in: {error}"),
            }
        }
        match this.read_with(cx, |this, _| this.kind).ok()? {
            PageKind::PullRequests => {
                let name = repo.path.clone();
                let query = pr_filter.query.clone();
                let read = lane
                    .run(cx, move || read_prs(source, repo, &pr_filter, limit))
                    .await;
                this.update(cx, |this, cx| match read {
                    Ok(read) => this.took_prs(read, query, limit, cx),
                    Err(error) => this.failed(&name, error, cx),
                })
                .ok()
            }
            PageKind::Issues => {
                Self::read_issues(lane, cx, source, repo, issue_filter, choices, limit).await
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

    /// Takes in the rows a repository gave for the search `query`.
    fn took_prs(&mut self, mut read: Read, query: String, limit: usize, cx: &mut Context<Self>) {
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
        if query.is_empty() {
            self.loaded.insert(of.clone(), read.prs.clone());
        } else if let Some(loaded) = self.loaded.get(&of) {
            let added = partial_matches(&read.prs, loaded, &query);
            read.prs.extend(added);
        }
        self.prs.extend(read.prs);
        self.answered.insert(of, query);
        self.read_any = true;
        self.act();
        cx.notify();
    }

    /// Whether the row's host answered the search now typed.
    fn searched(&self, entry: &PrEntry) -> bool {
        self.pr_filter.query.is_empty()
            || self.answered.get(&key(&entry.repo)) == Some(&self.pr_filter.query)
    }

    /// Reads again only where the changed item is: the repository of the column's folder, and
    /// on the Issues page its project's tracker. `shown` says the column is the one on screen.
    fn reread_after(&mut self, source: &PageSource, shown: bool, cx: &mut Context<Self>) {
        let mut repos: Vec<String> = self
            .found_in
            .iter()
            .filter(|(_, sources)| sources.iter().any(|each| each.folder == source.folder))
            .map(|(repo, _)| repo.clone())
            .collect();
        // A link may have opened an item of another listed repository in this column.
        let picked = self.active_tab().and_then(Tab::repository).map(key);
        repos.extend(
            picked
                .filter(|repo| shown && self.found_in.contains_key(repo) && !repos.contains(repo)),
        );
        let tracker = (self.kind == PageKind::Issues).then_some(source);
        self.reread(&repos, tracker, cx);
    }

    fn reread(&mut self, repos: &[String], tracker: Option<&PageSource>, cx: &mut Context<Self>) {
        // What a search would add from these may be out of date.
        for repo in repos {
            self.loaded.remove(repo);
        }
        // A reload under way may have read before the change, so it starts over.
        if self.pending > 0 {
            return self.reload(cx);
        }
        let mut jobs = Vec::new();
        for repo in repos {
            let Some(source) = self.found_in.get(repo).and_then(|sources| sources.first()) else {
                continue;
            };
            let host = repo.split('/').next().unwrap_or_default().to_string();
            jobs.push((repo.clone(), host, Job::Repository(source.clone())));
            self.claimed.remove(repo);
        }
        if let Some(source) = tracker
            && let Ok(Some(binding)) = self.engine.tracker_binding(&source.project)
        {
            let host = format!("tracker {}", binding.account);
            jobs.push((
                format!("tracker {}", source.project.as_str()),
                host,
                Job::Tracker(source.clone(), binding.account),
            ));
        }
        for (name, host, job) in jobs {
            let queue = Rc::new(RefCell::new(VecDeque::from([job])));
            let lane = self.lane(&host, queue, cx);
            self.rereads.insert(name, lane);
        }
    }

    /// The reader asked: labels and people are read again too.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.choices.clear();
        self.viewers.clear();
        self.loaded.clear();
        self.reload(cx);
        if let Some(detail) = &self.detail {
            let kind = self.kind;
            detail.view.update(cx, |view, cx| match kind {
                PageKind::PullRequests => view.refresh_all(cx),
                PageKind::Issues => view.refresh_issue(cx),
            });
        }
    }

    fn query(&self) -> &str {
        match self.kind {
            PageKind::PullRequests => &self.pr_filter.query,
            PageKind::Issues => &self.issue_filter.query,
        }
    }

    fn search_for(&mut self, query: String, cx: &mut Context<Self>) {
        self.typing = Task::ready(());
        if query == self.query() {
            return;
        }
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
            self.loaded.clear();
            self.answered.clear();
        }
        self.act();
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

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_search(String::new(), window, cx);
        self.search_for(String::new(), cx);
    }

    /// Puts the caret in the search, where it is on screen.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.condensed {
            self.list.scroll_to(ListOffset::default());
        }
        self.search.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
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
        if let Some(detail) = &self.detail
            && detail.source == *source
        {
            return detail.view.clone();
        }
        let detail = match self
            .parked
            .iter()
            .position(|parked| parked.source == *source)
        {
            Some(at) => self.parked.remove(at),
            None => {
                let (engine, folder) = (self.engine.clone(), source.folder.clone());
                let view = cx.new(|cx| PrView::new(engine, folder, PrLayout::Page, window, cx));
                let _events = cx.subscribe_in(&view, window, Self::column_event);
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

    fn column_event(
        &mut self,
        view: &Entity<PrView>,
        event: &PrViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self
            .columns()
            .find(|detail| detail.view == *view)
            .map(|detail| detail.source.clone())
        else {
            return;
        };
        let shown = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.view == *view);
        let project = source.project.clone();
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
                self.reread_after(&source, shown, cx);
                cx.emit(PageEvent::Changed);
            }
            PrViewEvent::IssueFiled(issue) => self.filed(&source, issue, cx),
            PrViewEvent::Close => self.close_active_tab(window, cx),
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
        self.open_tab(source, Opened::PullRequest(repo, number), window, cx);
    }

    // --- closing several ---

    /// The row's pull request, when its buttons may act on it: not one a search has not
    /// reached.
    fn actionable(&self, at: usize) -> Option<CloseTarget> {
        let entry = self.prs.get(at)?;
        // T3 Code offers them in the GitHub list.
        (entry.repo.host == PrHost::GitHub && self.searched(entry)).then(|| CloseTarget {
            folder: entry.source.folder.clone(),
            repo: entry.repo.clone(),
            number: entry.row.info.number,
        })
    }

    fn target(&self, at: usize) -> Option<CloseTarget> {
        self.actionable(at)
            .filter(|_| self.prs[at].row.info.state == "OPEN")
    }

    /// The pull request and the head commit its row shows: what a second press must still name.
    fn pressed(&self, at: usize) -> Option<(RepoId, u64, String)> {
        let entry = self.prs.get(at)?;
        Some((
            entry.repo.clone(),
            entry.row.info.number,
            entry.row.info.head_sha.clone(),
        ))
    }

    fn armed(&self, at: usize, id: &'static str) -> bool {
        self.confirming.is_some()
            && self.confirming == self.pressed(at)
            && self.confirm.is_armed(&(id, None), Instant::now())
    }

    /// A press of "Merge", "Ready for review" or "Reopen": the first asks, the second runs, as
    /// in the chat's panel.
    fn press_quick(&mut self, at: usize, quick: Quick, id: &'static str, cx: &mut Context<Self>) {
        let (Some(target), Some(pressed)) = (self.actionable(at), self.pressed(at)) else {
            return;
        };
        if self.closing {
            return;
        }
        if self.confirming.as_ref() != Some(&pressed) {
            self.confirm.disarm();
            self.confirming = Some(pressed.clone());
        }
        if self.confirm.press((id, None), Instant::now()) {
            self.confirming = None;
            self.run_quick(quick, target, pressed.2, cx);
        } else {
            // The button goes back to its own words.
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(ARMED_FOR).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        cx.notify();
    }

    fn run_quick(
        &mut self,
        quick: Quick,
        target: CloseTarget,
        head: String,
        cx: &mut Context<Self>,
    ) {
        self.closing = true;
        self.notice = None;
        let engine = self.engine.clone();
        let CloseTarget {
            folder,
            repo,
            number,
        } = target;
        let of = key(&repo);
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    let action = match quick {
                        Quick::Merge => {
                            let detail = perihelion_git::pr_detail_in(&folder, Some(&repo), number)
                                .map_err(error_text)?;
                            let picked = engine.pr_merge_method(&repo).unwrap_or_default();
                            let method =
                                choose_merge_method(&detail.merge_methods, picked, repo.host)
                                    .ok_or("No merge method is available for this repository.")?;
                            PrAction::Merge { method, head }
                        }
                        Quick::Ready => PrAction::Ready,
                        Quick::Reopen => PrAction::Reopen,
                        Quick::Close => PrAction::Close,
                    };
                    let remove_credits = engine
                        .settings()
                        .is_ok_and(|settings| settings.remove_agent_credits_on_merge);
                    perihelion_git::run_pr_change_with(
                        &folder,
                        &repo,
                        number,
                        &action,
                        remove_credits,
                    )
                    .map_err(|error| {
                        format!(
                            "Couldn't change {}#{number}: {}",
                            repo.path,
                            error_text(error)
                        )
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.closing = false;
                this.notice = done.err().map(Into::into);
                this.reread(std::slice::from_ref(&of), None, cx);
                cx.emit(PageEvent::Changed);
            });
        })
        .detach();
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
        crate::dialogs::alert(window, cx, move |alert, _, _| {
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
        let mut repos: Vec<String> = targets.iter().map(|target| key(&target.repo)).collect();
        repos.sort();
        repos.dedup();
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
                this.reread(&repos, None, cx);
                cx.emit(PageEvent::Changed);
            });
        })
        .detach();
        cx.notify();
    }

    // --- drawing ---

    /// What could not be read, each by its name, above whatever could.
    fn render_problems(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        // With nothing to list, the list's own place says why.
        let listed = !self.unreadable() && !self.problems.is_empty();
        let lines = self
            .notice
            .clone()
            .into_iter()
            .chain(listed.then(|| self.problem_lines()).into_iter().flatten())
            .map(|line: SharedString| div().child(line));
        h_flex()
            .w_full()
            .mb_3()
            .px_3()
            .py_2()
            .gap_2()
            .items_start()
            .rounded(px(8.))
            .border_1()
            .border_color(palette.warning.opacity(0.32))
            .bg(palette.warning.opacity(0.04))
            .text_xs()
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size(px(14.))
                    .mt(px(1.))
                    .text_color(palette.warning),
            )
            .child(
                v_flex()
                    .id("page-problems")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(lines),
            )
            .when(listed, |this| {
                this.child(
                    Button::new("page-retry")
                        .outline()
                        .xsmall()
                        .label("Retry")
                        .disabled(self.pending > 0)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            })
            .into_any_element()
    }

    fn has_problems(&self) -> bool {
        self.notice.is_some() || (!self.unreadable() && !self.problems.is_empty())
    }

    fn problem_lines(&self) -> impl Iterator<Item = SharedString> {
        self.problems
            .iter()
            .map(|(name, error)| format!("{name}: {error}").into())
    }

    /// The list is empty because nothing could be read.
    fn unreadable(&self) -> bool {
        let empty = match self.kind {
            PageKind::PullRequests => self.prs.is_empty(),
            PageKind::Issues => self.issues.is_empty(),
        };
        empty && self.pending == 0 && !self.read_any && !self.problems.is_empty()
    }

    /// The groups of the pull requests on screen.
    pub(super) fn pr_groups(&self) -> Vec<PrGroup> {
        // Rows their host has not searched are narrowed here meanwhile.
        group_prs(&self.prs, &self.pr_filter, &self.viewers, &|entry| {
            self.searched(entry)
        })
    }

    fn render_pr_rows(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.pr_groups();
        self.shown = groups
            .iter()
            .filter(|group| !self.folded.contains(group.label))
            .flat_map(|group| group.rows.iter().copied())
            .collect();
        let repos = groups.iter().flat_map(|group| &group.rows);
        let repos: HashSet<&RepoId> = repos.map(|&at| &self.prs[at].repo).collect();
        let hosts: HashSet<&str> = repos.iter().map(|repo| repo.domain.as_str()).collect();
        self.spans = Spans {
            hosts: hosts.len() > 1,
            places: repos.len() > 1,
        };
        let mut lines = Vec::new();
        if groups.is_empty() {
            lines.push(self.no_rows(
                self.pr_filter
                    != PrListFilter {
                        sort: self.pr_filter.sort,
                        ..PrListFilter::default()
                    },
            ));
        }
        let mut row = 0;
        for group in groups {
            if !group.label.is_empty() {
                lines.push(Placed::other(Line::Group(
                    group.label.to_string(),
                    group.rows.len(),
                )));
            }
            if self.folded.contains(group.label) {
                continue;
            }
            for at in group.rows {
                let entry = &self.prs[at];
                let line = Line::PullRequest {
                    of: key(&entry.repo),
                    number: entry.row.info.number,
                };
                lines.push(Placed { line, at, row });
                row += 1;
            }
        }
        let list = self.list_of(lines, cx);
        div()
            .id("page-list")
            .size_full()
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
            .child(list)
            .into_any_element()
    }

    /// What stands in place of the rows when there are none.
    fn no_rows(&self, narrowed: bool) -> Placed {
        Placed::other(match self.pending {
            0 => Line::Empty { narrowed },
            _ => Line::Ghosts,
        })
    }

    /// The list of `rows` under the bar, with "Load more" under them when there is more.
    fn list_of(&mut self, rows: Vec<Placed>, cx: &mut Context<Self>) -> AnyElement {
        let mut lines = vec![Placed::other(Line::Bar)];
        if self.has_problems() {
            lines.push(Placed::other(Line::Problems));
        }
        let some = rows
            .iter()
            .any(|placed| !matches!(placed.line, Line::Ghosts | Line::Empty { .. }));
        lines.extend(rows);
        // Another page of rows was asked for, or can be.
        let base = match self.kind {
            PageKind::PullRequests => PR_PAGE,
            PageKind::Issues => ISSUE_PAGE,
        };
        if some && (self.more || (self.pending > 0 && self.limit > base)) {
            lines.push(Placed::other(Line::More));
        }
        lines.push(Placed::other(Line::End));
        // Only what changed is measured again, so the reader stays where they were.
        let same = |(a, b): &(&Placed, &Placed)| a.line == b.line;
        let start = self.lines.iter().zip(&lines).take_while(same).count();
        let end = self.lines[start..]
            .iter()
            .rev()
            .zip(lines[start..].iter().rev())
            .take_while(same)
            .count();
        if start + end != self.lines.len() || start + end != lines.len() {
            self.list
                .splice(start..self.lines.len() - end, lines.len() - start - end);
        }
        self.lines = lines;
        gpui_kit::list(
            self.list.clone(),
            cx.processor(|this, ix, _, cx| this.render_line(ix, cx)),
        )
        .size_full()
        .into_any_element()
    }

    fn render_line(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(test)]
        {
            self.drawn += 1;
        }
        let Some(Placed { line, at, row }) = self.lines.get(ix).cloned() else {
            return div().into_any_element();
        };
        let is_row = |line: &Line| matches!(line, Line::PullRequest { .. } | Line::Issue { .. });
        let above = ix.checked_sub(1).map(|above| &self.lines[above].line);
        // A line between two rows; a heading has its own room above.
        let ruled = is_row(&line) && above.is_some_and(is_row);
        let spaced = matches!(line, Line::Group(..)) && above.is_some_and(is_row);
        let content = match line {
            Line::Bar => match self.kind {
                PageKind::PullRequests => self.pr_bar(cx),
                PageKind::Issues => self.issue_bar(cx),
            },
            Line::Problems => self.render_problems(cx),
            Line::Group(label, count) => self.group_header(label, count, cx),
            Line::PullRequest { .. } => self.pr_row(at, row, cx),
            Line::Issue { .. } => self.issue_row(at, row, cx),
            Line::Ghosts => self.ghosts(cx),
            Line::Empty { narrowed } => self.empty_state(narrowed, cx),
            Line::More => self.more_button(cx),
            Line::End => div().h(px(48.)).into_any_element(),
        };
        // T3 Code's page: a column in the middle, which scrolls whole.
        h_flex()
            .w_full()
            .justify_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(rows::COLUMN_W))
                    .px_6()
                    .when(ruled, |this| {
                        this.child(div().w_full().h(px(1.)).bg(cx.theme().border.opacity(0.6)))
                    })
                    .when(spaced, |this| {
                        this.pt(px(match self.kind {
                            PageKind::PullRequests => 12.,
                            PageKind::Issues => 24.,
                        }))
                    })
                    .child(content),
            )
            .into_any_element()
    }

    /// One of the row's buttons, shown while Shift is held, the row is under the drag or the
    /// button waits for its second press.
    fn quick_button(
        &self,
        at: usize,
        line: usize,
        quick: Quick,
        swept: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (id, resting, asked) = match quick {
            Quick::Close => {
                let target = self.target(at).filter(|_| self.speed || swept)?;
                return Some(self.close_button(line, target, cx));
            }
            Quick::Merge => ("pr-row-merge", "Merge", "Confirm merge?"),
            Quick::Ready => ("pr-row-ready", "Ready for review", "Confirm ready?"),
            Quick::Reopen => ("pr-row-reopen", "Reopen", "Confirm reopen?"),
        };
        let target = self.actionable(at)?;
        let armed = self.armed(at, id);
        if !self.speed && !armed {
            return None;
        }
        // One layer of a stack merges with the others, from its own view.
        let stacked = quick == Quick::Merge
            && self
                .places
                .contains_key(&(key(&target.repo), target.number));
        let label = if armed { asked } else { resting };
        Some(
            div()
                .flex_none()
                .pr_2()
                .child(
                    Button::new((id, line))
                        .outline()
                        .xsmall()
                        .label(label)
                        .accessibility_label(format!("{label} #{}", target.number))
                        .when(stacked, |button| {
                            button.tooltip("Open this pull request to merge its stack")
                        })
                        .disabled(self.closing)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if stacked {
                                this.pick(at, window, cx);
                            } else {
                                this.press_quick(at, quick, id, cx);
                            }
                        })),
                )
                .into_any_element(),
        )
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
        let page = cx.weak_entity();
        div()
            .id("list-page")
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(rows)
            .on_prepaint(move |bounds, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    let scrolled = page.list.logical_scroll_top().item_ix > 0;
                    let condensed = scrolled && page.kind == PageKind::PullRequests;
                    if page.width != bounds.size.width || page.condensed != condensed {
                        page.width = bounds.size.width;
                        page.condensed = condensed;
                        cx.notify();
                    }
                });
            })
    }
}
