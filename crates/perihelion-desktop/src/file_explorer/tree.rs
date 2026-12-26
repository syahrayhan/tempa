//! The file tree: folders are listed off the UI thread, chains of single folders share a
//! row, and only the rows on screen are drawn.

use super::*;
use crate::menus::{self, Entry as MenuRow};
use crate::preview_view::{PreviewKind, detect_preview_kind};
use crate::workspace::open_in;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::{
    DismissEvent, KeyDownEvent, MouseButton, Role, ScrollStrategy, WeakEntity, anchored, deferred,
    point, uniform_list,
};
use std::ops::Range;
use std::rc::Rc;

/// Folders the walk of a search and "Expand all" never go into.
const HEAVY: &[&str] = &["target", "node_modules", ".next", "dist"];
/// Entries that are never listed.
const HIDDEN: &[&str] = &[".git", ".DS_Store"];
/// Most folders that open together with a parent that holds nothing else.
const CHAIN_MAX: usize = 16;
/// Most entries one folder lists.
const DIR_CAP: usize = 5_000;
/// Most folders "Expand all" lists.
const EXPAND_CAP: usize = 2_000;
/// Most entries a search walks.
const WALK_CAP: usize = 100_000;
/// Most matches a search shows.
pub(super) const SEARCH_CAP: usize = 200;

pub(crate) const REVEAL_LABEL: &str = if cfg!(target_os = "macos") {
    "Reveal in Finder"
} else if cfg!(windows) {
    "Reveal in Explorer"
} else {
    "Open containing folder"
};
pub(super) const ROW_H: f32 = 24.;

/// One entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub name: String,
    /// Path relative to the root, `/`-separated.
    pub rel: String,
    pub is_dir: bool,
    /// Git ignores it, so it is dimmed and "Expand all" leaves it shut.
    pub ignored: bool,
}

/// What is known about one folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Listing {
    Loading,
    Ready(Vec<Entry>),
    Failed(String),
}

pub(super) type Listings = HashMap<String, Listing>;

/// One row on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    /// The deepest folder of a chain, or the file.
    pub entry: Entry,
    /// `a/b/c` for a chain, else the name.
    pub label: String,
    pub depth: usize,
    pub open: bool,
    pub loading: bool,
    /// Every folder the row stands for.
    pub chain: Vec<String>,
}

pub(super) fn join_rel(dir: &str, name: &str) -> String {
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

/// The children of `rel` under `root`, without the ignore marks git gives.
pub(super) fn read_dir(root: &Path, rel: &str) -> Result<Vec<Entry>, String> {
    let read = std::fs::read_dir(root.join(rel)).map_err(|error| error.to_string())?;
    let mut entries: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if HIDDEN.contains(&name.as_str()) {
                return None;
            }
            // `file_type` does not follow symlinks, so a link loop can't recurse.
            let is_dir = e.file_type().ok()?.is_dir();
            Some(Entry {
                rel: join_rel(rel, &name),
                ignored: is_dir && HEAVY.contains(&name.as_str()),
                name,
                is_dir,
            })
        })
        .take(DIR_CAP)
        .collect();
    sort_entries(&mut entries);
    Ok(entries)
}

/// Marks what git ignores, with one call for all of `listed`.
fn mark_ignored(root: &Path, listed: &mut [(String, Result<Vec<Entry>, String>)]) {
    let paths: Vec<String> = listed
        .iter()
        .filter_map(|(_, entries)| entries.as_ref().ok())
        .flatten()
        .map(|entry| entry.rel.clone())
        .collect();
    let ignored = perihelion_git::ignored_paths(root, &paths);
    for (_, entries) in listed {
        for entry in entries.iter_mut().flatten() {
            entry.ignored |= ignored.contains(&entry.rel);
        }
    }
}

/// Lists `rels`, and every chain of lone folders below them: a chain shows as one row, so its
/// name needs those listings too.
pub(super) fn list(root: &Path, rels: Vec<String>) -> Vec<(String, Result<Vec<Entry>, String>)> {
    let mut listed = Vec::new();
    for rel in rels {
        let entries = read_dir(root, &rel);
        let heads: Vec<String> = entries
            .iter()
            .flatten()
            .filter(|entry| entry.is_dir && lone_folder(root, &entry.rel))
            .map(|entry| entry.rel.clone())
            .collect();
        listed.push((rel, entries));
        for mut dir in heads {
            for _ in 0..CHAIN_MAX {
                let entries = read_dir(root, &dir);
                let next = match entries.as_deref() {
                    Ok([only]) if only.is_dir => Some(only.rel.clone()),
                    _ => None,
                };
                listed.push((dir, entries));
                match next {
                    Some(next) => dir = next,
                    None => break,
                }
            }
        }
    }
    mark_ignored(root, &mut listed);
    listed
}

/// Whether `rel` holds one folder and nothing else; reads at most a few names.
fn lone_folder(root: &Path, rel: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
        return false;
    };
    let mut shown = entries
        .flatten()
        .filter(|entry| !HIDDEN.iter().any(|name| entry.file_name() == *name));
    let first = shown.next();
    first.is_some_and(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        && shown.next().is_none()
}

/// Lists every folder that is not ignored, up to [`EXPAND_CAP`].
pub(super) fn list_all(root: &Path) -> Vec<(String, Result<Vec<Entry>, String>)> {
    let mut listed = Vec::new();
    let mut level = vec![String::new()];
    // Level by level, so git is asked once per level and ignored folders stay shut.
    while !level.is_empty() && listed.len() < EXPAND_CAP {
        level.truncate(EXPAND_CAP - listed.len());
        let mut here: Vec<_> = level
            .drain(..)
            .map(|dir| {
                let entries = read_dir(root, &dir);
                (dir, entries)
            })
            .collect();
        mark_ignored(root, &mut here);
        level = here
            .iter()
            .filter_map(|(_, entries)| entries.as_ref().ok())
            .flatten()
            .filter(|entry| entry.is_dir && !entry.ignored)
            .map(|entry| entry.rel.clone())
            .collect();
        listed.extend(here);
    }
    listed
}

/// Every file or directory under `root` whose relative path contains `query`
/// (case-insensitive), in tree order, at most `cap` of them. Ignored folders are
/// not searched.
pub(super) fn search(root: &Path, query: &str, cap: usize) -> Vec<Entry> {
    let needle = query.to_lowercase();
    let mut out = Vec::new();
    let mut walked = 0;
    let mut stack = vec![String::new()];
    // Depth-first in listing order: push children reversed so they pop in order. Git is
    // asked once, about the matches, so it is given more than `cap` to drop from.
    while let Some(dir) = stack.pop() {
        if out.len() >= cap.saturating_mul(4) || walked >= WALK_CAP {
            break;
        }
        let children: Vec<Entry> = read_dir(root, &dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| !entry.ignored)
            .collect();
        walked += children.len();
        for entry in children.iter().rev().filter(|e| e.is_dir) {
            stack.push(entry.rel.clone());
        }
        out.extend(
            children
                .into_iter()
                .filter(|entry| entry.rel.to_lowercase().contains(&needle)),
        );
    }
    let paths: Vec<String> = out.iter().map(|entry| entry.rel.clone()).collect();
    let ignored = perihelion_git::ignored_paths(root, &paths);
    out.retain(|entry| !ignored.contains(&entry.rel));
    out.truncate(cap);
    out
}

/// The tree of the matches of a search: each with the folders above it, all open.
pub(super) fn match_tree(matches: &[Entry]) -> (Listings, HashSet<String>) {
    let mut folders: HashMap<String, Vec<Entry>> = HashMap::new();
    let mut open = HashSet::new();
    let mut seen = HashSet::new();
    for found in matches {
        let mut dir = String::new();
        let mut parts = found.rel.split('/').peekable();
        while let Some(name) = parts.next() {
            let rel = join_rel(&dir, name);
            let last = parts.peek().is_none();
            if !last {
                open.insert(rel.clone());
            }
            if seen.insert(rel.clone()) {
                folders.entry(dir.clone()).or_default().push(Entry {
                    name: name.to_string(),
                    rel: rel.clone(),
                    is_dir: !last || found.is_dir,
                    ignored: false,
                });
            }
            dir = rel;
        }
    }
    let listings = folders
        .into_iter()
        .map(|(dir, mut entries)| {
            sort_entries(&mut entries);
            (dir, Listing::Ready(entries))
        })
        .collect();
    (listings, open)
}

#[cfg(test)]
thread_local! {
    /// How often a tree was laid out into rows on this thread.
    static FLATTENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The rows kept between frames: laying out a large tree takes longer than a frame.
pub(super) struct FlatRows {
    pub rows: Rc<Vec<Row>>,
    /// Every folder on show that git does not ignore is open.
    all_open: bool,
}

/// The rows of the open tree.
pub(super) fn flatten(listings: &Listings, expanded: &HashSet<String>) -> Vec<Row> {
    #[cfg(test)]
    FLATTENED.set(FLATTENED.get() + 1);
    let mut rows = Vec::new();
    push_rows(listings, expanded, "", 0, &mut rows);
    rows
}

fn push_rows(
    listings: &Listings,
    expanded: &HashSet<String>,
    dir: &str,
    depth: usize,
    rows: &mut Vec<Row>,
) {
    let Some(Listing::Ready(entries)) = listings.get(dir) else {
        return;
    };
    for entry in entries {
        let mut entry = entry.clone();
        let mut label = entry.name.clone();
        let mut chain = Vec::new();
        if entry.is_dir {
            chain.push(entry.rel.clone());
            // A folder that holds one folder and nothing else shares its row.
            while !entry.ignored
                && let Some(Listing::Ready(children)) = listings.get(&entry.rel)
                && let [only] = children.as_slice()
                && only.is_dir
                && chain.len() < CHAIN_MAX
            {
                label = format!("{label}/{}", only.name);
                chain.push(only.rel.clone());
                entry = only.clone();
            }
        }
        let open = entry.is_dir && expanded.contains(&entry.rel);
        let rel = entry.rel.clone();
        let loading = open && matches!(listings.get(&rel), Some(Listing::Loading) | None);
        rows.push(Row {
            entry,
            label,
            depth,
            open,
            loading,
            chain,
        });
        if open {
            push_rows(listings, expanded, &rel, depth + 1, rows);
        }
    }
}

/// The icon of a file, by its extension.
pub(crate) fn file_icon(name: &str) -> IconName {
    let extension = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension.to_ascii_lowercase().as_str() {
        "rs" | "js" | "jsx" | "ts" | "tsx" | "py" | "go" | "c" | "h" | "cpp" | "java" | "kt"
        | "swift" | "rb" | "php" | "sh" | "html" | "css" | "dart" | "sql" => IconName::FileCode,
        "json" | "toml" | "yaml" | "yml" => IconName::FileBraces,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" => IconName::FileImage,
        "zip" | "gz" | "tar" | "7z" => IconName::FileArchive,
        "wav" | "mp3" | "m4a" | "aac" | "flac" | "ogg" => IconName::FileMusic,
        "mp4" | "mov" | "webm" | "mkv" | "avi" => IconName::FileVideoCamera,
        "csv" | "tsv" => IconName::FileSpreadsheet,
        "ttf" | "otf" => IconName::FileType,
        "md" | "markdown" | "mdx" | "txt" | "pdf" => IconName::FileText,
        _ => IconName::File,
    }
}

impl FileExplorerView {
    /// Lists `rels` in the background. What a folder held stays on screen until the new
    /// answer is in, and an answer for another root is dropped.
    pub(super) fn load_dirs(&mut self, rels: Vec<String>, cx: &mut Context<Self>) {
        self.rows_changed();
        for rel in &rels {
            self.listings.entry(rel.clone()).or_insert(Listing::Loading);
        }
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let request = root.clone();
            let listed = cx
                .background_spawn(async move { list(&request, rels) })
                .await;
            let _ = this.update(cx, |this, cx| this.apply_listed(&root, listed, cx));
        })
        .detach();
    }

    fn apply_listed(
        &mut self,
        root: &Path,
        listed: Vec<(String, Result<Vec<Entry>, String>)>,
        cx: &mut Context<Self>,
    ) {
        if self.root != root {
            return;
        }
        self.rows_changed();
        for (rel, entries) in listed {
            let listing = match entries {
                Ok(entries) => Listing::Ready(entries),
                Err(error) => Listing::Failed(error),
            };
            self.listings.insert(rel, listing);
        }
        cx.notify();
    }

    /// Reads the root and every open folder again, and drops what is shut.
    pub(super) fn reload_tree(&mut self, cx: &mut Context<Self>) {
        let mut open: Vec<String> = self.expanded.iter().cloned().collect();
        open.sort();
        open.insert(0, String::new());
        self.listings
            .retain(|rel, _| rel.is_empty() || self.expanded.contains(rel));
        self.load_dirs(open, cx);
    }

    pub(super) fn toggle_folder(&mut self, chain: &[String], cx: &mut Context<Self>) {
        let Some(deepest) = chain.last() else {
            return;
        };
        self.rows_changed();
        if self.expanded.contains(deepest) {
            for rel in chain {
                self.expanded.remove(rel);
            }
        } else {
            self.expanded.extend(chain.iter().cloned());
            self.load_dirs(vec![deepest.clone()], cx);
        }
        cx.notify();
    }

    /// Opens the folders above `rel`, so its row is on screen.
    pub(super) fn open_ancestors(&mut self, rel: &str, cx: &mut Context<Self>) {
        if Path::new(rel).is_absolute() {
            return;
        }
        self.rows_changed();
        let missing: Vec<String> = rel
            .match_indices('/')
            .map(|(end, _)| rel[..end].to_string())
            .filter(|dir| self.expanded.insert(dir.clone()) || !self.listings.contains_key(dir))
            .collect();
        if !missing.is_empty() {
            self.load_dirs(missing, cx);
        }
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.flat_rows().1 {
            self.rows_changed();
            self.expanded.clear();
            cx.notify();
            return;
        }
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let request = root.clone();
            let listed = cx.background_spawn(async move { list_all(&request) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.root == root {
                    this.expanded.extend(
                        listed
                            .iter()
                            .map(|(rel, _)| rel.clone())
                            .filter(|rel| !rel.is_empty()),
                    );
                }
                this.apply_listed(&root, listed, cx);
            });
        })
        .detach();
    }

    /// What the last layout of the rows is made of has changed.
    pub(super) fn rows_changed(&mut self) {
        self.flat = None;
    }

    /// The rows to draw, the matches of the search or the open tree, and whether every
    /// folder of the tree is open.
    pub(super) fn flat_rows(&mut self) -> (Rc<Vec<Row>>, bool) {
        if self.flat.is_none() {
            let open_tree = flatten(&self.listings, &self.expanded);
            let mut folders = open_tree
                .iter()
                .filter(|row| row.entry.is_dir && !row.entry.ignored)
                .peekable();
            let all_open = folders.peek().is_some() && folders.all(|row| row.open);
            let rows = if self.query.trim().is_empty() {
                open_tree
            } else {
                let (listings, open) = match_tree(&self.matches);
                flatten(&listings, &open)
            };
            self.flat = Some(FlatRows {
                rows: Rc::new(rows),
                all_open,
            });
        }
        let flat = self.flat.as_ref().expect("laid out above");
        (flat.rows.clone(), flat.all_open)
    }

    /// Where the keyboard is among `rows`: its own row, else the open file's, else the first.
    fn cursor_row(&self, rows: &[Row]) -> usize {
        let at = |rel: &Option<String>| {
            let rel = rel.as_deref()?;
            rows.iter().position(|row| row.entry.rel == rel)
        };
        at(&self.cursor).or_else(|| at(&self.selected)).unwrap_or(0)
    }

    /// The keys of the focused tree, as in T3 Code's.
    fn tree_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let menu = key.key == "menu" || (key.key == "f10" && key.modifiers.shift);
        if !menu && key.modifiers.modified() {
            return;
        }
        let (rows, _) = self.flat_rows();
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let at = self.cursor_row(&rows);
        let row = &rows[at];
        if menu {
            cx.stop_propagation();
            return self.open_row_menu(&row.entry, at, row.depth, window, cx);
        }
        // The matches of a search are all open and stay so.
        let shuts = row.entry.is_dir && self.query.trim().is_empty();
        let to = match event.keystroke.key.as_str() {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(last),
            "home" => 0,
            "end" => last,
            "right" if shuts && !row.open => {
                self.toggle_folder(&row.chain, cx);
                at
            }
            "right" => (at + 1).min(last),
            "left" if shuts && row.open => {
                self.toggle_folder(&row.chain, cx);
                at
            }
            "left" => rows[..at]
                .iter()
                .rposition(|above| above.depth < row.depth)
                .unwrap_or(at),
            "enter" | "space" => {
                if row.entry.is_dir {
                    self.toggle_folder(&row.chain, cx);
                } else {
                    self.open_from_tree(&row.entry.rel, window, cx);
                }
                at
            }
            _ => return,
        };
        cx.stop_propagation();
        self.cursor = Some(rows[to].entry.rel.clone());
        let strategy = if to > at {
            ScrollStrategy::Bottom
        } else {
            ScrollStrategy::Top
        };
        self.tree_scroll.scroll_to_item(to, strategy);
        cx.notify();
    }

    /// The menu of a right click, for the keyboard: under the marked row.
    fn open_row_menu(
        &mut self,
        entry: &Entry,
        ix: usize,
        depth: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.tree_scroll.0.borrow().base_handle.clone();
        let below = px(ROW_H * (ix + 1) as f32) + list.offset().y;
        let at = list.bounds().origin + point(px(12. * (depth + 1) as f32), below);
        let build = self.row_menu(entry, cx.entity().downgrade());
        let menu = PopupMenu::build(window, cx, build);
        menu.focus_handle(cx).focus(window, cx);
        let dismissed =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                this.key_menu = None;
                // An entry that focused something else keeps it.
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    this.tree_focus.focus(window, cx);
                }
                cx.notify();
            });
        self.key_menu = Some((menu, at, dismissed));
        cx.notify();
    }

    fn render_row(
        &self,
        row: &Row,
        cursor: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &row.entry;
        let rel = entry.rel.clone();
        let selected = self.selected.as_deref() == Some(rel.as_str());
        let badge = self.changes.get(&rel).map(|kind| badge(*kind, palette));
        let is_dir = entry.is_dir;
        let icon = if !is_dir {
            file_icon(&entry.name)
        } else if row.open {
            IconName::FolderOpen
        } else {
            IconName::Folder
        };
        let chain = row.chain.clone();
        let menu = self.row_menu(entry, cx.entity().downgrade());
        let (foreground, ring) = (cx.theme().foreground, cx.theme().ring);
        h_flex()
            .id(SharedString::from(format!("file-row-{rel}")))
            .test_support()
            .role(Role::TreeItem)
            .aria_label(row.label.clone())
            .aria_selected(selected)
            .when(is_dir, |this| this.aria_expanded(row.open))
            .when(cursor, |this| this.aria_active_descendant())
            .border_1()
            .border_color(if cursor {
                ring
            } else {
                gpui_kit::transparent_black()
            })
            .h(px(ROW_H))
            .w_full()
            .gap_1p5()
            .items_center()
            .pl(px(4. + 12. * row.depth as f32))
            .pr_2()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |this| this.bg(foreground.opacity(0.12)))
            .when(!selected, |this| {
                this.hover(move |style| style.bg(foreground.opacity(0.07)))
            })
            .when(entry.ignored, |this| this.text_color(palette.text_faint))
            .child(div().w(px(14.)).flex_none().when(is_dir, |this| {
                this.child(
                    Icon::new(if row.open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(14.))
                    .text_color(palette.text_faint),
                )
            }))
            .child(
                Icon::new(icon)
                    .size(px(14.))
                    .flex_none()
                    .text_color(if entry.ignored {
                        palette.text_faint
                    } else {
                        palette.file
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .truncate()
                    .child(row.label.clone()),
            )
            .when(row.loading, |this| {
                this.child(
                    Icon::new(IconName::LoaderCircle)
                        .size(px(12.))
                        .text_color(palette.text_faint),
                )
            })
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
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.cursor = Some(rel.clone());
                if is_dir {
                    this.toggle_folder(&chain, cx);
                } else {
                    this.pick_file(&rel, event.click_count() > 1, window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .context_menu(move |menu_, window, cx| menu(menu_, window, cx))
            .into_any_element()
    }

    /// The rows of a file's or folder's menu: what T3 Code offers, then what only
    /// Perihelion has.
    fn row_entries(&self, entry: &Entry, owner: &WeakEntity<Self>) -> Vec<MenuRow> {
        let item = |label: SharedString,
                    run: fn(&mut Self, &str, &mut Window, &mut Context<Self>)| {
            let (owner, root, rel) = (owner.clone(), self.root.clone(), entry.rel.clone());
            MenuRow::new(label).run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    // A menu left open over another folder acts on nothing.
                    if this.root == root {
                        run(this, &rel, window, cx);
                    }
                });
            })
        };
        let file = !entry.is_dir;
        let mut rows = Vec::new();
        if file {
            rows.push(item("Open in new tab".into(), |this, rel, window, cx| {
                this.pick_file(rel, true, window, cx)
            }));
            if detect_preview_kind(Path::new(&entry.rel)) == PreviewKind::Markdown {
                rows.push(item("Open preview".into(), |this, rel, window, cx| {
                    this.set_drawn(rel, true, window, cx);
                    this.pick_file(rel, true, window, cx)
                }));
            }
        }
        rows.push(
            item("Open".into(), |this, rel, _, cx| {
                cx.open_with_system(&this.root.join(rel))
            })
            .icon(IconName::Pencil),
        );
        rows.push(
            item(REVEAL_LABEL.into(), |this, rel, _, cx| {
                this.reveal_path(rel, cx)
            })
            .icon(IconName::FolderTree),
        );
        let editors: Vec<MenuRow> = open_in::installed()
            .iter()
            .map(|(app, location)| {
                let (owner, root, rel) = (owner.clone(), self.root.clone(), entry.rel.clone());
                MenuRow::new(app.label).run(move |_, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        if this.root == root {
                            this.open_in_editor(location.clone(), &rel, cx)
                        }
                    });
                })
            })
            .collect();
        if !editors.is_empty() {
            rows.push(MenuRow::new("Open with").children(editors));
        }
        if file {
            rows.push(item("Download".into(), |this, rel, _, cx| {
                this.save_copy(rel, cx)
            }));
            rows.push(item("Copy file".into(), |this, rel, _, cx| {
                this.copy_file(rel, cx)
            }));
        }
        rows.push(item("Copy path".into(), |this, rel, _, cx| {
            let path = this.root.join(rel);
            cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
        }));
        rows.push(item("Copy mention".into(), |_, rel, _, cx| {
            cx.emit(FileExplorerEvent::CopyMention(rel.to_string()))
        }));
        rows.push(item("Add to chat".into(), |_, rel, _, cx| {
            cx.emit(FileExplorerEvent::MentionFile(rel.to_string()))
        }));
        rows.push(
            item("New file".into(), |this, rel, window, cx| {
                this.create_beside(CreateKind::File, rel, window, cx)
            })
            .separated(),
        );
        rows.push(item("New folder".into(), |this, rel, window, cx| {
            this.create_beside(CreateKind::Folder, rel, window, cx)
        }));
        rows.push(item("Rename".into(), |this, rel, window, cx| {
            this.open_input(InputMode::Rename(rel.to_string()), window, cx)
        }));
        if file {
            rows.push(
                item("Delete".into(), |this, rel, window, cx| {
                    this.confirm_delete(rel.to_string(), window, cx)
                })
                .danger(),
            );
        }
        rows
    }

    fn row_menu(
        &self,
        entry: &Entry,
        owner: WeakEntity<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let rows = self.row_entries(entry, &owner);
        move |menu, window, cx| menus::fill(menu, &rows, window, cx)
    }

    /// The subheader with the search, then the rows or what stands in their place.
    pub(super) fn render_tree(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let filtering = !self.query.trim().is_empty();
        let (rows, collapses) = self.flat_rows();
        if let Some(rel) = self.reveal.as_ref()
            && let Some(ix) = rows.iter().position(|row| &row.entry.rel == rel)
        {
            self.tree_scroll.scroll_to_item(ix, ScrollStrategy::Center);
            self.reveal = None;
        }
        let root_listing = self.listings.get("");
        let loading =
            matches!(root_listing, Some(Listing::Loading) | None) || (filtering && self.searching);
        let error = match root_listing {
            Some(Listing::Failed(error)) if !filtering => Some(error.clone()),
            _ => None,
        };
        let no_match = filtering && !self.searching && rows.is_empty();
        let toggle_label = if collapses {
            "Collapse all folders"
        } else {
            "Expand all folders"
        };
        let project = self
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let small = |id: &'static str, icon: IconName, label: &'static str| {
            Button::new(id)
                .ghost()
                .xsmall()
                .flex_none()
                .icon(Icon::new(icon).size(px(14.)))
                .accessibility_label(label)
                .tooltip(label)
        };
        let note = |text: String| {
            div()
                .flex_none()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(palette.text_faint)
                .child(text)
        };
        let count = rows.len();
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .h(px(36.))
                    .mb_1()
                    .px_2()
                    .child(
                        small("files-refresh", IconName::RefreshCw, "Refresh files")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.filter)
                                .xsmall()
                                .appearance(false)
                                .aria_label(format!("Search {project} files")),
                        ),
                    )
                    .child(small("files-new", IconName::FilePlus, "New file").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_input(InputMode::Create(CreateKind::File), window, cx)
                        }),
                    ))
                    .child(
                        small("files-new-folder", IconName::FolderPlus, "New folder").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.open_input(InputMode::Create(CreateKind::Folder), window, cx)
                            }),
                        ),
                    )
                    .child(
                        small(
                            "files-expand-all",
                            if collapses {
                                IconName::ChevronsDownUp
                            } else {
                                IconName::ChevronsUpDown
                            },
                            toggle_label,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                    ),
            )
            .children(self.render_new_entry(cx))
            .when_some(error, |this, error| {
                this.child(
                    div()
                        .id("files-error")
                        .test_support()
                        .p_4()
                        .text_xs()
                        .cursor_pointer()
                        .text_color(cx.theme().danger)
                        .child(format!("{error} Click to retry."))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            })
            .when(
                filtering && !self.searching && self.matches.len() >= SEARCH_CAP,
                |this| {
                    this.child(note(
                        "More matches available. Refine your search.".to_string(),
                    ))
                },
            )
            .when(loading, |this| {
                this.child(note("Loading files\u{2026}".to_string()))
            })
            .when(no_match, |this| {
                this.child(note("No matching files.".to_string()))
            })
            .child(
                div()
                    .id("file-tree-keys")
                    .role(Role::Tree)
                    .aria_label(format!("{project} files"))
                    .track_focus(&self.tree_focus)
                    .on_key_down(cx.listener(Self::tree_key))
                    .flex_1()
                    .min_h_0()
                    .px_1()
                    .child(
                        uniform_list(
                            "file-tree",
                            count,
                            cx.processor(move |this, range: Range<usize>, window, cx| {
                                let cursor = this
                                    .tree_focus
                                    .is_focused(window)
                                    .then(|| this.cursor_row(&rows));
                                range
                                    .map(|ix| {
                                        let cursor = cursor == Some(ix);
                                        this.render_row(&rows[ix], cursor, palette, cx)
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.tree_scroll)
                        .size_full(),
                    ),
            )
            .children(self.key_menu.as_ref().map(|(menu, at, _)| {
                deferred(
                    anchored()
                        .position(*at)
                        .snap_to_window_with_margin(px(8.))
                        .child(div().occlude().child(menu.clone())),
                )
                .with_priority(1)
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        dir
    }

    fn listings(root: &Path, rels: &[&str]) -> Listings {
        list(root, rels.iter().map(|rel| rel.to_string()).collect())
            .into_iter()
            .map(|(rel, entries)| (rel, Listing::Ready(entries.unwrap())))
            .collect()
    }

    fn labels(rows: &[Row]) -> Vec<(&str, usize)> {
        rows.iter()
            .map(|row| (row.label.as_str(), row.depth))
            .collect()
    }

    #[test]
    fn single_folders_share_a_row_and_open_together() {
        let dir = folder(&["a/b/c/one.rs", "a/b/c/two.rs", "x/y.rs", "z.txt"]);
        let shut = listings(dir.path(), &[""]);
        let mut open = HashSet::new();
        assert_eq!(
            labels(&flatten(&shut, &open)),
            [("a/b/c", 0), ("x", 0), ("z.txt", 0)]
        );
        let row = &flatten(&shut, &open)[0];
        assert_eq!(row.chain, ["a", "a/b", "a/b/c"]);
        open.extend(row.chain.iter().cloned());
        assert_eq!(
            labels(&flatten(&shut, &open)),
            [
                ("a/b/c", 0),
                ("one.rs", 1),
                ("two.rs", 1),
                ("x", 0),
                ("z.txt", 0)
            ]
        );
        open.insert("x".into());
        let rows = flatten(&shut, &open);
        assert!(rows[3].open && rows[3].loading, "x is not listed yet");
    }

    #[test]
    fn a_search_shows_its_matches_under_their_folders() {
        let found = [
            Entry {
                name: "Button.rs".into(),
                rel: "src/ui/Button.rs".into(),
                is_dir: false,
                ignored: false,
            },
            Entry {
                name: "Bar.rs".into(),
                rel: "src/Bar.rs".into(),
                is_dir: false,
                ignored: false,
            },
        ];
        let (listings, open) = match_tree(&found);
        assert_eq!(
            labels(&flatten(&listings, &open)),
            [("src", 0), ("ui", 1), ("Button.rs", 2), ("Bar.rs", 1)]
        );
    }

    #[test]
    fn ignored_folders_are_dimmed_and_stay_shut() {
        let dir = folder(&["node_modules/x/y.js", "build/out", "src/a.rs", ".gitignore"]);
        std::fs::write(dir.path().join(".gitignore"), "build\n").unwrap();
        perihelion_git::init_repository(dir.path()).unwrap();
        let rows = flatten(&listings(dir.path(), &[""]), &HashSet::new());
        let dimmed: Vec<_> = rows
            .iter()
            .filter(|row| row.entry.ignored)
            .map(|row| row.entry.name.as_str())
            .collect();
        assert_eq!(dimmed, ["build", "node_modules"]);
        let all: Vec<String> = list_all(dir.path())
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();
        assert_eq!(all, ["", "src"]);
    }

    #[gpui_kit::test]
    fn the_rows_are_laid_out_once_per_change(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = folder(&["sub/a.rs", "sub/b.rs", "c.txt"]);
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let mut draw = || {
            cx.update_window(handle.into(), |_, window, app| {
                view.update(app, |_, cx| cx.notify());
                window.render_frame(app);
            })
            .unwrap();
        };
        draw();
        let laid_out = FLATTENED.get();
        draw();
        draw();
        assert_eq!(FLATTENED.get(), laid_out, "a frame reuses the rows");
        cx.update_window(handle.into(), |_, window, app| {
            window.click("file-row-sub", app)
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(
                window.try_find("file-row-sub/a.rs").is_some(),
                "and follows"
            );
        })
        .unwrap();
        assert!(FLATTENED.get() > laid_out);
    }

    #[gpui_kit::test]
    fn the_tree_is_one_tab_stop_with_arrow_keys(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        use std::cell::RefCell;
        let dir = folder(&["sub/a.rs", "sub/b.rs", "c.txt"]);
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = opened.clone();
        let _events = cx.update(|cx| {
            cx.subscribe(&view, move |_, event: &FileExplorerEvent, _| {
                if let FileExplorerEvent::Open { rel, kept } = event {
                    log.borrow_mut().push((rel.clone(), *kept));
                }
            })
        });
        cx.run_until_parked();
        let mut press = |key: &str| {
            cx.update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                let shown = |id: &'static str| window.try_find(id).is_some();
                (shown("file-row-sub/a.rs"), shown("file-crumbs"))
            })
            .unwrap()
        };
        // Tab goes through the subheader to the tree.
        let reached = (0..8).any(|_| {
            press("tab");
            press("right").0
        });
        assert!(reached, "the first row, a folder, opens with Right");
        assert!(!press("left").0, "and shuts with Left");
        assert!(press("enter").0, "Enter opens a folder");
        press("right");
        assert!(opened.borrow().is_empty(), "moving opens nothing");
        press("space");
        assert_eq!(*opened.borrow(), [("sub/a.rs".to_string(), false)]);
        // The keyboard is still in the tree.
        press("down");
        press("enter");
        assert_eq!(opened.borrow().last().unwrap().0, "sub/b.rs");
        press("end");
        press("enter");
        assert_eq!(opened.borrow().last().unwrap().0, "c.txt");
        press("home");
        press("down");
        press("left");
        assert!(!press("left").0, "Left goes to the parent, then shuts it");
    }

    #[test]
    fn an_unreadable_folder_says_why() {
        let dir = folder(&["a.txt"]);
        let [(_, entries)] = list(&dir.path().join("a.txt"), vec![String::new()])
            .try_into()
            .unwrap();
        assert!(entries.is_err());
    }

    #[gpui_kit::test]
    fn enter_keeps_the_keyboard_without_the_side_tree(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = folder(&["a.txt"]);
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            view.update(app, |files, cx| {
                let prefs = perihelion_engine::FileViewSettings {
                    explorer_open: false,
                    ..Default::default()
                };
                files.set_prefs(prefs, cx);
                files.tree_focus.focus(window, cx);
            });
        });
        step(&|window, app| window.press("enter", app));
        step(&|_, _| {});
        step(&|window, app| window.input("X", app));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "Xx"
        );
    }

    #[gpui_kit::test]
    fn the_menu_keys_open_the_marked_rows_menu(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        let dir = folder(&["a.txt", "b.txt"]);
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            let focus = view.read(app).tree_focus.clone();
            focus.focus(window, app);
        });
        for key in ["shift-f10", "menu"] {
            step(&|window, app| window.press("down", app));
            step(&|window, app| window.press(key, app));
            step(&|window, app| {
                let focus = &view.read(app).tree_focus;
                assert!(
                    !focus.is_focused(window),
                    "{key}: the menu has the keyboard"
                );
            });
            step(&|window, app| window.press("escape", app));
            step(&|window, app| {
                assert!(view.read(app).tree_focus.is_focused(window), "{key}");
            });
        }
        // The first entry of the marked file's menu, the second row.
        step(&|window, app| window.press("shift-f10", app));
        step(&|window, app| window.press("down", app));
        step(&|window, app| window.press("enter", app));
        view.read_with(cx, |files, _| {
            assert_eq!(files.selected.as_deref(), Some("b.txt"));
        });
    }

    #[gpui_kit::test]
    fn a_files_menu_has_t3_codes_rows_first(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        let dir = folder(&["a.md"]);
        cx.update(gpui_kit::init);
        let mut view = None;
        cx.open_window(gpui_kit::size(px(900.), px(700.)), |w, cx| {
            let files = cx.new(|cx| FileExplorerView::new(dir.path().into(), vec![], w, cx));
            view = Some(files.clone());
            Root::new(files, w, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let entry = Entry {
                name: "a.md".into(),
                rel: "a.md".into(),
                is_dir: false,
                ignored: false,
            };
            let mut rows =
                crate::menus::outline(&view.read(app).row_entries(&entry, &view.downgrade()));
            // The editors are the ones this computer has.
            rows.retain(|row| !row.starts_with("Open with"));
            assert_eq!(
                rows,
                [
                    "Open in new tab",
                    "Open preview",
                    "Open",
                    REVEAL_LABEL,
                    "Download",
                    "Copy file",
                    "Copy path",
                    "Copy mention",
                    "Add to chat",
                    "---",
                    "New file",
                    "New folder",
                    "Rename",
                    "Delete",
                ]
            );
        });
    }
}
