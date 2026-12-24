//! Review of an agent's working-tree changes: a changed-files list, the diffs of every
//! file stacked under collapsible headers, and revert, stage and unstage actions per hunk
//! and per file of the selected one. The diff can
//! compare against `HEAD` (the working tree) or against a checkpoint.
//!
//! All git work runs on the background executor. Every request carries a revision number
//! so a slow answer can never overwrite a newer selection or a newer refresh.

use crate::motion::Button;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, StyledExt as _,
    button::{ButtonGroup, ButtonVariant, ButtonVariants as _},
    diff::{Diff, DiffEvent, DiffFile, DiffMode, DiffState},
    h_flex,
    input::{Input, InputEvent, InputState},
    list::ListItem,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    scroll::Scrollbar,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
    uniform_list,
};
use tempa_core::{ThreadId, ThreadStatus};
use tempa_git::{ChangeKind, DiffLineKind, DiffRange, FileChange};

use crate::review_comment::{CommentBox, PendingComments};
use crate::theme::{self, Palette};
use crate::working_copy::save_pending;

mod comments;
mod edit;
mod find;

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

const ANOTHER_GIT_STEP: &str = "Another git step is running in this folder.";

/// Registers the review's own shortcuts at application startup.
pub(crate) fn init(cx: &mut App) {
    find::init(cx);
}

/// Events a [`ReviewView`] emits for its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// The user asked to leave the review and go back to the chat.
    Closed,
    /// A hunk or a whole file was reverted on disk, or an edited file was saved.
    ChangesReverted,
    /// The user asked to go to the composer and send the pending comments.
    SendReviewComments,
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

/// What the file list and the diffs compare the working tree against.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DiffScope {
    /// Changes against `HEAD`; the only scope that allows stage and revert.
    WorkingTree,
    /// Everything changed since the checkpoint with this full id. Read-only.
    Checkpoint(String),
    /// Everything the branch changed since it left this base (commits and
    /// uncommitted work). Read-only.
    Branch(String),
    /// What one local commit changed. Read-only.
    Commit { id: String, subject: String },
}

/// The git action behind the commit bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitAction {
    CommitAll,
    CommitStaged,
    CommitAndPush,
    Push,
}

/// Runs `action` and says whether it left a new commit behind.
fn run_git_action(
    worktree: &Path,
    action: GitAction,
    message: &str,
) -> (bool, Result<String, String>) {
    let text = |error: tempa_git::Error| error.to_string();
    if action == GitAction::Push {
        return (false, tempa_git::push_branch(worktree).map_err(text));
    }
    if let Ok(repo) = tempa_git::Repo::discover(worktree)
        && let Ok(Some(branch)) = repo.current_branch()
        && tempa_git::is_protected_branch(&branch)
    {
        return (
            false,
            Err(format!(
                "Refusing to commit directly to protected branch `{branch}`. Switch to a feature branch first."
            )),
        );
    }
    let commit = if action == GitAction::CommitStaged {
        tempa_git::commit_staged(worktree, message)
    } else {
        tempa_git::commit_all(worktree, message)
    };
    match commit {
        Ok(_) if action == GitAction::CommitAndPush => {
            (true, tempa_git::push_branch(worktree).map_err(text))
        }
        Ok(sha) => (true, Ok(sha)),
        Err(error) => (false, Err(text(error))),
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
    header: SharedString,
    additions: usize,
    deletions: usize,
}

/// The parsed patch of the files in scope, produced off the UI thread.
struct FileDiff {
    files: Vec<DiffFile>,
    /// The hunks of each file, by path, as [`tempa_git::revert_hunk`] numbers them.
    hunks: HashMap<String, Arc<Vec<HunkSummary>>>,
}

/// One read of a scope: its files and their diffs.
struct ScopeChanges {
    changes: Vec<FileChange>,
    patch: String,
    diff: Result<FileDiff, String>,
}

/// A view that lets the user inspect and revert the changes an agent made in a worktree.
pub struct ReviewView {
    worktree: PathBuf,
    /// The repositories of a multi-repo project, by name, with the checkout
    /// this chat uses in each. Empty for a single repository.
    repositories: Vec<(SharedString, PathBuf)>,
    phase: Phase,
    changes: Arc<Vec<FileChange>>,
    /// Path of the selected file, relative to the repository root.
    selected: Option<String>,
    /// The patch currently installed in `diff`, so a refresh keeps the scroll position.
    patch: String,
    /// Why the diffs could not be read; the file list still works.
    diff_error: Option<SharedString>,
    hunks: Arc<HashMap<String, Arc<Vec<HunkSummary>>>>,
    diff: Entity<DiffState>,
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
    pub(crate) commit_message: Entity<InputState>,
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
    /// Filter box above the changed-files list.
    filter_input: Entity<InputState>,
    /// Lower-cased, trimmed text of `filter_input`.
    filter_query: String,
    /// Hide test and spec files from the changed-files list.
    hide_tests: bool,
    /// Files marked viewed, with how they looked then.
    viewed: HashMap<String, ViewedMark>,
    action_error: Option<SharedString>,
    /// The comparison the reviewed thread belongs to, if any.
    compare: Option<CompareStrip>,
    /// Checkpoints of the worktree, oldest first; reloaded with the change list.
    checkpoints: Vec<tempa_git::Checkpoint>,
    /// What the worktree's branch is measured against, when it is not the
    /// default branch itself; reloaded with the change list.
    branch_base: Option<String>,
    /// The branch's local commits, newest first; reloaded with the change list.
    commits: Arc<Vec<tempa_git::CommitInfo>>,
    /// Older commits were left out of `commits`.
    commits_truncated: bool,
    scope: DiffScope,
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
    _checkpoints_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewEvent> for ReviewView {}

impl ReviewView {
    /// Creates the view and starts reading the changes of `worktree` in the background.
    pub fn new(worktree: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|cx| DiffState::new([], cx).with_mode(DiffMode::Unified));
        let commit_message = cx.new(|cx| InputState::new(window, cx).placeholder("Commit message"));
        let comments: PendingComments = cx.new(|_| Vec::new());
        let comments_observer = cx.observe(&comments, |_, _, cx| cx.notify());
        let comment_box = CommentBox::new(comments.clone(), window, cx);
        let comment_input = comment_box.read(cx).input.clone();
        let box_observer = cx.observe(&comment_box, |_, _, cx| cx.notify());
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter changed files\u{2026}"));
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
            worktree,
            phase: Phase::Loading,
            changes: Arc::default(),
            selected: None,
            patch: String::new(),
            diff_error: None,
            hunks: Arc::default(),
            diff,
            ignore_whitespace: true,
            files_collapsed: true,
            toggled: HashSet::new(),
            find: None,
            refreshing: false,
            reverting: false,
            repositories: Vec::new(),
            commit_message,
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
            filter_input,
            filter_query: String::new(),
            hide_tests: false,
            viewed,
            action_error: None,
            compare: None,
            checkpoints: Vec::new(),
            branch_base: None,
            commits: Arc::default(),
            commits_truncated: false,
            scope: DiffScope::WorkingTree,
            revision: 0,
            files_focus,
            files_scroll: UniformListScrollHandle::new(),
            editing: None,
            edit_open: false,
            edit_loading: false,
            _edit_task: Task::ready(()),
            _changes_task: Task::ready(()),
            _checkpoints_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.load_changes(cx);
        this
    }

    /// Points the view at another worktree and reads it from scratch.
    pub fn set_worktree(&mut self, worktree: PathBuf, cx: &mut Context<Self>) {
        self.worktree = worktree;
        self.phase = Phase::Loading;
        self.changes = Arc::default();
        self.checkpoints.clear();
        self.branch_base = None;
        self.commits = Arc::default();
        self.commits_truncated = false;
        self.scope = DiffScope::WorkingTree;
        self.selected = None;
        self.toggled.clear();
        self.clear_diff(cx);
        self.committing = false;
        self.commit_status = None;
        self.push_failed = false;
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
        cx.notify();
    }

    /// Shows the changes of another repository of the project. Refused while
    /// an edit is unsaved, so nothing typed is lost.
    fn switch_repository(&mut self, worktree: PathBuf, cx: &mut Context<Self>) {
        if worktree == self.worktree
            || self.committing
            || self.unsaved_edit_blocks("switching repositories", cx)
        {
            return;
        }
        self.set_worktree(worktree, cx);
    }

    #[cfg(test)]
    pub(crate) fn commit_message(&self) -> &Entity<InputState> {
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

    /// Compares against `HEAD` or against a checkpoint and reads the file list again.
    fn set_scope(&mut self, scope: DiffScope, cx: &mut Context<Self>) {
        if self.scope == scope || self.unsaved_edit_blocks("changing the diff scope", cx) {
            return;
        }
        self.scope = scope;
        self.reset_editor();
        self.phase = Phase::Loading;
        self.changes = Arc::default();
        self.selected = None;
        self.toggled.clear();
        self.clear_diff(cx);
        self.load_changes(cx);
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
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(path, false, cx);
            state.scroll_to_file(path, cx);
        });
        cx.notify();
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
        let checkpoint_worktree = worktree.clone();
        let scope = self.scope.clone();
        let ignore_whitespace = self.ignore_whitespace;
        self._changes_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { read_scope(&worktree, &scope, ignore_whitespace) })
                .await;
            let _ = this.update(cx, |this, cx| this.install_changes(revision, result, cx));
        });
        self._checkpoints_task = cx.spawn(async move |this, cx| {
            // A failed listing just hides the menu; the change list reports real git problems.
            let (checkpoints, branch_base, (commits, truncated)) = cx
                .background_spawn(async move {
                    (
                        tempa_git::list_checkpoints(&checkpoint_worktree).unwrap_or_default(),
                        tempa_git::branch_base(&checkpoint_worktree).ok().flatten(),
                        tempa_git::branch_commits(&checkpoint_worktree).unwrap_or_default(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision {
                    this.checkpoints = checkpoints;
                    this.branch_base = branch_base;
                    this.commits = Arc::new(commits);
                    this.commits_truncated = truncated;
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
                self.phase = Phase::Ready;
                match read.diff {
                    Ok(diff) => {
                        self.diff_error = None;
                        self.hunks = Arc::new(diff.hunks);
                        // Installing resets the viewport, so an unchanged patch stays put.
                        if self.patch != read.patch {
                            self.patch = read.patch;
                            self.box_checked.set(None);
                            self.diff
                                .update(cx, |state, cx| state.set_files(diff.files, cx));
                            self.apply_folds(cx);
                            self.search(cx);
                        }
                    }
                    Err(error) => {
                        self.clear_diff(cx);
                        self.diff_error = Some(error.into());
                    }
                }
                let keep = self
                    .selected
                    .take()
                    .filter(|path| self.changes.iter().any(|change| &change.path == path));
                self.selected = keep.or_else(|| {
                    self.visible_indices()
                        .first()
                        .map(|&ix| self.changes[ix].path.clone())
                });
            }
            Err(error) => match self.phase {
                // Keep showing what we have; report the failed refresh next to it.
                Phase::Ready => self.action_error = Some(error.into()),
                _ => self.phase = Phase::Failed(error.into()),
            },
        }
        cx.notify();
    }

    fn clear_diff(&mut self, cx: &mut Context<Self>) {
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
        self.files_scroll
            .scroll_to_item(ix, ScrollStrategy::Nearest);
        let path = self.changes[visible[ix]].path.clone();
        self.select_path(&path, cx);
    }

    /// Indices into `changes` of the files that pass the path filter and the test toggle.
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
        let viewed = self
            .changes
            .iter()
            .filter(|change| is_viewed(&self.viewed, change))
            .count();
        (viewed, self.changes.len())
    }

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

    fn revert_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        self.run_revert(
            move |worktree| {
                tempa_git::revert_hunk(&worktree, &path, index).map_err(|e| e.to_string())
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
                        tempa_git::stage_file(&worktree, path)
                    } else {
                        tempa_git::unstage_file(&worktree, path)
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
        crate::motion::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let change = change.clone();
            let title = if deletes {
                format!("Delete {}?", change.path)
            } else {
                format!("Revert {}?", change.path)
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

    /// Commits everything or only the staged changes, or pushes the current branch, off the UI
    /// thread. Both commits refuse to run on a protected branch.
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

    fn run_git(&mut self, action: GitAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let push = action == GitAction::Push;
        let message = self.commit_message.read(cx).value().trim().to_string();
        if !push && message.is_empty() {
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
        self.commit_status = None;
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
            let (committed, result) = match saved {
                Err(error) => (false, Err(error)),
                Ok(()) => {
                    cx.background_spawn(async move {
                        tempa_git::cancellable(cancel, || {
                            run_git_action(&worktree, action, &message)
                        })
                    })
                    .await
                }
            };
            release_git(&busy, &claimed, cx);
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
                        let text = match output.trim().lines().next() {
                            Some(line) if !line.is_empty() && push => format!("{text} {line}"),
                            _ => text.to_string(),
                        };
                        (false, text.into())
                    }
                    Err(_) if stop.load(Ordering::Relaxed) => (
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
        checkpoint: tempa_git::Checkpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let checkpoint = checkpoint.clone();
            alert
                .title(format!("Restore checkpoint {}?", short_id(&checkpoint.id)))
                .description(
                    "The working tree goes back to this snapshot. Files changed or created \
                     since then are overwritten or deleted. This can't be undone.",
                )
                .confirm()
                .ok_text("Restore")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let id = checkpoint.id.clone();
                    let _ = owner.update(cx, |this, cx| {
                        this.run_revert(
                            move |worktree| {
                                tempa_git::restore_checkpoint(&worktree, &id)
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
    /// bar or else the branch name.
    fn run_create_pr(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let message = self.commit_message.read(cx).value().trim().to_string();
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
                        let title = if message.is_empty() {
                            tempa_git::Repo::discover(&worktree)
                                .and_then(|repo| repo.current_branch())
                                .map_err(|error| error.to_string())?
                                .ok_or_else(|| "Detached HEAD: write a title first.".to_string())?
                        } else {
                            message
                        };
                        tempa_git::create_pr(&worktree, &title, "", false)
                            .map_err(|error| error.to_string())
                    };
                    tempa_git::cancellable(cancel, open)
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
        let busy =
            self.committing || self.reverting || self.git_busy.read(cx).contains(&self.worktree);
        h_flex()
            .flex_none()
            .items_center()
            .px_4()
            .py_3()
            .gap_2p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.commit_message)
                        .px_3()
                        .h(theme::layout::input_h()),
                ),
            )
            .when_some(self.commit_status.clone(), |this, (is_error, text)| {
                this.child(
                    div()
                        .max_w(px(320.))
                        .truncate()
                        .text_xs()
                        .text_color(if is_error {
                            palette.removed
                        } else {
                            palette.added
                        })
                        .child(text),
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
                    .on_click(
                        cx.listener(|this, _, window, cx| {
                            this.run_git(GitAction::Push, window, cx)
                        }),
                    ),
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
            })
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let (additions, deletions) = self.changes.iter().fold((0, 0), |(a, d), change| {
            (a + change.additions, d + change.deletions)
        });
        let count = self.changes.len();
        let mode = self.diff.read(cx).mode();
        let checkpoints = self.checkpoints.clone();
        let scope_checkpoints = self.checkpoints.clone();
        let scope_base = self.branch_base.clone();
        let commits = self.commits.clone();
        let commits_truncated = self.commits_truncated;
        let last_turn = last_turn(&self.checkpoints);
        let owner = cx.entity().downgrade();
        let scope_owner = owner.clone();
        let scope_name = scope_label(&self.scope);
        let busy =
            self.reverting || self.committing || self.git_busy.read(cx).contains(&self.worktree);
        theme::layout::panel_header(cx)
            .child(
                Button::new("review-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to chat")
                    .tooltip("Back to chat")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ReviewEvent::Closed))),
            )
            .child(div().text_sm().font_medium().child("Review"))
            .when(self.repositories.len() > 1, |this| {
                let current = self
                    .repositories
                    .iter()
                    .find(|(_, path)| *path == self.worktree)
                    .map(|(name, _)| name.clone())
                    .unwrap_or_else(|| "Repository".into());
                let repositories = self.repositories.clone();
                let repo_owner = owner.clone();
                this.child(
                    Button::new("review-repository")
                        .ghost()
                        .small()
                        .label(current)
                        .dropdown_caret(true)
                        .disabled(busy)
                        .tooltip("Choose which repository of the project to review")
                        .dropdown_menu(move |menu, _, _| {
                            let mut menu = menu.accessibility_label("Repository");
                            for (name, path) in repositories.iter() {
                                let owner = repo_owner.clone();
                                let path = path.clone();
                                menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                    move |_, _, cx| {
                                        let path = path.clone();
                                        let _ = owner.update(cx, |this, cx| {
                                            this.switch_repository(path, cx)
                                        });
                                    },
                                ));
                            }
                            menu
                        }),
                )
            })
            .when(matches!(self.phase, Phase::Ready) && count > 0, |this| {
                this.child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{count} {},",
                            if count == 1 { "file" } else { "files" }
                        ))
                        .child(
                            h_flex()
                                .gap_1()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(
                                    div()
                                        .text_color(if additions > 0 {
                                            palette.added
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .child(format!("+{additions}")),
                                )
                                .child(
                                    div()
                                        .text_color(if deletions > 0 {
                                            palette.removed
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .child(format!("\u{2212}{deletions}")),
                                ),
                        ),
                )
            })
            .child(div().flex_1())
            .when(!self.comments.read(cx).is_empty(), |this| {
                let n = self.comments.read(cx).len();
                this.child(
                    Button::new("review-send-comments")
                        .primary()
                        .small()
                        .label(format!(
                            "Send {n} {} to agent",
                            if n == 1 { "comment" } else { "comments" }
                        ))
                        .tooltip("Go to the message box, where the comments wait")
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(ReviewEvent::SendReviewComments)),
                        ),
                )
            })
            .child(
                Button::new("review-scope")
                    .ghost()
                    .small()
                    .label(scope_name)
                    .dropdown_caret(true)
                    .disabled(busy)
                    .tooltip("Choose what the diff compares against")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                        let now = tempa_core::now_ms().max(0) as u64;
                        let mut menu = menu.min_w(px(300.)).accessibility_label("Diff scope");
                        let owner = scope_owner.clone();
                        menu = menu.item(PopupMenuItem::new("Working tree").on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.set_scope(DiffScope::WorkingTree, cx)
                                });
                            },
                        ));
                        if let Some(base) = scope_base.clone() {
                            let owner = scope_owner.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("Whole branch (since {base})"))
                                    .on_click(move |_, _, cx| {
                                        let base = base.clone();
                                        let _ = owner.update(cx, |this, cx| {
                                            this.set_scope(DiffScope::Branch(base), cx)
                                        });
                                    }),
                            );
                        }
                        if let Some(id) = last_turn.clone() {
                            let owner = scope_owner.clone();
                            menu = menu.item(PopupMenuItem::new("Last turn").on_click(
                                move |_, _, cx| {
                                    let id = id.clone();
                                    let _ = owner.update(cx, |this, cx| {
                                        this.set_scope(DiffScope::Checkpoint(id), cx)
                                    });
                                },
                            ));
                        }
                        let owner = scope_owner.clone();
                        let commits = commits.clone();
                        menu = menu.submenu("Commits", window, cx, move |menu, _, _| {
                            commit_menu(menu, &commits, commits_truncated, &owner)
                        });
                        menu = menu.separator();
                        for checkpoint in scope_checkpoints.iter() {
                            let owner = scope_owner.clone();
                            let id = checkpoint.id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!(
                                    "Since {}",
                                    checkpoint_label(checkpoint, now)
                                ))
                                .on_click(move |_, _, cx| {
                                    let id = id.clone();
                                    let _ = owner.update(cx, |this, cx| {
                                        this.set_scope(DiffScope::Checkpoint(id), cx)
                                    });
                                }),
                            );
                        }
                        menu
                    }),
            )
            .when(!checkpoints.is_empty(), |this| {
                this.child(
                    Button::new("review-checkpoints")
                        .ghost()
                        .small()
                        .label("Checkpoints")
                        .dropdown_caret(true)
                        .disabled(busy)
                        .tooltip("Restore the working tree to a checkpoint")
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            let now = tempa_core::now_ms().max(0) as u64;
                            let mut menu = menu.min_w(px(300.)).accessibility_label("Checkpoints");
                            for checkpoint in checkpoints.iter() {
                                let owner = owner.clone();
                                let target = checkpoint.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(checkpoint_label(checkpoint, now)).on_click(
                                        move |_, window, cx| {
                                            let target = target.clone();
                                            let _ = owner.update(cx, |this, cx| {
                                                this.confirm_restore_checkpoint(target, window, cx)
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                )
            })
            .child({
                let collapsed = self.all_collapsed(cx);
                let label = if collapsed {
                    "Expand all files"
                } else {
                    "Collapse all files"
                };
                Button::new("review-fold-all")
                    .ghost()
                    .small()
                    .icon(if collapsed {
                        gpui_kit::assets::IconName::ChevronsUpDown
                    } else {
                        gpui_kit::assets::IconName::ChevronsDownUp
                    })
                    .accessibility_label(label)
                    .tooltip(label)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_all_files(cx)))
            })
            .child({
                let hiding = self.ignore_whitespace;
                let label = if hiding {
                    "Show whitespace changes"
                } else {
                    "Hide whitespace changes"
                };
                Button::new("review-whitespace")
                    .ghost()
                    .small()
                    .icon(gpui_kit::assets::IconName::Pilcrow)
                    .selected(hiding)
                    .accessibility_label(label)
                    .tooltip(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_ignore_whitespace(!this.ignore_whitespace, cx)
                    }))
            })
            .child(
                Button::new("review-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .loading(self.refreshing)
                    .accessibility_label("Refresh changes")
                    .tooltip("Refresh changes")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .child(
                ButtonGroup::new("review-mode").small().outline().children(
                    [
                        ("review-mode-unified", "Unified", DiffMode::Unified),
                        ("review-mode-split", "Split", DiffMode::Split),
                    ]
                    .into_iter()
                    .map(|(id, label, choice)| {
                        let selected = mode == choice;
                        // The group still supplies joined edges and pressed semantics.
                        // Each button owns its callback for both pointer and key activation.
                        gpui_kit::component::button::Button::new(id)
                            .accessibility_label(label)
                            .selected(selected)
                            .child(crate::motion::ChangeFade::new(id, selected, label))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.set_diff_mode(choice, cx)),
                            )
                    }),
                ),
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

    fn render_centered(&self, cx: &mut Context<Self>, content: impl IntoElement) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(cx.theme().foreground)
            .child(content)
            .into_any_element()
    }

    fn render_loading(&self, label: &'static str, cx: &mut Context<Self>) -> AnyElement {
        self.render_centered(
            cx,
            v_flex().items_center().gap_3().child(Spinner::new()).child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            ),
        )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_centered(
            cx,
            v_flex()
                .items_center()
                .gap_1()
                .child(div().text_sm().font_medium().child("No changes yet"))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Files the agent edits will appear here."),
                ),
        )
    }

    fn render_failure(
        &self,
        title: &'static str,
        message: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_centered(
            cx,
            v_flex()
                .items_center()
                .gap_3()
                .max_w(px(420.))
                .px_6()
                .child(div().text_sm().font_medium().child(title))
                .child(
                    div()
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(message),
                )
                .child(
                    Button::new("review-retry")
                        .small()
                        .label("Retry")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                ),
        )
    }

    /// Filter box and "Hide tests" toggle above the changed-files list.
    fn render_file_filter(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .min_h(theme::layout::subbar_h())
            .px_3()
            .py_2p5()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.filter_input).px_3()),
            )
            .when_some(
                Some(self.viewed_progress()).filter(|(_, total)| *total > 0),
                |this, (viewed, total)| {
                    this.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{viewed}/{total} viewed")),
                    )
                },
            )
            .child(
                Button::new("review-hide-tests")
                    .outline()
                    .small()
                    .label("Hide tests")
                    .selected(self.hide_tests)
                    .tooltip("Hide test and spec files from the list")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hide_tests = !this.hide_tests;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_files(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let changes = self.changes.clone();
        let visible = Arc::new(self.visible_indices());
        let selected = self.selected.clone();
        let owner = cx.entity().downgrade();
        let focused = self.files_focus.is_focused(window) && window.last_input_was_keyboard();
        let muted = cx.theme().muted_foreground;
        let rows = visible.len();
        let viewed = Arc::new(self.viewed.clone());
        let list = div()
            .id("review-files")
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .track_focus(&self.files_focus)
            .role(gpui_kit::Role::List)
            .aria_label("Changed files")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.files_focus.focus(window, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "down" => this.move_selection(1, cx),
                    "up" => this.move_selection(-1, cx),
                    "v" => {
                        if let Some(path) = this.selected.clone() {
                            this.toggle_viewed(&path, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when(rows == 0, |this| {
                this.child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px_4()
                        .text_sm()
                        .text_center()
                        .text_color(muted)
                        .child("No files match the filter."),
                )
            })
            .when(rows > 0, |this| {
                this.child(
                    uniform_list("review-file-rows", rows, move |range, _, cx| {
                        range
                            .map(|ix| {
                                let change = &changes[visible[ix]];
                                let is_selected = selected.as_deref() == Some(change.path.as_str());
                                file_row(
                                    change,
                                    is_viewed(&viewed, change),
                                    is_selected,
                                    focused && is_selected,
                                    &owner,
                                    &palette,
                                    cx,
                                )
                            })
                            .collect()
                    })
                    .size_full()
                    .track_scroll(&self.files_scroll),
                )
                .child(Scrollbar::vertical(&self.files_scroll))
            });
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .child(self.render_file_filter(cx))
            .child(list)
            .into_any_element()
    }

    /// Notes for the selected file plus the box to add one, under the diff.
    fn render_path_bar(&self, change: &FileChange, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let hunks = self.hunks.get(&change.path).cloned().unwrap_or_default();
        let owner = cx.entity().downgrade();
        let busy = self.reverting || self.git_busy.read(cx).contains(&self.worktree);
        // A checkpoint diff is a read-only view: its hunks do not match the working tree.
        let read_only = !matches!(self.scope, DiffScope::WorkingTree);
        // A tracked binary file has no hunks, so there is nothing to restore it from here.
        let revertable = !(change.binary && !deletes_on_revert(change.kind));
        let deletes = deletes_on_revert(change.kind);
        let editing = self.editing_path(&change.path);
        let editable = self.can_edit(change);
        let unsaved = self.has_unsaved_edits(&change.path, cx);
        h_flex()
            .h(theme::layout::subbar_h())
            .flex_none()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette.text_secondary)
                            .child(change.path.clone()),
                    )
                    .when_some(change.old_path.clone(), |this, old| {
                        this.child(
                            div()
                                .flex_none()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("renamed from {old}")),
                        )
                    }),
            )
            .when_some(self.action_error.clone(), |this, error| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(palette.removed)
                        .child(error),
                )
            })
            .when(editing, |this| this.child(self.render_edit_actions(cx)))
            .when(!editing && editable, |this| {
                this.child(
                    Button::new("review-edit")
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::Pencil)
                        .label(if unsaved { "Edit (unsaved)" } else { "Edit" })
                        .disabled(self.reverting)
                        .tooltip("Edit this file here, with its changes marked")
                        .on_click(cx.listener(|this, _, window, cx| this.open_editor(window, cx))),
                )
            })
            .when(!editing && hunks.len() > 1, |this| {
                this.child(
                    Button::new("review-revert-hunk")
                        .ghost()
                        .small()
                        .label("Revert hunk")
                        .dropdown_caret(true)
                        .disabled(busy || read_only)
                        .tooltip("Revert a single hunk of this file")
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            let mut menu = menu.min_w(px(280.)).accessibility_label("Revert hunk");
                            for (index, hunk) in hunks.iter().enumerate() {
                                let owner = owner.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!(
                                        "{}  +{} \u{2212}{}",
                                        hunk.header, hunk.additions, hunk.deletions
                                    ))
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = owner
                                                .update(cx, |this, cx| this.revert_hunk(index, cx));
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                )
            })
            .when(!editing, |this| {
                this.child(
                    Button::new("review-stage")
                        .outline()
                        .small()
                        .label("Stage")
                        .disabled(busy || read_only)
                        .tooltip("Add this file to the index")
                        .on_click(cx.listener(|this, _, _, cx| this.stage_selected(true, cx))),
                )
                .child(
                    Button::new("review-unstage")
                        .outline()
                        .small()
                        .label("Unstage")
                        .disabled(busy || read_only)
                        .tooltip("Remove this file from the index; the file itself is kept")
                        .on_click(cx.listener(|this, _, _, cx| this.stage_selected(false, cx))),
                )
                .child(
                    Button::new("review-revert-file")
                        .outline()
                        .danger()
                        .small()
                        .icon(IconName::Undo2)
                        .label("Revert file")
                        .loading(busy)
                        .disabled(busy || read_only || !revertable)
                        .tooltip(if deletes {
                            "Delete this new file from the working tree"
                        } else {
                            "Restore this file to the last commit"
                        })
                        .on_click(
                            cx.listener(|this, _, window, cx| this.confirm_revert_file(window, cx)),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_diff_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(change) = self.selected_change().cloned() else {
            return self.render_empty(cx);
        };
        let body = if self.editing_path(&change.path) {
            self.render_editor(cx)
        } else if let Some(message) = self.diff_error.clone() {
            self.render_failure("Couldn't read this diff", message, cx)
        } else if self.diff.read(cx).files().is_empty() {
            self.render_centered(
                cx,
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.ignore_whitespace {
                        "Only whitespace changed."
                    } else {
                        "No changes to show."
                    }),
            )
        } else {
            let diff = Diff::new(&self.diff)
                .line_number(true)
                .span_highlights(self.find_highlights(cx));
            self.with_comment_boxes(diff, cx).into_any_element()
        };
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(self.render_path_bar(&change, cx))
            .children(self.render_find_bar(cx))
            .child(div().flex_1().min_h_0().min_w_0().child(body))
            .into_any_element()
    }
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.phase {
            Phase::Loading => self.render_loading("Reading changes\u{2026}", cx),
            Phase::Failed(message) => {
                self.render_failure("Couldn't read the changes", message.clone(), cx)
            }
            Phase::Ready if self.changes.is_empty() => self.render_empty(cx),
            Phase::Ready => h_resizable("review-panes")
                .child(
                    resizable_panel()
                        .size(theme::layout::inspector_list_w())
                        .size_range(px(200.)..px(420.))
                        .child(self.render_files(window, cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(px(320.)..px(4000.))
                        .child(self.render_diff_pane(cx)),
                )
                .into_any_element(),
        };
        v_flex()
            .id("review")
            .key_context("TempaReview")
            .on_action(cx.listener(Self::open_find))
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child({
                let owner = cx.entity().downgrade();
                let shown = self.git_actions;
                div()
                    .id("review-header")
                    .test_support()
                    .flex_none()
                    .child(self.render_header(cx))
                    .context_menu(move |menu, _, _| {
                        let owner = owner.clone();
                        menu.item(PopupMenuItem::new("Git actions").checked(shown).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.set_git_actions(!shown, cx);
                                    cx.emit(ReviewEvent::ShowGitActions(!shown));
                                });
                            },
                        ))
                    })
            })
            .when_some(self.render_compare_strip(cx), |this, strip| {
                this.child(strip)
            })
            .children(self.render_detached_box(cx))
            .child(div().flex_1().min_h_0().child(body))
            .when(
                // A running step keeps its Cancel button on screen and a finished one
                // its result, even once nothing is left to commit.
                self.git_actions || self.committing || self.commit_status.is_some(),
                |this| this.child(self.render_commit_bar(cx)),
            )
    }
}

/// One row of the changed-files list.
fn file_row(
    change: &FileChange,
    viewed: bool,
    selected: bool,
    focused: bool,
    owner: &WeakEntity<ReviewView>,
    palette: &Palette,
    cx: &mut App,
) -> AnyElement {
    let path = change.path.clone();
    let (directory, name) = split_path(&path);
    let (letter, letter_color) = match change.kind {
        ChangeKind::Added => ("A", palette.added),
        ChangeKind::Modified => ("M", palette.warning),
        ChangeKind::Deleted => ("D", palette.removed),
        ChangeKind::Renamed => ("R", palette.text_secondary),
        ChangeKind::Untracked => ("U", palette.added),
    };
    let view_owner = owner.clone();
    let view_path = path.clone();
    let owner = owner.clone();
    let click_path = path.clone();
    let mono = cx.theme().mono_font_family.clone();
    let muted = cx.theme().muted_foreground;
    ListItem::new(SharedString::from(format!("review-file:{path}")))
        .selected(selected)
        .secondary_selected(focused)
        .h(px(48.))
        .px_3p5()
        .w_full()
        .min_w_0()
        .accessibility_label(format!(
            "{path}, {}, +{} \u{2212}{}",
            kind_name(change.kind),
            change.additions,
            change.deletions
        ))
        .child(
            h_flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap_2()
                .when(viewed, |this| this.opacity(0.55))
                .child(
                    Button::new(SharedString::from(format!("review-viewed:{path}")))
                        .ghost()
                        .xsmall()
                        .flex_none()
                        .icon(if viewed {
                            IconName::CircleCheck
                        } else {
                            IconName::FileText
                        })
                        .accessibility_label(if viewed {
                            "Mark as not viewed"
                        } else {
                            "Mark as viewed"
                        })
                        .tooltip(if viewed {
                            "Viewed. Click to mark as not viewed"
                        } else {
                            "Mark as viewed (V)"
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = view_owner
                                .update(cx, |this, cx| this.toggle_viewed(&view_path, cx));
                        }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(name.to_string()))
                        .when(!directory.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(muted)
                                    .child(directory.to_string()),
                            )
                        }),
                )
                .child(
                    div()
                        .w(px(14.))
                        .flex_none()
                        .text_xs()
                        .font_family(mono.clone())
                        .text_color(letter_color)
                        .child(letter),
                )
                .child(if change.binary {
                    div()
                        .w(px(60.))
                        .flex_none()
                        .text_right()
                        .text_xs()
                        .text_color(muted)
                        .child("binary")
                        .into_any_element()
                } else {
                    h_flex()
                        .w(px(60.))
                        .flex_none()
                        .justify_end()
                        .gap_1()
                        .text_xs()
                        .font_family(mono)
                        .child(
                            div()
                                .text_color(if change.additions > 0 {
                                    palette.added
                                } else {
                                    muted
                                })
                                .child(format!("+{}", change.additions)),
                        )
                        .child(
                            div()
                                .text_color(if change.deletions > 0 {
                                    palette.removed
                                } else {
                                    muted
                                })
                                .child(format!("\u{2212}{}", change.deletions)),
                        )
                        .into_any_element()
                }),
        )
        .on_click(move |_, window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.files_focus.focus(window, cx);
                this.select_path(&click_path, cx);
            });
        })
        .into_any_element()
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

/// Viewed marks of every worktree reviewed in this run of Tempa, so closing
/// and reopening the review keeps them.
static VIEWED: std::sync::Mutex<Option<HashMap<PathBuf, HashMap<String, ViewedMark>>>> =
    std::sync::Mutex::new(None);

/// Whether `change` is marked viewed and unchanged since.
fn is_viewed(marks: &HashMap<String, ViewedMark>, change: &FileChange) -> bool {
    marks.get(&change.path) == Some(&ViewedMark::of(change))
}

/// The first seven characters of a commit id.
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

/// The newest turn's checkpoint, whatever thread took it.
fn last_turn(checkpoints: &[tempa_git::Checkpoint]) -> Option<String> {
    checkpoints
        .iter()
        .rev()
        .find(|checkpoint| checkpoint.label.starts_with("run-"))
        .map(|checkpoint| checkpoint.id.clone())
}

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
fn checkpoint_label(checkpoint: &tempa_git::Checkpoint, now_ms: u64) -> String {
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
    if label.is_empty() {
        base
    } else {
        format!("{base}  {label}")
    }
}

/// Whether `path` looks like a test or spec file: a `test`/`tests`/`spec`/`specs`/`__tests__`
/// directory, a `_test.`, `.test.`, `_spec.` or `.spec.` file name, a `test_` prefix, or a
/// `Test`/`Tests` class-file suffix. Matches whole segments, so `latest.rs` stays visible.
fn is_test_path(path: &str) -> bool {
    let mut segments = path.split('/');
    let name = segments.next_back().unwrap_or("");
    if segments.any(|dir| {
        matches!(
            dir.to_lowercase().as_str(),
            "test" | "tests" | "spec" | "specs" | "__tests__"
        )
    }) {
        return true;
    }
    let lower = name.to_lowercase();
    let stem = name.split('.').next().unwrap_or(name);
    ["_test.", ".test.", "_spec.", ".spec."]
        .iter()
        .any(|marker| lower.contains(marker))
        || lower.starts_with("test_")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
}

/// Formats review notes as the Markdown message sent to the agent.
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

/// Header text for the scope selector.
fn scope_label(scope: &DiffScope) -> String {
    match scope {
        DiffScope::WorkingTree => "Working tree".to_string(),
        DiffScope::Checkpoint(id) => format!("Since checkpoint {}", short_id(id)),
        DiffScope::Branch(base) => format!("Whole branch (since {base})"),
        DiffScope::Commit { subject, .. } => subject.clone(),
    }
}

/// The "Commits" submenu: one commit at a time, newest first.
fn commit_menu(
    menu: PopupMenu,
    commits: &[tempa_git::CommitInfo],
    truncated: bool,
    owner: &WeakEntity<ReviewView>,
) -> PopupMenu {
    let now = tempa_core::now_ms().max(0) as u64;
    let mut menu = menu
        .min_w(px(320.))
        .max_w(px(480.))
        .max_h(px(420.))
        .scrollable(true)
        .accessibility_label("Commits");
    if commits.is_empty() {
        return menu.item(PopupMenuItem::new("No commits on this branch.").disabled(true));
    }
    for commit in commits {
        let owner = owner.clone();
        let scope = DiffScope::Commit {
            id: commit.id.clone(),
            subject: commit.subject.clone(),
        };
        menu = menu.item(
            PopupMenuItem::new(format!(
                "{}  {}  {}",
                commit.subject,
                relative_age(now, commit.committed_at_ms),
                short_id(&commit.id)
            ))
            .on_click(move |_, _, cx| {
                let scope = scope.clone();
                let _ = owner.update(cx, |this, cx| this.set_scope(scope, cx));
            }),
        );
    }
    if truncated {
        menu = menu.item(
            PopupMenuItem::new(format!("Showing latest {} commits", commits.len())).disabled(true),
        );
    }
    menu
}

/// Cuts a multi-file patch into one text per `diff --git` section. Hunk lines start with a
/// space, `+`, `-` or `\`, so a line starting with `diff --git ` is always a file header.
fn split_patch_sections(patch: &str) -> Vec<String> {
    let mut sections: Vec<String> = Vec::new();
    for line in patch.split_inclusive('\n') {
        match sections.last_mut() {
            Some(last) if !line.starts_with("diff --git ") => last.push_str(line),
            _ if line.starts_with("diff --git ") => sections.push(line.to_string()),
            _ => {}
        }
    }
    sections
}

/// The file list of a patch.
fn changes_from_patch(patch: &str) -> Vec<FileChange> {
    let mut changes = Vec::new();
    for section in split_patch_sections(patch) {
        let Some(file) = tempa_git::parse_patch(&section).into_iter().next() else {
            continue;
        };
        let (mut additions, mut deletions) = (0, 0);
        for line in file.hunks.iter().flat_map(|hunk| &hunk.lines) {
            match line.kind {
                DiffLineKind::Add => additions += 1,
                DiffLineKind::Remove => deletions += 1,
                _ => {}
            }
        }
        let binary = file.hunks.is_empty()
            && (section.contains("\nBinary files ") || section.contains("\nGIT binary patch"));
        let kind = if section.contains("\nnew file mode") {
            ChangeKind::Added
        } else if section.contains("\ndeleted file mode") {
            ChangeKind::Deleted
        } else if file.old_path.is_some() {
            ChangeKind::Renamed
        } else {
            ChangeKind::Modified
        };
        changes.push(FileChange {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            kind,
            additions,
            deletions,
            binary,
        });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes
}

/// Reads the files and diffs of `scope`. Runs on the background executor.
fn read_scope(
    worktree: &Path,
    scope: &DiffScope,
    ignore_whitespace: bool,
) -> Result<ScopeChanges, String> {
    let range = match scope {
        DiffScope::WorkingTree => DiffRange::Uncommitted,
        DiffScope::Checkpoint(id) => DiffRange::Checkpoint(id),
        DiffScope::Branch(base) => DiffRange::BranchBase(base),
        DiffScope::Commit { id, .. } => DiffRange::Commit(id),
    };
    let diff =
        |ignore| tempa_git::diff_range(worktree, range, ignore).map_err(|error| error.to_string());
    // The working tree's list comes from git's status, which tells new from untracked.
    let status = match scope {
        DiffScope::WorkingTree => {
            Some(tempa_git::status(worktree).map_err(|error| error.to_string())?)
        }
        _ => None,
    };
    let full = diff(false)?;
    let changes = status.unwrap_or_else(|| changes_from_patch(&full));
    let patch = if ignore_whitespace {
        diff(true)?
    } else {
        full.clone()
    };
    let parsed = file_diff_from_patch(&patch).map(|mut parsed| {
        // Reverting numbers the hunks of the full patch, whatever is on screen.
        if ignore_whitespace {
            parsed.hunks = hunk_summaries(&full);
        }
        parsed
    });
    Ok(ScopeChanges {
        changes,
        patch,
        diff: parsed,
    })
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
    tempa_git::parse_patch(patch)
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
                    header: hunk.header.into(),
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
    let patch = tempa_git::diff_file(worktree, path).map_err(|error| error.to_string())?;
    let hunk_count = tempa_git::parse_patch(&patch)
        .first()
        .map_or(0, |file| file.hunks.len());
    for index in (0..hunk_count).rev() {
        tempa_git::revert_hunk(worktree, path, index).map_err(|error| error.to_string())?;
    }
    if hunk_count > 0 {
        return Ok(());
    }
    if new_file {
        // An empty or binary new file has no hunk to reverse: remove it directly.
        let root = tempa_git::Repo::discover(worktree)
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
            assert_eq!(view.commits.len(), 1);
            view.commits[0].clone()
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
            assert_eq!(scope_label(&view.scope), "add files");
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
    fn a_line_comment_waits_until_it_is_sent(cx: &mut gpui_kit::TestAppContext) {
        let repo = feature_repo();
        let (window, view) = open_review(repo.path(), cx);
        view.update(cx, |review, cx| {
            review.set_scope(DiffScope::Branch("main".to_string()), cx);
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
    fn detects_test_paths() {
        for path in [
            "tests/a.rs",
            "crates/x/tests/it.rs",
            "src/foo_test.go",
            "src/foo.test.ts",
            "src/foo.spec.ts",
            "spec/models/user_spec.rb",
            "test_utils.py",
            "app/FooTest.java",
            "src/__tests__/a.js",
        ] {
            assert!(is_test_path(path), "{path}");
        }
        for path in [
            "src/latest.rs",
            "src/inspector.rs",
            "crates/tempa-desktop/src/review_view.rs",
            "README.md",
            "src/contest/mod.rs",
        ] {
            assert!(!is_test_path(path), "{path}");
        }
    }

    const SINCE_PATCH: &str = "diff --git a/a.txt b/a.txt
index 111..222 100644
--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,2 @@
 keep
-old
+new
diff --git a/b.txt b/b.txt
new file mode 100644
index 0000000..333
--- /dev/null
+++ b/b.txt
@@ -0,0 +1,2 @@
+hello
+world
diff --git a/c.txt b/c.txt
deleted file mode 100644
index 444..0000000
--- a/c.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";

    #[test]
    fn splits_a_checkpoint_patch_per_file() {
        let sections = split_patch_sections(SINCE_PATCH);
        assert_eq!(sections.len(), 3);
        assert!(sections[1].starts_with("diff --git a/b.txt"));
        assert_eq!(sections.concat(), SINCE_PATCH);
        assert!(split_patch_sections("").is_empty());
    }

    #[test]
    fn lists_changes_since_a_checkpoint() {
        let changes = changes_from_patch(SINCE_PATCH);
        let summary: Vec<_> = changes
            .iter()
            .map(|c| (c.path.as_str(), c.kind, c.additions, c.deletions))
            .collect();
        assert_eq!(
            summary,
            [
                ("a.txt", ChangeKind::Modified, 1, 1),
                ("b.txt", ChangeKind::Added, 2, 0),
                ("c.txt", ChangeKind::Deleted, 0, 1),
            ]
        );
        let parsed = file_diff_from_patch(SINCE_PATCH).unwrap();
        assert_eq!(parsed.files.len(), 3);
        assert_eq!(parsed.hunks["b.txt"].len(), 1);
        assert!(file_diff_from_patch("").is_ok_and(|diff| diff.files.is_empty()));
    }

    #[test]
    fn labels_the_diff_scope() {
        assert_eq!(scope_label(&DiffScope::WorkingTree), "Working tree");
        assert_eq!(
            scope_label(&DiffScope::Checkpoint("0123456789abcdef".into())),
            "Since checkpoint 0123456"
        );
        assert_eq!(
            scope_label(&DiffScope::Branch("origin/main".into())),
            "Whole branch (since origin/main)"
        );
    }

    #[test]
    fn formats_checkpoint_rows() {
        assert_eq!(relative_age(100_000, 99_000), "just now");
        assert_eq!(relative_age(1_000_000, 1_000_000 - 5 * 60_000), "5m ago");
        assert_eq!(relative_age(10_000_000, 0), "2h ago");
        assert_eq!(relative_age(0, 5_000), "just now", "future clamps");
        let cp = tempa_git::Checkpoint {
            id: "0123456789abcdef".into(),
            reference: "refs/tempa/checkpoints/1".into(),
            label: " before refactor ".into(),
            created_at_ms: 0,
        };
        assert_eq!(
            checkpoint_label(&cp, 3_600_000),
            "0123456  1h ago  before refactor"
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
            review.set_scope(DiffScope::Branch("main".into()), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |review, cx| {
            assert_eq!(review.scope, DiffScope::WorkingTree);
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

    #[test]
    fn last_turn_is_the_newest_turn() {
        let checkpoint = |id: &str, label: &str| tempa_git::Checkpoint {
            id: id.into(),
            reference: String::new(),
            label: label.into(),
            created_at_ms: 0,
        };
        let checkpoints = [
            checkpoint("old", "run-1 t"),
            checkpoint("new", "run-2 t"),
            checkpoint("manual", "before refactor"),
        ];
        assert_eq!(last_turn(&checkpoints).as_deref(), Some("new"));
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
