//! Pull request / merge request panel: the open PRs of the repository, the selected PR with
//! its CI checks, checkout, open-in-browser, and a collapsible "Create PR" form. The checks
//! of the thread's own PR can be sent to the agent ("Fix with agent") or watched ("Auto-fix");
//! the Issues tab starts a new thread from an open issue. The owner does the agent side.
//!
//! Every `gh` / `glab` / `git` call runs on the background executor. Each load carries a
//! revision number and each action an action number, so a slow answer can never overwrite
//! newer state or state that belongs to a previous worktree.

use crate::motion::Button;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    list::ListItem,
    resizable::{h_resizable, resizable_panel},
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div, prelude::FluentBuilder as _, px,
};
use tempa_git::{
    FeedbackItem, FeedbackKind, IssueInfo, MergeMethod, PrAction, PrCheck, PrHost, PullRequestInfo,
    RepoId, check_failed,
};

use crate::review_view::{ANOTHER_GIT_STEP, git_busy, release_git};
use crate::theme::{self, Palette};
use crate::writer::{Writer, confirm_replace};

mod writing;

/// How many open PRs the left pane asks for.
const LIST_LIMIT: usize = 30;

/// How many open issues the Issues tab asks for.
const ISSUE_LIMIT: usize = 50;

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
    /// The user asked to start (`true`) or stop (`false`) shipping the thread's branch.
    Ship(bool),
    /// The user turned auto-send of review comments on or off.
    SetAutoSendReview(bool),
    /// The user asked to send the PR's review comments to the thread's agent now.
    SendReview,
    /// The user asked to merge the base branch into the thread's branch.
    UpdateBranch,
}

/// What the left pane lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListTab {
    PullRequests,
    Issues,
}

/// How a CI check state is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Success,
    Failure,
    Pending,
    Neutral,
}

/// Maps a raw `gh` check state to a colour class.
fn check_tone(state: &str) -> Tone {
    match state.to_ascii_uppercase().as_str() {
        "SUCCESS" => Tone::Success,
        "FAILURE" | "ERROR" => Tone::Failure,
        "PENDING" | "IN_PROGRESS" | "QUEUED" | "WAITING" | "EXPECTED" => Tone::Pending,
        _ => Tone::Neutral,
    }
}

/// Short label of the detected host for the header badge.
fn host_label(host: PrHost) -> &'static str {
    match host {
        PrHost::GitHub => "GitHub",
        PrHost::GitLab => "GitLab",
        PrHost::Bitbucket => "Bitbucket",
        PrHost::Forgejo => "Forgejo",
        PrHost::AzureDevOps => "Azure DevOps",
        PrHost::Other => "No host",
    }
}

/// Only GitHub and GitLab have CLI support in `tempa-git`.
fn host_supported(host: PrHost) -> bool {
    matches!(host, PrHost::GitHub | PrHost::GitLab)
}

/// What the PR list shows when it is empty.
fn empty_list_hint(host: Option<PrHost>) -> &'static str {
    match host {
        Some(h) if !host_supported(h) => {
            "Pull requests are only supported for GitHub and GitLab remotes."
        }
        _ => {
            "No open pull requests. If you expected some, check that `gh` or `glab` is installed and signed in."
        }
    }
}

/// Result of the "current branch" request.
struct Overview {
    host: PrHost,
    current: Result<Option<PullRequestInfo>, String>,
    checks: Result<Vec<PrCheck>, String>,
    feedback: Result<Vec<FeedbackItem>, String>,
}

/// A panel that lists, inspects, checks out and creates pull requests.
pub struct PrView {
    worktree: PathBuf,
    host: Option<PrHost>,
    prs: Vec<PullRequestInfo>,
    list_loading: bool,
    list_error: Option<SharedString>,
    /// The PR of the checked-out branch.
    current: Option<PullRequestInfo>,
    current_error: Option<SharedString>,
    checks: Vec<PrCheck>,
    checks_error: Option<SharedString>,
    /// Unresolved review comments on the current branch's PR (GitHub only).
    feedback: Vec<FeedbackItem>,
    feedback_error: Option<SharedString>,
    detail_loading: bool,
    /// PR chosen in the list; `None` shows the current branch's PR.
    selected: Option<u64>,
    /// PR number being checked out.
    checking_out: Option<u64>,
    /// PR number being squash-merged.
    merging: Option<u64>,
    comment_input: Entity<InputState>,
    commenting: bool,
    form_open: bool,
    title_input: Entity<InputState>,
    body_input: Entity<TextareaState>,
    /// Writes the form's text; `None` while that is off.
    writer: Option<Writer>,
    /// Stops the text "Generate" is writing.
    generating: Option<Arc<AtomicBool>>,
    draft: bool,
    creating: bool,
    /// Outcome of the last checkout or create: `(is_error, text)`.
    status: Option<(bool, SharedString)>,
    tab: ListTab,
    issues: Vec<IssueInfo>,
    issues_loading: bool,
    issues_error: Option<SharedString>,
    /// Whether the issues of this worktree were read at least once.
    issues_loaded: bool,
    /// Bumped by every issue load; older answers are dropped.
    issues_revision: u64,
    /// Auto-fix state of the thread's PR; `None` hides the switch (no worktree of its own).
    auto_fix: Option<bool>,
    /// Auto-send state of review comments; `None` hides the switch.
    auto_send: Option<bool>,
    /// Ship it state of the thread: `(shipping, note)`; `None` hides the button.
    ship: Option<(bool, SharedString)>,
    /// Bumped by every load; older answers are dropped.
    revision: u64,
    /// Bumped by every worktree switch; answers of actions for an old worktree are dropped.
    action_revision: u64,
    _list_task: Task<()>,
    _detail_task: Task<()>,
    _action_task: Task<()>,
    _issues_task: Task<()>,
}

impl EventEmitter<PrViewEvent> for PrView {}

impl PrView {
    /// Creates the panel and starts reading the PRs of `worktree` in the background.
    pub fn new(worktree: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Pull request title"));
        let comment_input = cx.new(|cx| InputState::new(window, cx).placeholder("Add a comment"));
        let body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Describe the change")
        });
        let mut this = Self {
            worktree,
            host: None,
            prs: Vec::new(),
            list_loading: false,
            list_error: None,
            current: None,
            current_error: None,
            checks: Vec::new(),
            checks_error: None,
            feedback: Vec::new(),
            feedback_error: None,
            detail_loading: false,
            selected: None,
            checking_out: None,
            merging: None,
            comment_input,
            commenting: false,
            form_open: false,
            title_input,
            body_input,
            writer: None,
            generating: None,
            draft: false,
            creating: false,
            status: None,
            tab: ListTab::PullRequests,
            issues: Vec::new(),
            issues_loading: false,
            issues_error: None,
            issues_loaded: false,
            issues_revision: 0,
            auto_fix: None,
            auto_send: None,
            ship: None,
            revision: 0,
            action_revision: 0,
            _list_task: Task::ready(()),
            _detail_task: Task::ready(()),
            _action_task: Task::ready(()),
            _issues_task: Task::ready(()),
        };
        this.load(cx);
        this
    }

    /// Points the panel at another worktree and reads it from scratch.
    pub fn set_worktree(&mut self, worktree: PathBuf, cx: &mut Context<Self>) {
        self.worktree = worktree;
        self.host = None;
        self.prs.clear();
        self.list_error = None;
        self.current = None;
        self.current_error = None;
        self.checks.clear();
        self.checks_error = None;
        self.feedback.clear();
        self.feedback_error = None;
        self.selected = None;
        self.checking_out = None;
        self.merging = None;
        self.commenting = false;
        self.creating = false;
        self.stop_generating();
        self.status = None;
        self.issues.clear();
        self.issues_error = None;
        self.issues_loaded = false;
        self.issues_revision += 1;
        self.issues_loading = false;
        self._issues_task = Task::ready(());
        if self.tab == ListTab::Issues {
            self.load_issues(cx);
        }
        // Invalidate every action that belongs to the previous worktree.
        self.action_revision += 1;
        self._action_task = Task::ready(());
        self.load(cx);
    }

    /// Whether dropping this view would lose something the user typed or a step it runs.
    pub(crate) fn holds_state(&self, cx: &App) -> bool {
        self.creating
            || self.generating.is_some()
            || self.commenting
            || self.merging.is_some()
            || self.checking_out.is_some()
            // An error nobody has seen yet.
            || matches!(self.status, Some((true, _)))
            || !self.comment_input.read(cx).value().is_empty()
            || (self.form_open
                && !(self.title_input.read(cx).value().is_empty()
                    && self.body_input.read(cx).value().is_empty()))
    }

    /// Reads the PR list, the current branch's PR and its checks again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
        if self.tab == ListTab::Issues {
            self.load_issues(cx);
        }
    }

    /// Shows the Ship it button and the shipping note, or hides them with `None`.
    pub fn set_ship(&mut self, state: Option<(bool, SharedString)>, cx: &mut Context<Self>) {
        self.ship = state;
        cx.notify();
    }

    /// Shows the auto-fix switch with `state`, or hides it with `None`.
    /// Shows the auto-send switch of review comments; `None` hides it.
    pub fn set_auto_send(&mut self, state: Option<bool>, cx: &mut Context<Self>) {
        self.auto_send = state;
        cx.notify();
    }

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
        self.status = Some((is_error, text.into()));
        cx.notify();
    }

    fn show_tab(&mut self, tab: ListTab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == ListTab::Issues && !self.issues_loaded && !self.issues_loading {
            self.load_issues(cx);
        }
        cx.notify();
    }

    fn load_issues(&mut self, cx: &mut Context<Self>) {
        self.issues_revision += 1;
        let revision = self.issues_revision;
        self.issues_loading = true;
        let dir = self.worktree.clone();
        self._issues_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    tempa_git::list_open_issues(&dir, ISSUE_LIMIT).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.issues_revision != revision {
                    return;
                }
                this.issues_loading = false;
                this.issues_loaded = true;
                match result {
                    Ok(issues) => {
                        this.issues = issues;
                        this.issues_error = None;
                    }
                    Err(error) => this.issues_error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        let revision = self.revision;
        self.list_loading = true;
        self.detail_loading = true;
        let list_dir = self.worktree.clone();
        let detail_dir = self.worktree.clone();
        self._list_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    tempa_git::list_open_prs(&list_dir, LIST_LIMIT).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                this.list_loading = false;
                match result {
                    Ok(prs) => {
                        this.prs = prs;
                        this.list_error = None;
                    }
                    Err(error) => this.list_error = Some(error.into()),
                }
                cx.notify();
            });
        });
        self._detail_task = cx.spawn(async move |this, cx| {
            let overview = cx
                .background_spawn(async move {
                    let host = tempa_git::detect_pr_host(&detail_dir);
                    let current = tempa_git::current_pr(&detail_dir).map_err(|e| e.to_string());
                    let checks = match &current {
                        Ok(Some(_)) => tempa_git::pr_checks(&detail_dir).map_err(|e| e.to_string()),
                        _ => Ok(Vec::new()),
                    };
                    let feedback = match &current {
                        Ok(Some(pr)) if host == PrHost::GitHub && pr.state == "OPEN" => {
                            tempa_git::pr_feedback(&detail_dir, pr.number)
                                .map_err(|e| e.to_string())
                        }
                        _ => Ok(Vec::new()),
                    };
                    Overview {
                        host,
                        current,
                        checks,
                        feedback,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                this.detail_loading = false;
                this.host = Some(overview.host);
                match overview.current {
                    Ok(current) => {
                        this.current = current;
                        this.current_error = None;
                    }
                    Err(error) => {
                        this.current = None;
                        this.current_error = Some(error.into());
                    }
                }
                match overview.checks {
                    Ok(checks) => {
                        this.checks = checks;
                        this.checks_error = None;
                    }
                    Err(error) => {
                        this.checks.clear();
                        this.checks_error = Some(error.into());
                    }
                }
                match overview.feedback {
                    Ok(feedback) => {
                        this.feedback = feedback;
                        this.feedback_error = None;
                    }
                    Err(error) => {
                        this.feedback.clear();
                        this.feedback_error = Some(error.into());
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// The PR the right pane shows.
    fn shown_pr(&self) -> Option<&PullRequestInfo> {
        match self.selected {
            Some(number) => self
                .prs
                .iter()
                .find(|pr| pr.number == number)
                .or_else(|| self.current.as_ref().filter(|pr| pr.number == number)),
            None => self.current.as_ref(),
        }
    }

    fn action_busy(&self) -> bool {
        self.checking_out.is_some() || self.merging.is_some() || self.commenting || self.creating
    }

    fn checkout(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.action_busy() {
            return;
        }
        let busy = git_busy(cx);
        let worktree = self.worktree.clone();
        let claimed = worktree.clone();
        if !busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(claimed.clone())
        }) {
            self.status = Some((true, ANOTHER_GIT_STEP.into()));
            cx.notify();
            return;
        }
        self.checking_out = Some(number);
        self.status = None;
        let action = self.action_revision;
        // Detached: the folder is freed even when this view is gone.
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    tempa_git::checkout_pr(&worktree, number).map_err(|e| e.to_string())
                })
                .await;
            release_git(&busy, &claimed, cx);
            let _ = this.update(cx, |this, cx| {
                if this.action_revision != action {
                    return;
                }
                this.checking_out = None;
                match result {
                    Ok(_) => {
                        this.status = Some((false, format!("Checked out #{number}.").into()));
                        // The checked-out branch's PR is now the current one.
                        this.selected = None;
                        this.load(cx);
                        cx.emit(PrViewEvent::CheckedOut(number));
                    }
                    Err(error) => this.status = Some((true, error.into())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn comment(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.action_busy() {
            return;
        }
        let body = self.comment_input.read(cx).value().trim().to_string();
        if body.is_empty() {
            self.status = Some((true, "Write a comment first.".into()));
            cx.notify();
            return;
        }
        self.commenting = true;
        self.status = None;
        let action = self.action_revision;
        let worktree = self.worktree.clone();
        self._action_task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    tempa_git::pr_comment(&worktree, number, &body).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.action_revision != action {
                    return;
                }
                this.commenting = false;
                match result {
                    Ok(_) => {
                        this.status = Some((false, format!("Commented on #{number}.").into()));
                        this.comment_input
                            .update(cx, |state, cx| state.set_value("", window, cx));
                    }
                    Err(error) => this.status = Some((true, error.into())),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Asks before merging `pr` at the head commit it had when the button was pressed.
    fn confirm_merge(&mut self, pr: PullRequestInfo, window: &mut Window, cx: &mut Context<Self>) {
        if self.action_busy() {
            return;
        }
        let owner = cx.entity().downgrade();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let pr = pr.clone();
            let number = pr.number;
            alert
                .title(format!("Merge PR #{number}?"))
                .description("This will squash-merge the pull request on the remote.")
                .confirm()
                .ok_text("Merge")
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.merge(&pr, cx));
                    true
                })
        });
    }

    fn merge(&mut self, pr: &PullRequestInfo, cx: &mut Context<Self>) {
        if self.action_busy() {
            return;
        }
        let number = pr.number;
        let Some(repository) = RepoId::from_pr_url(&pr.url) else {
            self.status = Some((true, format!("Couldn't read the URL of #{number}.").into()));
            cx.notify();
            return;
        };
        // GitLab keeps the project's own merge method, as before.
        let action = PrAction::Merge {
            method: if pr.host == PrHost::GitHub {
                MergeMethod::Squash
            } else {
                MergeMethod::Merge
            },
            head: pr.head_sha.clone(),
        };
        self.merging = Some(number);
        self.status = None;
        let revision = self.action_revision;
        let worktree = self.worktree.clone();
        self._action_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    tempa_git::run_pr_change(&worktree, &repository, number, &action)
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.action_revision != revision {
                    return;
                }
                this.merging = None;
                match result {
                    Ok(()) => {
                        this.status = Some((false, format!("Merged #{number}.").into()));
                        this.selected = None;
                        this.load(cx);
                    }
                    Err(error) => this.status = Some((true, error.into())),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.action_busy() {
            return;
        }
        let title = self.title_input.read(cx).value().trim().to_string();
        if title.is_empty() {
            self.status = Some((true, "Write a title first.".into()));
            cx.notify();
            return;
        }
        let body = self.body_input.read(cx).value().trim().to_string();
        let draft = self.draft;
        self.stop_generating();
        self.creating = true;
        self.status = None;
        let action = self.action_revision;
        let worktree = self.worktree.clone();
        self._action_task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    tempa_git::push_branch(&worktree).map_err(|e| e.to_string())?;
                    tempa_git::create_pr(&worktree, &title, &body, draft).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.action_revision != action {
                    return;
                }
                this.creating = false;
                match result {
                    Ok(url) => {
                        this.status = Some((false, format!("PR created: {}", url.trim()).into()));
                        this.form_open = false;
                        this.draft = false;
                        this.title_input
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        this.body_input
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        this.selected = None;
                        this.load(cx);
                    }
                    Err(error) => this.status = Some((true, error.into())),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        theme::layout::panel_header(cx)
            .child(
                Button::new("pr-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to chat")
                    .tooltip("Back to chat")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::Close))),
            )
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child("Pull requests & issues"),
            )
            .when_some(self.host, |this, host| {
                this.child(badge(
                    host_label(host),
                    palette.text_secondary,
                    palette.inset,
                ))
            })
            .child(div().flex_1())
            .child(
                Button::new("pr-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("Refresh")
                    .loading(self.list_loading || self.detail_loading || self.issues_loading)
                    .tooltip("Reload pull requests, checks and issues")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .when_some(self.ship.clone(), |this, (shipping, _)| {
                this.child(if shipping {
                    Button::new("pr-ship")
                        .outline()
                        .small()
                        .icon(IconName::CircleX)
                        .label("Stop shipping")
                        .tooltip("Stop pushing, fixing and merging this chat's branch")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::Ship(false))))
                } else {
                    Button::new("pr-ship")
                        .primary()
                        .small()
                        .icon(IconName::Rocket)
                        .label("Ship it")
                        .tooltip(
                            "Push, open a pull request, fix failing checks with the agent, \
                             then squash-merge",
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::Ship(true))))
                })
            })
            .child(
                Button::new("pr-new")
                    .outline()
                    .small()
                    .icon(IconName::Plus)
                    .label("New PR")
                    .selected(self.form_open)
                    .tooltip("Open the create pull request form")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.form_open = !this.form_open;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = theme::palette(cx);
        self.status.clone().map(|(is_error, text)| {
            div()
                .flex_none()
                .px_4()
                .py_2()
                .text_xs()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_color(if is_error {
                    cx.theme().danger
                } else {
                    palette.added
                })
                .child(text)
                .into_any_element()
        })
    }

    fn render_ship_note(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (shipping, note) = self.ship.clone()?;
        if note.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        Some(
            h_flex()
                .flex_none()
                .gap_2()
                .px_4()
                .py_2()
                .text_xs()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_color(palette.text_secondary)
                .when(shipping, |this| this.child(Spinner::new().xsmall()))
                .child(if shipping {
                    format!("Shipping: {note}")
                } else {
                    format!("Last ship: {note}")
                })
                .into_any_element(),
        )
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let creating = self.creating;
        v_flex()
            .flex_none()
            .px_4()
            .py_4()
            .gap_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(Icon::new(IconName::ChevronDown).xsmall())
                    .child(div().text_sm().font_medium().child("Create PR"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Pushes the current branch, then opens the PR."),
                    ),
            )
            .child(
                Input::new(&self.title_input)
                    .px_3()
                    .h(theme::layout::input_h()),
            )
            .child(Textarea::new(&self.body_input))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("pr-draft")
                            .checked(self.draft)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.draft = *checked;
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().child("Draft"))
                    .child(div().flex_1())
                    .when(self.writer.is_some(), |this| {
                        let writing = self.generating.is_some();
                        this.child(
                            Button::new("pr-write")
                                .ghost()
                                .small()
                                .label(if writing { "Cancel" } else { "Generate" })
                                .accessibility_label(if writing {
                                    "Cancel writing the pull request"
                                } else {
                                    "Generate a title and description"
                                })
                                .tooltip("Write the title and description from the branch")
                                .disabled(creating)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_text(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("pr-create")
                            .primary()
                            .small()
                            .label("Create")
                            .loading(creating)
                            .disabled(creating)
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = match self.tab {
            ListTab::PullRequests => self.render_pr_rows(cx),
            ListTab::Issues => self.render_issue_rows(cx),
        };
        let tab = self.tab;
        let issue_label = if self.issues_loaded {
            format!("Issues ({})", self.issues.len())
        } else {
            "Issues".to_string()
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .h(theme::layout::subbar_h())
                    .px_3()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("pr-tab-prs")
                            .ghost()
                            .xsmall()
                            .label(format!("Open PRs ({})", self.prs.len()))
                            .selected(tab == ListTab::PullRequests)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_tab(ListTab::PullRequests, cx)
                            })),
                    )
                    .child(
                        Button::new("pr-tab-issues")
                            .ghost()
                            .xsmall()
                            .label(issue_label)
                            .selected(tab == ListTab::Issues)
                            .tooltip("Open issues; start a thread from one")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.show_tab(ListTab::Issues, cx)),
                            ),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// A centred spinner, error or hint for an empty list.
    fn render_empty(
        &self,
        loading: bool,
        loading_text: &'static str,
        error: Option<SharedString>,
        hint: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let content = if loading {
            v_flex()
                .items_center()
                .gap_3()
                .child(Spinner::new())
                .child(div().text_sm().text_color(muted).child(loading_text))
                .into_any_element()
        } else if let Some(error) = error {
            div()
                .text_sm()
                .text_center()
                .text_color(cx.theme().danger)
                .child(error)
                .into_any_element()
        } else {
            div()
                .text_sm()
                .text_center()
                .text_color(muted)
                .child(hint)
                .into_any_element()
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px_4()
            .child(content)
            .into_any_element()
    }

    fn render_issue_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.issues.is_empty() {
            let hint = match self.host {
                Some(h) if !host_supported(h) => {
                    "Issues are only supported for GitHub and GitLab remotes."
                }
                _ => "No open issues.",
            };
            return self.render_empty(
                self.issues_loading,
                "Loading issues\u{2026}",
                self.issues_error.clone(),
                hint,
                cx,
            );
        }
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let border = cx.theme().border;
        let rows = self.issues.iter().enumerate().map(|(ix, issue)| {
            let number = issue.number;
            let url = issue.url.clone();
            let start = issue.clone();
            h_flex()
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_2p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(border)
                .child(
                    v_flex()
                        .flex_1()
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
                                        .child(issue.title.clone()),
                                ),
                        )
                        .when(!issue.labels.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(muted)
                                    .child(issue.labels.join(" \u{b7} ")),
                            )
                        }),
                )
                .child(
                    Button::new(("issue-start", ix))
                        .outline()
                        .xsmall()
                        .icon(IconName::Play)
                        .label("Start thread")
                        .tooltip("New thread that works on this issue")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(PrViewEvent::StartFromIssue(start.clone()))
                        })),
                )
                .child(
                    Button::new(("issue-open", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ExternalLink)
                        .accessibility_label(format!("Open issue #{number} in the browser"))
                        .tooltip("Open in browser")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
        });
        v_flex()
            .id("issue-list")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn render_pr_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let shown = self.shown_pr().map(|pr| pr.number);
        if self.prs.is_empty() {
            return self.render_empty(
                self.list_loading,
                "Loading pull requests\u{2026}",
                self.list_error.clone(),
                empty_list_hint(self.host),
                cx,
            );
        }
        let rows = self.prs.iter().map(|pr| {
            let number = pr.number;
            ListItem::new(SharedString::from(format!("pr-row:{number}")))
                .selected(shown == Some(number))
                .px_3p5()
                .py_2p5()
                .w_full()
                .min_w_0()
                .accessibility_label(format!("#{number} {}", pr.title))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(number);
                    cx.notify();
                }))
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
                                        .child(pr.title.clone()),
                                )
                                .when(pr.is_draft, |this| {
                                    this.child(badge(
                                        "Draft",
                                        palette.text_secondary,
                                        palette.inset,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(format!("{} \u{2192} {}", pr.head_branch, pr.base_branch)),
                        ),
                )
        });
        v_flex()
            .id("pr-list")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let Some(pr) = self.shown_pr().cloned() else {
            let text: SharedString = if self.detail_loading {
                "Loading\u{2026}".into()
            } else if let Some(error) = self.current_error.clone() {
                error
            } else if self.prs.is_empty() {
                "No pull request for the current branch. Use New PR to open one.".into()
            } else {
                "Select a pull request.".into()
            };
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .px_6()
                .child(div().text_sm().text_center().text_color(muted).child(text))
                .into_any_element();
        };
        let number = pr.number;
        let url = pr.url.clone();
        // What a press of "Merge PR" merges: this pull request at this head commit.
        let shown = pr.clone();
        let busy = self.action_busy();
        let is_current = self.current.as_ref().is_some_and(|c| c.number == number);
        let state_color = match pr.state.as_str() {
            "OPEN" => palette.added,
            "MERGED" => palette.accent,
            _ => palette.removed,
        };
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .id("pr-detail")
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .py_5()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .child(format!("#{number}")),
                            )
                            .child(badge(&pr.state, state_color, palette.inset))
                            .when(pr.is_draft, |this| {
                                this.child(badge("Draft", palette.text_secondary, palette.inset))
                            }),
                    )
                    .child(div().text_base().font_semibold().child(pr.title.clone()))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .font_family(mono)
                            .text_color(muted)
                            .child(Icon::new(IconName::GitBranch).xsmall())
                            .child(format!("{} \u{2192} {}", pr.head_branch, pr.base_branch)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("pr-checkout")
                            .primary()
                            .small()
                            .icon(IconName::Download)
                            .label("Checkout PR")
                            .loading(self.checking_out == Some(number))
                            .disabled(busy)
                            .tooltip("Check out this pull request in the worktree")
                            .on_click(cx.listener(move |this, _, _, cx| this.checkout(number, cx))),
                    )
                    .child(
                        Button::new("pr-open")
                            .outline()
                            .small()
                            .icon(IconName::ExternalLink)
                            .label("Open in Browser")
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                    .when(
                        is_current && pr.state == "OPEN" && self.ship.is_some(),
                        |this| {
                            this.child(
                            Button::new("pr-update")
                                .outline()
                                .small()
                                .icon(IconName::GitBranch)
                                .label("Update branch")
                                .disabled(busy)
                                .tooltip(
                                    "Merge the base branch into this branch; the agent resolves \
                                     conflicts",
                                )
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::UpdateBranch)),
                                ),
                        )
                        },
                    )
                    .when(pr.state == "OPEN", |this| {
                        this.child(
                            Button::new("pr-merge")
                                .outline()
                                .small()
                                .icon(IconName::GitPullRequest)
                                .label("Merge PR")
                                .loading(self.merging == Some(number))
                                .disabled(busy)
                                .tooltip("Squash-merge this pull request")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_merge(shown.clone(), window, cx)
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.comment_input)
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        Button::new("pr-comment")
                            .outline()
                            .small()
                            .label("Comment")
                            .loading(self.commenting)
                            .disabled(busy)
                            .tooltip("Post this comment on the pull request")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.comment(number, window, cx)
                            })),
                    ),
            )
            .child(self.render_checks(is_current, &palette, cx))
            .when(is_current && pr.state == "OPEN", |this| {
                this.child(self.render_feedback(&palette, cx))
            })
            .into_any_element()
    }

    fn render_feedback(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let github = self.host == Some(PrHost::GitHub);
        let body: AnyElement = if !github {
            note("Review comments are available for GitHub only.".into()).into_any_element()
        } else if self.detail_loading {
            h_flex()
                .gap_2()
                .child(Spinner::new())
                .child(note("Loading review comments\u{2026}".into()))
                .into_any_element()
        } else if let Some(error) = self.feedback_error.clone() {
            div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(error)
                .into_any_element()
        } else if self.feedback.is_empty() {
            note("No open review comments.".into()).into_any_element()
        } else {
            v_flex()
                .gap_2()
                .children(
                    self.feedback
                        .iter()
                        .enumerate()
                        .map(|(ix, item)| feedback_row(ix, item, palette, cx)),
                )
                .into_any_element()
        };
        let can_send = github && !self.detail_loading && !self.feedback.is_empty();
        let auto_send = self.auto_send.filter(|_| github);
        v_flex()
            .gap_3()
            .pt_4()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().font_medium().child("Review Comments"))
                    .child(div().flex_1())
                    .when(can_send, |this| {
                        this.child(
                            Button::new("pr-send-review")
                                .outline()
                                .xsmall()
                                .icon(IconName::Sparkles)
                                .label("Send to agent")
                                .tooltip("Send the comments not sent yet to this thread's agent")
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::SendReview)),
                                ),
                        )
                    })
                    .when_some(auto_send, |this, on| {
                        this.child(Switch::new("pr-autosend").checked(on).on_click(cx.listener(
                            |this, checked: &bool, _, cx| {
                                this.auto_send = Some(*checked);
                                cx.emit(PrViewEvent::SetAutoSendReview(*checked));
                                cx.notify();
                            },
                        )))
                        .child(div().text_sm().child("Auto-send"))
                    }),
            )
            .when(auto_send == Some(true), |this| {
                this.child(note(AUTO_SEND_NOTE.into()))
            })
            .child(body)
            .into_any_element()
    }

    fn render_checks(
        &self,
        is_current: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let body: AnyElement = if self.host != Some(PrHost::GitHub) && self.host.is_some() {
            note("CI checks are available for GitHub only.".into()).into_any_element()
        } else if !is_current {
            note(
                "Checks are shown for the checked-out branch. Check out this PR to see them."
                    .into(),
            )
            .into_any_element()
        } else if self.detail_loading {
            h_flex()
                .gap_2()
                .child(Spinner::new())
                .child(note("Loading checks\u{2026}".into()))
                .into_any_element()
        } else if let Some(error) = self.checks_error.clone() {
            div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(error)
                .into_any_element()
        } else if self.checks.is_empty() {
            note("No checks reported.".into()).into_any_element()
        } else {
            v_flex()
                .gap_1()
                .children(
                    self.checks
                        .iter()
                        .enumerate()
                        .map(|(ix, check)| check_row(ix, check, palette, cx)),
                )
                .into_any_element()
        };
        let github = self.host == Some(PrHost::GitHub);
        let can_fix = is_current
            && github
            && !self.detail_loading
            && self.checks.iter().any(|c| check_failed(&c.state));
        let auto_fix = self.auto_fix.filter(|_| is_current && github);
        v_flex()
            .gap_3()
            .pt_4()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().font_medium().child("CI Checks"))
                    .child(div().flex_1())
                    .when(can_fix, |this| {
                        this.child(
                            Button::new("pr-fix-checks")
                                .outline()
                                .xsmall()
                                .icon(IconName::Sparkles)
                                .label("Fix with agent")
                                .tooltip("Send the failing logs to this thread's agent")
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::FixChecks)),
                                ),
                        )
                    })
                    .when_some(auto_fix, |this, on| {
                        this.child(Switch::new("pr-autofix").checked(on).on_click(cx.listener(
                            |this, checked: &bool, _, cx| {
                                this.auto_fix = Some(*checked);
                                cx.emit(PrViewEvent::SetAutoFix(*checked));
                                cx.notify();
                            },
                        )))
                        .child(div().text_sm().child("Auto-fix"))
                    }),
            )
            .when(auto_fix == Some(true), |this| {
                this.child(note(AUTO_FIX_NOTE.into()))
            })
            .child(body)
            .into_any_element()
    }
}

impl Render for PrView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("pr-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .children(self.render_status(cx))
            .children(self.render_ship_note(cx))
            .when(self.form_open, |this| this.child(self.render_form(cx)))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("pr-panes")
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(220.)..px(480.))
                                .child(self.render_list(cx)),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(320.)..px(4000.))
                                .child(self.render_detail(cx)),
                        ),
                ),
            )
    }
}

/// What the checks section says while auto-fix is on.
const AUTO_FIX_NOTE: &str = "Auto-fix is on: when every check has finished and one failed, \
     Tempa sends the failing log to this thread once per push, at most 3 times in a row.";

/// What the review comments section says while auto-send is on.
const AUTO_SEND_NOTE: &str = "Auto-send is on: new comments from the repository's team go to \
     this thread's agent while the app is open. Comments from other people wait for Send to agent.";

/// How much of a comment the panel shows.
const FEEDBACK_PREVIEW_CHARS: usize = 400;

/// What kind of feedback `item` is, for its row.
fn feedback_label(item: &FeedbackItem) -> String {
    match &item.kind {
        FeedbackKind::Inline { .. } => item.location(),
        FeedbackKind::Review { state } if state == "CHANGES_REQUESTED" => {
            "Changes requested".to_owned()
        }
        FeedbackKind::Review { .. } => "Review".to_owned(),
        FeedbackKind::Comment => "Comment".to_owned(),
    }
}

/// `text` cut to `max` characters, with an ellipsis when cut.
fn preview(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}\u{2026}", &text[..end]),
        None => text.to_owned(),
    }
}

fn feedback_row(ix: usize, item: &FeedbackItem, palette: &Palette, cx: &mut App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let url = item.url.clone();
    v_flex()
        .id(("pr-feedback", ix))
        .gap_1()
        .px_3()
        .py_2()
        .rounded(px(6.))
        .bg(palette.inset)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .text_xs()
                .child(div().font_medium().child(item.author.clone()))
                .when(!item.trusted, |this| {
                    this.child(badge(
                        "Outside the team",
                        palette.warning,
                        palette.warning_surface,
                    ))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(muted)
                        .child(feedback_label(item)),
                )
                .when(!url.is_empty(), |this| {
                    this.child(
                        Button::new(("pr-feedback-open", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::ExternalLink)
                            .tooltip("Open on GitHub")
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                }),
        )
        .child(
            div()
                .text_sm()
                .child(preview(&item.body, FEEDBACK_PREVIEW_CHARS)),
        )
        .into_any_element()
}

/// A small rounded label.
fn badge(text: &str, fg: Hsla, bg: Hsla) -> AnyElement {
    div()
        .flex_none()
        .px_1p5()
        .rounded(px(4.))
        .text_xs()
        .text_color(fg)
        .bg(bg)
        .child(text.to_string())
        .into_any_element()
}

/// One row of the CI checks list: name, status badge and an optional link.
fn check_row(ix: usize, check: &PrCheck, palette: &Palette, cx: &mut App) -> AnyElement {
    let (color, surface) = match check_tone(&check.state) {
        Tone::Success => (palette.added, palette.added_surface),
        Tone::Failure => (cx.theme().danger, palette.removed.opacity(0.15)),
        Tone::Pending => (palette.warning, palette.warning_surface),
        Tone::Neutral => (palette.text_secondary, palette.inset),
    };
    let link = check.link.clone();
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .truncate()
                .child(check.name.clone()),
        )
        .child(badge(&check.state, color, surface))
        .when_some(link, |this, url| {
            this.child(
                Button::new(("pr-check-link", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .accessibility_label(format!("Open {} details", check.name))
                    .tooltip("Open check details")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
        })
        .text_color(cx.theme().foreground)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn a_checkout_waits_for_the_git_step_in_its_folder(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        // No repository, so the checkout itself fails at once.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_path_buf();
        let busy = cx.update(git_busy);
        busy.update(cx, |busy, _| busy.insert(path.clone()));
        let window = cx.add_window(|window, cx| PrView::new(path.clone(), window, cx));
        cx.run_until_parked();
        window
            .update(cx, |view, _, cx| {
                view.checkout(7, cx);
                assert_eq!(view.status, Some((true, ANOTHER_GIT_STEP.into())));
                assert_eq!(view.checking_out, None);
                assert!(busy.read(cx).contains(&path), "the other step keeps it");
                busy.update(cx, |busy, _| busy.clear());
                view.checkout(7, cx);
                assert!(busy.read(cx).contains(&path));
            })
            .unwrap();
        cx.run_until_parked();
        busy.read_with(cx, |busy, _| assert!(busy.is_empty()));
    }

    #[test]
    fn check_states_map_to_tones() {
        for (state, tone) in [
            ("SUCCESS", Tone::Success),
            ("success", Tone::Success),
            ("FAILURE", Tone::Failure),
            ("ERROR", Tone::Failure),
            ("PENDING", Tone::Pending),
            ("IN_PROGRESS", Tone::Pending),
            ("SKIPPED", Tone::Neutral),
            ("", Tone::Neutral),
        ] {
            assert_eq!(check_tone(state), tone, "{state}");
        }
    }

    #[test]
    fn host_labels_and_support() {
        assert_eq!(host_label(PrHost::AzureDevOps), "Azure DevOps");
        assert_eq!(host_label(PrHost::GitHub), "GitHub");
        assert!(host_supported(PrHost::GitLab));
        assert!(!host_supported(PrHost::Bitbucket));
        assert!(empty_list_hint(Some(PrHost::Forgejo)).contains("only supported"));
        assert!(empty_list_hint(Some(PrHost::GitHub)).contains("`gh`"));
    }

    #[test]
    fn feedback_rows_name_where_the_comment_is() {
        let item = |kind| FeedbackItem {
            id: "1".into(),
            kind,
            author: "ana".into(),
            is_bot: false,
            trusted: true,
            body: "Rename this.".into(),
            url: String::new(),
            created_at: String::new(),
        };
        let inline = item(FeedbackKind::Inline {
            path: "src/lib.rs".into(),
            line: Some(12),
        });
        assert_eq!(feedback_label(&inline), "src/lib.rs:12");
        let review = item(FeedbackKind::Review {
            state: "CHANGES_REQUESTED".into(),
        });
        assert_eq!(feedback_label(&review), "Changes requested");
        assert_eq!(feedback_label(&item(FeedbackKind::Comment)), "Comment");
        assert_eq!(preview("  short  ", 10), "short");
        assert_eq!(preview("abcdef", 3), "abc\u{2026}");
    }
}
