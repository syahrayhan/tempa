//! The diff panel: the files a scope changed, stacked under foldable headers with a tree of
//! them beside it, and a menu per file to edit, stage or revert it.
//!
//! All git work runs on the background executor. Every request carries a revision number
//! so a slow answer can never overwrite a newer selection or a newer refresh.

use crate::motion::Button;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    StyledExt as _,
    button::{ButtonVariant, ButtonVariants as _},
    diff::{Diff, DiffEvent, DiffFile, DiffMode, DiffState},
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
    uniform_list,
};
use perihelion_core::{ThreadId, ThreadStatus};
use perihelion_engine::{DiffView, DiffViewScope};
use perihelion_git::{
    ChangeKind, DiffLineKind, DiffRange, FileChange, Hunk, changes_from_patch, is_test_path,
};

use crate::change_tree::diff_stat;
use crate::review_comment::{CommentBox, PendingComments};
use crate::theme;
use crate::working_copy::save_pending;
use crate::writer::{Writer, confirm_replace};

mod comments;
mod edit;
mod files;
mod find;
mod panel;
mod scope;
mod writing;

use scope::{DiffScope, RepoFacts, ScopeChanges, Shown};

/// The folders with a git step running, shared by every place that can start one.
pub(crate) type GitBusy = Entity<HashSet<PathBuf>>;

struct RunningGit(GitBusy);

impl Global for RunningGit {}

/// The app's one set, so a window opened again still sees what runs.
pub(crate) fn git_busy(cx: &mut App) -> GitBusy {
    if let Some(running) = cx.try_global::<RunningGit>() {
        return running.0.clone();
    }
    let busy: GitBusy = cx.new(|_| HashSet::new());
    cx.set_global(RunningGit(busy.clone()));
    busy
}

/// Frees the folder, whether or not the view that claimed it is still there.
pub(crate) fn release_git<C: AppContext>(busy: &GitBusy, worktree: &Path, cx: &mut C) {
    busy.update(cx, |busy, cx| {
        busy.remove(worktree);
        cx.notify();
    });
}

pub(crate) const ANOTHER_GIT_STEP: &str = "Another git step is running in this folder.";

/// Registers the review's own shortcuts at application startup.
pub(crate) fn init(cx: &mut App) {
    find::init(cx);
}

/// One way to look at changes that the user picked in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewChange {
    Scope(DiffViewScope),
    FileTree(bool),
    HideTests(bool),
    Layout(DiffMode),
}

/// Events a [`ReviewView`] emits for its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// A hunk or a whole file was reverted on disk, or an edited file was saved.
    ChangesReverted,
    /// The user picked another way to look at changes, which other chats open with too.
    ViewChanged(ViewChange),
    /// The user asked to see this file.
    OpenFile(PathBuf),
    /// The user showed or hid the Git actions row.
    ShowGitActions(bool),
    /// The user asked to review another candidate of the comparison.
    ShowCandidate(ThreadId),
    /// The user picked a candidate's result as the comparison's winner.
    PickCandidate {
        comparison_id: String,
        thread_id: ThreadId,
    },
}

/// One candidate of a best-of-N comparison, as the review's compare strip shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareEntry {
    pub thread_id: ThreadId,
    /// The agent's name.
    pub label: SharedString,
    pub status: ThreadStatus,
    pub files_changed: usize,
    pub additions: u64,
    pub deletions: u64,
}

/// The candidates of the comparison the reviewed thread belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareStrip {
    pub comparison_id: String,
    /// The candidate whose worktree the review shows.
    pub current: ThreadId,
    pub winner: Option<ThreadId>,
    pub entries: Vec<CompareEntry>,
}

/// The git action behind the commit bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitAction {
    CommitAll,
    CommitStaged,
    CommitAndPush,
    Push,
}

const MOVED_BRANCH: &str = "The folder moved to another branch while the text was written.";

fn current_branch(worktree: &Path) -> Option<String> {
    let repo = perihelion_git::Repo::discover(worktree).ok()?;
    repo.current_branch().ok().flatten()
}

/// Runs `action` and says whether it left a new commit behind; `None` when a commit is there
/// that may not be this one.
fn run_git_action(
    worktree: &Path,
    action: GitAction,
    message: impl FnOnce() -> Result<String, String>,
) -> (Option<bool>, Result<String, String>) {
    let text = |error: perihelion_git::Error| error.to_string();
    if action == GitAction::Push {
        return (
            Some(false),
            perihelion_git::push_branch(worktree).map_err(text),
        );
    }
    let started = current_branch(worktree);
    if let Some(branch) = &started
        && perihelion_git::is_protected_branch(branch)
    {
        return (
            Some(false),
            Err(format!(
                "Refusing to commit directly to protected branch `{branch}`. Switch to a feature branch first."
            )),
        );
    }
    let message = match message() {
        Ok(message) => message,
        Err(error) => return (Some(false), Err(error)),
    };
    // Writing the message can take a minute.
    if current_branch(worktree) != started {
        return (
            Some(false),
            Err(format!("{MOVED_BRANCH} Nothing was committed.")),
        );
    }
    let commit = if action == GitAction::CommitStaged {
        perihelion_git::commit_staged(worktree, &message)
    } else {
        perihelion_git::commit_all(worktree, &message)
    };
    match commit {
        Ok(_) if action == GitAction::CommitAndPush => (
            Some(true),
            perihelion_git::push_branch(worktree).map_err(text),
        ),
        Ok(sha) => (Some(true), Ok(sha)),
        Err(error @ perihelion_git::Error::UnprovenCommit { .. }) => (None, Err(text(error))),
        Err(error) => (Some(false), Err(text(error))),
    }
}

/// Where the list of changed files stands.
#[derive(Clone, Debug)]
enum Phase {
    /// The first read of a worktree is running.
    Loading,
    /// The list is usable; a refresh may be running on top of it.
    Ready,
    /// The first read failed.
    Failed(SharedString),
}

/// A hunk of the selected file, as shown in the "Revert hunk" menu.
#[derive(Clone, Debug)]
struct HunkSummary {
    /// The hunk as it was read, so that no other text is reverted in its place.
    hunk: Arc<Hunk>,
    /// It changes whitespace that the diff on screen leaves out.
    hides_whitespace: bool,
    additions: usize,
    deletions: usize,
}

/// The parsed patch of the files in scope, produced off the UI thread.
struct FileDiff {
    files: Vec<DiffFile>,
    /// The hunks of each file, by path, as [`perihelion_git::revert_hunk`] numbers them.
    hunks: HashMap<String, Arc<Vec<HunkSummary>>>,
}

/// A view that lets the user inspect and revert the changes an agent made in a worktree.
pub struct ReviewView {
    worktree: PathBuf,
    /// The repository `worktree` is in, which the paths of `changes` start from.
    root: PathBuf,
    /// The repositories of a multi-repo project, by name, with the checkout
    /// this chat uses in each. Empty for a single repository.
    repositories: Vec<(SharedString, PathBuf)>,
    /// One turn of every repository at once, read only.
    all_repositories: bool,
    phase: Phase,
    changes: Arc<Vec<FileChange>>,
    /// Path of the selected file, relative to the repository root.
    selected: Option<String>,
    /// The file to go to once the next read is in.
    reveal: Option<String>,
    /// The patch currently installed in `diff`, so a refresh keeps the scroll position.
    patch: String,
    /// Why the diffs could not be read; the file list still works.
    diff_error: Option<SharedString>,
    hunks: Arc<HashMap<String, Arc<Vec<HunkSummary>>>>,
    /// Every parsed file; `diff` leaves the hidden tests out.
    files: Vec<DiffFile>,
    diff: Entity<DiffState>,
    /// Long lines wrap instead of scrolling sideways.
    wrap: bool,
    /// Leave whitespace-only edits out of the diffs.
    ignore_whitespace: bool,
    /// Files start collapsed to their headers.
    files_collapsed: bool,
    /// Files the user folded or unfolded against `files_collapsed`.
    toggled: HashSet<String>,
    /// The open "Find in diff" bar.
    find: Option<find::Find>,
    refreshing: bool,
    reverting: bool,
    /// Commit message typed in the commit bar.
    pub(crate) commit_message: Entity<TextareaState>,
    /// Writes commit and pull request text; `None` while that is off.
    writer: Option<Writer>,
    /// Stops the message "Generate" is writing.
    generating: Option<Arc<AtomicBool>>,
    /// A commit or push is running in the background.
    committing: bool,
    /// Whether the commit and push row shows.
    git_actions: bool,
    /// Stops the running commit or push.
    git_cancel: Arc<AtomicBool>,
    /// Outcome of the last commit or push: `(is_error, text)`.
    commit_status: Option<(bool, SharedString)>,
    /// The last push did not go through, so the button offers it again.
    push_failed: bool,
    git_busy: GitBusy,
    _git_busy_observer: Subscription,
    /// The unsent comments, shared with the composer.
    comments: PendingComments,
    comments_observer: Subscription,
    /// The box a comment is typed in, shared with the owner.
    comment_box: Entity<CommentBox>,
    comment_input: Entity<InputState>,
    box_observer: Subscription,
    /// Whether the diff has the open box's lines, by the box's id.
    box_checked: Cell<Option<(u64, bool)>>,
    /// Whether the file tree shows beside the diffs.
    file_tree: bool,
    closed_folders: HashSet<String>,
    /// Filter box above the file tree.
    filter_input: Entity<InputState>,
    /// Lower-cased, trimmed text of `filter_input`.
    filter_query: String,
    /// Leave test and spec files out.
    hide_tests: bool,
    /// Files marked viewed, with how they looked then.
    viewed: HashMap<String, ViewedMark>,
    action_error: Option<SharedString>,
    /// The comparison the reviewed thread belongs to, if any.
    compare: Option<CompareStrip>,
    /// The chat whose turns the scope menu lists.
    thread: Option<String>,
    /// What the header's menus list; reloaded with the change list.
    facts: RepoFacts,
    base_picker: panel::BasePicker,
    header_w: Rc<Cell<Pixels>>,
    /// The scope asked for.
    scope: DiffScope,
    /// What the changes on screen compare.
    shown: Shown,
    /// Bumped by every change-list request; older answers are dropped.
    revision: u64,
    files_focus: FocusHandle,
    files_scroll: UniformListScrollHandle,
    /// The file open in the editor, kept while another file is selected.
    editing: Option<edit::DiffEdit>,
    /// The editor, not the diff, shows for the edited file.
    edit_open: bool,
    /// The file to edit is being read.
    edit_loading: bool,
    _edit_task: Task<()>,
    _changes_task: Task<()>,
    _facts_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewEvent> for ReviewView {}

impl ReviewView {
    /// Creates the view and starts reading the changes of `worktree` in the background.
    pub fn new(worktree: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|cx| DiffState::new([], cx).with_mode(DiffMode::Unified));
        let commit_message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .placeholder("Commit message")
        });
        let comments: PendingComments = cx.new(|_| Vec::new());
        let comments_observer = cx.observe(&comments, |_, _, cx| cx.notify());
        let comment_box = CommentBox::new(comments.clone(), window, cx);
        let comment_input = comment_box.read(cx).input.clone();
        let box_observer = cx.observe(&comment_box, |_, _, cx| cx.notify());
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter files\u{2026}"));
        let git_busy = git_busy(cx);
        let _git_busy_observer = cx.observe(&git_busy, |_, _, cx| cx.notify());
        let files_focus = cx.focus_handle().tab_stop(true);
        files_focus.focus(window, cx);
        let subscriptions = vec![
            cx.subscribe_in(
                &filter_input,
                window,
                |this, state, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.filter_query = state.read(cx).value().trim().to_lowercase();
                        cx.notify();
                    }
                },
            ),
            cx.on_focus(&files_focus, window, |_, _, cx| cx.notify()),
            cx.on_blur(&files_focus, window, |_, _, cx| cx.notify()),
            cx.observe(&diff, |_, _, cx| cx.notify()),
            cx.subscribe(&diff, |this, _, event: &DiffEvent, cx| {
                match event {
                    DiffEvent::FileExpanded(path) => this.note_fold(path, false),
                    DiffEvent::FileCollapsed(path) => this.note_fold(path, true),
                    _ => return,
                }
                cx.notify();
            }),
        ];
        let viewed = VIEWED
            .lock()
            .ok()
            .and_then(|marks| marks.as_ref()?.get(&worktree).cloned())
            .unwrap_or_default();
        let mut this = Self {
            root: worktree.clone(),
            worktree,
            phase: Phase::Loading,
            changes: Arc::default(),
            selected: None,
            reveal: None,
            patch: String::new(),
            diff_error: None,
            hunks: Arc::default(),
            files: Vec::new(),
            diff,
            wrap: theme::code_wrap(),
            ignore_whitespace: true,
            files_collapsed: true,
            toggled: HashSet::new(),
            find: None,
            refreshing: false,
            reverting: false,
            repositories: Vec::new(),
            all_repositories: false,
            commit_message,
            writer: None,
            generating: None,
            committing: false,
            git_actions: false,
            git_cancel: Arc::default(),
            commit_status: None,
            push_failed: false,
            git_busy,
            _git_busy_observer,
            comments,
            comments_observer,
            comment_box,
            comment_input,
            box_observer,
            box_checked: Cell::default(),
            file_tree: false,
            closed_folders: HashSet::new(),
            filter_input,
            filter_query: String::new(),
            hide_tests: false,
            viewed,
            action_error: None,
            compare: None,
            thread: None,
            facts: RepoFacts::default(),
            base_picker: panel::BasePicker::new(window, cx),
            header_w: Rc::default(),
            shown: Shown::nothing(DiffScope::Branch(None)),
            scope: DiffScope::Branch(None),
            revision: 0,
            files_focus,
            files_scroll: UniformListScrollHandle::new(),
            editing: None,
            edit_open: false,
            edit_loading: false,
            _edit_task: Task::ready(()),
            _changes_task: Task::ready(()),
            _facts_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.load_changes(cx);
        this
    }

    /// Points the view at another worktree and reads it from scratch.
    pub fn set_worktree(&mut self, worktree: PathBuf, cx: &mut Context<Self>) {
        self.root.clone_from(&worktree);
        self.worktree = worktree;
        self.facts = RepoFacts::default();
        // A base, a turn or a commit belongs to the repository just left.
        self.base_picker.forget();
        self.scope = DiffScope::remembered(self.scope.to_remember().unwrap_or_default());
        self.shown = Shown::nothing(self.scope.clone());
        self.reveal = None;
        self.closed_folders.clear();
        self.all_repositories = false;
        self.clear_changes(cx);
        self.committing = false;
        self.commit_status = None;
        self.push_failed = false;
        self.stop_generating();
        self.reset_editor();
        self.load_changes(cx);
    }

    /// Sets the repositories the header can switch between. Shown only when
    /// there is more than one.
    pub fn set_repositories(
        &mut self,
        repositories: Vec<(SharedString, PathBuf)>,
        cx: &mut Context<Self>,
    ) {
        self.repositories = repositories;
        // A plain project folder has no changes of its own to show.
        if let Some((_, first)) = self.repositories.first()
            && !self.repositories.iter().any(|(_, at)| *at == self.worktree)
        {
            self.switch_repository(first.clone(), cx);
        }
        cx.notify();
    }

    /// The repository a git step acts on, named when the project has several.
    fn git_repository(&self) -> Option<&SharedString> {
        if self.all_repositories {
            return None;
        }
        self.repositories
            .iter()
            .find(|(_, path)| *path == self.worktree)
            .map(|(name, _)| name)
    }

    /// `text` about a git step, led by the repository it was in.
    fn in_repository(&self, text: SharedString) -> SharedString {
        match self.git_repository() {
            Some(name) => format!("{name}: {text}").into(),
            None => text,
        }
    }

    /// Shows the changes of another repository of the project. Refused while
    /// an edit is unsaved, so nothing typed is lost.
    fn switch_repository(&mut self, worktree: PathBuf, cx: &mut Context<Self>) {
        let same = worktree == self.worktree && !self.all_repositories;
        if same || self.unsaved_edit_blocks("switching repositories", cx) {
            return;
        }
        if self.committing {
            self.action_error =
                Some("Wait for the commit to finish before switching repositories.".into());
            cx.notify();
            return;
        }
        self.set_worktree(worktree, cx);
    }

    /// Shows a turn of every repository at once: the one on show, or the latest.
    pub(crate) fn show_all_repositories(&mut self, cx: &mut Context<Self>) {
        if self.all_repositories
            || self.repositories.len() < 2
            || self.unsaved_edit_blocks("switching repositories", cx)
        {
            return;
        }
        if !self.scope.of_a_turn() {
            self.scope = DiffScope::LatestTurn;
        }
        self.all_repositories = true;
        self.reset_editor();
        self.clear_changes(cx);
        self.load_changes(cx);
    }

    /// Goes to `path` of the latest turn in the repository `worktree`.
    pub(crate) fn show_turn_change(&mut self, worktree: &Path, path: &str, cx: &mut Context<Self>) {
        self.switch_repository(worktree.to_path_buf(), cx);
        if self.worktree != worktree || self.all_repositories {
            return;
        }
        self.set_scope(DiffScope::LatestTurn, cx);
        if self.scope != DiffScope::LatestTurn {
            return;
        }
        if self.hide_tests && is_test_path(path) {
            self.hide_tests = false;
            self.install_files(cx);
        }
        self.reveal = Some(path.to_string());
        if !self.refreshing {
            self.load_changes(cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn commit_message(&self) -> &Entity<TextareaState> {
        &self.commit_message
    }

    /// Refuses a change of view that would drop an editor with text not on disk.
    fn unsaved_edit_blocks(&mut self, what: &str, cx: &mut Context<Self>) -> bool {
        let Some(path) = self.unsaved_path(cx) else {
            return false;
        };
        self.save_edit(cx);
        self.action_error =
            Some(format!("Save or discard your edits to {path} before {what}.").into());
        cx.notify();
        true
    }

    fn unsaved_path(&self, cx: &App) -> Option<String> {
        let edit = self.editing.as_ref()?;
        let copy = edit.working.read(cx);
        (copy.dirty || copy.saving).then(|| edit.path.clone())
    }

    /// Whether dropping this view would lose something the user typed or has not seen.
    pub(crate) fn holds_state(&self, cx: &App) -> bool {
        self.committing
            || self.generating.is_some()
            || self.commit_status.is_some()
            || !self.commit_message.read(cx).value().is_empty()
            || self.unsaved_path(cx).is_some()
    }

    /// Reads the status and the selected diff again. The selection is kept when the file still
    /// has changes.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load_changes(cx);
    }

    /// Switches the diff between unified and split layout.
    pub fn set_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.diff.update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
    }

    /// The settings' defaults for whitespace-only edits and how files start.
    pub fn set_diff_options(
        &mut self,
        ignore_whitespace: bool,
        files_collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.files_collapsed != files_collapsed {
            self.files_collapsed = files_collapsed;
            self.toggled.clear();
            self.apply_folds(cx);
        }
        self.set_ignore_whitespace(ignore_whitespace, cx);
    }

    fn set_ignore_whitespace(&mut self, ignore: bool, cx: &mut Context<Self>) {
        if self.ignore_whitespace != ignore {
            self.ignore_whitespace = ignore;
            self.load_changes(cx);
        }
    }

    /// Records a file the user folded or unfolded, so a reload keeps it that way.
    fn note_fold(&mut self, path: &str, collapsed: bool) {
        if collapsed == self.files_collapsed {
            self.toggled.remove(path);
        } else {
            self.toggled.insert(path.to_string());
        }
    }

    /// Folds the installed files as the default and the user's choices say.
    fn apply_folds(&mut self, cx: &mut Context<Self>) {
        let (collapsed, expanded): (Vec<SharedString>, Vec<SharedString>) = self
            .diff
            .read(cx)
            .files()
            .iter()
            .map(|file| file.path().clone())
            .partition(|path| self.files_collapsed != self.toggled.contains(path.as_str()));
        self.diff.update(cx, |state, cx| {
            state.set_files_collapsed(collapsed, true, cx);
            state.set_files_collapsed(expanded, false, cx);
        });
    }

    fn all_collapsed(&self, cx: &App) -> bool {
        let state = self.diff.read(cx);
        state
            .files()
            .iter()
            .all(|file| state.is_file_collapsed(file.path()))
    }

    fn toggle_all_files(&mut self, cx: &mut Context<Self>) {
        let collapse = !self.all_collapsed(cx);
        self.toggled = if collapse == self.files_collapsed {
            HashSet::new()
        } else {
            self.changes
                .iter()
                .map(|change| change.path.clone())
                .collect()
        };
        self.apply_folds(cx);
        cx.notify();
    }

    /// Selects the changed file at `path` (repository-relative), unfolds its diff and scrolls
    /// to it. Unknown paths are ignored.
    pub fn select_path(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.changes.iter().any(|change| change.path == path) {
            return;
        }
        self.selected = Some(path.to_string());
        self.action_error = None;
        self.note_fold(path, false);
        self.reveal_in_tree(path);
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(path, false, cx);
            state.scroll_to_file(path, cx);
        });
        cx.notify();
    }

    /// Goes to the uncommitted change of `path` in `worktree` once the changes are read.
    pub(crate) fn show_change(&mut self, worktree: &Path, path: &str, cx: &mut Context<Self>) {
        self.switch_repository(worktree.to_path_buf(), cx);
        if self.worktree != worktree {
            return;
        }
        // One turn or commit may not have it; the whole branch does.
        if !matches!(self.scope, DiffScope::Branch(_) | DiffScope::Uncommitted) {
            self.set_scope(DiffScope::Uncommitted, cx);
            if self.scope != DiffScope::Uncommitted {
                return;
            }
        }
        // Asked for by name, so it shows even where tests are left out.
        if self.hide_tests && is_test_path(path) {
            self.hide_tests = false;
            self.install_files(cx);
        }
        self.reveal = Some(path.to_string());
        if !self.refreshing {
            self.load_changes(cx);
        }
    }

    /// Opens with what the user last picked here or in another chat.
    pub(crate) fn set_view(&mut self, view: DiffView, cx: &mut Context<Self>) {
        self.file_tree = view.file_tree;
        self.hide_tests = view.hide_tests;
        self.scope = DiffScope::remembered(view.scope);
        self.load_changes(cx);
    }

    /// Shows (or hides, with `None`) the strip comparing the candidates of a best-of-N run.
    pub fn set_comparison(&mut self, strip: Option<CompareStrip>, cx: &mut Context<Self>) {
        if self.compare != strip {
            self.compare = strip;
            cx.notify();
        }
    }

    /// The number of changed files currently listed.
    pub fn change_count(&self) -> usize {
        self.changes.len()
    }

    fn load_changes(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        let revision = self.revision;
        self.refreshing = true;
        self.action_error = None;
        let worktree = self.worktree.clone();
        let facts_worktree = worktree.clone();
        let (scope, thread) = (self.scope.clone(), self.thread.clone());
        let facts_thread = thread.clone();
        let ignore_whitespace = self.ignore_whitespace;
        // Only turns are the same thing in every repository.
        self.all_repositories &= self.scope.of_a_turn();
        let all = self.all_repositories.then(|| self.repositories.clone());
        self._changes_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let thread = thread.as_deref();
                    match all {
                        Some(all) => scope::read_all(&all, thread, &scope, ignore_whitespace),
                        None => scope::read_scope(&worktree, thread, &scope, ignore_whitespace),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.install_changes(revision, result, cx));
        });
        self._facts_task = cx.spawn(async move |this, cx| {
            let facts = cx
                .background_spawn(async move {
                    scope::read_facts(&facts_worktree, facts_thread.as_deref())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision {
                    this.facts = facts;
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    fn install_changes(
        &mut self,
        revision: u64,
        result: Result<ScopeChanges, String>,
        cx: &mut Context<Self>,
    ) {
        if self.revision != revision {
            return;
        }
        self.refreshing = false;
        match result {
            Ok(read) => {
                let mut changes = read.changes;
                // A file with unsaved text stays listed, so its editor stays reachable.
                if let Some(path) = self.unsaved_path(cx)
                    && !changes.iter().any(|change| change.path == path)
                {
                    changes.push(FileChange {
                        path,
                        old_path: None,
                        kind: ChangeKind::Modified,
                        additions: 0,
                        deletions: 0,
                        binary: false,
                    });
                }
                self.changes = Arc::new(changes);
                self.shown = read.shown;
                self.root = read.root;
                self.phase = Phase::Ready;
                if !read.unread.is_empty() {
                    self.action_error = Some(format!("Not shown: {}", read.unread).into());
                }
                match read.diff {
                    Ok(diff) => {
                        self.diff_error = None;
                        self.hunks = Arc::new(diff.hunks);
                        // Installing resets the viewport, so an unchanged patch stays put.
                        if self.patch != read.patch {
                            self.patch = read.patch;
                            self.files = diff.files;
                            self.install_files(cx);
                        }
                    }
                    Err(error) => {
                        self.clear_diff(cx);
                        self.diff_error = Some(error.into());
                    }
                }
                self.keep_selection();
                if let Some(path) = self.reveal.take() {
                    self.select_path(&path, cx);
                }
            }
            Err(error) => match self.phase {
                // Keep showing what we have; report the failed refresh next to it.
                Phase::Ready => self.action_error = Some(error.into()),
                _ => {
                    self.phase = Phase::Failed(error.into());
                    self.shown = Shown::nothing(self.scope.clone());
                }
            },
        }
        cx.notify();
    }

    /// Puts the parsed files on screen, without the tests when they are hidden.
    fn install_files(&mut self, cx: &mut Context<Self>) {
        let files: Vec<DiffFile> = self
            .files
            .iter()
            .filter(|file| !(self.hide_tests && is_test_path(file.path())))
            .cloned()
            .collect();
        self.box_checked.set(None);
        self.diff.update(cx, |state, cx| state.set_files(files, cx));
        self.apply_folds(cx);
        self.search(cx);
    }

    /// Keeps the picked file while it is listed, else picks the first one.
    fn keep_selection(&mut self) {
        let visible = self.visible_indices();
        let listed = |path: &String| visible.iter().any(|&ix| &self.changes[ix].path == path);
        if !self.selected.as_ref().is_some_and(listed) {
            self.selected = visible.first().map(|&ix| self.changes[ix].path.clone());
        }
    }

    fn clear_diff(&mut self, cx: &mut Context<Self>) {
        self.files.clear();
        self.diff.update(cx, |state, cx| state.set_files([], cx));
        self.hunks = Arc::default();
        self.patch.clear();
        self.box_checked.set(None);
        self.diff_error = None;
    }

    fn move_selection(&mut self, direction: isize, cx: &mut Context<Self>) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|path| {
                visible
                    .iter()
                    .position(|&ix| &self.changes[ix].path == path)
            })
            .unwrap_or(0);
        let ix = current
            .saturating_add_signed(direction)
            .min(visible.len() - 1);
        let path = self.changes[visible[ix]].path.clone();
        self.select_path(&path, cx);
    }

    /// Marks the file at `path` viewed, or clears its mark. Marking it
    /// moves on to the next file not yet viewed.
    fn toggle_viewed(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(change) = self.changes.iter().find(|change| change.path == path) else {
            return;
        };
        let marking = !is_viewed(&self.viewed, change);
        if marking {
            self.viewed.insert(path.to_string(), ViewedMark::of(change));
        } else {
            self.viewed.remove(path);
        }
        if let Ok(mut all) = VIEWED.lock() {
            all.get_or_insert_with(HashMap::new)
                .insert(self.worktree.clone(), self.viewed.clone());
        }
        if marking && self.selected.as_deref() == Some(path) {
            let next = self
                .visible_indices()
                .into_iter()
                .map(|ix| &self.changes[ix])
                .find(|change| !is_viewed(&self.viewed, change))
                .map(|change| change.path.clone());
            if let Some(next) = next {
                self.select_path(&next, cx);
            }
        }
        cx.notify();
    }

    /// Files viewed and files in the list, for the "3/7 viewed" count.
    fn viewed_progress(&self) -> (usize, usize) {
        let listed = self
            .changes
            .iter()
            .filter(|change| !(self.hide_tests && is_test_path(&change.path)));
        let viewed = listed
            .clone()
            .filter(|change| is_viewed(&self.viewed, change));
        (viewed.count(), listed.count())
    }

    /// Indices into `changes` of the files that pass the path filter and the test toggle.
    fn visible_indices(&self) -> Vec<usize> {
        self.changes
            .iter()
            .enumerate()
            .filter(|(_, change)| {
                (self.filter_query.is_empty()
                    || change.path.to_lowercase().contains(&self.filter_query))
                    && !(self.hide_tests && is_test_path(&change.path))
            })
            .map(|(ix, _)| ix)
            .collect()
    }

    fn selected_change(&self) -> Option<&FileChange> {
        let path = self.selected.as_ref()?;
        self.changes.iter().find(|change| &change.path == path)
    }

    fn revert_hunk(&mut self, index: usize, hunk: &HunkSummary, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if hunk.hides_whitespace {
            self.action_error = Some(
                "This hunk also changes whitespace that is hidden. Show whitespace changes to see all of it, then revert it."
                    .into(),
            );
            cx.notify();
            return;
        }
        let seen = hunk.hunk.clone();
        self.run_revert(
            move |worktree| match perihelion_git::revert_hunk(&worktree, &path, index, Some(&seen))
            {
                Err(perihelion_git::Error::HunkNotFound { .. }) => {
                    Err(format!("{path} changed since. Pick the hunk again."))
                }
                other => other.map_err(|e| e.to_string()),
            },
            cx,
        );
    }

    fn revert_file(&mut self, change: FileChange, cx: &mut Context<Self>) {
        self.run_revert(move |worktree| revert_whole_file(&worktree, &change), cx);
    }

    /// Runs a destructive git job in the background, then refreshes and reports the outcome.
    fn run_revert(
        &mut self,
        job: impl FnOnce(PathBuf) -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.run_worktree_job(job, true, cx);
    }

    /// Stages or unstages the selected file (and the old name of a rename).
    fn stage_selected(&mut self, stage: bool, cx: &mut Context<Self>) {
        let Some(change) = self.selected_change().cloned() else {
            return;
        };
        let paths: Vec<String> = std::iter::once(change.path)
            .chain(change.old_path)
            .collect();
        self.run_worktree_job(
            move |worktree| {
                for path in &paths {
                    let result = if stage {
                        perihelion_git::stage_file(&worktree, path)
                    } else {
                        perihelion_git::unstage_file(&worktree, path)
                    };
                    result.map_err(|error| error.to_string())?;
                }
                Ok(())
            },
            false,
            cx,
        );
    }

    /// Runs a git job on the background executor, then reloads the list. `emit_reverted` tells
    /// the owner the working tree changed under the agent.
    fn run_worktree_job(
        &mut self,
        job: impl FnOnce(PathBuf) -> Result<(), String> + Send + 'static,
        emit_reverted: bool,
        cx: &mut Context<Self>,
    ) {
        if self.reverting {
            return;
        }
        if !self.claim_git(cx) {
            self.action_error = Some(ANOTHER_GIT_STEP.into());
            cx.notify();
            return;
        }
        self.reverting = true;
        self.action_error = None;
        let worktree = self.worktree.clone();
        let (busy, claimed) = (self.git_busy.clone(), worktree.clone());
        // Detached: the claim has to be freed even when this view is gone.
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { job(worktree) }).await;
            release_git(&busy, &claimed, cx);
            let _ = this.update(cx, |this, cx| {
                this.reverting = false;
                // Reload even after a failure: a file revert may have gone halfway.
                this.load_changes(cx);
                match result {
                    Ok(()) if emit_reverted => cx.emit(ReviewEvent::ChangesReverted),
                    Ok(()) => {}
                    Err(error) => this.action_error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_revert_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.selected_change().cloned() else {
            return;
        };
        let owner = cx.entity().downgrade();
        let deletes = deletes_on_revert(change.kind);
        let place = self
            .git_repository()
            .map_or_else(String::new, |name| format!(" in {name}"));
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let change = change.clone();
            let title = if deletes {
                format!("Delete {}{place}?", change.path)
            } else {
                format!("Revert {}{place}?", change.path)
            };
            let description = if deletes {
                "The agent added this file. Reverting deletes it from the working tree. \
                 This can't be undone."
            } else {
                "This discards every change to the file and restores it to the last commit. \
                 This can't be undone."
            };
            alert
                .title(title)
                .description(description)
                .confirm()
                .ok_text(if deletes {
                    "Delete file"
                } else {
                    "Revert file"
                })
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let change = change.clone();
                    let _ = owner.update(cx, |this, cx| this.revert_file(change, cx));
                    true
                })
        });
    }

    /// Shows what one commit changed.
    pub(crate) fn show_commit(&mut self, id: String, subject: String, cx: &mut Context<Self>) {
        self.set_scope(DiffScope::Commit { id, subject }, cx);
    }

    #[cfg(test)]
    pub(crate) fn scope_label(&self) -> String {
        self.shown.scope.label()
    }

    /// Shows or hides the commit and push row.
    pub(crate) fn set_git_actions(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.git_actions = shown;
        cx.notify();
    }

    /// Takes this folder for a git step, unless one already runs in it.
    fn claim_git(&mut self, cx: &mut Context<Self>) -> bool {
        let worktree = self.worktree.clone();
        self.git_busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(worktree)
        })
    }

    /// Whether a typed commit message would be lost with this view.
    pub(crate) fn has_commit_message(&self, cx: &App) -> bool {
        !self.commit_message.read(cx).value().trim().is_empty()
    }

    /// Commits everything or only the staged changes, or pushes the current branch, off the UI
    /// thread. Both commits refuse to run on a protected branch.
    fn run_git(&mut self, action: GitAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        // A press goes on: the message still being written is given up.
        self.stop_generating();
        let push = action == GitAction::Push;
        let message = self.commit_message.read(cx).value().trim().to_string();
        let writer = self.writer.clone();
        if !push && message.is_empty() && writer.is_none() {
            self.commit_status = Some((true, "Write a commit message first.".into()));
            cx.notify();
            return;
        }
        if !self.claim_git(cx) {
            self.commit_status = Some((true, ANOTHER_GIT_STEP.into()));
            cx.notify();
            return;
        }
        self.committing = true;
        self.commit_status = (!push && message.is_empty())
            .then(|| (false, "Writing the commit message\u{2026}".into()));
        self.push_failed = false;
        self.git_cancel = Arc::default();
        let cancel = self.git_cancel.clone();
        let worktree = self.worktree.clone();
        // A commit takes what is on disk, so what was just typed has to be there first.
        let saves = (!push).then(|| save_pending(&worktree, cx));
        let (busy, claimed) = (self.git_busy.clone(), worktree.clone());
        let window = window.window_handle();
        cx.spawn(async move |this, cx| {
            let stop = cancel.clone();
            let saved = match saves {
                Some(saves) => saves.await,
                None => Ok(()),
            };
            let submitted = message.clone();
            let (committed, result, subject) = match saved {
                Err(error) => (Some(false), Err(error), None),
                Ok(()) => {
                    cx.background_spawn(async move {
                        perihelion_git::cancellable(cancel, || {
                            // The subject of a message written here, to show it.
                            let mut subject = None;
                            let write = || match writer {
                                Some(writer) if message.is_empty() => {
                                    let staged = action == GitAction::CommitStaged;
                                    let written =
                                        writer.commit_message_or_title(&worktree, staged)?;
                                    subject = written.lines().next().map(str::to_owned);
                                    Ok(written)
                                }
                                _ => Ok(message),
                            };
                            let (committed, result) = run_git_action(&worktree, action, write);
                            (committed, result, subject)
                        })
                    })
                    .await
                }
            };
            release_git(&busy, &claimed, cx);
            let unproven = committed.is_none();
            let committed = committed == Some(true);
            // Only what was committed leaves the box: more may have been typed since.
            if committed {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.commit_message.update(cx, |state, cx| {
                            if state.value().trim() == submitted {
                                state.set_value("", window, cx);
                            }
                        });
                    });
                });
            }
            let _ = this.update(cx, |this, cx| {
                // The review has moved to another repository since.
                if this.worktree != claimed {
                    return;
                }
                this.committing = false;
                this.push_failed = result.is_err() && (committed || push);
                // A commit that finished stays, even when the push after it did not.
                if action != GitAction::Push {
                    this.load_changes(cx);
                    cx.emit(ReviewEvent::ChangesReverted);
                }
                this.commit_status = Some(match result {
                    Ok(output) => {
                        let text = match action {
                            GitAction::Push => "Pushed.",
                            GitAction::CommitAndPush => "Committed and pushed.",
                            _ => "Committed.",
                        };
                        let text = match &subject {
                            Some(subject) => format!("{text} {subject}"),
                            None => text.to_string(),
                        };
                        let text = match output.trim().lines().next() {
                            Some(line) if !line.is_empty() && push => format!("{text} {line}"),
                            _ => text,
                        };
                        (false, text.into())
                    }
                    Err(_) if stop.load(Ordering::Relaxed) && !unproven => (
                        false,
                        if committed {
                            "Push cancelled. The commit is kept.".into()
                        } else {
                            "Cancelled.".into()
                        },
                    ),
                    Err(error) => (true, error.into()),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_restore_checkpoint(
        &mut self,
        checkpoint: perihelion_git::Checkpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.all_repositories {
            return;
        }
        let owner = cx.entity().downgrade();
        let place = self
            .git_repository()
            .map_or_else(String::new, |name| format!(" in {name}"));
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let checkpoint = checkpoint.clone();
            alert
                .title(format!(
                    "Restore checkpoint {}{place}?",
                    short_id(&checkpoint.id)
                ))
                .description(format!(
                    "The working tree goes back to this snapshot. Files changed or created \
                     since then are overwritten or deleted. This can't be undone.{}",
                    match checkpoint.folder {
                        Some(_) => "",
                        None => {
                            " An older Perihelion made it without noting the folder: it may hold \
                             the files of another worktree."
                        }
                    }
                ))
                .confirm()
                .ok_text("Restore")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let id = checkpoint.id.clone();
                    let _ = owner.update(cx, |this, cx| {
                        this.run_revert(
                            move |worktree| {
                                perihelion_git::restore_checkpoint(&worktree, &id)
                                    .map_err(|error| error.to_string())
                            },
                            cx,
                        )
                    });
                    true
                })
        });
    }

    /// Opens a pull request for the pushed branch, titled with the commit message in the
    /// bar, else with a written title, else with the branch name.
    fn run_create_pr(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let message = self.commit_message.read(cx).value().trim().to_string();
        let writer = self.writer.clone();
        if !self.claim_git(cx) {
            self.commit_status = Some((true, ANOTHER_GIT_STEP.into()));
            cx.notify();
            return;
        }
        self.committing = true;
        self.commit_status = None;
        self.git_cancel = Arc::default();
        let cancel = self.git_cancel.clone();
        let stop = cancel.clone();
        let worktree = self.worktree.clone();
        let (busy, claimed) = (self.git_busy.clone(), worktree.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let open = || {
                        let (mut title, mut body) = match message.split_once('\n') {
                            Some((title, body)) => {
                                (title.trim().to_string(), body.trim().to_string())
                            }
                            None => (message, String::new()),
                        };
                        let started = current_branch(&worktree);
                        // A failed or slow writer leaves the pull request as it was before.
                        if body.is_empty()
                            && let Some(writer) = writer
                        {
                            match writer
                                .pull_request(&worktree, perihelion_engine::FALLBACK_TIMEOUT)
                            {
                                Ok((written, text)) => {
                                    if title.is_empty() {
                                        title = written;
                                    }
                                    body = text;
                                }
                                Err(error) => log::warn!("{error}"),
                            }
                        }
                        if title.is_empty() {
                            title = perihelion_git::Repo::discover(&worktree)
                                .and_then(|repo| repo.current_branch())
                                .map_err(|error| error.to_string())?
                                .ok_or_else(|| "Detached HEAD: write a title first.".to_string())?;
                        }
                        if current_branch(&worktree) != started {
                            return Err(format!("{MOVED_BRANCH} No pull request was opened."));
                        }
                        perihelion_git::create_pr(&worktree, &title, &body, false)
                            .map_err(|error| error.to_string())
                    };
                    perihelion_git::cancellable(cancel, open)
                })
                .await;
            release_git(&busy, &claimed, cx);
            let _ = this.update(cx, |this, cx| {
                if this.worktree != claimed {
                    return;
                }
                this.committing = false;
                this.commit_status = Some(match result {
                    Ok(url) => (false, format!("PR created: {}", url.trim()).into()),
                    Err(_) if stop.load(Ordering::Relaxed) => (
                        false,
                        "Cancelled. Check whether the pull request was opened.".into(),
                    ),
                    Err(error) => (true, error.into()),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_commit_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let busy = self.is_busy(cx);
        // The message has its own row: beside the buttons a narrow panel leaves it none.
        v_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(Textarea::new(&self.commit_message))
            .when_some(self.git_repository().cloned(), |this, name| {
                this.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Repository: {name}")),
                )
            })
            .when_some(self.commit_status.clone(), |this, (is_error, text)| {
                let text = self.in_repository(text);
                this.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(if is_error {
                            cx.theme().danger
                        } else {
                            palette.added
                        })
                        .child(text),
                )
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .when(self.writer.is_some(), |this| {
                        let writing = self.generating.is_some();
                        this.child(
                            Button::new("review-write-message")
                                .ghost()
                                .small()
                                .label(if writing { "Cancel" } else { "Generate" })
                                .accessibility_label(if writing {
                                    "Cancel writing the commit message"
                                } else {
                                    "Generate a commit message"
                                })
                                .tooltip("Write the commit message from the changes")
                                .disabled(!writing && busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_message(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("review-commit")
                            .primary()
                            .small()
                            .label("Commit all")
                            .loading(self.committing)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_git(GitAction::CommitAll, window, cx)
                            })),
                    )
                    .child(
                        Button::new("review-commit-staged")
                            .outline()
                            .small()
                            .label("Commit staged")
                            .tooltip("Commit only the files you staged")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_git(GitAction::CommitStaged, window, cx)
                            })),
                    )
                    .child(
                        Button::new("review-commit-push")
                            .outline()
                            .small()
                            .label("Commit & push")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_git(GitAction::CommitAndPush, window, cx)
                            })),
                    )
                    .child(
                        Button::new("review-push")
                            .outline()
                            .small()
                            .label(if self.push_failed {
                                "Push again"
                            } else {
                                "Push"
                            })
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_git(GitAction::Push, window, cx)
                            })),
                    )
                    .child(
                        Button::new("review-create-pr")
                            .outline()
                            .small()
                            .label("Create PR")
                            .tooltip("Open a pull request for the pushed branch")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.run_create_pr(cx))),
                    )
                    .when(self.committing, |this| {
                        this.child(
                            Button::new("review-git-cancel")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .tooltip("Stop the running action; finished commits are kept")
                                .on_click(cx.listener(|this, _, _, _| {
                                    this.git_cancel.store(true, Ordering::Relaxed);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    /// One card per candidate of the comparison: its agent, where it stands, the size of its
    /// changes, and buttons to review it or keep its result.
    fn render_compare_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let strip = self.compare.as_ref()?;
        let palette = theme::palette(cx);
        let any_busy = strip.entries.iter().any(|e| candidate_busy(e.status));
        let decided = strip.winner.is_some();
        let summary = match &strip.winner {
            Some(winner) => {
                let name = strip
                    .entries
                    .iter()
                    .find(|e| &e.thread_id == winner)
                    .map_or_else(|| SharedString::from("one agent"), |e| e.label.clone());
                format!("Kept {name}'s result. The other attempts are archived.")
            }
            None if any_busy => format!("Comparing {} agents\u{2026}", strip.entries.len()),
            None => format!(
                "{} agents finished. Review each one, then keep the best.",
                strip.entries.len()
            ),
        };
        let mut cards = Vec::with_capacity(strip.entries.len());
        for (ix, entry) in strip.entries.iter().enumerate() {
            let current = entry.thread_id == strip.current;
            let winner = strip.winner.as_ref() == Some(&entry.thread_id);
            let busy = candidate_busy(entry.status);
            let show_id = entry.thread_id.clone();
            let pick_id = entry.thread_id.clone();
            let comparison_id = strip.comparison_id.clone();
            let header = h_flex()
                .gap_1p5()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .child(entry.label.clone()),
                )
                .when(busy, |this| this.child(Spinner::new().xsmall()))
                .when(winner, |this| {
                    this.child(div().text_xs().text_color(palette.added).child("Kept"))
                });
            let stats = h_flex()
                .gap_1p5()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(candidate_state(entry.status))
                .child("\u{b7}")
                .child(format!(
                    "{} {}",
                    entry.files_changed,
                    if entry.files_changed == 1 {
                        "file"
                    } else {
                        "files"
                    }
                ))
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(palette.added)
                        .child(format!("+{}", entry.additions)),
                )
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(palette.removed)
                        .child(format!("\u{2212}{}", entry.deletions)),
                );
            let actions = h_flex()
                .gap_1()
                .pt_1()
                .child(
                    Button::new(("compare-show", ix))
                        .ghost()
                        .xsmall()
                        .label(if current { "Reviewing" } else { "Review" })
                        .disabled(current)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ReviewEvent::ShowCandidate(show_id.clone()))
                        })),
                )
                .when(!decided, |this| {
                    this.child(
                        Button::new(("compare-pick", ix))
                            .primary()
                            .xsmall()
                            .label("Use this result")
                            .disabled(any_busy)
                            .tooltip(if any_busy {
                                "Wait for every agent to finish"
                            } else {
                                "Keep this result and archive the other attempts"
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ReviewEvent::PickCandidate {
                                    comparison_id: comparison_id.clone(),
                                    thread_id: pick_id.clone(),
                                })
                            })),
                    )
                });
            cards.push(
                v_flex()
                    .id(("compare-card", ix))
                    .flex_1()
                    .min_w(px(160.))
                    .max_w(px(320.))
                    .p_3()
                    .gap_1p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if current {
                        palette.accent
                    } else {
                        cx.theme().border
                    })
                    .bg(if current {
                        palette.accent_surface
                    } else {
                        palette.surface
                    })
                    .child(header)
                    .child(stats)
                    .child(actions),
            );
        }
        Some(
            v_flex()
                .flex_none()
                .px_4()
                .py_3()
                .gap_2p5()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(summary),
                )
                .child(h_flex().gap_2().flex_wrap().children(cards))
                .into_any_element(),
        )
    }
}

/// What a file's change looked like when it was marked viewed; a mark
/// whose file has changed since no longer counts, as on GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewedMark {
    kind: ChangeKind,
    additions: u32,
    deletions: u32,
}

impl ViewedMark {
    fn of(change: &FileChange) -> Self {
        Self {
            kind: change.kind,
            additions: change.additions,
            deletions: change.deletions,
        }
    }
}

/// Viewed marks of every worktree reviewed in this run of Perihelion, so closing
/// and reopening the review keeps them.
static VIEWED: std::sync::Mutex<Option<HashMap<PathBuf, HashMap<String, ViewedMark>>>> =
    std::sync::Mutex::new(None);

/// Whether `change` is marked viewed and unchanged since.
fn is_viewed(marks: &HashMap<String, ViewedMark>, change: &FileChange) -> bool {
    marks.get(&change.path) == Some(&ViewedMark::of(change))
}

/// Whether a candidate is still at work.
fn candidate_busy(status: ThreadStatus) -> bool {
    matches!(status, ThreadStatus::Running | ThreadStatus::NeedsApproval)
}

/// A few words on where a candidate stands.
fn candidate_state(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Running => "Working",
        ThreadStatus::NeedsApproval => "Needs approval",
        ThreadStatus::Failed => "Failed",
        ThreadStatus::Archived => "Archived",
        ThreadStatus::Idle => "Finished",
    }
}

/// The first seven characters of a commit id.
fn short_id(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// `"1h ago"`-style age of `then_ms` as seen at `now_ms`.
pub(crate) fn relative_age(now_ms: u64, then_ms: u64) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    match secs {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

/// One menu row: short id, age and the label when there is one.
fn checkpoint_label(checkpoint: &perihelion_git::Checkpoint, now_ms: u64) -> String {
    let base = format!(
        "{}  {}",
        short_id(&checkpoint.id),
        relative_age(now_ms, checkpoint.created_at_ms)
    );
    // A turn's checkpoint is labelled "run-N <thread id>"; the id only helps
    // a rewind find it.
    let label = checkpoint.label.trim();
    let label = match label.split_once(' ') {
        Some((run, _)) if run.starts_with("run-") => run,
        _ => label,
    };
    let mut text = if label.is_empty() {
        base
    } else {
        format!("{base}  {label}")
    };
    if checkpoint.folder.is_none() {
        text.push_str("  (folder unknown)");
    }
    text
}

/// Whether `path` looks like a test or spec file: a `test`/`tests`/`spec`/`specs`/`__tests__`
/// directory, a `_test.`, `.test.`, `_spec.` or `.spec.` file name, a `test_` prefix, or a
/// `Test`/`Tests` class-file suffix. Matches whole segments, so `latest.rs` stays visible.
fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn kind_name(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Modified => "modified",
        ChangeKind::Deleted => "deleted",
        ChangeKind::Renamed => "renamed",
        ChangeKind::Untracked => "untracked",
    }
}

/// New files have no committed version to restore, so reverting them deletes them.
fn deletes_on_revert(kind: ChangeKind) -> bool {
    matches!(kind, ChangeKind::Added | ChangeKind::Untracked)
}

/// Parses a patch into diff lines and hunk summaries.
fn file_diff_from_patch(patch: &str) -> Result<FileDiff, String> {
    let files = if patch.is_empty() {
        Vec::new()
    } else {
        DiffFile::parse(patch).map_err(|error| format!("Invalid diff: {error}"))?
    };
    Ok(FileDiff {
        files,
        hunks: hunk_summaries(patch),
    })
}

fn hunk_summaries(patch: &str) -> HashMap<String, Arc<Vec<HunkSummary>>> {
    perihelion_git::parse_patch(patch)
        .into_iter()
        .map(|file| {
            let hunks = file
                .hunks
                .into_iter()
                .map(|hunk| HunkSummary {
                    additions: hunk
                        .lines
                        .iter()
                        .filter(|line| line.kind == DiffLineKind::Add)
                        .count(),
                    deletions: hunk
                        .lines
                        .iter()
                        .filter(|line| line.kind == DiffLineKind::Remove)
                        .count(),
                    hunk: Arc::new(hunk),
                    hides_whitespace: false,
                })
                .collect();
            (file.path, Arc::new(hunks))
        })
        .collect()
}

/// Restores a file to `HEAD`, or deletes it when the agent created it.
///
/// Hunks are reverted from last to first, so the indices of the hunks still to revert stay
/// valid. A rename touches two paths: the new one is deleted and the old one is restored.
fn revert_whole_file(worktree: &Path, change: &FileChange) -> Result<(), String> {
    revert_path(worktree, &change.path, deletes_on_revert(change.kind))?;
    // The new side of a rename is a new file, so it is deleted like an untracked one.
    if let Some(old_path) = &change.old_path {
        revert_path(worktree, old_path, false)?;
    }
    Ok(())
}

fn revert_path(worktree: &Path, path: &str, new_file: bool) -> Result<(), String> {
    let patch = perihelion_git::diff_file(worktree, path).map_err(|error| error.to_string())?;
    let hunk_count = perihelion_git::parse_patch(&patch)
        .first()
        .map_or(0, |file| file.hunks.len());
    for index in (0..hunk_count).rev() {
        perihelion_git::revert_hunk(worktree, path, index, None)
            .map_err(|error| error.to_string())?;
    }
    if hunk_count > 0 {
        return Ok(());
    }
    if new_file {
        // An empty or binary new file has no hunk to reverse: remove it directly.
        let root = perihelion_git::Repo::discover(worktree)
            .map_err(|error| error.to_string())?
            .root()
            .to_path_buf();
        return match std::fs::remove_file(root.join(path)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Couldn't delete {path}: {error}")),
        };
    }
    if patch.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{path} has no text changes to revert (binary file or mode change)."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::diff::{DiffLineRange, DiffSide};

    #[gpui_kit::test]
    fn compound_review_mode_keeps_pointer_and_keyboard_selection(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        let data = tempfile::tempdir().unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1380.), px(940.)), |window, cx| {
            let review = cx.new(|cx| ReviewView::new(data.path().into(), window, cx));
            view = Some(review.clone());
            Root::new(review, window, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.click("review-mode-split", app);
            assert_eq!(view.read(app).diff.read(app).mode(), DiffMode::Split);
            app.set_reduce_motion(true);
            for _ in 0..80 {
                if window.find("review-mode-unified").focused() == Some(true) {
                    break;
                }
                window.focus_next(app);
                window.render_frame(app);
            }
            assert_eq!(window.find("review-mode-unified").focused(), Some(true));
            window.press("enter", app);
            assert_eq!(view.read(app).diff.read(app).mode(), DiffMode::Unified);
        })
        .unwrap();
    }

    /// A throwaway repository on a feature branch with one commit of its own.
    fn feature_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args([
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@e",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@e"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
        git(&["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "three\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "add files"]);
        dir
    }

    /// A review of what is not committed.
    fn open_review(
        worktree: &Path,
        cx: &mut gpui_kit::TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, Entity<ReviewView>) {
        use gpui_kit::{base::Root, size};
        cx.update(gpui_kit::init);
        let mut view = None;
        let worktree = worktree.to_path_buf();
        let frame = cx.open_window(size(px(1380.), px(940.)), |window, cx| {
            let review = cx.new(|cx| ReviewView::new(worktree, window, cx));
            review.update(cx, |review, cx| {
                review.set_scope(DiffScope::Uncommitted, cx)
            });
            view = Some(review.clone());
            Root::new(review, window, cx)
        });
        cx.run_until_parked();
        (frame.into(), view.unwrap())
    }

    #[gpui_kit::test]
    fn the_commits_scope_shows_one_commit(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        // Uncommitted work is not part of a commit.
        std::fs::write(repo.path().join("c.txt"), "later\n").unwrap();
        let (_, view) = open_review(repo.path(), cx);
        let commit = view.read_with(cx, |view, _| {
            assert_eq!(view.facts.commits.len(), 1);
            view.facts.commits[0].clone()
        });
        view.update(cx, |view, cx| {
            view.set_scope(
                DiffScope::Commit {
                    id: commit.id,
                    subject: commit.subject,
                },
                cx,
            )
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let paths: Vec<_> = view.changes.iter().map(|c| c.path.as_str()).collect();
            assert_eq!(paths, ["a.txt", "b.txt"]);
            assert_eq!(view.shown.scope.label(), "add files");
        });
    }

    #[gpui_kit::test]
    fn every_file_of_the_scope_is_stacked_and_folded_until_picked(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(repo.path().join("b.txt"), "    three\n").unwrap();
        let (_, view) = open_review(repo.path(), cx);
        let folded =
            |view: &ReviewView, cx: &App, path: &str| view.diff.read(cx).is_file_collapsed(path);
        // Whitespace-only edits are hidden by default, and files start folded.
        view.read_with(cx, |view, cx| {
            assert_eq!(view.changes.len(), 2);
            assert!(folded(view, cx, "a.txt"));
            assert!(!view.patch.contains("+    three"));
        });
        view.update(cx, |view, cx| {
            view.select_path("a.txt", cx);
            view.set_ignore_whitespace(false, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.diff.read(cx).files().len(), 2);
            assert!(!folded(view, cx, "a.txt"), "the choice survives a reload");
            assert!(folded(view, cx, "b.txt"));
        });
        view.update(cx, |view, cx| view.set_diff_options(false, false, cx));
        view.read_with(cx, |view, cx| assert!(!folded(view, cx, "b.txt")));
    }

    #[gpui_kit::test]
    fn the_branch_shows_commits_and_uncommitted_work_together(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        std::fs::write(repo.path().join("c.txt"), "later\n").unwrap();
        let (_, view) = open_review(repo.path(), cx);
        let paths = |view: &ReviewView| -> Vec<String> {
            view.changes.iter().map(|c| c.path.clone()).collect()
        };
        view.update(cx, |view, cx| view.set_scope(DiffScope::Branch(None), cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(paths(view), ["a.txt", "b.txt", "c.txt"]);
            assert_eq!(view.shown.base.as_deref(), Some("main"));
            // Hunks against `main` do not fit staging or reverting.
            assert!(!view.shown.against_head());
        });
        // Compared with the branch's own commit only the new file is left.
        let head = git_out(repo.path(), &["rev-parse", "HEAD"]);
        view.update(cx, |view, cx| {
            view.set_scope(DiffScope::Branch(Some(head.trim().into())), cx)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(paths(view), ["c.txt"]));
    }

    #[gpui_kit::test]
    fn a_turn_shows_what_changed_until_the_next_one_started(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        let write = |name: &str, text: &str| {
            std::fs::write(repo.path().join(name), text).unwrap();
        };
        let checkpoint = |label: &str| {
            perihelion_git::create_checkpoint(repo.path(), label).unwrap();
        };
        checkpoint("run-1 t");
        write("first.txt", "1\n");
        checkpoint("run-2 t");
        write("second.txt", "2\n");
        let (_, view) = open_review(repo.path(), cx);
        view.update(cx, |view, cx| view.set_thread("t", cx));
        for (scope, expected, turn) in [
            (DiffScope::Turn(1), "first.txt", 1),
            (DiffScope::LatestTurn, "second.txt", 2),
        ] {
            view.update(cx, |view, cx| view.set_scope(scope, cx));
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let paths: Vec<_> = view.changes.iter().map(|c| c.path.as_str()).collect();
                assert_eq!(paths, [expected]);
                assert_eq!(view.shown.turn, Some(turn));
            });
        }
        // Another chat of the same folder has no turns: its latest one is the branch.
        view.update(cx, |view, cx| {
            view.set_thread("other", cx);
            assert!(view.changes.is_empty());
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.shown.scope, DiffScope::Branch(None));
            assert_eq!(view.changes.len(), 4);
        });
    }

    #[gpui_kit::test]
    fn the_file_tree_folds_filters_and_leaves_tests_out(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::create_dir_all(repo.path().join("src/tests")).unwrap();
        std::fs::write(repo.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.path().join("src/tests/it.rs"), "\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("review-file:src/main.rs").is_none());
            w.click("review-tree", app);
            w.render_frame(app);
            assert!(w.try_find("review-file:src/tests/it.rs").is_some());
            w.click("review-folder:src", app);
            w.render_frame(app);
            assert!(w.try_find("review-file:src/main.rs").is_none());
            // Walking to a file opens the folders above it.
            view.update(app, |view, cx| view.select_path("src/main.rs", cx));
            w.render_frame(app);
            assert!(w.try_find("review-file:src/main.rs").is_some());
            w.click("review-hide-tests", app);
            w.render_frame(app);
            assert!(w.try_find("review-file:src/tests/it.rs").is_none());
        })
        .unwrap();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.diff.read(cx).files().len(), 1);
            assert!(view.file_tree && view.hide_tests);
            // Files left out are not counted as work still to do.
            assert_eq!(view.viewed_progress(), (0, 1));
        });
    }

    #[gpui_kit::test]
    fn a_file_menu_only_offers_what_the_scope_allows(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        let offers = |label: &str, cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window, |_, w, app| {
                w.render_frame(app);
                w.right_click("review-header:a.txt", app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| {
                w.render_frame(app);
                let found = w.within("popup-menu").try_find_by_label(label).is_some();
                w.press("escape", app);
                w.render_frame(app);
                found
            })
            .unwrap()
        };
        assert!(offers("Stage", cx));
        assert!(offers("Edit", cx));
        view.update(cx, |view, cx| view.set_scope(DiffScope::Branch(None), cx));
        cx.run_until_parked();
        assert!(!offers("Stage", cx));
        assert!(offers("Edit", cx));
    }

    #[gpui_kit::test]
    fn hunks_of_a_renamed_file_are_not_offered_one_by_one(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        let lines = |edit: &str| -> String {
            (1..40)
                .map(|n| match n {
                    3 | 35 => format!("{edit} {n}\n"),
                    _ => format!("line {n}\n"),
                })
                .collect()
        };
        std::fs::write(repo.path().join("old.txt"), lines("line")).unwrap();
        git_out(repo.path(), &["add", "-A"]);
        git_out(repo.path(), &["commit", "-qm", "long"]);
        git_out(repo.path(), &["mv", "old.txt", "new.txt"]);
        std::fs::write(repo.path().join("new.txt"), lines("edit")).unwrap();
        std::fs::write(repo.path().join("a.txt"), "one\n").unwrap();
        let (_, view) = open_review(repo.path(), cx);
        view.update(cx, |view, cx| {
            let renamed = view.changes.iter().find(|c| c.path == "new.txt").unwrap();
            assert_eq!(renamed.old_path.as_deref(), Some("old.txt"));
            let hunks = view.hunks["new.txt"].clone();
            assert_eq!(hunks.len(), 2);
            // Even asked for, it does not take the whole new file for the hunk.
            view.selected = Some("new.txt".into());
            view.revert_hunk(0, &hunks[0], cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(view.action_error.is_some()));
        assert!(repo.path().join("new.txt").exists());
    }

    #[gpui_kit::test]
    fn a_hunk_with_hidden_whitespace_is_not_reverted_unseen(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        let lines = |of: &dyn Fn(usize) -> String| (1..40).map(of).collect::<String>();
        std::fs::write(repo.path().join("a.txt"), lines(&|n| format!("line {n}\n"))).unwrap();
        git_out(repo.path(), &["commit", "-qam", "long"]);
        let edited = lines(&|n| match n {
            3 | 30 => format!("edit {n}\n"),
            // The user's own, next to the agent's.
            28 => format!("    line {n}\n"),
            _ => format!("line {n}\n"),
        });
        std::fs::write(repo.path().join("a.txt"), &edited).unwrap();
        let (_, view) = open_review(repo.path(), cx);
        assert!(view.read_with(cx, |view, _| view.ignore_whitespace));
        let revert = |index: usize, cx: &mut gpui_kit::TestAppContext| {
            view.update(cx, |view, cx| {
                view.selected = Some("a.txt".into());
                let hunk = view.hunks["a.txt"][index].clone();
                view.revert_hunk(index, &hunk, cx);
            });
            cx.run_until_parked();
            let error = view.read_with(cx, |view, _| view.action_error.is_some());
            let text = std::fs::read_to_string(repo.path().join("a.txt")).unwrap();
            (error, text)
        };
        assert_eq!(revert(1, cx), (true, edited.clone()));
        // The hunk that is shown whole goes back.
        assert_eq!(
            revert(0, cx),
            (false, edited.replace("edit 3\n", "line 3\n"))
        );
        // So does the other one once its whitespace is on screen.
        view.update(cx, |view, cx| view.set_ignore_whitespace(false, cx));
        cx.run_until_parked();
        assert_eq!(revert(0, cx), (false, lines(&|n| format!("line {n}\n"))));
    }

    #[gpui_kit::test]
    fn a_base_of_one_repository_is_not_asked_of_another(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (first, second) = (feature_repo(), feature_repo());
        git_out(first.path(), &["branch", "side"]);
        let (window, view) = open_review(first.path(), cx);
        let draw = |cx: &mut gpui_kit::TestAppContext| {
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap();
        };
        view.update(cx, |view, cx| {
            view.set_scope(DiffScope::Branch(Some("side".into())), cx)
        });
        draw(cx);
        view.update(cx, |view, cx| {
            assert_eq!(view.base_picker.picked.as_deref(), Some("side"));
            view.set_scope(DiffScope::Uncommitted, cx);
            view.set_worktree(second.path().into(), cx);
        });
        draw(cx);
        view.read_with(cx, |view, _| assert_eq!(view.base_picker.picked, None));
        // A base that is gone still leaves the menu to pick another one.
        view.update(cx, |view, cx| {
            view.set_scope(DiffScope::Branch(Some("side".into())), cx)
        });
        draw(cx);
        view.read_with(cx, |view, _| {
            assert!(matches!(view.phase, Phase::Failed(_)));
        });
        cx.update_window(window, |_, w, _| {
            assert!(w.try_find("review-base").is_some())
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_opens_from_the_root_of_its_repository(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        std::fs::create_dir(repo.path().join("app")).unwrap();
        std::fs::write(repo.path().join("app/m.rs"), "x\n").unwrap();
        let (_, view) = open_review(&repo.path().join("app"), cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.changes[0].path, "app/m.rs");
            assert!(view.root.join("app/m.rs").exists());
        });
    }

    #[gpui_kit::test]
    fn a_change_asked_for_by_name_shows_whatever_is_left_out(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (repo, other) = (feature_repo(), feature_repo());
        std::fs::create_dir(repo.path().join("tests")).unwrap();
        std::fs::write(repo.path().join("tests/it.rs"), "x\n").unwrap();
        std::fs::write(repo.path().join("a.txt"), "  one\ntwo\n").unwrap();
        let (window, view) = open_review(other.path(), cx);
        let picks = Rc::new(Cell::new(0));
        let _sub = cx.update(|app| {
            let picks = picks.clone();
            app.subscribe(&view, move |_, event: &ReviewEvent, _| {
                if matches!(event, ReviewEvent::ViewChanged(_)) {
                    picks.set(picks.get() + 1);
                }
            })
        });
        view.update(cx, |view, cx| {
            view.hide_tests = true;
            view.scope = DiffScope::LatestTurn;
            view.show_change(repo.path(), "tests/it.rs", cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.selected.as_deref(), Some("tests/it.rs"));
            assert_eq!(view.diff.read(cx).files().len(), 2);
        });
        // Whitespace is left out by default, but the file still has its place.
        assert!(view.read_with(cx, |view, _| view.ignore_whitespace));
        view.update(cx, |view, cx| view.show_change(repo.path(), "a.txt", cx));
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("review-header:a.txt").is_some());
        })
        .unwrap();
        // The diff is already read here, and a test still comes back into it.
        view.update(cx, |view, cx| {
            view.hide_tests = true;
            view.install_files(cx);
            assert_eq!(view.diff.read(cx).files().len(), 1);
            view.show_change(repo.path(), "tests/it.rs", cx);
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert_eq!(view.selected.as_deref(), Some("tests/it.rs"));
            assert_eq!(view.diff.read(cx).files().len(), 2);
            // A running commit keeps its repository on screen, and says so.
            view.committing = true;
            view.show_change(other.path(), "a.txt", cx);
            assert_eq!(view.worktree, repo.path());
            assert!(view.action_error.is_some());
        });
        // None of this was the user picking a scope for other chats.
        assert_eq!(picks.get(), 0);
    }

    #[gpui_kit::test]
    fn a_line_comment_waits_until_it_is_sent(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        let (window, view) = open_review(repo.path(), cx);
        view.update(cx, |review, cx| {
            review.set_scope(DiffScope::Branch(Some("main".into())), cx);
        });
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |review, cx| {
                    let range = DiffLineRange::new("a.txt", DiffSide::Modified, 1, 2);
                    review.start_comment(range, window, cx);
                    review
                        .comment_input
                        .update(cx, |input, cx| input.set_value("Why two?", window, cx));
                    review.submit_comment(cx);
                });
            })
            .unwrap();
        view.read_with(cx, |review, cx| {
            let comments = review.comments.read(cx);
            assert_eq!(comments.len(), 1);
            assert_eq!(comments[0].chip_label(), "a.txt +1 to +2");
            assert_eq!(comments[0].section_id, "branch");
            assert_eq!(comments[0].quote, "@@ -0,0 +1,2 @@\n+one\n+two");
            assert!(review.comment_box.read(cx).anchor.is_none());
        });
    }

    #[gpui_kit::test]
    fn git_actions_stay_hidden_until_turned_on(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.run_until_parked();
        let shown = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window, |_, w, app| {
                w.render_frame(app);
                w.try_find("review-push").is_some()
            })
            .unwrap()
        };
        assert!(!shown(cx));
        view.update(cx, |review, cx| review.set_git_actions(true, cx));
        assert!(shown(cx));
    }

    #[gpui_kit::test]
    fn find_in_diff_counts_matches_across_files_and_walks_them(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "one\nneedle\n").unwrap();
        std::fs::write(repo.path().join("b.txt"), "NEEDLE\n").unwrap();
        let (frame, view) = open_review(repo.path(), cx);
        cx.update(init);
        cx.update_window(frame, |_, window, app| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                },
                app,
            );
            window.render_frame(app);
            assert!(window.try_find("review-find").is_some());
            for key in "needle".chars() {
                window.press(&key.to_string(), app);
            }
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame, |_, window, app| {
            window.render_frame(app);
            assert_eq!(view.read(app).find_highlights(app).len(), 2);
            assert!(!view.read(app).diff.read(app).is_file_collapsed("a.txt"));
            window.press("enter", app);
            window.press("enter", app);
            window.press("shift-enter", app);
            window.press("escape", app);
            window.render_frame(app);
            assert!(window.try_find("review-find").is_none());
            assert!(view.read(app).find_highlights(app).is_empty());
        })
        .unwrap();
    }

    #[test]
    fn a_viewed_mark_lapses_when_the_file_changes() {
        let change = |additions| FileChange {
            path: "src/a.rs".into(),
            old_path: None,
            kind: ChangeKind::Modified,
            additions,
            deletions: 1,
            binary: false,
        };
        let mut marks = HashMap::new();
        assert!(!is_viewed(&marks, &change(3)));
        marks.insert("src/a.rs".to_string(), ViewedMark::of(&change(3)));
        assert!(is_viewed(&marks, &change(3)));
        assert!(!is_viewed(&marks, &change(4)));
    }

    #[test]
    fn a_checkpoint_patch_gives_each_file_its_hunks() {
        let patch = "diff --git a/b.txt b/b.txt\nnew file mode 100644\n--- /dev/null\n\
                     +++ b/b.txt\n@@ -0,0 +1 @@\n+hello\n";
        let parsed = file_diff_from_patch(patch).unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.hunks["b.txt"].len(), 1);
        assert!(file_diff_from_patch("").is_ok_and(|diff| diff.files.is_empty()));
    }

    #[test]
    fn formats_checkpoint_rows() {
        assert_eq!(relative_age(100_000, 99_000), "just now");
        assert_eq!(relative_age(1_000_000, 1_000_000 - 5 * 60_000), "5m ago");
        assert_eq!(relative_age(10_000_000, 0), "2h ago");
        assert_eq!(relative_age(0, 5_000), "just now", "future clamps");
        let cp = perihelion_git::Checkpoint {
            id: "0123456789abcdef".into(),
            reference: "refs/perihelion/checkpoints/1".into(),
            label: " before refactor ".into(),
            created_at_ms: 0,
            folder: None,
        };
        assert_eq!(
            checkpoint_label(&cp, 3_600_000),
            "0123456  1h ago  before refactor  (folder unknown)"
        );
    }

    /// A review editing `a.txt`, with "typed " not written yet.
    fn editing_review(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        tempfile::TempDir,
        gpui_kit::AnyWindowHandle,
        Entity<ReviewView>,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                review.select_path("a.txt", cx);
                review.open_editor(w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            w.input("typed ", app);
        })
        .unwrap();
        (repo, window, view)
    }

    fn editor_text(view: &ReviewView, cx: &App) -> String {
        let edit = view.editing.as_ref().expect("the editor is kept");
        edit.working.read(cx).input.read(cx).text().to_string()
    }

    #[gpui_kit::test]
    fn a_scope_change_keeps_a_conflicted_edit(cx: &mut gpui_kit::TestAppContext) {
        let (repo, _, view) = editing_review(cx);
        std::fs::write(repo.path().join("a.txt"), "theirs\n").unwrap();
        view.update(cx, |review, cx| review.save_edit(cx));
        cx.run_until_parked();
        view.update(cx, |review, cx| {
            review.set_scope(DiffScope::Branch(Some("main".into())), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |review, cx| {
            assert_eq!(review.scope, DiffScope::Uncommitted);
            assert!(editor_text(review, cx).contains("typed "));
            assert!(review.action_error.is_some());
            assert!(review.holds_state(cx));
        });
    }

    #[gpui_kit::test]
    fn a_commit_first_writes_what_was_just_typed(cx: &mut gpui_kit::TestAppContext) {
        let (repo, window, view) = editing_review(cx);
        commit_all_from_the_bar(window, &view, cx);
        assert_eq!(
            git_out(repo.path(), &["show", "HEAD:a.txt"]),
            "typed changed\n"
        );
    }

    #[gpui_kit::test]
    fn a_commit_stops_the_message_being_written(cx: &mut gpui_kit::TestAppContext) {
        let (repo, window, view) = editing_review(cx);
        let cancel: Arc<AtomicBool> = Arc::default();
        view.update(cx, |review, _| review.generating = Some(cancel.clone()));
        commit_all_from_the_bar(window, &view, cx);
        assert!(cancel.load(Ordering::Relaxed));
        view.read_with(cx, |review, _| assert!(review.generating.is_none()));
        assert_eq!(
            git_out(repo.path(), &["show", "HEAD:a.txt"]),
            "typed changed\n"
        );
    }

    #[gpui_kit::test]
    fn a_commit_stops_at_a_conflicted_edit(cx: &mut gpui_kit::TestAppContext) {
        let (repo, window, view) = editing_review(cx);
        std::fs::write(repo.path().join("a.txt"), "theirs\n").unwrap();
        let head = git_out(repo.path(), &["rev-parse", "HEAD"]);
        commit_all_from_the_bar(window, &view, cx);
        assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), head);
        view.read_with(cx, |review, cx| {
            let (failed, text) = review.commit_status.clone().unwrap();
            assert!(failed && text.contains("a.txt"), "{text}");
            assert!(editor_text(review, cx).contains("typed "));
        });
    }

    #[gpui_kit::test]
    fn text_that_cannot_be_saved_is_offered_again(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let (repo, window, view) = editing_review(cx);
        cx.update(|cx| crate::working_copy::init_recovery(data.path().into(), cx));
        std::fs::write(repo.path().join("a.txt"), "theirs\n").unwrap();
        view.update(cx, |review, cx| review.save_edit(cx));
        cx.run_until_parked();
        drop(view);
        cx.update_window(window, |_, w, _| w.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 1);
        cx.update(|cx| {
            let notice = cx.global::<crate::working_copy::Recovery>().notice.clone();
            assert!(notice.unwrap().contains("a.txt"));
        });

        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                review.select_path("a.txt", cx);
                review.open_editor(w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            use gpui_kit::test::TestWindowExt as _;
            w.render_frame(app);
            w.click("file-recovered-restore", app);
        })
        .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |review, cx| {
            assert_eq!(editor_text(review, cx), "typed changed\n");
        });
        // Nothing overwrote the file on its own.
        assert_eq!(
            std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
            "theirs\n"
        );
    }

    #[test]
    fn a_branch_that_changes_while_the_message_is_written_stops_the_commit() {
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (committed, result) = run_git_action(repo.path(), GitAction::CommitAll, || {
            let moved = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(["checkout", "-qb", "other"])
                .status();
            assert!(moved.unwrap().success());
            Ok("change".to_owned())
        });
        assert_eq!(committed, Some(false));
        assert!(result.unwrap_err().contains("another branch"));
        assert!(!perihelion_git::status(repo.path()).unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn a_revert_takes_turns_with_other_git_steps(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        let busy = cx.update(git_busy);
        let folder = repo.path().to_path_buf();
        let revert = |view: &Entity<ReviewView>, cx: &mut gpui_kit::TestAppContext| {
            view.update(cx, |review, cx| {
                review.run_revert(
                    |dir| {
                        std::fs::write(dir.join("a.txt"), "reverted\n").map_err(|e| e.to_string())
                    },
                    cx,
                );
            });
        };
        let read = || std::fs::read_to_string(repo.path().join("a.txt")).unwrap();

        busy.update(cx, |busy, _| busy.insert(folder.clone()));
        revert(&view, cx);
        cx.run_until_parked();
        assert_eq!(read(), "changed\n", "a publish is running");
        view.read_with(cx, |review, _| assert!(review.action_error.is_some()));

        busy.update(cx, |busy, _| busy.remove(&folder));
        revert(&view, cx);
        busy.read_with(cx, |busy, _| assert!(busy.contains(&folder)));
        // The folder is freed even when the review goes away first.
        drop(view);
        cx.update_window(window, |_, w, _| w.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(read(), "reverted\n");
        busy.read_with(cx, |busy, _| assert!(busy.is_empty()));
    }

    #[gpui_kit::test]
    fn text_typed_during_a_commit_stays_in_the_box(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                review
                    .commit_message
                    .update(cx, |input, cx| input.set_value("Change", w, cx));
                review.run_git(GitAction::CommitAll, w, cx);
                review
                    .commit_message
                    .update(cx, |input, cx| input.set_value("The next one", w, cx));
            });
        })
        .unwrap();
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        cx.run_until_parked();
        assert_eq!(
            git_out(repo.path(), &["log", "-1", "--format=%s"]),
            "Change\n"
        );
        view.read_with(cx, |review, cx| {
            assert_eq!(review.commit_message.read(cx).value(), "The next one");
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_stopped_commit_that_may_have_landed_is_not_called_cancelled(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::os::unix::fs::PermissionsExt as _;
        let repo = feature_repo();
        for (name, body) in [
            ("commit-msg", "echo reworded > \"$1\""),
            ("post-commit", "touch .git/hook-ran\nexec sleep 30"),
        ] {
            let hook = repo.path().join(".git/hooks").join(name);
            std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        git_out(repo.path(), &["config", "core.hooksPath", ".git/hooks"]);
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                review
                    .commit_message
                    .update(cx, |input, cx| input.set_value("Change", w, cx));
                review.run_git(GitAction::CommitAll, w, cx);
            });
        })
        .unwrap();
        let cancel = view.read_with(cx, |review, _| review.git_cancel.clone());
        let marker = repo.path().join(".git/hook-ran");
        let stopper = std::thread::spawn(move || {
            for _ in 0..1000 {
                if marker.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        cx.run_until_parked();
        stopper.join().unwrap();
        view.read_with(cx, |review, cx| {
            let (_, text) = review.commit_status.clone().unwrap();
            assert!(
                text.starts_with("Stopped. A new commit is on this branch"),
                "{text}"
            );
            assert_eq!(review.commit_message.read(cx).value(), "Change");
        });
    }

    fn commit_all_from_the_bar(
        window: gpui_kit::AnyWindowHandle,
        view: &Entity<ReviewView>,
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                review
                    .commit_message
                    .update(cx, |input, cx| input.set_value("Change", w, cx));
                review.run_git(GitAction::CommitAll, w, cx);
            });
        })
        .unwrap();
        // The wait for a pending save polls on a timer.
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        cx.run_until_parked();
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_rejected_push_stays_on_screen_after_the_tree_is_clean(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        let repo = feature_repo();
        let remote = tempfile::tempdir().unwrap();
        git_out(remote.path(), &["init", "-q", "--bare"]);
        let hook = remote.path().join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let url = remote.path().to_str().unwrap();
        git_out(repo.path(), &["remote", "add", "origin", url]);
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                review
                    .commit_message
                    .update(cx, |input, cx| input.set_value("Change", w, cx));
                review.run_git(GitAction::CommitAndPush, w, cx);
                // A second step in the same folder waits its turn.
                review.committing = false;
                review.run_git(GitAction::Push, w, cx);
                let (failed, text) = review.commit_status.clone().unwrap();
                assert!(failed && text.contains("Another git step"), "{text}");
                review.committing = true;
            });
        })
        .unwrap();
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        cx.run_until_parked();
        view.read_with(cx, |review, _| {
            assert!(review.changes.is_empty(), "the commit is kept");
            assert!(review.commit_status.as_ref().unwrap().0);
            assert!(review.push_failed);
        });
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("review-push").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_open_comment_box_keeps_its_quote_when_the_diff_changes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "one\nTWO\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        let comment_on = |line, cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window, |_, w, app| {
                view.update(app, |review, cx| {
                    let range = DiffLineRange::new("a.txt", DiffSide::Modified, line, line);
                    review.start_comment(range, w, cx);
                });
            })
            .unwrap();
        };
        view.update(cx, |review, cx| review.select_path("a.txt", cx));
        comment_on(2, cx);
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            w.input("Why", app);
        })
        .unwrap();
        // Moving the box to another line keeps what was typed.
        comment_on(1, cx);
        comment_on(2, cx);
        std::fs::write(repo.path().join("a.txt"), "one\nother\n").unwrap();
        view.update(cx, |review, cx| review.refresh(cx));
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("review-comment-detached").is_some());
            w.click("review-comment-add", app);
        })
        .unwrap();
        view.read_with(cx, |review, cx| {
            let comments = review.comments.read(cx);
            assert_eq!(comments[0].text, "Why");
            assert!(comments[0].quote.ends_with("+TWO"), "{}", comments[0].quote);
        });
    }

    #[gpui_kit::test]
    fn a_git_step_names_its_repository_and_a_plain_folder_shows_the_first(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let plain = tempfile::tempdir().unwrap();
        let repo = feature_repo();
        let (window, view) = open_review(plain.path(), cx);
        cx.update_window(window, |_, _, app| {
            view.update(app, |review, cx| {
                assert_eq!(review.in_repository("Pushed.".into()), "Pushed.");
                review.set_repositories(vec![("api".into(), repo.path().to_path_buf())], cx);
                assert_eq!(review.worktree, repo.path());
                assert_eq!(review.in_repository("Pushed.".into()), "api: Pushed.");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn all_repositories_shows_one_turn_of_each_and_only_reads(cx: &mut gpui_kit::TestAppContext) {
        let (app, lib) = (feature_repo(), feature_repo());
        for repo in [&app, &lib] {
            perihelion_git::create_checkpoint(repo.path(), "run-1 t").unwrap();
            std::fs::write(repo.path().join("a.txt"), "turn\n").unwrap();
        }
        let (window, view) = open_review(app.path(), cx);
        cx.update_window(window, |_, _, app_cx| {
            view.update(app_cx, |review, cx| {
                review.set_thread("t", cx);
                let repositories = vec![
                    ("app".into(), app.path().to_path_buf()),
                    ("lib".into(), lib.path().to_path_buf()),
                ];
                review.set_repositories(repositories, cx);
                review.show_all_repositories(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        view.update(cx, |review, cx| {
            let paths: Vec<_> = review.changes.iter().map(|c| c.path.as_str()).collect();
            assert_eq!(paths, ["app/a.txt", "lib/a.txt"]);
            assert_eq!(review.files.len(), 2);
            assert!(!review.can_edit(&review.changes[0]));
            assert!(!review.shown.against_head());
            // Another comparison is one repository's again.
            review.set_scope(DiffScope::Uncommitted, cx);
            assert!(!review.all_repositories);
        });
        cx.run_until_parked();
        view.update(cx, |review, cx| {
            assert_eq!(review.changes[0].path, "a.txt");
            review.show_all_repositories(cx);
            review.show_turn_change(lib.path(), "a.txt", cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |review, _| {
            assert!(!review.all_repositories);
            assert_eq!(review.worktree, lib.path());
            assert_eq!(review.selected.as_deref(), Some("a.txt"));
            assert_eq!(review.scope, DiffScope::LatestTurn);
        });
    }

    #[gpui_kit::test]
    fn all_repositories_survives_a_missing_one_and_equal_names(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        let (app, lib) = (feature_repo(), feature_repo());
        for repo in [&app, &lib] {
            perihelion_git::create_checkpoint(repo.path(), "run-1 t").unwrap();
            std::fs::write(repo.path().join("a.txt"), "turn\n").unwrap();
        }
        let gone = app.path().join("gone");
        std::fs::create_dir(&gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        let (window, view) = open_review(app.path(), cx);
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = opened.clone();
        let _watch = cx.update(|cx| {
            cx.subscribe(&view, move |_, event: &ReviewEvent, _| {
                if let ReviewEvent::OpenFile(path) = event {
                    seen.borrow_mut().push(path.clone());
                }
            })
        });
        cx.update_window(window, |_, _, app_cx| {
            view.update(app_cx, |review, cx| {
                review.set_thread("t", cx);
                let repositories = vec![
                    ("api".into(), app.path().to_path_buf()),
                    ("api".into(), lib.path().to_path_buf()),
                    ("gone".into(), gone),
                ];
                review.set_repositories(repositories, cx);
                review.show_all_repositories(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app_cx| {
            view.update(app_cx, |review, cx| {
                let paths: Vec<_> = review.changes.iter().map(|c| c.path.as_str()).collect();
                assert_eq!(paths, ["api/a.txt", "api-2/a.txt"]);
                let error = review.action_error.clone().unwrap();
                assert!(error.starts_with("Not shown: gone: "), "{error}");
                review.open_file("api/a.txt", cx);
                review.open_file("api-2/a.txt", cx);
                // A restore would have to guess the repository.
                let checkpoint = review.facts.checkpoints[0].clone();
                review.confirm_restore_checkpoint(checkpoint, window, cx);
            });
            assert!(!window.has_active_dialog(app_cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            *opened.borrow(),
            [app.path().join("a.txt"), lib.path().join("a.txt")]
        );
    }

    #[gpui_kit::test]
    fn a_comment_names_its_repository(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        let (window, view) = open_review(repo.path(), cx);
        cx.update_window(window, |_, w, app| {
            view.update(app, |review, cx| {
                let other = PathBuf::from("/elsewhere");
                let repositories = vec![
                    ("app".into(), repo.path().to_path_buf()),
                    ("lib".into(), other),
                ];
                review.set_repositories(repositories, cx);
                let range = DiffLineRange::new("a.txt", DiffSide::Modified, 1, 1);
                review.start_comment(range, w, cx);
                review
                    .comment_input
                    .update(cx, |input, cx| input.set_value("Why?", w, cx));
                review.submit_comment(cx);
                let comments = review.comments.read(cx).clone();
                assert_eq!(comments[0].section_id, "app:uncommitted");
                let prompt = crate::review_comment::with_comments(String::new(), &comments);
                assert!(prompt.contains("repository=\"app\""), "{prompt}");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_refresh_keeps_a_matching_file_folded(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let repo = feature_repo();
        std::fs::write(repo.path().join("a.txt"), "needle\n").unwrap();
        std::fs::write(repo.path().join("b.txt"), "needle\n").unwrap();
        let (frame, view) = open_review(repo.path(), cx);
        cx.update(init);
        cx.update_window(frame, |_, window, app| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                },
                app,
            );
            window.render_frame(app);
            for key in "needle".chars() {
                window.press(&key.to_string(), app);
            }
        })
        .unwrap();
        cx.run_until_parked();
        std::fs::write(repo.path().join("a.txt"), "needle\nmore\n").unwrap();
        view.update(cx, |review, cx| review.refresh(cx));
        cx.run_until_parked();
        view.read_with(cx, |review, cx| {
            assert!(review.diff.read(cx).is_file_collapsed("b.txt"));
        });
    }

    #[gpui_kit::test]
    fn quitting_keeps_a_conflicted_edit_in_a_recovery_file(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let (repo, _, view) = editing_review(cx);
        cx.update(|cx| crate::working_copy::init_recovery(data.path().into(), cx));
        std::fs::write(repo.path().join("a.txt"), "theirs\n").unwrap();
        view.update(cx, |review, cx| review.save_edit(cx));
        cx.run_until_parked();
        cx.quit();
        let kept: Vec<_> = std::fs::read_dir(data.path()).unwrap().flatten().collect();
        assert_eq!(kept.len(), 1);
        let text = std::fs::read_to_string(kept[0].path()).unwrap();
        assert!(text.ends_with("\ntyped changed\n"), "{text}");
        assert_eq!(
            std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
            "theirs\n"
        );
    }
}
