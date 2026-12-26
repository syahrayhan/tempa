//! The pull request / merge request of a chat, in one column like T3 Code's detail panel:
//! header, one prominent action, `⋯` menu and the Summary. The "Pull requests" and "Issues"
//! pages in [`page`] show it beside their lists.
//!
//! Every `gh` / `glab` / `git` call runs on the background executor. Each load carries a
//! revision number and each action an action number, so a slow answer can never overwrite
//! newer state or state that belongs to another pull request.

mod actions;
mod artifacts;
mod checks;
mod code;
mod comments;
mod composer;
mod confirm;
mod create;
mod drafts;
mod guide;
mod header;
mod issue;
mod list;
mod new_issue;
mod page;
mod pickers;
mod reactions;
mod review;
mod stack;
mod summary;
#[cfg(test)]
pub(crate) mod tests;
mod timeline;
mod tracker;
mod writing;

pub(crate) use page::{IssueKey, PanelState, link_entries};
pub use page::{ListPage, PageEvent, PageKind};

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, h_flex,
    input::{InputState, TextareaState},
    spinner::Spinner,
    text::TextViewState,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, canvas,
    div, point, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{Engine, PrDrafts, PrRef};
use perihelion_git::{
    IssueInfo, IssueReactions, MergeMethod, Mergeability, PrAction, PrActivity, PrDetail, PrHost,
    PrStack, PrState, PrimaryControl, PullRequestInfo, RepoId, primary_control,
};
use time::OffsetDateTime;

use crate::review_view::{ANOTHER_GIT_STEP, git_busy, release_git};
use crate::theme;
use crate::writer::{Writer, confirm_replace};
use confirm::{ARMED_FOR, Confirm, ConfirmKey};

/// How long after an unknown merge state the pull request is read again, and how often at most.
const RETRY_AFTER: Duration = Duration::from_secs(3);
const MAX_RETRIES: u8 = 5;
/// The conversation is read again on a refresh once it is this old.
const ACTIVITY_STALE: Duration = Duration::from_secs(60);
/// How long presses are ignored after a refresh changed what is shown.
const SETTLE_FOR: Duration = Duration::from_millis(500);

/// Events a [`PrView`] emits for its owner.
#[derive(Clone, Debug)]
pub enum PrViewEvent {
    /// The user asked to leave the panel.
    Close,
    /// `gh pr checkout` / `glab mr checkout` succeeded for this PR number.
    CheckedOut(u64),
    /// The user turned auto-fix for the thread's PR on or off.
    SetAutoFix(bool),
    /// The user asked to send the failing checks to the thread's agent now.
    FixChecks,
    /// The user asked for a new thread that works on this issue.
    StartFromIssue(IssueInfo),
    /// The user asked for a new thread that works on this Linear or Jira issue.
    StartFromTrackerIssue { account: String, key: String },
    /// The user asked to start (`true`) or stop (`false`) shipping the thread's branch.
    Ship(bool),
    /// The user turned auto-send of review comments on or off.
    SetAutoSendReview(bool),
    /// The user asked to send the PR's review comments to the thread's agent now.
    SendReview,
    /// The user asked to merge the base branch into the thread's branch.
    UpdateBranch,
    /// Text to put in the chat's composer. It is never sent on its own.
    AddToChat(String),
    /// The user asked for the "Pull requests" page.
    OpenPage,
    /// A change was asked of the host for this pull request.
    Changed(u64),
    /// An issue was filed or changed, so a list of issues is out of date.
    IssuesChanged,
    /// The new issue form filed this one.
    IssueFiled(IssueKey),
    /// The user asked to link this pull request or issue to the open chat.
    LinkToThread { url: String, title: String },
}

/// Which pull request is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrTarget {
    /// The one of the checked-out branch.
    Branch,
    Number(u64),
}

/// Beside a chat, or beside the list of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrLayout {
    Panel,
    Page,
}

#[derive(Debug)]
enum Load<T> {
    Loading,
    Ready(T),
    Missing,
    Failed(SharedString),
}

/// What one load found.
struct Loaded {
    host: PrHost,
    branch: Option<PullRequestInfo>,
    detail: Load<PrDetail>,
    /// The merge method last chosen for the repository.
    pick: Option<MergeMethod>,
    /// Where a new pull request of the branch would open.
    form_repo: Option<RepoId>,
    /// Whether review guides are on.
    guides: bool,
    /// The GitHub stack of the pull request in `detail`.
    stack: Result<Option<PrStack>, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DetailTab {
    #[default]
    Summary,
    Guide,
    Timeline,
    Code,
    Artifacts,
}

/// What the reader did to the pull request on screen; another one starts afresh.
#[derive(Default)]
struct Reading {
    menu_open: bool,
    composer_open: bool,
    /// The comment box shows the review form.
    review_mode: bool,
    tab: DetailTab,
    timeline_oldest: bool,
    /// Timeline events asked for beyond the first ones.
    timeline_more: usize,
    description_closed: bool,
    checks_open: bool,
    comments_closed: bool,
    show_bots: bool,
    show_resolved: bool,
    oldest_first: bool,
    /// Conversations asked for beyond the first ones.
    more: usize,
    /// Resolved conversations the reader opened.
    opened: HashSet<String>,
    all_checks: bool,
    /// The header is folded because the body is scrolled past it.
    condensed: bool,
    /// A refresh changed what is shown just now, so a press may be aimed at what was there.
    settling: bool,
}

/// A title or description being edited.
struct Editor {
    state: Entity<TextareaState>,
    /// The text it opened with.
    was: String,
}

/// What was typed for a pull request that another repository's of the same number has taken the
/// place of, kept for when that repository comes back.
#[derive(Default)]
struct Parked {
    line_box: Option<code::LineBox>,
    /// By field: `true` is the title.
    editors: Vec<(bool, Editor)>,
}

/// What the header's main button does: for which pull request, what, how it merges, and whether
/// resolving conflicts merges into the worktree.
type MainAction = (u64, PrimaryControl, Option<MergeMethod>, bool);

/// A panel that shows, merges, checks out and creates pull requests.
pub struct PrView {
    engine: Engine,
    worktree: PathBuf,
    layout: PrLayout,
    target: PrTarget,
    /// The repository of a numbered target: the one the row or link that opened it names,
    /// else the one it was first read from. Reading it again never resolves another.
    repository: Option<RepoId>,
    host: Option<PrHost>,
    /// The PR of the checked-out branch.
    branch: Option<PullRequestInfo>,
    detail: Load<PrDetail>,
    loading: bool,
    /// Why the last refresh of the detail on screen failed.
    refresh_error: Option<SharedString>,
    activity: Load<PrActivity>,
    activity_at: Option<Instant>,
    /// Read the conversation again with the next detail.
    force_activity: bool,
    /// The head commit the reader has been shown; merge and approval apply to it.
    seen_head: Option<(u64, String)>,
    /// Reads spent waiting for the host to work out the merge state.
    unknown_reads: u8,
    reading: Reading,
    confirm: Confirm,
    /// The change the host is being asked for.
    pending: Option<(u64, PrAction)>,
    /// A merge was accepted; the next read says whether it happened.
    merge_check: Option<u64>,
    merge_pick: Option<MergeMethod>,
    /// What the reader picked here; a load that read the preference earlier must not undo it.
    picked: Option<(RepoId, MergeMethod)>,
    composers: HashMap<u64, Entity<TextareaState>>,
    /// Drafts and sends of the pull requests shown here, shared with other views of them.
    shared: HashMap<u64, (Entity<drafts::Shared>, [Subscription; 2])>,
    code: code::Code,
    guide: guide::Guide,
    guides_on: bool,
    stack: stack::Stack,
    /// The boxes open on diff lines.
    line_boxes: HashMap<u64, code::LineBox>,
    picker: Option<pickers::Picker>,
    /// Open editors by pull request and field: `true` is the title.
    editors: HashMap<(u64, bool), Editor>,
    /// Comments being edited, by the host's id of the comment.
    note_editors: HashMap<String, Editor>,
    /// The reactions of the pull request at this address, and which comments may be edited.
    reactions: (String, IssueReactions),
    artifacts: artifacts::Artifacts,
    /// By [`PrDrafts::key`], which names the repository and the number.
    parked: HashMap<String, Parked>,
    /// Parsed Markdown by what it belongs to.
    markdown: HashMap<String, Entity<TextViewState>>,
    scroll: ScrollHandle,
    fold_height: Rc<Cell<Pixels>>,
    /// The column's width, measured on the last frame.
    width: Pixels,
    /// The control that just copied something.
    copied: Option<&'static str>,

    /// Whether the column shows an issue or the pull request.
    tab: list::ListTab,
    /// The issue shown beside the list.
    issue: Option<issue::Pane>,
    /// A comment was posted, so its box is cleared at the next draw.
    /// Issues left with something typed in them, by number.
    parked_issues: Vec<issue::Pane>,
    /// The project's Linear and Jira issues.
    tracked: tracker::Tracked,
    new_issue: Option<new_issue::Form>,

    /// PR number being checked out.
    checking_out: Option<u64>,
    form_open: bool,
    /// The repository the form says it will open the pull request in.
    form_repo: Option<RepoId>,
    title_input: Entity<InputState>,
    body_input: Entity<TextareaState>,
    /// Writes the form's text; `None` while that is off.
    writer: Option<Writer>,
    /// Stops the text "Generate" is writing.
    generating: Option<Arc<AtomicBool>>,
    draft: bool,
    creating: bool,
    /// Outcome of the last action: `(about which PR, is_error, text)`.
    status: Option<(Option<u64>, bool, SharedString)>,
    /// Auto-fix state of the thread's PR; `None` hides the switch (no worktree of its own).
    auto_fix: Option<bool>,
    /// Auto-send state of review comments; `None` hides the switch.
    auto_send: Option<bool>,
    /// Ship it state of the thread: `(shipping, note)`; `None` hides the button.
    ship: Option<(bool, SharedString)>,

    /// Bumped by every load; older answers are dropped.
    revision: u64,
    activity_revision: u64,
    _load_task: Task<()>,
    _activity_task: Task<()>,
    _action_task: Task<()>,
    _retry_task: Task<()>,
    _disarm_task: Task<()>,
    _settle_task: Task<()>,
    _copied_task: Task<()>,
    _activation: Subscription,
    _escape: Subscription,
}

impl EventEmitter<PrViewEvent> for PrView {}

/// What a `perihelion-git` error says to the user. A refusal already is a sentence.
fn error_text(error: perihelion_git::Error) -> String {
    match error {
        perihelion_git::Error::InvalidInput(message) => message,
        other => other.to_string(),
    }
}

/// An RFC 3339 time, or nothing when it cannot be read.
fn moment(at: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()
}

/// `5m ago` for an RFC 3339 time, or nothing when it cannot be read.
fn age(at: &str) -> String {
    let Some(then) = moment(at) else {
        return String::new();
    };
    let secs = (OffsetDateTime::now_utc() - then).whole_seconds().max(0);
    match secs {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

/// Opens an address the forge gave. Only web and mail addresses leave the app.
fn open_link(url: &str, cx: &mut App) {
    let _ = crate::links::open_url(url, cx);
}

/// Only GitHub and GitLab have CLI support in `perihelion-git`.
fn host_supported(host: PrHost) -> bool {
    matches!(host, PrHost::GitHub | PrHost::GitLab)
}

/// Reads the branch's pull request and the one asked for, of `known` when its repository is
/// settled. Blocking.
fn read(engine: &Engine, dir: &std::path::Path, target: PrTarget, known: Option<RepoId>) -> Loaded {
    let host = perihelion_git::detect_pr_host(dir);
    let branch = perihelion_git::current_pr(dir).map_err(error_text);
    let number = match target {
        PrTarget::Number(number) => Some(number),
        PrTarget::Branch => branch
            .as_ref()
            .ok()
            .and_then(|pr| pr.as_ref())
            .map(|pr| pr.number),
    };
    // The branch's pull request names its repository itself.
    let known = known.or_else(|| {
        let pr = branch.as_ref().ok()?.as_ref()?;
        (target == PrTarget::Branch)
            .then(|| RepoId::from_pr_url(&pr.url))
            .flatten()
    });
    let detail = match number {
        Some(number) => match known.as_ref().map_or_else(
            || perihelion_git::pr_detail(dir, number),
            |repository| perihelion_git::pr_detail_in(dir, Some(repository), number),
        ) {
            Ok(detail) => Load::Ready(detail),
            Err(perihelion_git::Error::PrNotFound(_)) => Load::Missing,
            Err(error) => Load::Failed(error_text(error).into()),
        },
        None => match &branch {
            Err(error) => Load::Failed(error.clone().into()),
            Ok(_) => Load::Missing,
        },
    };
    let pick = match &detail {
        Load::Ready(detail) => engine
            .preferred_merge_method(dir, &detail.repository, &detail.merge_methods)
            .unwrap_or_else(|error| {
                log::warn!("could not read the merge method: {error}");
                None
            }),
        _ => None,
    };
    // Read with the detail: whether a merge is this one pull request's depends on it.
    let stack = match &detail {
        Load::Ready(detail) => {
            perihelion_git::pr_stack(dir, &detail.repository, detail.info.number)
                .map_err(error_text)
        }
        _ => Ok(None),
    };
    // Only the form of a branch without a pull request names it.
    let form_repo = matches!(branch, Ok(None))
        .then(|| perihelion_git::page_repo(dir).ok().flatten())
        .flatten();
    Loaded {
        host,
        branch: branch.ok().flatten(),
        detail,
        pick,
        form_repo,
        guides: engine
            .settings()
            .is_ok_and(|settings| settings.review_guides),
        stack,
    }
}

impl PrView {
    /// Creates the panel and starts reading the branch's pull request in the background.
    pub fn new(
        engine: Engine,
        worktree: PathBuf,
        layout: PrLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Pull request title"));
        let body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Describe the change")
        });
        // Leaving the window disarms, as a click elsewhere does.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.disarm(cx);
            }
        });
        // A click leaves focus where it was, so Escape is watched wherever it is pressed. It
        // still does whatever else it does.
        let view = cx.weak_entity();
        let escape = cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.key == "escape" {
                let _ = view.update(cx, |this, cx| this.disarm(cx));
            }
        });
        let mut this = Self {
            engine,
            worktree,
            layout,
            target: PrTarget::Branch,
            repository: None,
            host: None,
            branch: None,
            detail: Load::Loading,
            loading: false,
            refresh_error: None,
            activity: Load::Loading,
            activity_at: None,
            force_activity: false,
            seen_head: None,
            unknown_reads: 0,
            reading: Reading::default(),
            confirm: Confirm::default(),
            pending: None,
            merge_check: None,
            merge_pick: None,
            picked: None,
            composers: HashMap::new(),
            shared: HashMap::new(),
            code: code::Code::new(cx),
            guide: guide::Guide::new(cx),
            guides_on: false,
            stack: stack::Stack::default(),
            line_boxes: HashMap::new(),
            picker: None,
            editors: HashMap::new(),
            note_editors: HashMap::new(),
            reactions: Default::default(),
            artifacts: Default::default(),
            parked: HashMap::new(),
            markdown: HashMap::new(),
            scroll: ScrollHandle::new(),
            fold_height: Rc::default(),
            width: px(0.),
            copied: None,
            tab: list::ListTab::PullRequests,
            issue: None,
            parked_issues: Vec::new(),
            tracked: tracker::Tracked::default(),
            new_issue: None,
            checking_out: None,
            form_open: false,
            form_repo: None,
            title_input,
            body_input,
            writer: None,
            generating: None,
            draft: false,
            creating: false,
            status: None,
            auto_fix: None,
            auto_send: None,
            ship: None,
            revision: 0,
            activity_revision: 0,
            _load_task: Task::ready(()),
            _activity_task: Task::ready(()),
            _action_task: Task::ready(()),
            _retry_task: Task::ready(()),
            _disarm_task: Task::ready(()),
            _settle_task: Task::ready(()),
            _copied_task: Task::ready(()),
            _activation: activation,
            _escape: escape,
        };
        // A page's column shows what is picked in its list, not the branch's.
        if layout == PrLayout::Panel {
            this.load(cx);
        }
        this
    }

    /// Moves the view beside a chat or onto the page. Beside a chat it shows the branch's.
    pub fn set_layout(&mut self, layout: PrLayout, cx: &mut Context<Self>) {
        if self.layout == layout {
            return;
        }
        self.layout = layout;
        if layout == PrLayout::Panel {
            self.show(PrTarget::Branch, cx);
        }
        cx.notify();
    }

    /// Shows another pull request.
    pub fn show(&mut self, target: PrTarget, cx: &mut Context<Self>) {
        self.retarget(target, None, cx);
    }

    /// Shows pull request `number` of `repository`, as the row or link opened names it.
    pub(crate) fn show_of(
        &mut self,
        repository: Option<RepoId>,
        number: u64,
        cx: &mut Context<Self>,
    ) {
        self.tab = list::ListTab::PullRequests;
        self.retarget(PrTarget::Number(number), repository, cx);
    }

    fn retarget(&mut self, target: PrTarget, named: Option<RepoId>, cx: &mut Context<Self>) {
        let wanted = match target {
            PrTarget::Number(number) => Some(number),
            PrTarget::Branch => self.branch.as_ref().map(|pr| pr.number),
        };
        let on_screen = match &self.detail {
            Load::Ready(detail) if Some(detail.info.number) == wanted => {
                Some(detail.repository.clone())
            }
            _ => None,
        };
        // The branch's pull request names its repository too.
        let named = named.or_else(|| match (target, &self.branch) {
            (PrTarget::Branch, Some(pr)) => RepoId::from_pr_url(&pr.url),
            _ => None,
        });
        // The same number in another repository is another pull request.
        let elsewhere = named.as_ref().is_some_and(|named| {
            let held = on_screen.as_ref().or(self.repository.as_ref());
            held.is_some_and(|held| !held.same(named))
        });
        if self.target == target && !elsewhere {
            return;
        }
        self.target = target;
        self.repository = match target {
            PrTarget::Number(_) => named.or(on_screen),
            PrTarget::Branch => None,
        };
        if wanted.is_none() || wanted != self.shown_number() || elsewhere {
            self.reset_reading();
            self.detail = Load::Loading;
            self.refresh_error = None;
            self.load(cx);
        }
        self.confirm.disarm();
        cx.notify();
    }

    fn issue_panes(&self) -> impl Iterator<Item = &issue::Pane> {
        self.issue.iter().chain(&self.parked_issues)
    }

    /// Whether dropping this view would lose something the user typed or a step it runs.
    pub(crate) fn holds_state(&self, cx: &App) -> bool {
        self.creating
            || self.generating.is_some()
            || self.pending.is_some()
            || self.checking_out.is_some()
            || !self.editors.is_empty()
            || !self.note_editors.is_empty()
            || !self.line_boxes.is_empty()
            || !self.parked.is_empty()
            || self
                .shared
                .values()
                .any(|(shared, _)| shared.read(cx).sending.is_some())
            // An error nobody has seen yet.
            || matches!(self.status, Some((_, true, _)))
            || self
                .composers
                .values()
                .any(|input| !input.read(cx).value().is_empty())
            || !self.title_input.read(cx).value().is_empty()
            || !self.body_input.read(cx).value().is_empty()
            || self.issue_panes().any(|pane| pane.holds_state(cx))
            || self.tracked.panes.iter().any(|pane| pane.holds_state(cx))
            || self
                .new_issue
                .as_ref()
                .is_some_and(|form| form.busy || form.has_unsaved_text(cx))
    }

    /// Whether something the user typed would be lost with the window. Saved drafts stay.
    pub(crate) fn has_unsaved_text(&self, cx: &App) -> bool {
        let typed = |input: &Entity<TextareaState>| !input.read(cx).value().trim().is_empty();
        // A comment box of a pull request that was read is one of its saved drafts.
        self.composers
            .iter()
            .any(|(number, input)| !self.shared.contains_key(number) && typed(input))
            || self
                .line_boxes
                .values()
                .chain(self.parked.values().filter_map(|of| of.line_box.as_ref()))
                .any(|open| typed(&open.input))
            || self
                .shared
                .values()
                .any(|(shared, _)| shared.read(cx).has_unsaved_text())
            || typed(&self.body_input)
            || self.issue_panes().any(|pane| pane.has_unsaved_text(cx))
            || self
                .tracked
                .panes
                .iter()
                .any(|pane| pane.has_unsaved_text(cx))
            || self
                .new_issue
                .as_ref()
                .is_some_and(|form| form.has_unsaved_text(cx))
            || !self.title_input.read(cx).value().trim().is_empty()
            || self
                .editors
                .values()
                .chain(self.note_editors.values())
                .chain(
                    self.parked
                        .values()
                        .flat_map(|of| of.editors.iter().map(|(_, editor)| editor)),
                )
                .any(|editor| editor.state.read(cx).value() != editor.was.as_str())
    }

    #[cfg(test)]
    pub(crate) fn type_title(&self, text: &str, window: &mut Window, cx: &mut App) {
        let text = text.to_string();
        self.title_input
            .update(cx, |state, cx| state.set_value(text, window, cx));
    }

    /// Reads the pull request again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    /// The reader asked: everything is read again, the conversation included.
    fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.force_activity = true;
        self.unknown_reads = 0;
        self.refresh(cx);
    }

    /// Shows the Ship it button and the shipping note, or hides them with `None`.
    pub fn set_ship(&mut self, state: Option<(bool, SharedString)>, cx: &mut Context<Self>) {
        let before = self.main_action();
        self.ship = state;
        self.main_moved(before, cx);
        cx.notify();
    }

    /// Shows the auto-send switch of review comments; `None` hides it.
    pub fn set_auto_send(&mut self, state: Option<bool>, cx: &mut Context<Self>) {
        self.auto_send = state;
        cx.notify();
    }

    /// Shows the auto-fix switch with `state`, or hides it with `None`.
    pub fn set_auto_fix(&mut self, state: Option<bool>, cx: &mut Context<Self>) {
        self.auto_fix = state;
        cx.notify();
    }

    /// Shows a one-line outcome from the owner (for example after "Fix with agent").
    pub fn set_status(
        &mut self,
        is_error: bool,
        text: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = Some((None, is_error, text.into()));
        cx.notify();
    }

    /// The number and address of the pull request on show.
    pub(crate) fn shown_link(&self) -> Option<(u64, String)> {
        match &self.detail {
            Load::Ready(detail) => Some((detail.info.number, detail.info.url.clone())),
            _ => None,
        }
    }

    fn shown_number(&self) -> Option<u64> {
        match &self.detail {
            Load::Ready(detail) => Some(detail.info.number),
            _ => None,
        }
    }

    /// Whether what is on screen belongs to the checked-out branch: its pull request, or the
    /// lack of one. Ship it, Auto-fix, Auto-send and Update branch act on that branch.
    fn is_branch_pr(&self) -> bool {
        match self.shown_number() {
            Some(number) => self.branch.as_ref().is_some_and(|pr| pr.number == number),
            None => self.target == PrTarget::Branch,
        }
    }

    /// Whether resolving conflicts merges the base into the chat's worktree.
    fn updates_branch(&self) -> bool {
        self.is_branch_pr() && self.ship.is_some()
    }

    fn main_action(&self) -> Option<MainAction> {
        let Load::Ready(detail) = &self.detail else {
            return None;
        };
        let control = primary_control(detail);
        let method = matches!(
            control,
            PrimaryControl::Merge | PrimaryControl::EnableAutoMerge
        )
        .then(|| self.merge_method(detail))
        .flatten();
        let update = control == PrimaryControl::ResolveConflicts && self.updates_branch();
        Some((detail.info.number, control, method, update))
    }

    /// Disarms the main button when a refresh put another action where `before` was.
    fn main_moved(&mut self, before: Option<MainAction>, cx: &mut Context<Self>) {
        let after = self.main_action();
        if before.is_none() || after.is_none() || before == after {
            return;
        }
        self.confirm.disarm();
        self.settle(cx);
    }

    /// Ignores presses for a moment: things moved.
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.reading.settling = true;
        self._settle_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.reading.settling = false;
                cx.notify();
            });
        });
    }

    fn reset_reading(&mut self) {
        self.reading = Reading::default();
        self.scroll = ScrollHandle::new();
        self.markdown.clear();
        self.code.reset();
        self.guide.reset();
        self.stack.reset();
        self.picker = None;
        self.activity = Load::Loading;
        self.activity_at = None;
        self.activity_revision += 1;
        self.unknown_reads = 0;
        self.confirm.disarm();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        let revision = self.revision;
        self.loading = true;
        if !matches!(self.detail, Load::Ready(_)) {
            self.detail = Load::Loading;
        }
        let (engine, dir, target) = (self.engine.clone(), self.worktree.clone(), self.target);
        let known = self.repository.clone();
        self._load_task = cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move { read(&engine, &dir, target, known) })
                .await;
            let _ = this.update(cx, |this, cx| this.apply(revision, loaded, cx));
        });
        cx.notify();
    }

    /// Takes the answer of the load numbered `revision`, unless something newer was asked.
    fn apply(&mut self, revision: u64, loaded: Loaded, cx: &mut Context<Self>) {
        let other = matches!(
            (self.target, &loaded.detail),
            (PrTarget::Number(wanted), Load::Ready(detail)) if detail.info.number != wanted
        );
        if revision != self.revision {
            return;
        }
        self.loading = false;
        if other {
            cx.notify();
            return;
        }
        let before = self.main_action();
        self.guides_on = loaded.guides;
        if !self.guides_on && self.reading.tab == DetailTab::Guide {
            self.reading.tab = DetailTab::Summary;
        }
        self.host = Some(loaded.host);
        self.branch = loaded.branch;
        if loaded.form_repo.is_some() {
            self.form_repo = loaded.form_repo;
        }
        match loaded.detail {
            Load::Ready(detail) => {
                if matches!(self.target, PrTarget::Number(_)) {
                    self.repository = Some(detail.repository.clone());
                }
                self.merge_pick = match &self.picked {
                    Some((repository, method)) if *repository == detail.repository => Some(*method),
                    _ => loaded.pick,
                };
                let number = detail.info.number;
                self.show_detail(detail, cx);
                self.stack.show(number, loaded.stack);
            }
            // A failed refresh keeps what is on screen.
            Load::Failed(error) if matches!(self.detail, Load::Ready(_)) => {
                if self.refresh_error.replace(error).is_none() {
                    self.settle(cx);
                }
            }
            other => {
                self.reset_reading();
                self.refresh_error = None;
                self.detail = other;
            }
        }
        self.main_moved(before, cx);
        cx.notify();
    }

    fn show_detail(&mut self, detail: PrDetail, cx: &mut Context<Self>) {
        let number = detail.info.number;
        let previous = match &self.detail {
            Load::Ready(old) if old.repository == detail.repository => {
                Some((old.info.number, old.updated_at.clone()))
            }
            _ => None,
        };
        let same = previous.as_ref().is_some_and(|(old, _)| *old == number);
        if !same {
            self.reset_reading();
        }
        if self.seen_head.as_ref().is_none_or(|(of, _)| *of != number) {
            self.seen_head = Some((number, detail.info.head_sha.clone()));
        }
        // A pending approval must not stay armed for a head that moved.
        if detail.mergeable != Mergeability::Unknown {
            self.unknown_reads = 0;
        }
        if self.merge_check.take() == Some(number) && detail.state != PrState::Merged {
            self.status = Some((
                Some(number),
                false,
                "The host has not merged this yet. It may be waiting in a merge queue.".into(),
            ));
        }
        let changed = previous.is_some_and(|(_, at)| at != detail.updated_at);
        let old = self
            .activity_at
            .is_none_or(|at| at.elapsed() >= ACTIVITY_STALE);
        let unknown = detail.mergeable == Mergeability::Unknown
            && matches!(detail.state, PrState::Open | PrState::Draft);
        if matches!(&self.detail, Load::Ready(old) if *old != detail) {
            self.settle(cx);
        }
        self.ensure_shared(&detail.repository, number, cx);
        if self.seen_head.is_none() {
            self.seen_head = Some((number, detail.info.head_sha.clone()));
        }
        self.detail = Load::Ready(detail);
        self.refresh_error = None;
        self.check_drafts(cx);
        // An agent may have written one since.
        self.load_guide(cx);
        if !same || changed || old || std::mem::take(&mut self.force_activity) {
            self.load_activity(cx);
        }
        if unknown && self.unknown_reads < MAX_RETRIES {
            self.unknown_reads += 1;
            self._retry_task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RETRY_AFTER).await;
                let _ = this.update(cx, |this, cx| this.load(cx));
            });
        }
    }

    /// Takes the drafts of pull request `number` and listens to them.
    fn ensure_shared(&mut self, repository: &RepoId, number: u64, cx: &mut Context<Self>) {
        let key = PrDrafts::key(repository, number);
        if let Some((shared, _)) = self.shared.get(&number) {
            if shared.read(cx).is_of(&key) {
                return;
            }
            // Another repository's pull request of this number: nothing made for that one,
            // the boxes or the head last seen, goes to this one. What was typed waits.
            self.composers.remove(&number);
            self.seen_head = None;
            let parked = Parked {
                line_box: self.line_boxes.remove(&number),
                editors: [false, true]
                    .into_iter()
                    .filter_map(|title| {
                        let editor = self.editors.remove(&(number, title))?;
                        Some((title, editor))
                    })
                    .collect(),
            };
            if parked.line_box.is_some() || !parked.editors.is_empty() {
                let of = shared.read(cx).key().to_string();
                self.parked.insert(of, parked);
            }
        }
        if let Some(back) = self.parked.remove(&key) {
            if let Some(line_box) = back.line_box {
                self.line_boxes.insert(number, line_box);
            }
            for (title, editor) in back.editors {
                self.editors.insert((number, title), editor);
            }
        }
        let shared = drafts::shared(&key, &self.engine, cx);
        let changed = cx.observe(&shared, |_, _, cx| cx.notify());
        let submit = cx.subscribe(&shared, move |this, shared, event: &drafts::Submit, cx| {
            if drafts::key_held(cx) || shared.read(cx).owner != Some(cx.entity_id()) {
                return;
            }
            match &event.0 {
                drafts::Field::Comment => this.post(number, None, cx),
                drafts::Field::Summary => this.press_submit(number, cx),
                drafts::Field::Reply(thread) => this.submit_reply(number, thread.clone(), cx),
            }
        });
        self.shared.insert(number, (shared, [changed, submit]));
    }

    /// Reads the conversation after the detail, so that the header never waits for it.
    fn load_activity(&mut self, cx: &mut Context<Self>) {
        self.load_artifacts(self.artifacts.page, cx);
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let (repository, number) = (detail.repository.clone(), detail.info.number);
        let url = detail.info.url.clone();
        self.activity_revision += 1;
        let revision = self.activity_revision;
        self.activity_at = Some(Instant::now());
        let dir = self.worktree.clone();
        self._activity_task = cx.spawn(async move |this, cx| {
            let (at, of) = (dir.clone(), repository.clone());
            let result = cx
                .background_spawn(async move {
                    perihelion_git::pr_activity(&at, &of, number).map_err(error_text)
                })
                .await;
            let shown = this.update(cx, |this, cx| {
                if this.activity_revision != revision {
                    return;
                }
                this.show_activity(
                    match result {
                        Ok(activity) => Load::Ready(activity),
                        Err(error) => Load::Failed(error.into()),
                    },
                    cx,
                );
            });
            if shown.is_err() {
                return;
            }
            // After the conversation, which never waits for them.
            let read = cx
                .background_spawn(
                    async move { perihelion_git::pr_reactions(&dir, &repository, number) },
                )
                .await;
            let _ = this.update(cx, |this, cx| match read {
                Ok(read) if this.activity_revision == revision => {
                    this.reactions = (url, read);
                    cx.notify();
                }
                Ok(_) => {}
                Err(error) => log::warn!("could not read the reactions of #{number}: {error}"),
            });
        });
    }

    fn show_activity(&mut self, activity: Load<PrActivity>, cx: &mut Context<Self>) {
        let same =
            matches!((&self.activity, &activity), (Load::Ready(a), Load::Ready(b)) if a == b);
        if !matches!(self.activity, Load::Loading) && !same {
            self.settle(cx);
        }
        self.activity = activity;
        cx.notify();
    }

    fn busy(&self, cx: &App) -> bool {
        self.pending.is_some()
            || self.checking_out.is_some()
            || self.creating
            || self.stack.busy()
            || self
                .shown_number()
                .is_some_and(|number| self.sending(number, cx).is_some())
    }

    fn run(&mut self, action: PrAction, cx: &mut Context<Self>) {
        self.run_all(vec![action], cx);
    }

    /// Asks the host for `actions` in order, stopping at the first refusal, then reads the
    /// pull request again: what it says is what is shown.
    fn run_all(&mut self, actions: Vec<PrAction>, cx: &mut Context<Self>) {
        let (Load::Ready(detail), Some(first)) = (&self.detail, actions.first()) else {
            return;
        };
        if self.busy(cx) {
            return;
        }
        let (repository, number) = (detail.repository.clone(), detail.info.number);
        self.pending = Some((number, first.clone()));
        self.status = None;
        self.confirm.disarm();
        // What is typed is shared by every view of the pull request.
        let typed = matches!(first, PrAction::Comment(_))
            .then(|| self.shared.get(&number).map(|(shared, _)| shared.clone()))
            .flatten();
        if let Some(shared) = &typed {
            shared.update(cx, |shared, cx| {
                shared.sending = Some(drafts::Sending::Comment);
                cx.notify();
            });
        }
        let comment = typed.is_some();
        let dir = self.worktree.clone();
        let engine = self.engine.clone();
        let task = cx.spawn(async move |this, cx| {
            let (done, failed) = cx
                .background_spawn(async move {
                    let remove_credits = engine
                        .settings()
                        .is_ok_and(|settings| settings.remove_agent_credits_on_merge);
                    let mut done = Vec::new();
                    for action in actions {
                        match perihelion_git::run_pr_change_with(
                            &dir,
                            &repository,
                            number,
                            &action,
                            remove_credits,
                        ) {
                            Ok(()) => done.push(action),
                            Err(error) => return (done, Some((action, error))),
                        }
                    }
                    (done, None)
                })
                .await;
            if let Some(shared) = &typed {
                shared.update(cx, |shared, cx| {
                    shared.sending = None;
                    for action in &done {
                        if let PrAction::Comment(sent) = action {
                            shared.clear_sent(drafts::Field::Comment, sent, cx);
                        }
                    }
                    cx.notify();
                });
            }
            let _ = this.update(cx, |this, cx| this.finish(number, done, failed, cx));
        });
        // A comment is cleared even when this view is gone.
        if comment {
            task.detach();
        } else {
            self._action_task = task;
        }
        cx.notify();
    }

    fn finish(
        &mut self,
        number: u64,
        done: Vec<PrAction>,
        failed: Option<(PrAction, perihelion_git::Error)>,
        cx: &mut Context<Self>,
    ) {
        self.pending = None;
        let mut note = None;
        for action in done {
            match action {
                // Only what was sent is cleared.
                PrAction::Comment(sent) => {
                    // The shared box may already be empty, and then this one says nothing new.
                    if self
                        .composers
                        .get(&number)
                        .is_some_and(|input| input.read(cx).value().trim() == sent)
                    {
                        if let Some((shared, _)) = self.shared.get(&number) {
                            shared
                                .update(cx, |shared, cx| shared.forget(drafts::Field::Comment, cx));
                        }
                        // A new, empty box is made on the next frame.
                        self.composers.remove(&number);
                        if self.shown_number() == Some(number) {
                            self.reading.composer_open = false;
                        }
                    }
                }
                PrAction::SetTitle(sent) => self.close_editor((number, true), &sent, cx),
                PrAction::SetBody(sent) => self.close_editor((number, false), &sent, cx),
                PrAction::EditComment { id, body, .. } => {
                    let saved = |editor: &Editor| editor.state.read(cx).value().trim() == body;
                    if self.note_editors.get(&id).is_some_and(saved) {
                        self.note_editors.remove(&id);
                    }
                }
                PrAction::Merge { .. } => self.merge_check = Some(number),
                PrAction::DeleteBranch(branch) => {
                    note = Some((false, format!("Branch {branch} deleted.")));
                }
                PrAction::Revert => {
                    note = Some((false, format!("Asked for a revert of #{number}.")));
                }
                PrAction::ApproveWorkflows { .. } => {
                    note = Some((false, "Workflows approved.".to_string()));
                }
                _ => {}
            }
        }
        if let Some((action, error)) = failed {
            // The host may have taken it all the same. It is never sent again here.
            let unsure = error.unsure();
            let error = error_text(error);
            let text = match action {
                PrAction::Comment(_) if unsure => "The host gave no clear answer, so the comment \
                     may have been posted. Check the conversation before you post it again."
                    .to_string(),
                PrAction::Approve { .. } if unsure => "The host gave no clear answer, so the \
                     review may have been submitted. Check it before you approve again."
                    .to_string(),
                PrAction::Merge { .. } if unsure => "The host gave no clear answer, so the pull \
                     request may have been merged. Check its state before you merge again."
                    .to_string(),
                PrAction::EnableAutoMerge { .. } if unsure => "The host gave no clear answer, so \
                     auto-merge may be on. Check it before you turn it on again."
                    .to_string(),
                PrAction::Merge { .. } | PrAction::EnableAutoMerge { .. } => format!(
                    "The host refused the merge. Check that you have write access, that the \
                     checks it requires have passed, and that the branch is not conflicting. \
                     {error}"
                ),
                PrAction::Comment(_) => format!("Could not post the comment. {error}"),
                PrAction::Approve { .. } => format!("The review could not be submitted. {error}"),
                PrAction::ApproveWorkflows { .. } => {
                    format!("Could not approve workflows. {error}")
                }
                PrAction::EditComment { .. } => format!("Could not save the comment. {error}"),
                PrAction::React { .. } => format!("Could not react. {error}"),
                _ if unsure => format!(
                    "The host gave no clear answer, so this may have been done. Check before you \
                     try again. {error}"
                ),
                _ => error,
            };
            note = Some((true, text));
        }
        if let Some((is_error, text)) = note {
            self.status = Some((Some(number), is_error, text.into()));
        }
        self.force_activity = true;
        cx.emit(PrViewEvent::Changed(number));
        self.load(cx);
    }

    /// Closes an editor whose save landed, unless its text has changed since.
    fn close_editor(&mut self, key: (u64, bool), sent: &str, cx: &App) {
        if self
            .editors
            .get(&key)
            .is_some_and(|editor| editor.state.read(cx).value().trim() == sent)
        {
            self.editors.remove(&key);
        }
    }

    /// First press arms `key`, the second one in time answers `true`.
    fn press(&mut self, key: ConfirmKey, cx: &mut Context<Self>) -> bool {
        // Meant for what was here before the refresh.
        if self.reading.settling {
            return false;
        }
        let run = self.confirm.press(key, Instant::now());
        if !run {
            self._disarm_task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(ARMED_FOR).await;
                let _ = this.update(cx, |this, cx| this.disarm(cx));
            });
        }
        cx.notify();
        run
    }

    fn armed(&self, key: &ConfirmKey) -> bool {
        self.confirm.is_armed(key, Instant::now())
    }

    /// `button`, disarming on a press anywhere else while it is armed.
    fn disarm_outside(
        &self,
        button: crate::motion::Button,
        armed: bool,
        cx: &mut Context<Self>,
    ) -> crate::motion::Button {
        button.when(armed, |button| {
            button.on_mouse_down_out(cx.listener(|this, _, _, cx| this.disarm(cx)))
        })
    }

    fn disarm(&mut self, cx: &mut Context<Self>) {
        if self.confirm.any() {
            self.confirm.disarm();
            cx.notify();
        }
    }

    fn copy(&mut self, id: &'static str, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(id);
        self._copied_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Puts `text` in the chat's composer, without sending it.
    fn add_to_chat(&mut self, text: String, cx: &mut Context<Self>) {
        self.status = Some((
            self.shown_number(),
            false,
            "The task is in the composer. Read it over, then send.".into(),
        ));
        cx.emit(PrViewEvent::AddToChat(text));
        cx.notify();
    }

    fn pr_ref(detail: &PrDetail) -> PrRef<'_> {
        PrRef {
            number: detail.info.number,
            title: &detail.info.title,
            url: &detail.info.url,
            head: &detail.info.head_branch,
            base: &detail.info.base_branch,
        }
    }

    fn checkout(&mut self, repository: RepoId, number: u64, cx: &mut Context<Self>) {
        if self.busy(cx) {
            return;
        }
        let busy = git_busy(cx);
        let worktree = self.worktree.clone();
        let claimed = worktree.clone();
        if !busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(claimed.clone())
        }) {
            self.status = Some((Some(number), true, ANOTHER_GIT_STEP.into()));
            cx.notify();
            return;
        }
        self.checking_out = Some(number);
        self.status = None;
        // Detached: the folder is freed even when this view is gone.
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    perihelion_git::checkout_pr(&worktree, &repository, number).map_err(error_text)
                })
                .await;
            release_git(&busy, &claimed, cx);
            let _ = this.update(cx, |this, cx| {
                this.checking_out = None;
                match result {
                    Ok(_) => {
                        this.status = Some((
                            Some(number),
                            false,
                            format!("Checked out #{number}.").into(),
                        ));
                        this.load(cx);
                        cx.emit(PrViewEvent::CheckedOut(number));
                    }
                    Err(error) => this.status = Some((Some(number), true, error.into())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The parsed Markdown kept under `key`, updated to `text`. Pull request text is untrusted:
    /// remote images stay unloaded and only web links open.
    fn markdown(&mut self, key: String, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let text = &crate::math::shown(text, cx);
        let state = self
            .markdown
            .entry(key)
            .or_insert_with(|| cx.new(|cx| TextViewState::markdown(text, cx)))
            .clone();
        state.update(cx, |state, cx| state.set_text(text, cx));
        let this = cx.weak_entity();
        crate::workspace::assistant_markdown(&state, cx)
            .on_link_click(move |url, _, _, cx| {
                if let Err(reason) = crate::links::open_url(url, cx) {
                    let _ = this.update(cx, |this, cx| {
                        this.status = Some((None, true, reason.into()));
                        cx.notify();
                    });
                }
            })
            .into_any_element()
    }

    /// The line under the header: the last action's outcome, a failed refresh and shipping.
    fn render_notes(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let ask = self
            .shown_number()
            .and_then(|number| self.interrupted_note(number, "pr-sent", cx));
        let palette = theme::palette(cx);
        let line = || {
            div()
                .flex_none()
                .px_4()
                .py_1p5()
                .text_xs()
                .border_b_1()
                .border_color(cx.theme().border)
        };
        let mut notes = Vec::new();
        if let Some(error) = self.refresh_error.clone() {
            notes.push(
                line()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(cx.theme().danger)
                                    .child(error),
                            )
                            .child(
                                crate::motion::Button::new("pr-retry-refresh")
                                    .outline()
                                    .xsmall()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx))),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Load::Ready(detail) = &self.detail
            && matches!(detail.state, PrState::Open | PrState::Draft)
            && let Some((number, seen)) = &self.seen_head
            && *number == detail.info.number
            && *seen != detail.info.head_sha
        {
            let (number, head) = (*number, detail.info.head_sha.clone());
            let short: String = seen.chars().take(7).collect();
            notes.push(
                line()
                    .text_color(palette.warning)
                    .child(format!(
                        "New commits were pushed. A merge or review still applies to {short}."
                    ))
                    .child(
                        h_flex().pt_1().child(
                            crate::motion::Button::new("pr-load-commits")
                                .outline()
                                .xsmall()
                                .label("Load new commits")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.seen_head = Some((number, head.clone()));
                                    this.confirm.disarm();
                                    this.check_drafts(cx);
                                    cx.notify();
                                })),
                        ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(ask) = ask {
            notes.push(line().child(ask).into_any_element());
        }
        if let Some((about, is_error, text)) = self.status.clone()
            && about.is_none_or(|number| self.shown_number().is_none_or(|shown| shown == number))
        {
            notes.push(
                line()
                    .text_color(if is_error {
                        cx.theme().danger
                    } else {
                        palette.added
                    })
                    .child(text)
                    .into_any_element(),
            );
        }
        if let Some((shipping, note)) = self.ship.clone()
            && !note.is_empty()
            && self.is_branch_pr()
        {
            notes.push(
                line()
                    .text_color(palette.text_secondary)
                    .child(
                        h_flex()
                            .gap_2()
                            .when(shipping, |this| this.child(Spinner::new().xsmall()))
                            .child(if shipping {
                                format!("Shipping: {note}")
                            } else {
                                format!("Last ship: {note}")
                            }),
                    )
                    .into_any_element(),
            );
        }
        notes
    }

    /// Folds the header once the body is scrolled past it, and opens it at the top again.
    fn fold(&mut self) {
        let offset = self.scroll.offset();
        let top = -offset.y;
        let fold = self.fold_height.get();
        if fold <= px(0.) {
            return;
        }
        if self.reading.condensed {
            if top < px(4.) {
                self.reading.condensed = false;
            }
        } else if top > fold + px(32.) {
            self.reading.condensed = true;
            // The body grows by what the header loses; keep the same lines in view.
            let lost = fold - header::CONDENSED_ROW_H;
            self.scroll.set_offset(point(offset.x, offset.y + lost));
        }
    }

    /// Header, notices, tabs and body, or what stands in for them.
    fn render_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let measure = canvas(
            move |bounds, _, cx| {
                entity.update(cx, |this, cx| {
                    if this.width != bounds.size.width {
                        this.width = bounds.size.width;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h_0();
        let column = v_flex()
            .id("pr-column")
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(measure);
        if let Load::Ready(detail) = &self.detail {
            let detail = detail.clone();
            let body = if self.reading.tab == DetailTab::Code {
                // The diff scrolls itself.
                self.render_code(&detail, cx)
            } else if self.reading.tab == DetailTab::Guide {
                self.render_guide(window, cx)
            } else {
                self.fold();
                let body = if self.reading.tab == DetailTab::Timeline {
                    self.render_timeline(&detail, cx)
                } else if self.reading.tab == DetailTab::Artifacts {
                    self.render_artifacts(&detail, cx)
                } else {
                    self.render_summary(&detail, cx)
                };
                div()
                    .id("pr-body")
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(body)
                    .into_any_element()
            };
            return column
                .child(self.render_header(&detail, window, cx))
                .children(self.render_notes(cx))
                .child(self.render_tab_bar(&detail, cx))
                .child(body)
                .child(self.render_composer(&detail, window, cx))
                .into_any_element();
        }
        column
            .child(self.render_bare_header(cx))
            .children(self.render_notes(cx))
            .child(self.render_placeholder(cx))
            .into_any_element()
    }
}

impl Render for PrView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let column = self.render_column(window, cx);
        let content = match self.layout {
            PrLayout::Panel => column,
            PrLayout::Page if self.tab == list::ListTab::Issues => self
                .render_new_issue(cx)
                .or_else(|| self.render_tracker_issue(window, cx))
                .or_else(|| self.render_issue(window, cx))
                // The form was cancelled: there is no pull request to fall back to.
                .unwrap_or_else(|| {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Select an issue")
                        .into_any_element()
                }),
            PrLayout::Page => column,
        };
        v_flex()
            .id("pr-view")
            .capture_key_down(|event, _, cx| drafts::set_key_held(event.is_held, cx))
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(content)
    }
}
