//! A collapsible file tree with a filter box and a read-only preview of the
//! selected file. The owner decides what to do with `MentionFile` and `Close`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use tempa_git::{ChangeKind, FileChange};

use crate::theme::{self, Palette};

/// Directories and files the tree never shows.
const IGNORED: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".next",
    "dist",
    ".DS_Store",
];
/// The preview stops at this many bytes...
const PREVIEW_BYTES: u64 = 64 * 1024;
/// ...or this many lines, whichever comes first.
const PREVIEW_LINES: usize = 400;
/// Most rows a filter walk returns; keeps a huge repo responsive.
const SEARCH_CAP: usize = 500;

/// Events a [`FileExplorerView`] emits for its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileExplorerEvent {
    /// Insert `@path` (relative to the root) into the composer.
    MentionFile(String),
    /// Open this absolute path in the rich preview panel.
    OpenPreview(PathBuf),
    Close,
}

/// One row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    /// Path relative to the root, `/`-separated.
    rel: String,
    is_dir: bool,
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
    /// Listing per directory (`""` is the root), filled on first expand.
    listings: HashMap<String, Vec<Entry>>,
    filter: Entity<InputState>,
    query: String,
    /// Filter matches, recomputed in the background when the query or root changes.
    matches: Vec<Entry>,
    /// A filter walk is running.
    searching: bool,
    selected: Option<String>,
    preview: Option<Preview>,
    /// Inline "new file" row: visibility, input, and the last validation or IO error.
    show_new_file: bool,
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
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        let new_file_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("path/to/new_file.rs"));
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, |this, state, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.query = state.read(cx).value().to_string();
                    this.refresh_matches(cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &new_file_input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.create_file(window, cx),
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
            listings: HashMap::new(),
            filter,
            query: String::new(),
            matches: Vec::new(),
            searching: false,
            selected: None,
            preview: None,
            show_new_file: false,
            new_file_input,
            new_file_error: None,
            search_revision: 0,
            preview_revision: 0,
            _search_task: Task::ready(()),
            _preview_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.changes = change_map(&changes);
        this.listings
            .insert(String::new(), list_dir(&this.root, ""));
        this
    }

    /// Point the tree at another directory and drop all state tied to the old one.
    pub fn set_root(&mut self, root: PathBuf, changes: Vec<FileChange>, cx: &mut Context<Self>) {
        self.root = root;
        self.changes = change_map(&changes);
        self.expanded.clear();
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
        // Keep the current preview on screen while the file is read again.
        if let Some(rel) = self.selected.clone() {
            self.load_preview(rel, cx);
        }
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.listings.clear();
        self.listings
            .insert(String::new(), list_dir(&self.root, ""));
        let open: Vec<String> = self.expanded.iter().cloned().collect();
        for rel in open {
            self.listings
                .insert(rel.clone(), list_dir(&self.root, &rel));
        }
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
                    this.preview = Some(preview);
                    cx.notify();
                }
            });
        });
    }

    fn toggle_dir(&mut self, rel: &str) {
        if !self.expanded.remove(rel) {
            self.expanded.insert(rel.to_string());
            if !self.listings.contains_key(rel) {
                self.listings
                    .insert(rel.to_string(), list_dir(&self.root, rel));
            }
        }
    }

    fn select_file(&mut self, rel: &str, cx: &mut Context<Self>) {
        self.selected = Some(rel.to_string());
        self.preview = Some(Preview::Loading);
        self.load_preview(rel.to_string(), cx);
    }

    fn toggle_new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_new_file = !self.show_new_file;
        self.new_file_error = None;
        if self.show_new_file {
            self.new_file_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        cx.notify();
    }

    /// Creates the file typed in the inline input, then shows it in the tree and preview.
    fn create_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.new_file_input.read(cx).value().to_string();
        let created = validate_new_path(&input).and_then(|rel| {
            create_empty_file(&self.root, &rel)?;
            Ok(rel)
        });
        match created {
            Ok(rel) => {
                self.new_file_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.show_new_file = false;
                self.new_file_error = None;
                // Open every parent so the new row is visible.
                let mut dir = String::new();
                let parts: Vec<&str> = rel.split('/').collect();
                for part in &parts[..parts.len() - 1] {
                    dir = join_rel(&dir, part);
                    self.expanded.insert(dir.clone());
                }
                self.reload(cx);
                self.select_file(&rel, cx);
            }
            Err(error) => self.new_file_error = Some(error),
        }
        cx.notify();
    }

    /// The rows to draw with their depth: the filter matches, or the open tree.
    fn rows(&self) -> Vec<(Entry, usize)> {
        if !self.query.trim().is_empty() {
            return self.matches.iter().cloned().map(|e| (e, 0)).collect();
        }
        let mut rows = Vec::new();
        self.collect_rows("", 0, &mut rows);
        rows
    }

    fn collect_rows(&self, dir: &str, depth: usize, rows: &mut Vec<(Entry, usize)>) {
        for entry in self.listings.get(dir).into_iter().flatten() {
            rows.push((entry.clone(), depth));
            if entry.is_dir && self.expanded.contains(&entry.rel) {
                self.collect_rows(&entry.rel, depth + 1, rows);
            }
        }
    }

    fn render_row(
        &self,
        ix: usize,
        entry: Entry,
        depth: usize,
        filtering: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.expanded.contains(&entry.rel);
        let selected = self.selected.as_deref() == Some(entry.rel.as_str());
        let badge = self
            .changes
            .get(&entry.rel)
            .map(|kind| badge(*kind, palette));
        let icon = if entry.is_dir {
            if open {
                IconName::FolderOpen
            } else {
                IconName::Folder
            }
        } else {
            IconName::FileText
        };
        let label = if filtering {
            entry.rel.clone()
        } else {
            entry.name.clone()
        };
        let rel = entry.rel.clone();
        let is_dir = entry.is_dir;
        h_flex()
            .id(("file-row", ix))
            .items_center()
            .gap_1p5()
            .h(px(26.))
            .pl(px(8. + 14. * depth as f32))
            .pr_2()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .when(selected, |this| this.bg(cx.theme().list_active))
            .hover(|this| this.bg(cx.theme().list_hover))
            .child(div().w(px(12.)).flex_none().when(is_dir, |this| {
                this.child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall()
                    .text_color(palette.text_faint),
                )
            }))
            .child(Icon::new(icon).small().flex_none().text_color(palette.file))
            .child(div().flex_1().min_w_0().text_sm().truncate().child(label))
            .when_some(badge, |this, (letter, color)| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(color)
                        .child(letter),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_dir {
                    this.toggle_dir(&rel);
                } else {
                    this.select_file(&rel, cx);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_preview(
        &self,
        rel: &str,
        preview: &Preview,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let mention = rel.to_string();
        let copy = rel.to_string();
        let preview_path = self.root.join(rel);
        let body = match preview {
            Preview::Text { lines, truncated } => {
                let width = lines.len().to_string().len();
                v_flex()
                    .p_2()
                    .text_xs()
                    .font_family(mono)
                    .children(lines.iter().enumerate().map(|(i, line)| {
                        h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(8. * width as f32))
                                    .text_right()
                                    .text_color(palette.text_faint)
                                    .child(format!("{}", i + 1)),
                            )
                            .child(div().child(SharedString::from(line.clone())))
                    }))
                    .when(*truncated, |this| {
                        this.child(
                            div()
                                .pt_2()
                                .text_color(palette.text_faint)
                                .child("Preview truncated"),
                        )
                    })
                    .into_any_element()
            }
            Preview::Loading => centered("Loading\u{2026}", palette),
            Preview::Binary => centered("Binary file", palette),
            Preview::Failed(error) => centered(&format!("Can't read file: {error}"), palette),
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .h(px(34.))
                    .px_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .truncate()
                            .child(rel.to_string()),
                    )
                    .child(
                        Button::new("file-copy-path")
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .tooltip("Copy relative path")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            })),
                    )
                    .child(
                        Button::new("file-preview")
                            .ghost()
                            .small()
                            .icon(IconName::Eye)
                            .tooltip("Open in Rich Preview")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(FileExplorerEvent::OpenPreview(preview_path.clone()))
                            })),
                    )
                    .child(
                        Button::new("file-mention")
                            .ghost()
                            .small()
                            .label("Mention @file")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(FileExplorerEvent::MentionFile(mention.clone()))
                            })),
                    ),
            )
            .child(
                div()
                    .id("file-preview")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .child(body),
            )
            .into_any_element()
    }
}

impl Render for FileExplorerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let filtering = !self.query.trim().is_empty();
        let rows = self.rows();
        let empty = rows.is_empty();
        let rows: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(ix, (entry, depth))| self.render_row(ix, entry, depth, filtering, palette, cx))
            .collect();
        let preview = match (&self.selected, &self.preview) {
            (Some(rel), Some(preview)) => Some(self.render_preview(rel, preview, palette, cx)),
            _ => None,
        };
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .h(px(38.))
                    .px_3()
                    .child(div().flex_1().text_sm().font_medium().child("Files"))
                    .child(
                        Button::new("files-new")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .tooltip("New file")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_new_file(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("files-refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip("Refresh files")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        Button::new("files-close")
                            .ghost()
                            .small()
                            .icon(IconName::X)
                            .tooltip("Close files")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(FileExplorerEvent::Close))),
                    ),
            )
            .child(div().px_3().pb_2().child(Input::new(&self.filter)))
            .when(self.show_new_file, |this| {
                this.child(
                    v_flex()
                        .px_3()
                        .pb_2()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.new_file_input)),
                                )
                                .child(
                                    Button::new("files-create")
                                        .primary()
                                        .small()
                                        .label("Create")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.create_file(window, cx)
                                        })),
                                ),
                        )
                        .when_some(self.new_file_error.clone(), |this, error| {
                            this.child(div().text_xs().text_color(palette.removed).child(error))
                        }),
                )
            })
            .child(
                div()
                    .id("file-tree")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_1()
                    .children(rows)
                    .when(empty, |this| {
                        this.child(centered(
                            if filtering && self.searching {
                                "Searching\u{2026}"
                            } else if filtering {
                                "No matching files"
                            } else {
                                "Empty folder"
                            },
                            palette,
                        ))
                    }),
            )
            .children(preview)
    }
}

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

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Directories first, then files, each group alphabetical ignoring case.
fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// The visible children of `rel` under `root`. Unreadable directories give an empty list.
fn list_dir(root: &Path, rel: &str) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(root.join(rel)) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if IGNORED.contains(&name.as_str()) {
                return None;
            }
            // `file_type` does not follow symlinks, so a link loop can't recurse.
            let is_dir = e.file_type().ok()?.is_dir();
            Some(Entry {
                rel: join_rel(rel, &name),
                name,
                is_dir,
            })
        })
        .collect();
    sort_entries(&mut entries);
    entries
}

/// Every file or directory under `root` whose relative path contains `query`
/// (case-insensitive), in tree order, at most `cap` of them.
fn search(root: &Path, query: &str, cap: usize) -> Vec<Entry> {
    let needle = query.to_lowercase();
    let mut out = Vec::new();
    let mut stack = vec![String::new()];
    // Depth-first in listing order: push children reversed so they pop in order.
    while let Some(dir) = stack.pop() {
        let children = list_dir(root, &dir);
        for entry in children.iter().rev().filter(|e| e.is_dir) {
            stack.push(entry.rel.clone());
        }
        for entry in children {
            if entry.rel.to_lowercase().contains(&needle) {
                out.push(entry);
                if out.len() >= cap {
                    return out;
                }
            }
        }
    }
    out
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

/// Creates an empty file at `rel` (already validated) under `root`, with its parent
/// directories. Fails when the file exists or a symlinked parent leads outside `root`.
fn create_empty_file(root: &Path, rel: &str) -> Result<(), String> {
    let target = root.join(rel);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Can't create folder: {e}"))?;
        let real_root = root.canonicalize().map_err(|e| e.to_string())?;
        let real_parent = parent.canonicalize().map_err(|e| e.to_string())?;
        if !real_parent.starts_with(&real_root) {
            return Err("Path leaves the project root.".to_string());
        }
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

/// Reads at most [`PREVIEW_BYTES`] and [`PREVIEW_LINES`] of `path`.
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

    fn fixture(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tempa-explorer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["src/ui", "target", "node_modules/x", ".git", "docs"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for file in [
            "Zed.md",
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

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.rel.as_str()).collect()
    }

    #[test]
    fn lists_dirs_first_and_skips_ignored() {
        let dir = fixture("list");
        assert_eq!(
            names(&list_dir(&dir, "")),
            ["docs", "src", "alpha.rs", "Zed.md"]
        );
        assert_eq!(names(&list_dir(&dir, "src")), ["src/ui", "src/main.rs"]);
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
}
