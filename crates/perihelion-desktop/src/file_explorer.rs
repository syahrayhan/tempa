//! A collapsible file tree with a filter box and an editable working copy or bounded preview of the
//! selected file. The owner decides what to do with `MentionFile` and `Close`.

use crate::motion::Button;
use crate::review_comment::{CommentBox, PendingComments};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::{ButtonVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState, Position, RopeExt as _},
    menu::PopupMenu,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Point, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::FileViewSettings;
use perihelion_git::{ChangeKind, FileChange};

use crate::theme::{self, Palette};
use crate::working_copy::{Document, EditEvent, FileKey, WorkingCopy, unsaved_below};

mod comments;
mod surface;
mod tree;

pub(crate) use tree::{REVEAL_LABEL, file_icon};

use tree::{Listings, SEARCH_CAP, join_rel, search};
/// The preview stops at this many bytes...
const PREVIEW_BYTES: u64 = 64 * 1024;
/// ...or this many lines, whichever comes first.
const PREVIEW_LINES: usize = 400;
/// Events a [`FileExplorerView`] emits for its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileExplorerEvent {
    /// Insert `@path` (relative to the root) into the composer.
    MentionFile(String),
    /// Put `@path` of this file on the clipboard.
    CopyMention(String),
    /// The user picked this file; `kept` asks for a tab of its own.
    Open { rel: String, kept: bool },
    /// A file asked for at a line was read. The owner shows it, if it still waits for it.
    Arrived(String),
    /// The text of this file was edited or saved.
    Edited(String),
    /// A file or folder of this root got another name.
    Renamed {
        root: PathBuf,
        from: String,
        to: String,
    },
    /// Open this file in the preview browser.
    OpenInBrowser(PathBuf),
    /// The user changed how files are shown.
    PrefsChanged(FileViewSettings),
    /// A working copy in this root was saved.
    FileSaved(PathBuf),
    #[allow(dead_code)]
    Close,
}

/// What the inline input row creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreateKind {
    File,
    Folder,
}

/// What pressing Enter in the inline input row does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum InputMode {
    Create(CreateKind),
    /// Move the entry at this relative path to the typed path.
    Rename(String),
}

/// What the preview pane shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Preview {
    Loading,
    Text { lines: Vec<String>, truncated: bool },
    Binary,
    Failed(String),
}

pub struct FileExplorerView {
    root: PathBuf,
    changes: HashMap<String, ChangeKind>,
    expanded: HashSet<String>,
    /// The open folders of the roots that were on screen before.
    remembered: HashMap<PathBuf, HashSet<String>>,
    /// Listing per directory (`""` is the root), filled on first expand.
    listings: Listings,
    /// The tree laid out as rows, until something in it changes.
    flat: Option<tree::FlatRows>,
    tree_scroll: UniformListScrollHandle,
    /// The tree is one tab stop; the arrows move `cursor` in it.
    tree_focus: FocusHandle,
    /// The row the keyboard is on.
    cursor: Option<String>,
    /// The marked row's menu, when a key opened it.
    key_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    /// The row to scroll to once its folder is listed.
    reveal: Option<String>,
    filter: Entity<InputState>,
    query: String,
    /// Filter matches, recomputed in the background when the query or root changes.
    matches: Vec<tree::Entry>,
    /// A filter walk is running.
    searching: bool,
    selected: Option<String>,
    preview: Option<Preview>,
    focus: FocusHandle,
    /// The new text of an open editor's file, for the next frame to put there.
    fresh: Option<(FileKey, Document, String)>,
    chrome: surface::Chrome,
    // Keep drafts and in-flight saves across file/thread switches. Clean inactive editors
    // are released; reopening then reads fresh bytes from disk.
    editors: HashMap<FileKey, (Entity<WorkingCopy>, Subscription)>,
    edit_error: Option<String>,
    opening_editor: bool,
    /// The editor to close once its save has worked.
    closing: Option<FileKey>,
    /// The preview shows instead of the selected file's editor, which keeps its edits.
    preview_over_edits: bool,
    /// The unsent comments, shared with the composer.
    comments: PendingComments,
    comments_observer: Subscription,
    /// The box a comment is typed in, shared with the owner.
    comment_box: Entity<CommentBox>,
    comment_input: Entity<InputState>,
    box_observer: Subscription,
    _open_editor: Task<()>,
    /// Inline input row (new file, new folder, rename): visibility, mode, input, and the last
    /// validation or IO error.
    show_new_file: bool,
    input_mode: InputMode,
    new_file_input: Entity<InputState>,
    new_file_error: Option<String>,
    /// Bumped by every filter walk; older answers are dropped.
    search_revision: u64,
    /// Bumped by every preview read; older answers are dropped.
    preview_revision: u64,
    _search_task: Task<()>,
    _preview_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FileExplorerEvent> for FileExplorerView {}

impl FileExplorerView {
    pub fn new(
        root: PathBuf,
        changes: Vec<FileChange>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search files"));
        let new_file_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("path/to/new_file.rs"));
        let comments: PendingComments = cx.new(|_| Vec::new());
        let comment_box = CommentBox::new(comments.clone(), window, cx);
        let comment_input = comment_box.read(cx).input.clone();
        let box_observer = cx.observe(&comment_box, |_, _, cx| cx.notify());
        let comments_observer = cx.observe(&comments, |_, _, cx| cx.notify());
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, |this, state, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.query = state.read(cx).value().to_string();
                    this.rows_changed();
                    this.refresh_matches(cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &new_file_input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit_input(window, cx),
                    InputEvent::Change => {
                        this.new_file_error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
        ];
        let mut this = Self {
            root,
            changes: HashMap::new(),
            expanded: HashSet::new(),
            remembered: HashMap::new(),
            listings: HashMap::new(),
            flat: None,
            tree_scroll: UniformListScrollHandle::new(),
            tree_focus: cx.focus_handle().tab_stop(true),
            cursor: None,
            key_menu: None,
            reveal: None,
            filter,
            query: String::new(),
            matches: Vec::new(),
            searching: false,
            selected: None,
            preview: None,
            focus: cx.focus_handle(),
            fresh: None,
            chrome: surface::Chrome::default(),
            editors: HashMap::new(),
            edit_error: None,
            opening_editor: false,
            closing: None,
            preview_over_edits: false,
            comments,
            comments_observer,
            comment_box,
            comment_input,
            box_observer,
            _open_editor: Task::ready(()),
            show_new_file: false,
            input_mode: InputMode::Create(CreateKind::File),
            new_file_input,
            new_file_error: None,
            search_revision: 0,
            preview_revision: 0,
            _search_task: Task::ready(()),
            _preview_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.changes = change_map(&changes);
        this.load_dirs(vec![String::new()], cx);
        this
    }

    /// Switch checkouts. Cancel the old form and reads; retain only worktree-keyed drafts.
    pub fn set_root(&mut self, root: PathBuf, changes: Vec<FileChange>, cx: &mut Context<Self>) {
        self.leave_editor(cx);
        self.show_new_file = false;
        self.input_mode = InputMode::Create(CreateKind::File);
        self.new_file_error = None;
        if self.root != root {
            let open = std::mem::take(&mut self.expanded);
            self.remembered
                .insert(std::mem::replace(&mut self.root, root), open);
            self.expanded = self.remembered.remove(&self.root).unwrap_or_default();
            self.listings.clear();
        }
        self.changes = change_map(&changes);
        self.reveal = None;
        self.cursor = None;
        self.key_menu = None;
        self.matches.clear();
        self.rows_changed();
        self.selected = None;
        self.preview = None;
        self.preview_revision += 1;
        self._preview_task = Task::ready(());
        self.reload(cx);
        cx.notify();
    }

    pub fn set_changes(&mut self, changes: Vec<FileChange>, cx: &mut Context<Self>) {
        self.changes = change_map(&changes);
        cx.notify();
    }

    /// Re-read the open directories and the selected file from disk.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        if let Some((_, view)) = &self.chrome.rendered {
            view.update(cx, |view, cx| view.reload_if_changed(cx));
        }
        // Keep the current preview on screen while the file is read again.
        if let Some(rel) = self.selected.clone() {
            if self.whole_lines(&rel).is_some() {
                self.load_whole(rel.clone(), cx);
            }
            self.renew_editor(self.key(&rel), cx);
            self.load_preview(rel, cx);
        }
        cx.notify();
    }

    /// Gives an editor without edits the text its file has on disk by now. A file that is
    /// no text any more loses its editor, so the preview says what it is.
    fn renew_editor(&self, key: FileKey, cx: &mut Context<Self>) {
        if !self.editors.contains_key(&key) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let request = key.clone();
            let read = cx.background_spawn(async move { request.read() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.unwritten_editor(&key, cx).is_some() {
                    return;
                }
                if let Ok((file, text)) = read {
                    this.fresh = Some((key, file, text));
                    cx.notify();
                } else if this.editors.remove(&key).is_some() {
                    if this.root == key.root && this.selected.as_ref() == Some(&key.path) {
                        this.load_preview(key.path.clone(), cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_tree(cx);
        self.refresh_matches(cx);
    }

    /// Runs the filter walk on the background executor. A newer request or a cleared
    /// query makes any older answer stale.
    fn refresh_matches(&mut self, cx: &mut Context<Self>) {
        self.search_revision += 1;
        let revision = self.search_revision;
        let query = self.query.trim().to_string();
        if query.is_empty() {
            self.matches.clear();
            self.rows_changed();
            self.searching = false;
            self._search_task = Task::ready(());
            return;
        }
        self.searching = true;
        let root = self.root.clone();
        self._search_task = cx.spawn(async move |this, cx| {
            let matches = cx
                .background_spawn(async move { search(&root, &query, SEARCH_CAP) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_revision == revision {
                    this.matches = matches;
                    this.rows_changed();
                    this.searching = false;
                    cx.notify();
                }
            });
        });
    }

    /// Reads `rel` on the background executor; a newer read drops this answer.
    fn load_preview(&mut self, rel: String, cx: &mut Context<Self>) {
        self.preview_revision += 1;
        let revision = self.preview_revision;
        let path = self.root.join(&rel);
        self._preview_task = cx.spawn(async move |this, cx| {
            let preview = cx
                .background_spawn(async move { read_preview(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.preview_revision == revision && this.selected.as_deref() == Some(&rel) {
                    this.chrome.auto_edit = matches!(preview, Preview::Text { .. });
                    this.preview = Some(preview);
                    cx.notify();
                }
            });
        });
    }

    /// Shows the text that cannot go into `rel`, with the bar that says so, also where the
    /// file is on show without it.
    pub(crate) fn show_edits(&mut self, rel: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show(rel, window, cx);
        self.preview_over_edits = false;
        self.take_focus(window, cx);
    }

    /// Picks `rel`, with the folders above it open.
    pub(crate) fn show(&mut self, rel: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_ancestors(rel, cx);
        self.reveal = Some(rel.to_string());
        self.select_file(rel, window, cx);
        cx.notify();
    }

    /// A click on a file of the tree; `kept` asks for a tab of its own.
    fn pick_file(&mut self, rel: &str, kept: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.select_file(rel, window, cx);
        cx.emit(FileExplorerEvent::Open {
            rel: rel.to_string(),
            kept,
        });
        // After the owner has shown the tab: that may move the focus itself.
        cx.defer_in(window, |this, window, cx| this.take_focus(window, cx));
        cx.notify();
    }

    /// Enter or Space on a file of the tree: it opens and the keyboard stays in the tree.
    fn open_from_tree(&mut self, rel: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.select_file(rel, window, cx);
        cx.emit(FileExplorerEvent::Open {
            rel: rel.to_string(),
            kept: false,
        });
        // Without the side tree the file takes the whole panel, and the keyboard with it.
        let stays = self.chrome.prefs.explorer_open && !outside(rel);
        // Showing the tab may move the focus, in a panel that covers the chat.
        cx.defer_in(window, move |this, window, cx| match stays {
            true => this.tree_focus.focus(window, cx),
            false => this.take_focus(window, cx),
        });
    }

    /// The user asked for the file on show by hand: its text takes the keyboard. Nothing
    /// else does this, or words meant for another field would be saved into the file.
    pub(crate) fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            return;
        };
        if let Some(editor) = self.visible_editor(&rel) {
            let input = editor.read(cx).input.clone();
            input.update(cx, |state, cx| state.focus(window, cx));
        } else {
            // Held here until the file is read. Gone elsewhere by then, it stays there.
            self.focus.focus(window, cx);
            self.chrome.want_focus = true;
        }
    }

    /// Shows the tree alone.
    pub(crate) fn close_file(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_none() {
            return;
        }
        self.leave_editor(cx);
        self.selected = None;
        self.preview = None;
        self.preview_revision += 1;
        self._preview_task = Task::ready(());
        cx.notify();
    }

    /// The tab of `path` was closed: a read still on its way must not bring it back.
    pub(crate) fn forget(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self
            .selected
            .as_deref()
            .is_some_and(|rel| Path::new(rel) == path)
        {
            self.close_file(cx);
        }
    }

    /// The line the cursor is on in the editor of `rel`, from 0.
    #[cfg(test)]
    pub(crate) fn cursor_line(&self, rel: &str, cx: &App) -> Option<u32> {
        let (editor, _) = self.editors.get(&self.key(rel))?;
        Some(editor.read(cx).input.read(cx).cursor_position().line)
    }

    /// A click on a line number, as the tests of the owner need it.
    #[cfg(test)]
    pub(crate) fn click_line_for_test(
        &mut self,
        rel: &str,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.click_line(rel, line as usize, false, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn comment_text(&self, cx: &App) -> String {
        self.comment_input.read(cx).value().to_string()
    }

    /// The text in the editor of `rel`.
    #[cfg(test)]
    pub(crate) fn editor_text(&self, rel: &str, cx: &App) -> Option<String> {
        let (editor, _) = self.editors.get(&self.key(rel))?;
        Some(editor.read(cx).input.read(cx).text().to_string())
    }

    /// Writes what is typed and not yet on disk.
    pub(crate) fn save_edits(&mut self, cx: &mut Context<Self>) {
        for (editor, _) in self.editors.values() {
            editor.update(cx, |editor, cx| editor.save(cx));
        }
    }

    /// Whether anything typed in any of its editors is not on disk yet.
    pub(crate) fn has_unwritten(&self, cx: &App) -> bool {
        self.editors.values().any(|(editor, _)| {
            let copy = editor.read(cx);
            copy.dirty || copy.saving
        })
    }

    /// A file whose typed text cannot go into it until the user says what to do.
    pub(crate) fn blocked_file(&self, cx: &App) -> Option<String> {
        self.editors.iter().find_map(|(key, (editor, _))| {
            let copy = editor.read(cx);
            let blocked = copy.dirty && !copy.saving && (copy.conflict || copy.error.is_some());
            blocked.then(|| key.path.clone())
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the text typed into `rel` is not on disk yet.
    pub(crate) fn is_unsaved(&self, rel: &str, cx: &App) -> bool {
        self.unwritten_editor(&self.key(rel), cx).is_some()
    }

    fn select_file(&mut self, rel: &str, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(rel) {
            return;
        }
        self.leave_editor(cx);
        self.chrome.whole = None;
        self.selected = Some(rel.to_string());
        self.chrome.want_focus = false;
        // The file's own crumb, after the root's.
        self.chrome
            .crumbs
            .scroll_to_item(2 * rel.split('/').count());
        self.preview = Some(Preview::Loading);
        self.load_preview(rel.to_string(), cx);
    }

    fn key(&self, path: &str) -> FileKey {
        FileKey {
            root: self.root.clone(),
            path: path.into(),
        }
    }

    fn leave_editor(&mut self, cx: &mut Context<Self>) {
        self._open_editor = Task::ready(());
        self.opening_editor = false;
        self.closing = None;
        self.preview_over_edits = false;
        self.edit_error = None;
        self.editors.retain(|_, (editor, _)| {
            let copy = editor.read(cx);
            copy.dirty || copy.saving
        });
    }

    fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hidden = std::mem::take(&mut self.preview_over_edits);
        let Some(rel) = self.selected.as_deref() else {
            return;
        };
        if hidden {
            // An editor that got saved meanwhile may be behind the file: read it again.
            if !self.protected_edit(rel, cx) {
                self.editors.remove(&self.key(rel));
            }
            cx.notify();
        }
        if !self.opening_editor {
            self.open_working_copy(self.key(rel), None, window, cx);
        }
    }

    /// A problem is output, not a trusted filesystem path. Unlike selecting a file
    /// from the tree, do not load a preview: go through the working copy's guarded
    /// read before making this the selection. A bad target leaves the draft alone.
    pub(crate) fn open_problem(
        &mut self,
        problem: &perihelion_engine::CheckProblem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_at(&problem.path, problem.line, problem.column, window, cx);
    }

    /// The editor of `rel` at a line and column, both counted from 1.
    pub(crate) fn open_at(
        &mut self,
        rel: &str,
        line: u32,
        column: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_working_copy(self.key(rel), Some((line, column)), window, cx);
    }

    fn activate_problem(
        &mut self,
        key: &FileKey,
        editor: &Entity<WorkingCopy>,
        (line, column): (u32, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._preview_task = Task::ready(());
        self.preview_revision += 1;
        self.preview_over_edits = false;
        self.selected = Some(key.path.clone());
        cx.emit(FileExplorerEvent::Arrived(key.path.clone()));
        // Only the editor is rendered until the user explicitly returns to preview.
        self.preview = Some(Preview::Loading);
        self.editors
            .retain(|k, (e, _)| k == key || e.read(cx).dirty || e.read(cx).saving);
        editor.read(cx).input.clone().update(cx, |input, cx| {
            let text = input.text();
            let row = (line.saturating_sub(1) as usize).min(text.lines_len().saturating_sub(1));
            let slice = text.slice_line(row);
            // Dart columns count UTF-16 code units. GPUI positions count characters.
            let units = (column.saturating_sub(1) as usize).min(slice.len_utf16());
            let chars = slice.byte_to_char_idx(slice.utf16_to_byte_idx(units));
            let position = Position::new(row as u32, chars as u32);
            input.unfold_at(position, cx);
            input.set_cursor_position(position, window, cx);
        });
    }

    /// The open editor of a file whose text is not on disk yet.
    fn unwritten_editor(&self, key: &FileKey, cx: &App) -> Option<Entity<WorkingCopy>> {
        let (editor, _) = self.editors.get(key)?;
        let copy = editor.read(cx);
        (copy.dirty || copy.saving).then(|| editor.clone())
    }

    fn text_focused(&self, key: &FileKey, window: &Window, cx: &App) -> bool {
        self.editors.get(key).is_some_and(|(editor, _)| {
            let input = editor.read(cx).input.clone();
            input.focus_handle(cx).is_focused(window)
        })
    }

    fn open_working_copy(
        &mut self,
        key: FileKey,
        location: Option<(u32, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A file outside the folder is read only; it keeps its lines view.
        if outside(&key.path) {
            return;
        }
        if let Some(location) = location {
            // An editor without edits is read again: the file may have changed since.
            if let Some(editor) = self.unwritten_editor(&key, cx) {
                self._open_editor = Task::ready(());
                self.opening_editor = false;
                self.edit_error = None;
                self.activate_problem(&key, &editor, location, window, cx);
                return cx.notify();
            }
        } else if self.editors.contains_key(&key) {
            return;
        }
        self.opening_editor = true;
        self.edit_error = None;
        // A line is asked for by hand: held here, unless the file's text has the keyboard.
        if location.is_some() && !self.text_focused(&key, window, cx) {
            self.focus.focus(window, cx);
            self.chrome.want_focus = true;
        }
        self._open_editor = cx.spawn_in(window, async move |this, cx| {
            let request = key.clone();
            let result = cx.background_spawn(async move { request.read() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.root != key.root
                    || (location.is_none() && this.selected.as_ref() != Some(&key.path))
                {
                    return;
                }
                this.opening_editor = false;
                match result {
                    Ok((file, text)) => {
                        // A new editor and the jump to a line both take the keyboard:
                        // give it back unless the user is still waiting for this file.
                        let before = window.focused(cx);
                        let asked = std::mem::take(&mut this.chrome.want_focus)
                            && this.focus.is_focused(window)
                            || this.text_focused(&key, window, cx);
                        // Typed while the file was read: that text wins. An editor that
                        // has the file as it is keeps its undo history.
                        let open = this.unwritten_editor(&key, cx).or_else(|| {
                            let (editor, _) = this.editors.get(&key)?;
                            editor.read(cx).is(&text).then(|| editor.clone())
                        });
                        if let Some(editor) = open {
                            if let Some(location) = location {
                                this.activate_problem(&key, &editor, location, window, cx);
                            }
                        } else {
                            let editor = cx.new(|cx| WorkingCopy::new(file, text, window, cx));
                            if let Some(wrap) = this.chrome.wrap {
                                let input = editor.read(cx).input.clone();
                                input.update(cx, |input, cx| input.set_soft_wrap(wrap, window, cx));
                            }
                            let closing = key.clone();
                            let sub = cx.subscribe(&editor, move |this, editor, event, cx| {
                                if matches!(event, EditEvent::Saved) {
                                    cx.emit(FileExplorerEvent::FileSaved(closing.root.clone()));
                                }
                                // Text read again is no reason to keep a passing tab.
                                if !matches!(event, EditEvent::Renewed) {
                                    cx.emit(FileExplorerEvent::Edited(closing.path.clone()));
                                }
                                this.finish_closing(&closing, &editor, cx);
                                cx.notify();
                            });
                            if let Some(location) = location {
                                this.activate_problem(&key, &editor, location, window, cx);
                            }
                            this.editors.insert(key, (editor, sub));
                        }
                        if !asked {
                            match before {
                                Some(before) => before.focus(window, cx),
                                // Escape closes a dialog only from inside it.
                                None if this.chrome.dialog => this.focus.focus(window, cx),
                                None => window.blur(cx),
                            }
                        }
                    }
                    Err(error) => {
                        this.edit_error = Some(match location {
                            Some(_) => format!("Could not open {}: {error}", key.path),
                            None => format!("Read only: {error}"),
                        })
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn back_to_preview(&mut self, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            return;
        };
        let key = self.key(&rel);
        if let Some((editor, _)) = self.editors.get(&key) {
            let editor = editor.clone();
            let copy = editor.read(cx);
            if copy.dirty && (copy.error.is_some() || copy.conflict) {
                // The text cannot go into the file: it stays in its editor.
                self.preview_over_edits = true;
                self.preview = Some(Preview::Loading);
                self.load_preview(rel, cx);
                cx.notify();
                return;
            } else if copy.dirty || copy.saving {
                // Close once the text is on disk; a failed save keeps the editor.
                self.closing = Some(key);
                editor.update(cx, |copy, cx| copy.save(cx));
                return;
            }
        }
        self.close_editor(rel, cx);
    }

    /// Throws away the selected file's edits: only ever on a click that says so.
    fn discard_edits(&mut self, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            return;
        };
        if let Some((editor, _)) = self.editors.get(&self.key(&rel)) {
            editor.clone().update(cx, |copy, _| copy.discard());
        }
        self.close_editor(rel, cx);
    }

    fn finish_closing(
        &mut self,
        key: &FileKey,
        editor: &Entity<WorkingCopy>,
        cx: &mut Context<Self>,
    ) {
        if self.closing.as_ref() != Some(key) {
            return;
        }
        let copy = editor.read(cx);
        if copy.error.is_some() || copy.conflict {
            self.closing = None;
        } else if !copy.dirty && !copy.saving {
            self.closing = None;
            if self.root == key.root && self.selected.as_ref() == Some(&key.path) {
                self.close_editor(key.path.clone(), cx);
            }
        }
    }

    /// Drops the editor of `rel` and reads the file again, now that nothing is left to write.
    fn close_editor(&mut self, rel: String, cx: &mut Context<Self>) {
        self.editors.remove(&self.key(&rel));
        self.chrome.rendered = None;
        self.edit_error = None;
        self.preview = Some(Preview::Loading);
        self.load_preview(rel, cx);
        cx.notify();
    }

    fn protected_edit(&self, rel: &str, cx: &Context<Self>) -> bool {
        self.editors.get(&self.key(rel)).is_some_and(|(editor, _)| {
            let copy = editor.read(cx);
            copy.dirty || copy.saving
        })
    }

    /// A new file or folder next to `rel`, or inside it when it is a folder.
    fn create_beside(
        &mut self,
        kind: CreateKind,
        rel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = if self.root.join(rel).is_dir() {
            rel
        } else {
            rel.rsplit_once('/').map_or("", |(dir, _)| dir)
        };
        let typed = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        self.show_new_file = false;
        self.open_input(InputMode::Create(kind), window, cx);
        self.new_file_input
            .update(cx, |state, cx| state.set_value(typed, window, cx));
    }

    /// Saves a copy of `rel` where the user says.
    fn save_copy(&mut self, rel: &str, cx: &mut Context<Self>) {
        let saved = crate::file_clipboard::save_copy(self.root.join(rel), &self.root, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = saved.await {
                let _ = this.update(cx, |this, cx| {
                    this.new_file_error = Some(error);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy_file(&mut self, rel: &str, cx: &mut Context<Self>) {
        let copied = crate::file_clipboard::copy_file(self.root.join(rel), cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = copied.await {
                let _ = this.update(cx, |this, cx| {
                    this.new_file_error = Some(format!("Can't copy the file: {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn reveal_path(&mut self, rel: &str, cx: &mut Context<Self>) {
        cx.reveal_path(&self.root.join(rel));
    }

    /// Shows the inline input row for `mode`, or hides it when that mode is already open.
    fn open_input(&mut self, mode: InputMode, window: &mut Window, cx: &mut Context<Self>) {
        self.new_file_error = None;
        if self.show_new_file && self.input_mode == mode {
            self.show_new_file = false;
            cx.notify();
            return;
        }
        let (value, placeholder) = match &mode {
            InputMode::Create(CreateKind::File) => (String::new(), "path/to/new_file.rs"),
            InputMode::Create(CreateKind::Folder) => (String::new(), "path/to/new_folder"),
            InputMode::Rename(rel) => (rel.clone(), "new/path.rs"),
        };
        self.input_mode = mode;
        self.show_new_file = true;
        self.new_file_input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
            state.set_value(value, window, cx);
        });
        self.new_file_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    /// Runs the inline input: creates the file or folder, or renames the selected file.
    fn submit_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_new_file {
            return;
        }
        let input = self.new_file_input.read(cx).value().to_string();
        let mut renamed = None;
        let result = match self.input_mode.clone() {
            InputMode::Create(kind) => {
                create_entry(&self.root, kind, &input).map(|rel| (rel, kind == CreateKind::Folder))
            }
            InputMode::Rename(from) if unsaved_below(&self.root.join(&from), cx) => {
                Err("Save or discard your edits before renaming.".into())
            }
            InputMode::Rename(from) => rename_entry(&self.root, &from, &input).map(|rel| {
                let is_dir = self.root.join(&rel).is_dir();
                renamed = Some(from);
                (rel, is_dir)
            }),
        };
        match result {
            Ok((rel, is_dir)) => {
                self.new_file_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.show_new_file = false;
                self.new_file_error = None;
                // Open every parent (and the folder itself) so the new row is visible.
                let mut dir = String::new();
                let parts: Vec<&str> = rel.split('/').collect();
                let parents = if is_dir {
                    &parts[..]
                } else {
                    &parts[..parts.len() - 1]
                };
                for part in parents {
                    dir = join_rel(&dir, part);
                    self.expanded.insert(dir.clone());
                    self.rows_changed();
                }
                match renamed {
                    Some(from) => self.follow_rename(from, rel, window, cx),
                    // Its own tab: the one on show belongs to another file.
                    None if !is_dir => self.pick_file(&rel, true, window, cx),
                    None => {}
                }
                self.reload(cx);
            }
            Err(error) => self.new_file_error = Some(error),
        }
        cx.notify();
    }

    /// Takes the open folders and the file on show to their new name, and has the owner
    /// move the tabs.
    fn follow_rename(
        &mut self,
        from: String,
        to: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let moved = |path: &str| {
            let rest = path.strip_prefix(&from)?;
            (rest.is_empty() || rest.starts_with('/')).then(|| format!("{to}{rest}"))
        };
        let open: Vec<String> = self.expanded.iter().filter_map(|dir| moved(dir)).collect();
        self.expanded.retain(|dir| moved(dir).is_none());
        self.expanded.extend(open);
        self.rows_changed();
        if let Some(path) = self.selected.as_deref().and_then(moved) {
            self.select_file(&path, window, cx);
        }
        cx.emit(FileExplorerEvent::Renamed {
            root: self.root.clone(),
            from,
            to,
        });
    }

    /// Renames as the box under the subheader does.
    #[cfg(test)]
    pub(crate) fn rename_as_typed(
        &mut self,
        from: &str,
        to: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Asking for the box that is open closes it.
        self.show_new_file = false;
        self.open_input(InputMode::Rename(from.into()), window, cx);
        self.new_file_input
            .update(cx, |state, cx| state.set_value(to.to_string(), window, cx));
        self.submit_input(window, cx);
    }

    /// Creates a file as the box under the subheader does.
    #[cfg(test)]
    pub(crate) fn new_file_as_typed(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_input(InputMode::Create(CreateKind::File), window, cx);
        self.new_file_input.update(cx, |state, cx| {
            state.set_value(path.to_string(), window, cx)
        });
        self.submit_input(window, cx);
    }

    /// Asks before deleting a file.
    fn confirm_delete(&mut self, rel: String, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let rel = rel.clone();
            let root = root.clone();
            alert
                .title(format!("Delete {rel}?"))
                .description("The file is removed from disk. This can't be undone.")
                .confirm()
                .ok_text("Delete file")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let rel = rel.clone();
                    let _ = owner.update(cx, |this, cx| {
                        if this.root == root {
                            this.delete_selected(&rel, cx);
                        }
                    });
                    true
                })
        });
    }

    fn delete_selected(&mut self, rel: &str, cx: &mut Context<Self>) {
        if unsaved_below(&self.root.join(rel), cx) {
            self.new_file_error = Some("Save or discard your edits before deleting.".into());
            cx.notify();
            return;
        }
        match delete_entry(&self.root, rel) {
            Ok(()) => {
                self.new_file_error = None;
                if self.selected.as_deref() == Some(rel) {
                    self.leave_editor(cx);
                    self.selected = None;
                    self.preview = None;
                    self.preview_revision += 1;
                    self._preview_task = Task::ready(());
                }
                self.reload(cx);
            }
            Err(error) => self.new_file_error = Some(error),
        }
        cx.notify();
    }
}

impl Render for FileExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        self.prepare(window, cx);
        let content = match self.selected.clone() {
            Some(rel) => self.render_surface(&rel, palette, cx),
            None => v_flex()
                .size_full()
                .min_h_0()
                .children(self.render_detached_box(cx))
                .child(div().flex_1().min_h_0().child(self.render_tree(cx)))
                .into_any_element(),
        };
        div()
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(content)
    }
}

impl FileExplorerView {
    /// The box a new name is typed in, and why the last one was refused.
    fn render_new_entry(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if self.show_new_file {
            let label = match self.input_mode {
                InputMode::Rename(_) => "Rename",
                InputMode::Create(_) => "Create",
            };
            rows.push(
                h_flex()
                    .flex_none()
                    .items_center()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.new_file_input).small()),
                    )
                    .child(
                        Button::new("files-create")
                            .primary()
                            .small()
                            .label(label)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_input(window, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(error) = self.new_file_error.clone() {
            rows.push(
                div()
                    .flex_none()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(error)
                    .into_any_element(),
            );
        }
        rows
    }
}

/// The folder a saved copy is offered in.
fn centered(text: &str, palette: Palette) -> AnyElement {
    div()
        .p_4()
        .text_sm()
        .text_color(palette.text_faint)
        .child(text.to_string())
        .into_any_element()
}

fn badge(kind: ChangeKind, palette: Palette) -> (&'static str, gpui_kit::Hsla) {
    match kind {
        ChangeKind::Added => ("A", palette.added),
        ChangeKind::Modified => ("M", palette.warning),
        ChangeKind::Deleted => ("D", palette.removed),
        ChangeKind::Renamed => ("R", palette.text_secondary),
        ChangeKind::Untracked => ("U", palette.added),
    }
}

fn change_map(changes: &[FileChange]) -> HashMap<String, ChangeKind> {
    changes.iter().map(|c| (c.path.clone(), c.kind)).collect()
}

/// Checks a user-typed relative path and returns it normalised (`/`-separated). Rejects
/// empty input, absolute paths, `..`, `.git` components, a trailing `/` and NUL bytes.
fn validate_new_path(input: &str) -> Result<String, String> {
    let input = input.trim().replace('\\', "/");
    if input.is_empty() {
        return Err("Enter a file path.".to_string());
    }
    if input.contains('\0') {
        return Err("Path contains an invalid character.".to_string());
    }
    if input.ends_with('/') {
        return Err("Path must end with a file name.".to_string());
    }
    let mut parts = Vec::new();
    for component in Path::new(&input).components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                if part.eq_ignore_ascii_case(".git") {
                    return Err("Paths inside .git are not allowed.".to_string());
                }
                parts.push(part.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir => return Err("`..` is not allowed.".to_string()),
            Component::RootDir | Component::Prefix(_) => {
                return Err("Use a path relative to the project root.".to_string());
            }
        }
    }
    if parts.is_empty() {
        return Err("Enter a file path.".to_string());
    }
    Ok(parts.join("/"))
}

/// Creates `dir` and its missing parents, after checking that the deepest existing ancestor
/// resolves (through symlinks) to a place inside `root`. Nothing is created on failure.
///
/// shortcut: check and create are separate steps, so a racing process could swap a link in
/// between; upgrade to `openat`-style creation if the tree can change under us.
fn create_dirs_confined(root: &Path, dir: &Path) -> Result<(), String> {
    let real_root = root.canonicalize().map_err(|e| e.to_string())?;
    let mut existing = dir;
    // `symlink_metadata` also sees a dangling link, which `exists` would skip over.
    while existing.symlink_metadata().is_err() {
        existing = existing
            .parent()
            .ok_or_else(|| "Path leaves the project root.".to_string())?;
    }
    let real = existing
        .canonicalize()
        .map_err(|e| format!("Can't resolve path: {e}"))?;
    if !real.starts_with(&real_root) {
        return Err("Path leaves the project root.".to_string());
    }
    if real.starts_with(real_root.join(".git")) {
        return Err("Cannot touch .git.".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create folder: {e}"))
}

/// Looks up `input` (a user-typed relative path) under `root` without following a final
/// symlink. Returns the normalised path, the absolute path and its metadata. Fails for
/// `.git` paths, a missing entry, or a parent that resolves outside `root`.
fn confined_existing(
    root: &Path,
    input: &str,
) -> Result<(String, PathBuf, std::fs::Metadata), String> {
    let rel = validate_new_path(input)?;
    let target = root.join(&rel);
    let meta = std::fs::symlink_metadata(&target).map_err(|_| "File not found.".to_string())?;
    let real_root = root.canonicalize().map_err(|e| e.to_string())?;
    let parent = target
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| "File not found.".to_string())?;
    if !parent.starts_with(&real_root) {
        return Err("Path leaves the project root.".to_string());
    }
    if parent.starts_with(real_root.join(".git")) {
        return Err("Cannot touch .git.".to_string());
    }
    Ok((rel, target, meta))
}

/// Creates the file or folder typed by the user and returns its normalised relative path.
fn create_entry(root: &Path, kind: CreateKind, input: &str) -> Result<String, String> {
    let input = match kind {
        CreateKind::File => input,
        CreateKind::Folder => input.trim().trim_end_matches(['/', '\\']),
    };
    let rel = validate_new_path(input)?;
    match kind {
        CreateKind::File => create_empty_file(root, &rel)?,
        CreateKind::Folder => create_empty_dir(root, &rel)?,
    }
    Ok(rel)
}

/// Creates an empty file at `rel` (already validated) under `root`, with its parent
/// directories. Fails when the file exists or a symlinked parent leads outside `root`.
fn create_empty_file(root: &Path, rel: &str) -> Result<(), String> {
    let target = root.join(rel);
    if let Some(parent) = target.parent() {
        create_dirs_confined(root, parent)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map(|_| ())
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                "File already exists.".to_string()
            } else {
                format!("Can't create file: {e}")
            }
        })
}

/// Creates the folder `rel` (already validated) under `root`, with its parents. Fails when
/// anything exists there or a symlinked parent leads outside `root`.
fn create_empty_dir(root: &Path, rel: &str) -> Result<(), String> {
    let target = root.join(rel);
    if target.symlink_metadata().is_ok() {
        return Err("Folder already exists.".to_string());
    }
    create_dirs_confined(root, &target)
}

/// Moves the entry at `from` to the typed path `to_input`; returns the new relative path.
/// Never overwrites, and never leaves `root`.
///
/// shortcut: a case-only rename (`A.rs` to `a.rs`) counts as "already exists" on a
/// case-insensitive disk; add a same-file check if that matters.
fn rename_entry(root: &Path, from: &str, to_input: &str) -> Result<String, String> {
    let to = validate_new_path(to_input)?;
    let (from, source, _) = confined_existing(root, from)?;
    if to == from {
        return Err("Name is unchanged.".to_string());
    }
    let dest = root.join(&to);
    if dest.symlink_metadata().is_ok() {
        return Err("A file with that name already exists.".to_string());
    }
    if let Some(parent) = dest.parent() {
        create_dirs_confined(root, parent)?;
    }
    std::fs::rename(&source, &dest).map_err(|e| format!("Can't rename: {e}"))?;
    Ok(to)
}

/// Deletes the file at `rel`. A symlink is removed itself, never its target. Folders and
/// `.git` paths are refused.
fn delete_entry(root: &Path, rel: &str) -> Result<(), String> {
    let (_, target, meta) = confined_existing(root, rel)?;
    if meta.is_dir() {
        return Err("Only files can be deleted here.".to_string());
    }
    std::fs::remove_file(&target).map_err(|e| format!("Can't delete file: {e}"))
}

/// Reads at most [`PREVIEW_BYTES`] and [`PREVIEW_LINES`] of `path`.
/// Whether `rel` names a file that is not in the folder on show.
fn outside(rel: &str) -> bool {
    Path::new(rel).is_absolute()
}

fn read_preview(path: &Path) -> Preview {
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => return Preview::Failed("Not a regular file".to_string()),
        Err(error) => return Preview::Failed(error.to_string()),
        Ok(_) => {}
    }
    let mut buf = Vec::new();
    let read = File::open(path).and_then(|file| {
        let total = file.metadata()?.len();
        file.take(PREVIEW_BYTES).read_to_end(&mut buf)?;
        Ok(total)
    });
    let total = match read {
        Ok(total) => total,
        Err(error) => return Preview::Failed(error.to_string()),
    };
    if buf.contains(&0) {
        return Preview::Binary;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let truncated = total > PREVIEW_BYTES || lines.len() > PREVIEW_LINES;
    lines.truncate(PREVIEW_LINES);
    Preview::Text { lines, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn a_file_line_comment_quotes_the_clicked_lines(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "one\ntwo\nthree\n").unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            view.update(cx, |files, cx| files.select_file("a.rs", w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            view.update(cx, |files, cx| {
                files.click_line("a.rs", 3, false, w, cx);
                files.click_line("a.rs", 2, true, w, cx);
                files
                    .comment_input
                    .update(cx, |input, cx| input.set_value("Merge these", w, cx));
                files.submit_comment(w, cx);
            });
        })
        .unwrap();
        view.read_with(cx, |files, cx| {
            let comments = files.comments.read(cx);
            assert_eq!(comments.len(), 1);
            assert_eq!(comments[0].chip_label(), "a.rs L2 to L3");
            assert_eq!(comments[0].quote, "two\nthree");
            assert!(files.comment_box.read(cx).anchor.is_none());
        });
    }

    // Exercise the actual tree row, GPUI editor, shortcut, fallback and save button.
    // The two roots intentionally have the same path and initial bytes.
    #[gpui_kit::test]
    fn edit_from_files_keeps_worktrees_separate(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for dir in [&a, &b] {
            std::fs::write(dir.path().join("a.md"), "").unwrap();
            std::fs::write(dir.path().join("b.bin"), [0, 11]).unwrap();
        }
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(a.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        macro_rules! step {
            ($w:ident, $app:ident, $code:block) => {{
                cx.update_window(handle.into(), |_, $w, $app| {
                    $w.render_frame($app);
                    $code
                })
                .unwrap();
                cx.run_until_parked();
            }};
        }
        step!(w, app, {
            w.click("file-row-a.md", app);
        });
        step!(w, app, {
            w.input("draft A", app);
        });
        // A pending create in A must not submit in B.
        step!(w, app, {
            w.click("files-new", app);
            w.input("wrong.txt", app);
        });
        step!(w, app, {
            view.update(app, |files, cx| {
                files.set_root(b.path().into(), vec![], cx);
                files.submit_input(w, cx);
            });
        });
        assert!(!b.path().join("wrong.txt").exists());
        step!(w, app, {
            w.click("file-row-a.md", app);
        });
        step!(w, app, {
            w.input("saved B", app);
        });
        step!(w, app, {
            w.click("file-edit-save", app);
        });
        assert_eq!(std::fs::read(b.path().join("a.md")).unwrap(), b"saved B");
        assert_eq!(std::fs::read(a.path().join("a.md")).unwrap(), b"");
        step!(w, app, {
            w.click("file-row-b.bin", app);
        });
        step!(w, app, {
            assert!(w.try_find("file-edit-save").is_none());
            view.update(app, |files, cx| files.set_root(a.path().into(), vec![], cx));
        });
        step!(w, app, {
            w.click("file-row-a.md", app);
        });
        step!(w, app, {
            // Returning to a dirty file restores the existing editor, not a fresh read.
            w.press(
                if cfg!(target_os = "macos") {
                    "cmd-s"
                } else {
                    "ctrl-s"
                },
                app,
            );
        });
        assert_eq!(std::fs::read(a.path().join("a.md")).unwrap(), b"draft A");
        // An outside writer wins; the draft remains visible and can be discarded explicitly.
        std::fs::write(a.path().join("a.md"), "external").unwrap();
        step!(w, app, {
            w.input(" more", app);
        });
        step!(w, app, {
            w.click("file-edit-save", app);
        });
        assert_eq!(std::fs::read(a.path().join("a.md")).unwrap(), b"external");
        step!(w, app, {
            let editor = &view.read(app).editors[&view.read(app).key("a.md")].0;
            assert!(editor.read(app).conflict, "both texts are kept");
            assert!(w.try_find("file-changed-on-disk").is_some());
            w.click("file-conflict-load", app);
        });
        step!(w, app, {
            let editor = view.read(app).editors[&view.read(app).key("a.md")]
                .0
                .clone();
            assert_eq!(editor.read(app).input.read(app).text(), "external");
            assert!(!editor.read(app).conflict && !editor.read(app).dirty);
            w.input("!", app);
        });
        // Typing that stops is saved without a Save click.
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        let saved = std::fs::read_to_string(a.path().join("a.md")).unwrap();
        assert!(saved.contains('!') && saved.contains("external"), "{saved}");
        std::fs::write(a.path().join("a.md"), "external again").unwrap();
        step!(w, app, {
            w.input("mine ", app);
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        step!(w, app, {
            w.click("file-conflict-save", app);
        });
        let saved = std::fs::read_to_string(a.path().join("a.md")).unwrap();
        assert!(saved.contains("mine "), "{saved}");
        // Leaving the editor saves what the timer has not reached.
        step!(w, app, {
            w.input("?", app);
        });
        step!(w, app, {
            w.click("file-rendered", app);
        });
        step!(w, app, {
            assert!(
                w.try_find("file-edit-save").is_none(),
                "one click leaves the editor"
            );
        });
        let saved = std::fs::read_to_string(a.path().join("a.md")).unwrap();
        assert!(saved.contains('?'), "{saved}");
        // An editor without edits follows the file; with the same text it stays open.
        step!(w, app, {
            w.click("file-rendered", app);
        });
        step!(w, app, {});
        step!(w, app, {
            view.update(app, |files, cx| files.refresh(cx));
        });
        step!(w, app, {
            assert_eq!(view.read(app).editors.len(), 1);
            std::fs::write(a.path().join("a.md"), "external again").unwrap();
            view.update(app, |files, cx| files.refresh(cx));
        });
        step!(w, app, {});
        // The frame after the stale editor closed opens the new text.
        step!(w, app, {});
        step!(w, app, {
            let editor = &view.read(app).editors[&view.read(app).key("a.md")].0;
            assert_eq!(editor.read(app).input.read(app).text(), "external again");
            assert!(!editor.read(app).dirty);
        });
        // A check problem in a file that changed meanwhile opens the new text at its line.
        step!(w, app, {
            std::fs::write(a.path().join("a.md"), "one\ntwo\n").unwrap();
            let problem = perihelion_engine::CheckProblem {
                severity: perihelion_engine::Severity::Error,
                path: "a.md".into(),
                line: 2,
                column: 1,
                code: String::new(),
                message: String::new(),
            };
            view.update(app, |files, cx| {
                files.refresh(cx);
                files.open_problem(&problem, w, cx);
            });
        });
        step!(w, app, {
            let editor = &view.read(app).editors[&view.read(app).key("a.md")].0;
            let input = editor.read(app).input.read(app);
            assert_eq!(input.text().to_string(), "one\ntwo\n");
            assert_eq!(input.cursor_position().line, 1);
        });
    }

    fn fixture(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("perihelion-explorer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["src/ui", "target", "node_modules/x", ".git", "docs"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for file in [
            "Notes.md",
            "alpha.rs",
            "src/main.rs",
            "src/ui/Button.rs",
            "target/out",
            ".DS_Store",
        ] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        dir
    }

    fn names(entries: &[tree::Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.rel.as_str()).collect()
    }

    #[test]
    fn lists_dirs_first_and_hides_git_and_finder_files() {
        let dir = fixture("list");
        let root = tree::read_dir(&dir, "").unwrap();
        assert_eq!(
            names(&root),
            [
                "docs",
                "node_modules",
                "src",
                "target",
                "alpha.rs",
                "Notes.md"
            ]
        );
        assert!(root[1].ignored && root[3].ignored && !root[2].ignored);
        assert_eq!(
            names(&tree::read_dir(&dir, "src").unwrap()),
            ["src/ui", "src/main.rs"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn search_is_case_insensitive_on_the_path() {
        let dir = fixture("search");
        assert_eq!(names(&search(&dir, "BUTTON", 10)), ["src/ui/Button.rs"]);
        assert_eq!(
            names(&search(&dir, "src/", 10)),
            ["src/ui", "src/main.rs", "src/ui/Button.rs"]
        );
        assert!(search(&dir, "out", 10).is_empty(), "target/ is ignored");
        assert_eq!(search(&dir, "r", 2).len(), 2, "cap applies");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn validates_new_paths() {
        assert_eq!(validate_new_path(" src/a.rs ").unwrap(), "src/a.rs");
        assert_eq!(validate_new_path("./a//b.txt").unwrap(), "a/b.txt");
        assert_eq!(validate_new_path("a\\b.txt").unwrap(), "a/b.txt");
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/..",
            ".git/config",
            "a/.GIT/hooks",
            "dir/",
            "a\0b",
        ] {
            assert!(validate_new_path(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn creates_file_with_parents_and_refuses_overwrite() {
        let dir = fixture("create");
        create_empty_file(&dir, "new/deep/file.rs").unwrap();
        assert!(dir.join("new/deep/file.rs").is_file());
        assert_eq!(
            create_empty_file(&dir, "new/deep/file.rs").unwrap_err(),
            "File already exists."
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_escape() {
        let dir = fixture("escape");
        let outside = fixture("outside");
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        assert!(create_empty_file(&dir, "link/x.txt").is_err());
        assert!(!outside.join("x.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn creates_folder_with_parents_and_refuses_existing() {
        let dir = fixture("mkdir");
        assert_eq!(
            create_entry(&dir, CreateKind::Folder, " a/b/c/ ").unwrap(),
            "a/b/c"
        );
        assert!(dir.join("a/b/c").is_dir());
        assert_eq!(
            create_entry(&dir, CreateKind::Folder, "a/b/c").unwrap_err(),
            "Folder already exists."
        );
        assert_eq!(
            create_entry(&dir, CreateKind::Folder, "alpha.rs").unwrap_err(),
            "Folder already exists."
        );
        for bad in ["", "/", "../x", ".git/hooks", "a/../../x"] {
            assert!(
                create_entry(&dir, CreateKind::Folder, bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn folder_creation_refuses_symlink_escape() {
        let dir = fixture("mkdir-escape");
        let outside = fixture("mkdir-outside");
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        assert!(create_entry(&dir, CreateKind::Folder, "link/new/deep").is_err());
        assert!(!outside.join("new").exists(), "nothing created outside");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn renames_and_moves_without_overwriting() {
        let dir = fixture("rename");
        assert_eq!(
            rename_entry(&dir, "alpha.rs", "moved/beta.rs").unwrap(),
            "moved/beta.rs"
        );
        assert!(!dir.join("alpha.rs").exists());
        assert!(dir.join("moved/beta.rs").is_file());
        assert_eq!(
            rename_entry(&dir, "Notes.md", "src/main.rs").unwrap_err(),
            "A file with that name already exists."
        );
        assert!(
            dir.join("Notes.md").is_file(),
            "source kept after a refusal"
        );
        assert_eq!(
            rename_entry(&dir, "Notes.md", "Notes.md").unwrap_err(),
            "Name is unchanged."
        );
        assert_eq!(
            rename_entry(&dir, "missing.rs", "x.rs").unwrap_err(),
            "File not found."
        );
        for bad in ["../x.rs", ".git/x", "/abs/x"] {
            assert!(rename_entry(&dir, "Notes.md", bad).is_err(), "{bad:?}");
        }
        assert!(rename_entry(&dir, ".git/config", "x").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn rename_refuses_symlink_escape() {
        let dir = fixture("rename-escape");
        let outside = fixture("rename-outside");
        std::fs::write(outside.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        assert_eq!(
            rename_entry(&dir, "alpha.rs", "link/gamma.rs").unwrap_err(),
            "Path leaves the project root."
        );
        assert!(!outside.join("gamma.rs").exists());
        assert!(dir.join("alpha.rs").exists(), "source kept");
        assert!(rename_entry(&dir, "link/secret", "stolen").is_err());
        assert!(outside.join("secret").exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn deletes_files_only_and_never_git() {
        let dir = fixture("delete");
        std::fs::write(dir.join(".git/config"), "c").unwrap();
        delete_entry(&dir, "src/main.rs").unwrap();
        assert!(!dir.join("src/main.rs").exists());
        assert_eq!(
            delete_entry(&dir, "src/main.rs").unwrap_err(),
            "File not found."
        );
        assert_eq!(
            delete_entry(&dir, "src").unwrap_err(),
            "Only files can be deleted here."
        );
        assert!(dir.join("src/ui/Button.rs").exists());
        for bad in [".git/config", "../x", "/etc/passwd", ""] {
            assert!(delete_entry(&dir, bad).is_err(), "{bad:?}");
        }
        assert!(dir.join(".git/config").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn delete_never_follows_symlinks_out_of_root() {
        let dir = fixture("delete-escape");
        let outside = fixture("delete-outside");
        std::fs::write(outside.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("linkdir")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), dir.join("linkfile")).unwrap();
        // A parent that resolves outside the root is refused.
        assert!(delete_entry(&dir, "linkdir/secret").is_err());
        assert!(outside.join("secret").exists());
        // A link to an outside file loses only the link.
        delete_entry(&dir, "linkfile").unwrap();
        assert!(dir.join("linkfile").symlink_metadata().is_err());
        assert!(outside.join("secret").exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn preview_detects_binary_and_truncates() {
        let dir = fixture("preview");
        std::fs::write(dir.join("bin"), b"ab\0cd").unwrap();
        assert_eq!(read_preview(&dir.join("bin")), Preview::Binary);

        let long = "line\n".repeat(PREVIEW_LINES + 5);
        std::fs::write(dir.join("long.txt"), long).unwrap();
        match read_preview(&dir.join("long.txt")) {
            Preview::Text { lines, truncated } => {
                assert_eq!(lines.len(), PREVIEW_LINES);
                assert!(truncated);
            }
            other => panic!("unexpected {other:?}"),
        }

        std::fs::write(dir.join("small.txt"), "a\nb\n").unwrap();
        assert_eq!(
            read_preview(&dir.join("small.txt")),
            Preview::Text {
                lines: vec!["a".into(), "b".into()],
                truncated: false
            }
        );
        assert!(matches!(
            read_preview(&dir.join("missing")),
            Preview::Failed(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn back_to_preview_keeps_text_that_cannot_be_saved(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "old").unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        macro_rules! step {
            ($w:ident, $app:ident, $code:block) => {{
                cx.update_window(handle.into(), |_, $w, $app| {
                    $w.render_frame($app);
                    $code
                })
                .unwrap();
                cx.run_until_parked();
            }};
        }
        step!(w, app, {
            w.click("file-row-a.md", app);
        });
        step!(w, app, {
            w.input("typed ", app);
        });
        // The write fails: the file is gone.
        std::fs::remove_file(dir.path().join("a.md")).unwrap();
        step!(w, app, {
            w.click("file-rendered", app);
        });
        let text = |cx: &mut gpui_kit::TestAppContext| {
            view.read_with(cx, |files, cx| {
                let (editor, _) = &files.editors[&files.key("a.md")];
                let copy = editor.read(cx);
                assert!(copy.error.is_some(), "the failure stays");
                copy.input.read(cx).text().to_string()
            })
        };
        assert_eq!(text(cx), "typed old");
        step!(w, app, {
            w.input("more ", app);
        });
        assert_eq!(text(cx), "typed more old");
    }

    #[gpui_kit::test]
    fn the_preview_adds_its_file_to_the_chat(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "text").unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = asked.clone();
        let _events = cx.update(|app| {
            app.subscribe(&view, move |_, event: &FileExplorerEvent, _| {
                if let FileExplorerEvent::MentionFile(path) = event {
                    seen.borrow_mut().push(path.clone());
                }
            })
        });
        cx.run_until_parked();
        for target in ["file-row-a.md", "file-add-to-chat"] {
            cx.update_window(handle.into(), |_, w, app| {
                w.render_frame(app);
                w.click(target, app);
            })
            .unwrap();
            cx.run_until_parked();
        }
        assert_eq!(*asked.borrow(), ["a.md"]);
    }

    #[gpui_kit::test]
    fn only_the_discard_button_throws_edits_away(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "old").unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        macro_rules! step {
            ($w:ident, $app:ident, $code:block) => {{
                cx.update_window(handle.into(), |_, $w, $app| {
                    $w.render_frame($app);
                    $code
                })
                .unwrap();
                cx.run_until_parked();
            }};
        }
        step!(w, app, {
            w.click("file-row-a.md", app);
        });
        step!(w, app, {
            w.input("typed ", app);
        });
        std::fs::write(dir.path().join("a.md"), "theirs").unwrap();
        step!(w, app, {
            w.click("file-edit-save", app);
        });
        // The conflict is showing when this click lands.
        step!(w, app, {
            w.click("file-rendered", app);
        });
        step!(w, app, {
            assert!(w.try_find("file-edit-save").is_none(), "the preview shows");
            let files = view.read(app);
            let copy = files.editors[&files.key("a.md")].0.read(app);
            assert_eq!(copy.input.read(app).text().to_string(), "typed old");
            w.click("file-rendered", app);
        });
        step!(w, app, {
            w.click("file-edit-discard", app);
        });
        // The next frame opens the file as it is on disk.
        step!(w, app, {});
        view.read_with(cx, |files, cx| {
            let copy = files.editors[&files.key("a.md")].0.read(cx);
            assert!(!copy.dirty);
            assert_eq!(copy.input.read(cx).text().to_string(), "theirs");
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "theirs"
        );
    }

    #[gpui_kit::test]
    fn download_onto_the_file_itself_keeps_it(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "keep me").unwrap();
        cx.update(gpui_kit::init);
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            FileExplorerView::new(dir.path().into(), vec![], w, cx)
        });
        handle
            .update(cx, |files, _, cx| files.save_copy("a.txt", cx))
            .unwrap();
        cx.simulate_new_path_selection(|_| Some(file.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me");
        handle
            .update(cx, |files, _, _| assert!(files.new_file_error.is_some()))
            .unwrap();
    }

    #[gpui_kit::test]
    fn load_anyway_cuts_a_line_too_long_to_lay_out(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = tempfile::tempdir().unwrap();
        // One line over the editor's 2 MiB, with a two-byte character across the cap.
        let line = format!("a{}", "é".repeat(2 * 1024 * 1024));
        std::fs::write(dir.path().join("one.json"), line).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        macro_rules! step {
            ($w:ident, $app:ident, $code:block) => {{
                cx.update_window(handle.into(), |_, $w, $app| {
                    $w.render_frame($app);
                    $code
                })
                .unwrap();
                cx.run_until_parked();
            }};
        }
        step!(w, app, {
            view.update(app, |files, cx| files.select_file("one.json", w, cx));
        });
        step!(w, app, {});
        step!(w, app, {
            w.click("file-load-anyway", app);
        });
        step!(w, app, {
            assert!(w.try_find("file-lines-cut").is_some(), "says so");
        });
        view.read_with(cx, |files, _| {
            let lines = files.whole_lines("one.json").unwrap();
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].len(), PREVIEW_BYTES as usize - 1);
        });
    }

    #[gpui_kit::test]
    fn load_anyway_reads_a_file_the_editor_refuses(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = tempfile::tempdir().unwrap();
        // Over the editor's 2 MiB, so only the first part shows.
        std::fs::write(dir.path().join("big.log"), "line\n".repeat(500_000)).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        macro_rules! step {
            ($w:ident, $app:ident, $code:block) => {{
                cx.update_window(handle.into(), |_, $w, $app| {
                    $w.render_frame($app);
                    $code
                })
                .unwrap();
                cx.run_until_parked();
            }};
        }
        step!(w, app, {
            view.update(app, |files, cx| files.select_file("big.log", w, cx));
        });
        step!(w, app, {});
        step!(w, app, {
            w.click("file-load-anyway", app);
        });
        step!(w, app, {
            assert!(w.try_find("file-load-anyway").is_none());
        });
        view.read_with(cx, |files, _| {
            assert_eq!(files.whole_lines("big.log").unwrap().len(), 500_000);
            assert!(files.whole_lines("other.log").is_none());
        });
    }
}
