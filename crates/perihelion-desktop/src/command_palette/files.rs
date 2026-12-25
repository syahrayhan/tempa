//! "Go to file" and "Search project contents": two modes of the palette for the
//! open chat's folder, after T3 Code's `ProjectFilePicker.tsx` and
//! `ProjectContentSearchDialog.tsx`. Git and the disk are only read off the UI
//! thread.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::{AppContext as _, Context, SharedString, Task, Window};
use perihelion_core::ThreadId;
use perihelion_git::{ContentMatches, ContentQuery, PatternError};

use super::catalog::{Row, Run};
use super::{CommandPaletteView, Group, PaletteEvent};
use crate::workspace::rank_paths_by_words;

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
}

pub(super) struct FileSearch {
    pub(super) mode: SearchMode,
    on: [bool; 3],
    /// Listed once, when the mode opens.
    files: Option<Arc<Vec<String>>>,
    /// The listing stopped at its limit.
    left_out: bool,
    /// The matches on screen answer a former query: they can't be opened.
    pub(super) stale: bool,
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

fn open_file(thread: Option<&ThreadId>, path: &str, line: Option<u32>) -> Run {
    Run::Emit(PaletteEvent::OpenFile {
        thread: thread.cloned(),
        path: path.to_string(),
        line,
    })
}

/// The bytes of `path` that the words matched: each where it stands whole, in the name
/// first, or else its letters in order.
pub(super) fn word_marks(path: &str, typed: &str) -> Vec<Range<usize>> {
    // ASCII folding keeps every byte where it is.
    let lower = path.to_ascii_lowercase();
    let name = lower.rfind('/').map_or(0, |slash| slash + 1);
    let mut marks = Vec::new();
    for word in typed.split_whitespace().map(str::to_ascii_lowercase) {
        let whole = lower[name..]
            .find(&word)
            .map(|at| name + at)
            .or_else(|| lower.find(&word));
        if let Some(at) = whole {
            marks.push(at..at + word.len());
            continue;
        }
        let mut letters = lower.char_indices();
        for wanted in word.chars() {
            if let Some((at, c)) = letters.find(|(_, c)| *c == wanted) {
                marks.push(at..at + c.len_utf8());
            }
        }
    }
    marks.sort_by_key(|mark| mark.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for mark in marks {
        match merged.last_mut() {
            Some(last) if mark.start <= last.end => last.end = last.end.max(mark.end),
            _ => merged.push(mark),
        }
    }
    merged
}

/// The marks that fall in `part` of the path, counted from its start.
fn within(marks: &[Range<usize>], part: Range<usize>) -> Vec<Range<usize>> {
    marks
        .iter()
        .filter(|mark| mark.start < part.end && mark.end > part.start)
        .map(|mark| mark.start.max(part.start) - part.start..mark.end.min(part.end) - part.start)
        .collect()
}

fn file_rows(thread: Option<&ThreadId>, paths: &[String], typed: &str) -> Vec<Row> {
    paths
        .iter()
        .map(|path| {
            let (name, folder) = split_path(path);
            let marks = word_marks(path, typed);
            let run = open_file(thread, path, None);
            let mut row = Row::new(name.to_string(), IconName::File, run);
            row.title_marks = within(&marks, path.len() - name.len()..path.len());
            row.marks = within(&marks, 0..folder.len());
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
fn match_groups(thread: Option<&ThreadId>, found: ContentMatches) -> (Vec<Group>, String) {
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
                open_file(thread, &hit.path, Some(hit.line)),
            );
            row.title_marks = hit.marks.clone();
            row.line = Some(hit.line);
            row
        });
        groups.push(Group {
            heading: format!("{name}{folder} · {}", file.len()).into(),
            rows: rows.collect(),
        });
    }
    let status = if total == 0 && found.truncated {
        "The search took too long. Try a narrower one.".to_string()
    } else if total == 0 {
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
    /// Matches of a former query wait on screen for the new ones.
    pub(super) fn stale(&self) -> bool {
        self.search.as_ref().is_some_and(|search| search.stale)
    }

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
        self.groups.clear();
        let cancel = Arc::new(AtomicBool::new(false));
        let listing = match (mode, self.folder()) {
            (SearchMode::Files, Some(folder)) => Self::list_folder(folder, cancel.clone(), cx),
            _ => Task::ready(()),
        };
        self.search = Some(FileSearch {
            mode,
            on: [false; 3],
            files: None,
            left_out: false,
            stale: false,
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
                    perihelion_git::cancellable(cancel, || perihelion_git::list_files(&folder))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(search) = &mut this.search else {
                    return;
                };
                match files {
                    Ok((files, more)) => {
                        search.left_out = more;
                        search.files = Some(Arc::new(files));
                    }
                    Err(_) => search.files = Some(Arc::default()),
                }
                // Nothing was listed until now, so no highlighted row moves.
                this.rebuild(cx);
                cx.notify();
            });
        })
    }

    /// The files that answer what is typed, from the listing held in memory. Ranking
    /// a large listing is slow, so it runs off the UI thread.
    pub(super) fn rebuild_search(&mut self, typed: &str, cx: &mut Context<Self>) {
        let has_folder = self.context.folder.is_some();
        let Some(search) = &mut self.search else {
            return;
        };
        let typed = typed.trim().to_string();
        let files = search.files.clone();
        // The rows of a former query stay until the next ones arrive.
        search.stale = has_folder
            && !typed.is_empty()
            && (search.mode == SearchMode::Contents || files.is_some());
        if !search.stale {
            self.groups.clear();
        }
        if !has_folder {
            search.status = NO_FOLDER.into();
            return;
        }
        if search.mode != SearchMode::Files {
            return;
        }
        let Some(files) = files else {
            search.status = "Searching workspace files…".into();
            return;
        };
        if typed.is_empty() {
            self._search_task = Task::ready(());
            let paths: Vec<_> = files.iter().take(FILE_ROWS).cloned().collect();
            return self.show_files(&paths, &typed);
        }
        let revision = self.search_revision;
        self._search_task = cx.spawn(async move |this, cx| {
            let (paths, typed) = cx
                .background_spawn(
                    async move { (rank_paths_by_words(&files, &typed, FILE_ROWS), typed) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_revision != revision {
                    return;
                }
                this.show_files(&paths, &typed);
                cx.notify();
            });
        });
    }

    /// Puts the files found on screen, with what there is to say about them.
    fn show_files(&mut self, paths: &[String], typed: &str) {
        let heading = self.project_name();
        let rows = file_rows(self.context.thread.as_ref(), paths, typed);
        let Some(search) = &mut self.search else {
            return;
        };
        search.stale = false;
        let left_out = if search.left_out {
            let listed = perihelion_git::MAX_FILES / 1000;
            format!("Only {listed},000 files are listed; the rest are left out.")
        } else {
            String::new()
        };
        let listed_none = search.files.as_ref().is_none_or(|files| files.is_empty());
        let none = match (paths.is_empty(), listed_none) {
            (false, _) => "",
            (true, false) => "No matching files.",
            (true, true) => "No files found.",
        };
        search.status = format!("{none} {left_out}").trim().to_string().into();
        // Enter pressed over the rows that are replaced is not for these.
        self.enter_armed = None;
        self.groups.clear();
        if !rows.is_empty() {
            self.groups.push(Group { heading, rows });
        }
    }

    /// Asks git for the lines that match, stopping the search before this one.
    pub(super) fn search_contents(&mut self, cx: &mut Context<Self>) {
        let folder = self.folder();
        // Spaces are part of what is searched; a blank query is none.
        let text = self.query.read(cx).value().to_string();
        let revision = self.search_revision;
        let (Some(search), Some(folder)) = (&mut self.search, folder) else {
            return;
        };
        if search.mode != SearchMode::Contents {
            // The file ranking owns the task.
            return;
        }
        self._search_task = Task::ready(());
        search.cancel.store(true, Ordering::Relaxed);
        search.cancel = Arc::new(AtomicBool::new(false));
        if text.trim().is_empty() {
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
                search.stale = false;
                this.enter_armed = None;
                match found {
                    Ok(found) => {
                        let thread = this.context.thread.as_ref();
                        let (groups, status) = match_groups(thread, found);
                        search.status = status.into();
                        this.groups = groups;
                    }
                    Err(error) => {
                        let pattern = perihelion_git::pattern_error(&error).filter(|_| regex);
                        search.status = match pattern {
                            Some(PatternError::Invalid) => "Invalid regular expression",
                            Some(PatternError::TooCostly) => {
                                "This regular expression takes too long to match."
                            }
                            Some(PatternError::Unsupported) => {
                                "This Git can't search with regular expressions."
                            }
                            None => "Couldn't search this folder. Try again.",
                        }
                        .into();
                        this.groups.clear();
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
) -> perihelion_git::Result<ContentMatches> {
    perihelion_git::cancellable(cancel, || perihelion_git::search_contents(folder, query))
}
