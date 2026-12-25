//! "Go to file" and "Search project contents": two modes of the palette for the
//! open chat's folder, after T3 Code's `ProjectFilePicker.tsx` and
//! `ProjectContentSearchDialog.tsx`. Git and the disk are only read off the UI
//! thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::{AppContext as _, Context, SharedString, Task, Window};
use tempa_git::{ContentMatches, ContentQuery};

use super::catalog::{Row, Run};
use super::{CommandPaletteView, Group, PaletteEvent};
use crate::workspace::rank_paths;

/// Files listed at most, as T3 Code's picker.
const FILE_ROWS: usize = 200;
/// Typing pauses this long before the contents are searched.
pub(super) const DEBOUNCE: Duration = Duration::from_millis(100);
const NO_FOLDER: &str = "Open a project to search its files.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    Files,
    Contents,
}

/// What narrows a content search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Toggle {
    Case,
    Word,
    Regex,
}

impl Toggle {
    pub(super) const ALL: [Self; 3] = [Self::Case, Self::Word, Self::Regex];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Case => "Aa",
            Self::Word => "ab",
            Self::Regex => ".*",
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Case => "Match case",
            Self::Word => "Match whole word",
            Self::Regex => "Use regular expression",
        }
    }

    /// Pressed with Alt, as the field keeps the focus.
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Case => "c",
            Self::Word => "w",
            Self::Regex => "r",
        }
    }
}

pub(super) struct FileSearch {
    pub(super) mode: SearchMode,
    on: [bool; 3],
    /// Listed once, when the mode opens.
    files: Option<Arc<Vec<String>>>,
    /// What is happening, or why nothing is listed.
    pub(super) status: SharedString,
    /// Stops the git command in flight.
    cancel: Arc<AtomicBool>,
    _listing: Task<()>,
}

impl FileSearch {
    pub(super) fn is_on(&self, toggle: Toggle) -> bool {
        self.on[toggle as usize]
    }
}

impl Drop for FileSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A path's last part, and the folders before it.
fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/')
        .map_or((path, ""), |(folder, name)| (name, folder))
}

fn open_file(path: &str, line: Option<u32>) -> Run {
    Run::Emit(PaletteEvent::OpenFile {
        path: path.to_string(),
        line,
    })
}

fn file_rows(paths: &[String]) -> Vec<Row> {
    paths
        .iter()
        .map(|path| {
            let (name, folder) = split_path(path);
            let row = Row::new(name.to_string(), IconName::File, open_file(path, None));
            if folder.is_empty() {
                row
            } else {
                row.detail(folder.to_string())
            }
        })
        .collect()
}

fn count(n: usize, more: bool, one: &str) -> String {
    let plus = if more { "+" } else { "" };
    let s = if n == 1 && !more { "" } else { "s" };
    format!("{n}{plus} {one}{s}")
}

/// Matches grouped by file, and the line that counts them.
fn match_groups(found: ContentMatches) -> (Vec<Group>, String) {
    let total = found.matches.len();
    let mut groups = Vec::new();
    for file in found.matches.chunk_by(|a, b| a.path == b.path) {
        let (name, folder) = split_path(&file[0].path);
        let folder = if folder.is_empty() {
            String::new()
        } else {
            format!(" · {folder}")
        };
        let rows = file.iter().map(|hit| {
            let mut row = Row::new(
                hit.text.clone(),
                IconName::File,
                open_file(&hit.path, Some(hit.line)),
            );
            row.marks = hit.marks.clone();
            row.line = Some(hit.line);
            row
        });
        groups.push(Group {
            heading: format!("{name}{folder} · {}", file.len()).into(),
            rows: rows.collect(),
        });
    }
    let status = if total == 0 {
        "No results found.".to_string()
    } else {
        format!(
            "{} in {}",
            count(total, found.truncated, "result"),
            count(groups.len(), false, "file")
        )
    };
    (groups, status)
}

impl CommandPaletteView {
    pub(crate) fn search_mode(&self) -> Option<SearchMode> {
        self.search.as_ref().map(|search| search.mode)
    }

    fn folder(&self) -> Option<PathBuf> {
        self.context.folder.as_ref().map(|(path, _)| path.clone())
    }

    fn project_name(&self) -> SharedString {
        self.context
            .folder
            .as_ref()
            .map_or_else(|| "project".into(), |(_, name)| name.clone())
    }

    /// Turns the palette into "Go to file" or the content search.
    pub(crate) fn show_search(
        &mut self,
        mode: SearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.list.is_none() && self.search.is_none() {
            self.former = self.query.read(cx).value().to_string();
        }
        self.list = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let listing = match (mode, self.folder()) {
            (SearchMode::Files, Some(folder)) => Self::list_folder(folder, cancel.clone(), cx),
            _ => Task::ready(()),
        };
        self.search = Some(FileSearch {
            mode,
            on: [false; 3],
            files: None,
            status: SharedString::default(),
            cancel,
            _listing: listing,
        });
        let placeholder: SharedString = match mode {
            SearchMode::Files => "Search files…".into(),
            SearchMode::Contents => format!("Search in {}", self.project_name()).into(),
        };
        self.set_query("", placeholder, window, cx);
    }

    fn list_folder(folder: PathBuf, cancel: Arc<AtomicBool>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_spawn(async move {
                    tempa_git::cancellable(cancel, || tempa_git::list_files(&folder))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(search) = &mut this.search else {
                    return;
                };
                match files {
                    Ok((files, _)) => search.files = Some(Arc::new(files)),
                    Err(_) => search.files = Some(Arc::default()),
                }
                // Nothing was listed until now, so no highlighted row moves.
                this.rebuild(cx);
                cx.notify();
            });
        })
    }

    /// The files that answer what is typed, from the listing held in memory.
    pub(super) fn rebuild_search(&mut self, typed: &str) {
        let heading = self.project_name();
        let has_folder = self.context.folder.is_some();
        let Some(search) = &mut self.search else {
            return;
        };
        self.groups.clear();
        if !has_folder {
            search.status = NO_FOLDER.into();
            return;
        }
        if search.mode != SearchMode::Files {
            return;
        }
        let Some(files) = &search.files else {
            search.status = "Searching workspace files…".into();
            return;
        };
        let typed = typed.trim();
        let paths = if typed.is_empty() {
            files.iter().take(FILE_ROWS).cloned().collect()
        } else {
            rank_paths(files, typed, FILE_ROWS)
        };
        search.status = match (paths.is_empty(), files.is_empty()) {
            (false, _) => SharedString::default(),
            (true, false) => "No matching files.".into(),
            (true, true) => "No files found.".into(),
        };
        if !paths.is_empty() {
            self.groups.push(Group {
                heading,
                rows: file_rows(&paths),
            });
        }
    }

    /// Asks git for the lines that match, stopping the search before this one.
    pub(super) fn search_contents(&mut self, cx: &mut Context<Self>) {
        self._search_task = Task::ready(());
        let folder = self.folder();
        let text = self.query.read(cx).value().trim().to_string();
        let revision = self.search_revision;
        let (Some(search), Some(folder)) = (&mut self.search, folder) else {
            return;
        };
        if search.mode != SearchMode::Contents {
            return;
        }
        search.cancel.store(true, Ordering::Relaxed);
        search.cancel = Arc::new(AtomicBool::new(false));
        if text.is_empty() {
            search.status = "Type to search across your project.".into();
            return;
        }
        search.status = "Searching…".into();
        let cancel = search.cancel.clone();
        let [case_sensitive, whole_word, regex] = search.on;
        self._search_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let found = cx
                .background_spawn(async move {
                    let query = ContentQuery {
                        text: &text,
                        case_sensitive,
                        whole_word,
                        regex,
                    };
                    search_folder(&folder, query, cancel)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_revision != revision {
                    return;
                }
                let Some(search) = &mut this.search else {
                    return;
                };
                match found {
                    Ok(found) => {
                        let (groups, status) = match_groups(found);
                        search.status = status.into();
                        this.groups = groups;
                    }
                    Err(error) => {
                        search.status = if regex && tempa_git::pattern_error(&error).is_some() {
                            "Invalid regular expression".into()
                        } else {
                            "Couldn't search this folder. Try again.".into()
                        };
                    }
                }
                cx.notify();
            });
        });
    }

    pub(super) fn toggle(&mut self, toggle: Toggle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        search.on[toggle as usize] ^= true;
        self.query.update(cx, |query, cx| query.focus(window, cx));
        self.run_search(cx);
    }
}

fn search_folder(
    folder: &Path,
    query: ContentQuery,
    cancel: Arc<AtomicBool>,
) -> tempa_git::Result<ContentMatches> {
    tempa_git::cancellable(cancel, || tempa_git::search_contents(folder, query))
}
