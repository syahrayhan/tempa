//! Global command palette and search overlay (`Cmd+K` / `Ctrl+K`).
//!
//! Commands, lists that open inside, projects, settings and chats ranked as
//! typed (see [`perihelion_engine::palette_search`]), then full-text matches from
//! chats and memories via [`Engine::search`].

mod catalog;
mod files;
mod view;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable as _, Global, KeyBinding, NoAction, ScrollHandle, SharedString, Subscription, Task,
    Window,
};
use perihelion_core::{ItemId, Memory, ProjectId, ThreadId, now_ms};
use perihelion_engine::Engine;
use perihelion_engine::palette_search::{
    Query, SearchMatch, rank_groups, score_terms, score_thread,
};

use catalog::{Catalog, Item, List, Row, Run};
use files::FileSearch;
pub use files::SearchMode;

use crate::settings_view::SettingKey;

const PALETTE_CONTEXT: &str = "PerihelionCommandPalette";
/// The card's size at most, as T3 Code's.
pub(crate) const PALETTE_WIDTH: f32 = 576.;
pub(crate) const PALETTE_HEIGHT: f32 = 420.;
/// Chats listed before anything is typed.
const RECENT: usize = 12;
/// Rows of chats at most, and of the other groups beside matching chats.
const THREADS: usize = 20;
const SECONDARY: usize = 3;

pub(crate) fn init(cx: &mut App) {
    // These keys belong to the palette's single-line input while it's open.
    // Mask the normal Input actions in this scope so the raw handlers can see
    // key repeats and key releases. Editing shortcuts keep their usual bindings.
    cx.bind_keys(
        ["up", "down", "enter", "escape", "tab", "shift-tab"]
            .into_iter()
            .map(|key| KeyBinding::new(key, NoAction, Some("PerihelionCommandPalette > Input"))),
    );
}

/// Ways to add a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddSource {
    Folder,
    New,
    Clone,
}

/// What the workspace has open when the palette opens.
#[derive(Clone, Debug, Default)]
pub struct PaletteContext {
    pub project: Option<ProjectId>,
    pub thread: Option<ThreadId>,
    /// The open chat is working, so it can't move to another project.
    pub busy: bool,
    /// Settings lies over the chat.
    pub settings: bool,
    /// The composer has text a link can carry.
    pub written: bool,
    /// The sidebar groups chats by project.
    pub grouped: bool,
    /// The open chat has subagents, or is one.
    pub subagents: bool,
    /// Pop-out windows are switched on.
    pub popout: bool,
    /// Whether the open chat is unread; `None` when that can't be changed.
    pub unread: Option<bool>,
    pub browser: bool,
    /// The open chat's folder, and its project's name.
    pub folder: Option<(PathBuf, SharedString)>,
}

/// Actions emitted when the user picks an entry in [`CommandPaletteView`].
#[derive(Clone, Debug)]
pub enum PaletteEvent {
    Close,
    OpenThread(ThreadId),
    /// Opens the chat on the message that matched.
    OpenThreadAt {
        thread: ThreadId,
        item: ItemId,
        term: String,
    },
    /// The project's latest chat, or a new one.
    OpenProject(ProjectId),
    OpenSetting(SettingKey),
    NewChat,
    NewChatIn(ProjectId),
    AddProjectFrom(AddSource),
    PublishRepository,
    NewScratchChat,
    /// A chat in which an agent looks into a problem with the app.
    TriageIssue,
    /// The list of workflow and scheduled task runs.
    OpenWorkflows,
    /// The action of the open chat's project with this id.
    RunAction(String),
    InitializeGit(ThreadId),
    /// `None` moves the chat out of every project.
    MoveTo(ThreadId, Option<ProjectId>),
    /// The palette stays open.
    PinProject(ProjectId, bool),
    ProjectSettings(ProjectId),
    FindInThread,
    FindOnPage,
    CopyChatLink,
    /// The composer's text as a link; with its repository and model too.
    CopyPromptLink(bool),
    ToggleThreadGrouping,
    ToggleThemeEditor,
    PopOut,
    ShowSubagents,
    /// A file of the open chat's folder, on a line when the contents matched.
    OpenFile {
        thread: Option<ThreadId>,
        path: String,
        line: Option<u32>,
    },
    /// `true` moves to the next area.
    FocusArea(bool),
    RegenerateTitle(ThreadId),
    ToggleRead(ThreadId),
    ToggleTerminal,
    ToggleFileExplorer,
    ToggleBrowser,
    ToggleSideChat,
    ToggleSidebar,
    OpenReview,
    OpenPrs,
    OpenIssues,
    OpenUsage,
    OpenDevices,
    OpenPreview,
    DelegateSubagent,
    /// The open chat's agent starts again with the next message.
    RestartAgentSession,
    OpenMemory,
    OpenSettings,
    ToggleAppearance,
    /// `None` follows the system; otherwise whether to be dark.
    SetAppearance(Option<bool>),
    SetTheme(String),
    OpenOnboarding,
    RunWorkflow(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SearchState {
    #[default]
    Ready,
    Loading,
    Failed,
}

impl SearchState {
    fn message(self, has_results: bool, actions_only: bool) -> &'static str {
        match self {
            Self::Loading => "Searching messages and memories…",
            Self::Failed => "Couldn't search all messages and memories. Try again.",
            Self::Ready if !has_results && actions_only => "No matching actions.",
            Self::Ready if !has_results => "No matching commands, projects, or chats.",
            Self::Ready => "",
        }
    }
}

struct Group {
    heading: SharedString,
    rows: Vec<Row>,
}

/// The groups that arrive after the others.
const IN_MESSAGES: &str = "In messages";
const MEMORY: &str = "Memory";

/// The chats as the palette last read them, to show at once when it opens again.
#[derive(Default)]
struct KnownChats(Arc<Vec<catalog::Chat>>);

impl Global for KnownChats {}

/// A message match with the words marked, on one line.
pub(crate) fn marked(snippet: &str) -> (String, Vec<std::ops::Range<usize>>) {
    let mut text = String::new();
    let mut marks = Vec::new();
    let mut start = None;
    let flat = snippet.replace(['\n', '\r', '\t'], " ");
    let mut rest = flat.as_str();
    while let Some(at) = rest.find('<') {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("<mark>") {
            start = Some(text.len());
            rest = after;
        } else if let Some(after) = rest.strip_prefix("</mark>") {
            marks.extend(start.take().map(|start| start..text.len()));
            rest = after;
        } else {
            text.push('<');
            rest = &rest[1..];
        }
    }
    text.push_str(rest);
    (text, marks)
}

/// Interactive command palette and FTS5 search view.
pub struct CommandPaletteView {
    engine: Engine,
    context: PaletteContext,
    query: Entity<InputState>,
    catalog: Catalog,
    /// The list open inside, and what was typed before it.
    list: Option<List>,
    former: String,
    /// "Go to file" or the content search, when one of them is open.
    search: Option<FileSearch>,
    /// What is on screen; Enter acts on exactly these.
    groups: Vec<Group>,
    search_state: SearchState,
    selected: usize,
    scroll: ScrollHandle,
    /// The row under Enter when it was pressed.
    enter_armed: Option<usize>,
    activated: bool,
    memory_count: usize,
    /// Message matches in chats that are not in the list yet.
    unplaced: Vec<perihelion_engine::SearchHit>,
    /// Bumped by every search; older answers are dropped.
    search_revision: u64,
    _search_task: Task<()>,
    _chats_task: Task<()>,
    /// The search field with its buttons: Tab stays inside.
    field: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for CommandPaletteView {}

impl CommandPaletteView {
    #[cfg(test)]
    pub(crate) fn typed(&self, cx: &App) -> String {
        self.query.read(cx).value().to_string()
    }

    pub fn new(
        engine: Engine,
        project_id: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let context = PaletteContext {
            project: project_id,
            ..Default::default()
        };
        Self::with_context(engine, context, window, cx)
    }

    pub fn with_context(
        engine: Engine,
        context: PaletteContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search commands, projects, and chats…")
        });
        query.read(cx).focus_handle(cx).focus(window, cx);

        let sub = cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_search(cx);
            }
        });

        let known = cx.default_global::<KnownChats>().0.clone();
        let catalog = Catalog::load(&engine, &context, known, cx);
        let mut this = Self {
            engine,
            context,
            query,
            catalog,
            list: None,
            former: String::new(),
            search: None,
            groups: Vec::new(),
            search_state: SearchState::default(),
            selected: 0,
            scroll: ScrollHandle::new(),
            enter_armed: None,
            activated: false,
            memory_count: 0,
            unplaced: Vec::new(),
            search_revision: 0,
            _search_task: Task::ready(()),
            _chats_task: Task::ready(()),
            field: cx.focus_handle(),
            _subscriptions: vec![sub],
        };
        this.rebuild(cx);
        this.load_chats(cx);
        this
    }

    /// Reads the chats in the background and puts them in place of the known ones.
    fn load_chats(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let context = self.context.clone();
        self._chats_task = cx.spawn(async move |this, cx| {
            let chats = cx
                .background_spawn(async move { Arc::new(catalog::chats(&engine, &context)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                cx.set_global(KnownChats(chats.clone()));
                this.catalog.chats = chats;
                if this.search.is_none() {
                    this.refresh(true, cx);
                    this.place_unplaced();
                }
            });
        });
    }

    /// Ranks again without starting over: late matches and the highlight stay. With
    /// `hold`, rows that would change under the highlight are left as they are, and
    /// the next key shows the new ones.
    fn refresh(&mut self, hold: bool, cx: &mut Context<Self>) {
        let highlighted = self.row(self.selected).map(Row::label);
        let shown = std::mem::take(&mut self.groups);
        self.rebuild(cx);
        let late = |group: &Group| group.heading == IN_MESSAGES || group.heading == MEMORY;
        let fresh = self.groups.len();
        let mut shown = shown;
        self.groups
            .extend(shown.extract_if(.., |group| late(group)));
        if hold && highlighted.is_some() && self.row(self.selected).map(Row::label) != highlighted {
            let late = self.groups.split_off(fresh);
            shown.extend(late);
            self.groups = shown;
        }
        self.selected = self.selected.min(self.row_count().saturating_sub(1));
        cx.notify();
    }

    /// Turns the palette into the theme picker.
    pub(crate) fn show_themes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_list(List::Themes, window, cx);
    }

    /// Turns the palette into the list of projects a new chat can start in.
    pub(crate) fn show_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_list(List::Projects, window, cx);
    }

    fn open_list(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        // Over a file search the first page's query is kept already.
        if self.search.take().is_none() && self.list.is_none() {
            self.former = self.query.read(cx).value().to_string();
        }
        self.list = Some(list);
        self.set_query("", list.placeholder(), window, cx);
    }

    /// Back to the first page, with what was typed there.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let searching = self.search.take().is_some();
        if self.list.take().is_none() && !searching {
            return;
        }
        let former = std::mem::take(&mut self.former);
        self.set_query(&former, "Search commands, projects, and chats…", window, cx);
    }

    fn set_query(
        &mut self,
        text: &str,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.to_string();
        let placeholder = placeholder.into();
        self.query.update(cx, |query, cx| {
            query.set_value(text, window, cx);
            query.set_placeholder(placeholder, window, cx);
            query.focus(window, cx);
        });
        self.run_search(cx);
    }

    /// Sets a project's pin in the rows, after the workspace saved it.
    pub(crate) fn pinned(&mut self, context: PaletteContext, cx: &mut Context<Self>) {
        self.context = context;
        let known = self.catalog.chats.clone();
        self.catalog = Catalog::load(&self.engine, &self.context, known, cx);
        self.refresh(false, cx);
        self.load_chats(cx);
    }

    fn row_count(&self) -> usize {
        self.groups.iter().map(|group| group.rows.len()).sum()
    }

    fn row(&self, index: usize) -> Option<&Row> {
        self.groups.iter().flat_map(|group| &group.rows).nth(index)
    }

    fn actions_only(&self, cx: &App) -> bool {
        self.list.is_none()
            && self.search.is_none()
            && self.query.read(cx).value().trim_start().starts_with('>')
    }

    /// Ranks what is known against what is typed. Message matches come later.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let typed = self.query.read(cx).value().to_string();
        if self.search.is_some() {
            return self.rebuild_search(&typed, cx);
        }
        let actions_only = self.actions_only(cx);
        let typed = if actions_only {
            &typed.trim_start()[1..]
        } else {
            typed.as_str()
        };
        let query = Query::new(typed);
        let rows = |items: &[Item]| {
            items
                .iter()
                .map(|item| item.row.clone())
                .collect::<Vec<_>>()
        };
        let mut groups = Vec::new();
        match (self.list, &query) {
            (Some(list), None) => groups.push(Group {
                heading: list.heading().into(),
                rows: rows(self.items(list)),
            }),
            (Some(list), Some(query)) => {
                let items = self.items(list);
                for (_, ranked) in rank_groups(&[(items.len(), usize::MAX)], |_, row, typos| {
                    score_terms(query, &items[row].terms, typos)
                }) {
                    groups.push(Group {
                        heading: list.heading().into(),
                        rows: ranked
                            .iter()
                            .map(|(at, _)| items[*at].row.clone())
                            .collect(),
                    });
                }
                // A list without a match searches everything, as T3 Code does.
                if groups.is_empty() {
                    groups = self.ranked(query, false);
                }
            }
            (None, None) => {
                groups.push(Group {
                    heading: "Actions".into(),
                    rows: rows(&self.catalog.actions),
                });
                if !actions_only {
                    groups.push(Group {
                        heading: "Recent Threads".into(),
                        rows: self
                            .catalog
                            .chats
                            .iter()
                            .take(RECENT)
                            .map(|chat| chat.row.clone())
                            .collect(),
                    });
                }
            }
            (None, Some(query)) => groups = self.ranked(query, actions_only),
        }
        groups.retain(|group| !group.rows.is_empty());
        self.groups = groups;
    }

    fn items(&self, list: List) -> &[Item] {
        let at = List::ALL
            .iter()
            .position(|other| *other == list)
            .unwrap_or(0);
        &self.catalog.lists[at]
    }

    /// The first page's groups for a query, in the order of their best match.
    fn ranked(&self, query: &Query, actions_only: bool) -> Vec<Group> {
        let catalog = &self.catalog;
        let searched: [(&'static str, &[Item]); 4] = [
            ("Actions", &catalog.actions),
            ("Suggestions", &catalog.suggestions),
            ("Projects", &catalog.projects),
            ("Settings", &catalog.settings),
        ];
        // Chats come after suggestions, as what people search for most.
        const CHATS: usize = 2;
        let now = now_ms();
        let count = |group: usize| {
            let items = |at: usize| searched[at].1.len();
            match group {
                CHATS => catalog.chats.len(),
                0 | 1 => items(group),
                _ => items(group - 1),
            }
        };
        let groups = if actions_only { 1 } else { 5 };
        let sizes: Vec<_> = (0..groups)
            .map(|group| (count(group), usize::MAX))
            .collect();
        let score = |group: usize, row: usize, typos: bool| -> Option<SearchMatch> {
            match group {
                CHATS => score_thread(query, &catalog.chats[row].subject, now, typos),
                0 | 1 => score_terms(query, &searched[group].1[row].terms, typos),
                _ => score_terms(query, &searched[group - 1].1[row].terms, typos),
            }
        };
        let ranked = rank_groups(&sizes, score);
        let has_chats = ranked.iter().any(|(group, _)| *group == CHATS);
        ranked
            .into_iter()
            .map(|(group, rows)| {
                let limit = match group {
                    CHATS => THREADS,
                    // Suggestions.
                    1 => SECONDARY,
                    _ if has_chats => SECONDARY,
                    _ => usize::MAX,
                };
                let rows = rows.into_iter().take(limit).map(|(at, _)| match group {
                    CHATS => catalog.chats[at].row.clone(),
                    0 | 1 => searched[group].1[at].row.clone(),
                    _ => searched[group - 1].1[at].row.clone(),
                });
                Group {
                    heading: match group {
                        CHATS => "Threads",
                        0 | 1 => searched[group].0,
                        _ => searched[group - 1].0,
                    }
                    .into(),
                    rows: rows.collect(),
                }
            })
            .collect()
    }

    /// Ranks again and starts over at the first row, then asks for message
    /// and memory matches when the query is long enough.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.search_revision += 1;
        self.selected = 0;
        self.scroll.set_offset(Default::default());
        self.enter_armed = None;
        self.memory_count = 0;
        self.unplaced.clear();
        // Rebuilding drops the older message matches, which must be neither
        // visible nor actionable while newer ones load.
        self.rebuild(cx);
        if self.search.is_some() {
            self.search_state = SearchState::Ready;
            self.search_contents(cx);
            cx.notify();
            return;
        }
        let revision = self.search_revision;
        let text = self.query.read(cx).value().trim().to_string();
        if self.list.is_some() || text.starts_with('>') || text.chars().take(2).count() < 2 {
            self.search_state = SearchState::Ready;
            self._search_task = Task::ready(());
            cx.notify();
            return;
        }
        self.search_state = SearchState::Loading;
        let engine = self.engine.clone();
        let project_id = self.context.project.clone();
        self._search_task = cx.spawn(async move |this, cx| {
            let (hits, memories) = cx
                .background_spawn(async move {
                    (
                        engine.search_messages(&text, 12, |_| true),
                        engine.search_memories(&text, project_id.as_ref(), 8),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_revision != revision {
                    return;
                }
                this.search_state = if hits.is_ok() && memories.is_ok() {
                    SearchState::Ready
                } else {
                    SearchState::Failed
                };
                this.append(hits.unwrap_or_default(), memories.unwrap_or_default());
                cx.notify();
            });
        });
        cx.notify();
    }

    /// The row of a message match, when its chat is known.
    fn message_row(&self, hit: &perihelion_engine::SearchHit) -> Option<Row> {
        let chat = self
            .catalog
            .chats
            .iter()
            .find(|chat| chat.id == hit.item.thread_id)?;
        let (snippet, marks) = marked(&hit.snippet);
        let term = marks
            .first()
            .map(|mark| snippet[mark.clone()].to_string())
            .unwrap_or_default();
        let mut row = chat.row.clone();
        row.detail = Some(snippet.into());
        row.marks = marks;
        row.run = Run::Emit(PaletteEvent::OpenThreadAt {
            thread: hit.item.thread_id.clone(),
            item: hit.item.id.clone(),
            term,
        });
        Some(row)
    }

    /// Shows the matches that waited for the chat list, at the end, so no row moves.
    fn place_unplaced(&mut self) {
        let mut rows = Vec::new();
        for hit in std::mem::take(&mut self.unplaced) {
            match self.message_row(&hit) {
                Some(row) => rows.push(row),
                None => self.unplaced.push(hit),
            }
        }
        match self.groups.last_mut() {
            _ if rows.is_empty() => {}
            Some(last) if last.heading == IN_MESSAGES => last.rows.extend(rows),
            _ => self.groups.push(Group {
                heading: IN_MESSAGES.into(),
                rows,
            }),
        }
    }

    /// Adds late matches below everything, so no row moves.
    fn append(&mut self, hits: Vec<perihelion_engine::SearchHit>, memories: Vec<Memory>) {
        let mut messages = Vec::new();
        for hit in hits {
            match self.message_row(&hit) {
                Some(row) => messages.push(row),
                None => self.unplaced.push(hit),
            }
        }
        self.memory_count = memories.len();
        let memories: Vec<Row> = memories
            .into_iter()
            .map(|memory| {
                Row::new(
                    format!("Memory: {}", memory.text.replace('\n', " ")),
                    gpui_kit::assets::IconName::Database,
                    Run::Emit(PaletteEvent::OpenMemory),
                )
            })
            .collect();
        for (heading, rows) in [(IN_MESSAGES, messages), (MEMORY, memories)] {
            if !rows.is_empty() {
                self.groups.push(Group {
                    heading: heading.into(),
                    rows,
                });
            }
        }
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        self.enter_armed = None;
        if self.stale() {
            return;
        }
        let count = self.row_count();
        if count == 0 {
            return;
        }
        self.selected = if down {
            (self.selected + 1) % count
        } else {
            self.selected.checked_sub(1).unwrap_or(count - 1)
        };
        self.reveal_selected();
        cx.notify();
    }

    /// The list's children are headings and rows.
    fn reveal_selected(&mut self) {
        let mut child = 0;
        let mut row = 0;
        for group in &self.groups {
            child += 1;
            if self.selected < row + group.rows.len() {
                let at = child + self.selected - row;
                // The first row of a group keeps its heading in view.
                self.scroll
                    .scroll_to_item(if self.selected == row { at - 1 } else { at });
                return;
            }
            row += group.rows.len();
            child += group.rows.len();
        }
    }

    fn activate(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        if self.activated || self.stale() {
            return;
        }
        let event = match row.run {
            // The palette stays open, and keeps working.
            Run::Emit(event @ PaletteEvent::PinProject(..)) => return cx.emit(event),
            Run::Open(list) => return self.open_list(list, window, cx),
            Run::Search(mode) => return self.show_search(mode, window, cx),
            Run::Emit(event) => event,
            Run::Link(url) => {
                cx.open_url(&url);
                PaletteEvent::Close
            }
        };
        self.finish(event, cx);
    }

    fn finish(&mut self, event: PaletteEvent, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.activated, true) {
            cx.emit(event);
        }
    }

    /// Pins or unpins the highlighted project.
    fn toggle_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some((project, pinned)) = self.row(index).and_then(|row| row.pin.clone()) {
            cx.emit(PaletteEvent::PinProject(project, !pinned));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::catalog::{jira_url, linear_url};
    use super::*;

    use gpui_kit::{
        InputEvent as _, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton,
        MouseDownEvent, MouseUpEvent, Render, Role, TestAppContext, base::Root, px, size,
        test::TestWindowExt as _,
    };
    use perihelion_core::MemoryScope;
    use std::{cell::RefCell, rc::Rc};

    struct PaletteHarness {
        view: Entity<CommandPaletteView>,
        _event: Subscription,
    }

    impl Render for PaletteHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.view.clone()
        }
    }

    #[gpui_kit::test]
    fn navigation_keeps_search_focus_scrolls_and_fires_once(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut palette = None;
        let handle = cx.open_window(size(px(480.), px(210.)), |window, app| {
            let view = app.new(|cx| CommandPaletteView::new(engine, None, window, cx));
            palette = Some(view.clone());
            let emitted = events.clone();
            let harness = app.new(|cx| PaletteHarness {
                _event: cx.subscribe(&view, move |_, _, event: &PaletteEvent, _| {
                    emitted.borrow_mut().push(event.clone());
                }),
                view,
            });
            Root::new(harness, window, app)
        });
        let palette = palette.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            let query = palette.read(app).query.clone();
            assert!(query.read(app).focus_handle(app).is_focused(window));
            let first = window.find(("palette-row", 0usize));
            assert_eq!(first.role(), Some(Role::ListBoxOption));
            assert_eq!(first.label(), Some("New chat"));
            assert_eq!(first.selected(), Some(true));
            let last = palette.read(app).row_count() - 1;
            window.press("up", app);
            assert_eq!(palette.read(app).selected, last);
            assert_eq!(window.find(("palette-row", last)).selected(), Some(true));
            assert!(palette.read(app).scroll.offset().y < px(0.));
            window.press("down", app);
            assert_eq!(window.find(("palette-row", 0usize)).selected(), Some(true));
            window.press("down", app);
            assert_eq!(window.find(("palette-row", 1usize)).selected(), Some(true));
            window.press("down", app);
            assert_eq!(window.find(("palette-row", 2usize)).selected(), Some(true));
            window.press("tab", app);
            window.press("shift-tab", app);
            assert!(query.read(app).focus_handle(app).is_focused(window));

            let enter = Keystroke::parse_with_os("enter", app.platform_info().os).unwrap();
            for held in [false, true, true] {
                window.dispatch_event(
                    KeyDownEvent {
                        keystroke: enter.clone(),
                        is_held: held,
                        prefer_character_input: false,
                    }
                    .to_platform_input(),
                    app,
                );
            }
            assert!(events.borrow().is_empty());
            window.dispatch_event(KeyUpEvent { keystroke: enter }.to_platform_input(), app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(matches!(
            events.borrow().as_slice(),
            [PaletteEvent::NewScratchChat]
        ));
        cx.update_window(handle.into(), |_, window, app| {
            window.press("enter", app);
            window.click(("palette-row", 1usize), app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(events.borrow().len(), 1);
    }

    #[gpui_kit::test]
    fn editing_a_query_never_activates_a_stale_search_hit(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project.path()).unwrap();
        engine
            .add_memory(&project.id, "stargazer", None, MemoryScope::Project, None)
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut palette = None;
        let handle = cx.open_window(size(px(480.), px(300.)), |window, app| {
            let view = app.new(|cx| CommandPaletteView::new(engine, Some(project.id), window, cx));
            palette = Some(view.clone());
            let emitted = events.clone();
            let harness = app.new(|cx| PaletteHarness {
                _event: cx.subscribe(&view, move |_, _, event: &PaletteEvent, _| {
                    emitted.borrow_mut().push(event.clone());
                }),
                view,
            });
            Root::new(harness, window, app)
        });
        let palette = palette.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.input("stargazer", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert_eq!(palette.read(app).memory_count, 1);
            assert_eq!(
                window.find(("palette-row", 0usize)).label(),
                Some("Memory: stargazer")
            );
            window.input("q", app);
        })
        .unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert_eq!(palette.read(app).memory_count, 0);
            assert!(window.try_find(("palette-row", 0usize)).is_none());
            window.press("up", app);
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(events.borrow().is_empty());
        cx.update_window(handle.into(), |_, window, app| {
            assert_eq!(palette.read(app).search_state, SearchState::Ready);
            window.press("escape", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(matches!(events.borrow().as_slice(), [PaletteEvent::Close]));
    }

    fn labels(palette: &CommandPaletteView) -> Vec<String> {
        palette
            .groups
            .iter()
            .flat_map(|group| &group.rows)
            .map(Row::label)
            .collect()
    }

    type Opened = (
        Entity<CommandPaletteView>,
        gpui_kit::AnyWindowHandle,
        Rc<RefCell<Vec<PaletteEvent>>>,
        [tempfile::TempDir; 2],
    );

    /// A palette over a project with two chats, in a window of its own.
    fn opened(cx: &mut TestAppContext) -> Opened {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        for title in ["Fix sidebar lag", "Sidebar colours"] {
            engine
                .create_thread(
                    &project.id,
                    title,
                    perihelion_engine::Isolation::ProjectRoot,
                )
                .unwrap();
        }
        engine
            .add_custom_theme(perihelion_engine::CustomTheme {
                name: "Ink".into(),
                dark: Some(Default::default()),
                ..Default::default()
            })
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut view = None;
        let handle = cx.open_window(size(px(640.), px(600.)), |window, app| {
            let palette =
                app.new(|cx| CommandPaletteView::new(engine, Some(project.id.clone()), window, cx));
            view = Some(palette.clone());
            let emitted = events.clone();
            let harness = app.new(|cx| PaletteHarness {
                _event: cx.subscribe(&palette, move |_, _, event: &PaletteEvent, _| {
                    emitted.borrow_mut().push(event.clone());
                }),
                view: palette,
            });
            Root::new(harness, window, app)
        });
        // The chats are read in the background.
        cx.run_until_parked();
        (view.unwrap(), handle.into(), events, [data, folder])
    }

    #[gpui_kit::test]
    fn the_lists_mark_what_is_in_use(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update_window(window, |_, window, app| {
            view.update(app, |palette, cx| palette.show_themes(window, cx));
            window.input("ink", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            assert_eq!(labels(view.read(app)), ["Ink, For dark mode"]);
            view.update(app, |palette, cx| {
                palette.open_list(List::Appearance, window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            // New settings follow the system's appearance.
            assert_eq!(labels(view.read(app)), ["System, Current", "Light", "Dark"]);
        });
    }

    #[gpui_kit::test]
    fn a_list_opens_inside_and_backspace_returns_to_what_was_typed(cx: &mut TestAppContext) {
        let (view, window, events, _dirs) = opened(cx);
        cx.update_window(window, |_, window, app| window.input("new chat in", app))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(labels(view.read(app))[0].starts_with("New chat in…"));
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(view.read(app).list, Some(List::Projects));
            assert!(labels(view.read(app))[0].contains(", Current · "));
            window.press("backspace", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(view.read(app).list, None);
            assert_eq!(view.read(app).query.read(app).value(), "new chat in");
        })
        .unwrap();
        assert!(events.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn chats_and_list_options_answer_from_the_first_page(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update(|app| {
            let all = labels(view.read(app));
            assert_eq!(all[0], "New chat");
            assert!(
                all.iter()
                    .any(|label| label.starts_with("Sidebar colours, "))
            );
        });
        cx.update_window(window, |_, window, app| window.input("ink", app))
            .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let view = view.read(app);
            assert_eq!(view.groups[0].heading, "Suggestions");
            assert_eq!(view.groups[0].rows[0].title, "Change theme: Ink");
        });
    }

    #[gpui_kit::test]
    fn a_greater_than_sign_shows_actions_only(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update_window(window, |_, window, app| window.input(">side", app))
            .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let view = view.read(app);
            let headings: Vec<_> = view
                .groups
                .iter()
                .map(|group| group.heading.clone())
                .collect();
            assert_eq!(headings, ["Actions"]);
        });
    }

    #[gpui_kit::test]
    fn files_and_contents_of_the_folder_open_what_is_highlighted(cx: &mut TestAppContext) {
        let (view, window, events, [_data, folder]) = opened(cx);
        std::fs::create_dir(folder.path().join("src")).unwrap();
        std::fs::write(
            folder.path().join("src/main.rs"),
            "fn main() {\n    needle();\n}\n",
        )
        .unwrap();
        std::fs::write(folder.path().join("notes.md"), "Needle notes\n").unwrap();
        cx.update_window(window, |_, window, app| {
            view.update(app, |view, cx| {
                view.context.folder = Some((folder.path().to_path_buf(), "demo".into()));
                view.show_search(SearchMode::Files, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let mut listed = labels(view.read(app));
            listed.sort();
            assert_eq!(listed, ["main.rs, src", "notes.md"]);
            window.input("main", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(labels(view.read(app)), ["main.rs, src"]);
            // Escape leaves the file search, not the palette.
            window.press("escape", app);
            assert_eq!(view.read(app).search_mode(), None);
            view.update(app, |view, cx| {
                view.show_search(SearchMode::Contents, window, cx);
            });
            window.input("needle", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(files::DEBOUNCE);
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(labels(view.read(app)).len(), 2);
            view.update(app, |view, cx| view.toggle(files::Toggle::Case, window, cx));
            // What was found for the former options can't be opened.
            window.render_frame(app);
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(files::DEBOUNCE);
        cx.run_until_parked();
        assert!(events.borrow().is_empty());
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let palette = view.read(app);
            assert_eq!(palette.query.read(app).value(), "needle");
            assert_eq!(labels(palette), ["Line 2, needle();"]);
            let search = palette.search.as_ref().unwrap();
            assert_eq!(search.status, "1 result in 1 file");
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(matches!(
            events.borrow().as_slice(),
            [PaletteEvent::OpenFile { path, line: Some(2), .. }] if path == "src/main.rs"
        ));
    }

    fn parked(cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(files::DEBOUNCE);
        cx.run_until_parked();
    }

    fn headings(palette: &CommandPaletteView) -> Vec<(String, usize)> {
        palette
            .groups
            .iter()
            .map(|group| (group.heading.to_string(), group.rows.len()))
            .collect()
    }

    /// Opens a search of the test's folder.
    fn searching(
        cx: &mut TestAppContext,
        view: &Entity<CommandPaletteView>,
        window: gpui_kit::AnyWindowHandle,
        folder: &tempfile::TempDir,
        mode: SearchMode,
    ) {
        cx.update_window(window, |_, window, app| {
            view.update(app, |view, cx| {
                view.context.folder = Some((folder.path().to_path_buf(), "demo".into()));
                view.show_search(mode, window, cx);
            });
        })
        .unwrap();
        parked(cx);
    }

    fn typed(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, text: &str) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input(text, app);
        })
        .unwrap();
        parked(cx);
    }

    fn pressed(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, key: &str) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.press(key, app);
        })
        .unwrap();
        parked(cx);
    }

    fn status(palette: &CommandPaletteView) -> String {
        palette.search.as_ref().unwrap().status.to_string()
    }

    #[gpui_kit::test]
    fn a_list_opened_over_a_file_search_replaces_it(cx: &mut TestAppContext) {
        let (view, window, events, [_data, folder]) = opened(cx);
        std::fs::write(folder.path().join("theme.rs"), "").unwrap();
        typed(cx, window, "side");
        searching(cx, &view, window, &folder, SearchMode::Files);
        typed(cx, window, "theme");
        cx.update_window(window, |_, window, app| {
            view.update(app, |palette, cx| palette.show_themes(window, cx));
        })
        .unwrap();
        parked(cx);
        cx.update(|app| {
            let view = view.read(app);
            assert_eq!(view.search_mode(), None);
            assert_eq!(view.groups[0].heading, "Themes");
        });
        pressed(cx, window, "enter");
        assert!(matches!(
            events.borrow().as_slice(),
            [PaletteEvent::SetTheme(_)]
        ));
        cx.update(|app| assert_eq!(view.read(app).former, "side"));
    }

    #[gpui_kit::test]
    fn alt_keys_type_and_tab_reaches_the_search_options(cx: &mut TestAppContext) {
        let (view, window, _, [_data, folder]) = opened(cx);
        searching(cx, &view, window, &folder, SearchMode::Contents);
        let on = |cx: &mut TestAppContext| {
            cx.update(|app| {
                let search = view.read(app).search.as_ref().unwrap();
                files::Toggle::ALL.map(|toggle| search.is_on(toggle))
            })
        };
        pressed(cx, window, "alt-c");
        assert_eq!(on(cx), [false; 3]);
        pressed(cx, window, "tab");
        pressed(cx, window, "enter");
        assert_eq!(on(cx), [true, false, false]);
        // Tabbing goes round the field and its buttons, never behind the palette.
        for key in ["tab"; 6].into_iter().chain(["shift-tab"; 6]) {
            pressed(cx, window, key);
            cx.update_window(window, |_, window, app| {
                assert!(view.read(app).field.contains_focused(window, app), "{key}");
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn every_word_of_a_file_search_matches(cx: &mut TestAppContext) {
        let (view, window, _, [_data, folder]) = opened(cx);
        let nested = folder.path().join("src/command_palette");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("view.rs"), "").unwrap();
        std::fs::write(folder.path().join("palette.md"), "").unwrap();
        searching(cx, &view, window, &folder, SearchMode::Files);
        typed(cx, window, "palette view");
        cx.update(|app| assert_eq!(labels(view.read(app)), ["view.rs, src/command_palette"]));
    }

    #[gpui_kit::test]
    fn pinning_keeps_message_and_memory_rows(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update(|app| {
            let palette = view.read(app);
            let project = palette.context.project.clone().unwrap();
            palette
                .engine
                .add_memory(&project, "stargazer", None, MemoryScope::Project, None)
                .unwrap();
        });
        typed(cx, window, "stargazer");
        cx.update(|app| {
            view.update(app, |palette, cx| {
                assert_eq!(labels(palette), ["Memory: stargazer"]);
                palette.pinned(palette.context.clone(), cx);
                assert_eq!(labels(palette), ["Memory: stargazer"]);
            });
        });
    }

    #[gpui_kit::test]
    fn actions_and_suggestions_are_cut_to_three(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update(|app| {
            view.update(app, |palette, cx| {
                let project = palette.context.project.clone().unwrap();
                palette
                    .engine
                    .create_thread(
                        &project,
                        "Open sesame",
                        perihelion_engine::Isolation::ProjectRoot,
                    )
                    .unwrap();
                palette.pinned(palette.context.clone(), cx);
            });
        });
        typed(cx, window, "open");
        cx.update(|app| {
            let groups = headings(view.read(app));
            assert!(groups.contains(&("Actions".into(), 3)), "{groups:?}");
        });
        cx.update_window(window, |_, window, app| {
            view.update(app, |palette, cx| {
                palette.set_query("theme", "", window, cx)
            });
        })
        .unwrap();
        parked(cx);
        cx.update(|app| {
            let groups = headings(view.read(app));
            assert!(groups.contains(&("Suggestions".into(), 3)), "{groups:?}");
        });
    }

    #[gpui_kit::test]
    fn a_list_without_a_match_searches_everything(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update_window(window, |_, window, app| {
            view.update(app, |palette, cx| palette.show_themes(window, cx));
        })
        .unwrap();
        typed(cx, window, "sidebar colours");
        cx.update(|app| {
            let groups = headings(view.read(app));
            assert!(groups.contains(&("Threads".into(), 1)), "{groups:?}");
        });
    }

    #[gpui_kit::test]
    fn a_content_search_keeps_its_spaces_and_says_why_it_stops(cx: &mut TestAppContext) {
        let (view, window, _, [_data, folder]) = opened(cx);
        std::fs::write(
            folder.path().join("a.txt"),
            format!("xfoo\nx foo\n{}!\n", "a".repeat(40)),
        )
        .unwrap();
        searching(cx, &view, window, &folder, SearchMode::Contents);
        typed(cx, window, " foo");
        cx.update(|app| assert_eq!(labels(view.read(app)), ["Line 2, x foo"]));
        cx.update_window(window, |_, window, app| {
            view.update(app, |palette, cx| {
                palette.set_query("(a+)+$", "", window, cx);
                palette.toggle(files::Toggle::Regex, window, cx);
            });
        })
        .unwrap();
        parked(cx);
        cx.update(|app| {
            assert_eq!(
                status(view.read(app)),
                "This regular expression takes too long to match."
            );
            assert!(labels(view.read(app)).is_empty());
        });
    }

    #[gpui_kit::test]
    fn old_results_stay_until_new_ones_arrive_and_cannot_be_opened(cx: &mut TestAppContext) {
        let (view, window, events, [_data, folder]) = opened(cx);
        std::fs::write(folder.path().join("a.txt"), "needle\nneedle\n").unwrap();
        searching(cx, &view, window, &folder, SearchMode::Contents);
        typed(cx, window, "needle");
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input("x", app);
        })
        .unwrap();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(view.read(app).row_count(), 2);
            window.press("down", app);
            assert_eq!(view.read(app).selected, 0);
            window.press("enter", app);
            window.click(("palette-row", 0usize), app);
        })
        .unwrap();
        parked(cx);
        assert!(events.borrow().is_empty());
        cx.update(|app| assert_eq!(view.read(app).row_count(), 0));
    }

    #[gpui_kit::test]
    fn files_past_the_limit_are_told(cx: &mut TestAppContext) {
        let (view, window, _, [_data, folder]) = opened(cx);
        for n in 0..=perihelion_git::MAX_FILES {
            std::fs::File::create(folder.path().join(format!("{n}.txt"))).unwrap();
        }
        searching(cx, &view, window, &folder, SearchMode::Files);
        cx.update(|app| {
            assert_eq!(
                status(view.read(app)),
                "Only 25,000 files are listed; the rest are left out."
            )
        });
    }

    #[gpui_kit::test]
    fn the_last_known_chats_show_while_they_are_read_again(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = opened(cx);
        cx.update_window(window, |_, window, app| {
            let palette = view.read(app);
            let (engine, context) = (palette.engine.clone(), palette.context.clone());
            let project = context.project.clone().unwrap();
            engine
                .create_thread(&project, "Newer", perihelion_engine::Isolation::ProjectRoot)
                .unwrap();
            let again = app.new(|cx| CommandPaletteView::with_context(engine, context, window, cx));
            let titles = |app: &App| {
                again
                    .read(app)
                    .catalog
                    .chats
                    .iter()
                    .map(|chat| chat.row.title.to_string())
                    .collect::<Vec<_>>()
            };
            assert_eq!(titles(app).len(), 2);
            app.spawn(async move |_| drop(again)).detach();
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[test]
    fn a_file_row_marks_what_the_words_matched() {
        let marks = files::word_marks("src/command_palette/view.rs", "palette vw");
        let marked: Vec<_> = marks
            .iter()
            .map(|mark| &"src/command_palette/view.rs"[mark.clone()])
            .collect();
        assert_eq!(marked, ["palette", "v", "w"]);
    }

    fn enter(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, down: bool) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let keystroke = Keystroke::parse_with_os("enter", app.platform_info().os).unwrap();
            let event = if down {
                KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                }
                .to_platform_input()
            } else {
                KeyUpEvent { keystroke }.to_platform_input()
            };
            window.dispatch_event(event, app);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn enter_held_while_results_arrive_opens_nothing(cx: &mut TestAppContext) {
        let (view, window, events, [_data, folder]) = opened(cx);
        std::fs::write(folder.path().join("a.txt"), "needle\n").unwrap();
        std::fs::write(folder.path().join("b.txt"), "needlex\n").unwrap();
        searching(cx, &view, window, &folder, SearchMode::Contents);
        typed(cx, window, "needle");
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input("x", app);
        })
        .unwrap();
        enter(cx, window, true);
        parked(cx);
        enter(cx, window, false);
        parked(cx);
        assert!(events.borrow().is_empty(), "{:?}", events.borrow());
    }

    #[gpui_kit::test]
    fn a_row_that_changes_under_a_pressed_mouse_is_not_clicked(cx: &mut TestAppContext) {
        let (view, window, events, [_data, folder]) = opened(cx);
        std::fs::write(folder.path().join("a.txt"), "needle\n").unwrap();
        std::fs::write(folder.path().join("b.txt"), "needlex\n").unwrap();
        searching(cx, &view, window, &folder, SearchMode::Contents);
        let mouse = |cx: &mut TestAppContext, down: bool| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let position = window.find(("palette-row", 0usize)).bounds().center();
                let button = MouseButton::Left;
                let event = if down {
                    MouseDownEvent {
                        button,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }
                    .to_platform_input()
                } else {
                    MouseUpEvent {
                        button,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }
                    .to_platform_input()
                };
                window.dispatch_event(event, app);
            })
            .unwrap();
        };
        typed(cx, window, "needle");
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input("x", app);
        })
        .unwrap();
        mouse(cx, true);
        parked(cx);
        mouse(cx, false);
        parked(cx);
        assert!(events.borrow().is_empty(), "{:?}", events.borrow());
        // A press and release on the same row still opens it.
        mouse(cx, true);
        mouse(cx, false);
        parked(cx);
        assert!(matches!(
            events.borrow().as_slice(),
            [PaletteEvent::OpenFile { path, .. }] if path == "b.txt"
        ));
    }

    #[gpui_kit::test]
    fn pinning_from_an_action_leaves_the_palette_working(cx: &mut TestAppContext) {
        let (_, window, events, _dirs) = opened(cx);
        typed(cx, window, ">pin project");
        pressed(cx, window, "enter");
        pressed(cx, window, "escape");
        assert!(matches!(
            events.borrow().as_slice(),
            [PaletteEvent::PinProject(..), PaletteEvent::Close]
        ));
    }

    #[gpui_kit::test]
    fn file_names_are_ranked_off_the_ui_thread(cx: &mut TestAppContext) {
        let (view, window, _, [_data, folder]) = opened(cx);
        std::fs::write(folder.path().join("main.rs"), "").unwrap();
        std::fs::write(folder.path().join("notes.md"), "").unwrap();
        searching(cx, &view, window, &folder, SearchMode::Files);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input("main", app);
        })
        .unwrap();
        // Until the answer is back the old rows stay, and can't be opened.
        cx.update(|app| {
            assert!(view.read(app).stale());
            assert_eq!(view.read(app).row_count(), 2);
        });
        parked(cx);
        cx.update(|app| {
            assert!(!view.read(app).stale());
            assert_eq!(labels(view.read(app)), ["main.rs"]);
        });
    }

    #[gpui_kit::test]
    fn a_message_match_shows_once_its_chat_is_known(cx: &mut TestAppContext) {
        let (view, _, _, _dirs) = opened(cx);
        cx.update(|app| {
            view.update(app, |palette, cx| {
                let project = palette.context.project.clone().unwrap();
                // Made after the chats were read.
                let chat = palette
                    .engine
                    .create_thread(&project, "Newer", perihelion_engine::Isolation::ProjectRoot)
                    .unwrap();
                palette
                    .engine
                    .store()
                    .insert_item(&perihelion_core::Item {
                        id: ItemId::generate(),
                        thread_id: chat.id,
                        run_id: None,
                        run_ordinal: 0,
                        session_id: None,
                        kind: perihelion_core::ItemKind::UserMessage,
                        text: "stargazer".into(),
                        detail: None,
                        status: perihelion_core::ItemStatus::Completed,
                        run_status: None,
                        created_at: 0,
                    })
                    .unwrap();
                let hits = palette.engine.search("stargazer", 12).unwrap();
                assert_eq!(hits.len(), 1);
                palette.append(hits, Vec::new());
                palette.load_chats(cx);
            });
        });
        parked(cx);
        cx.update(|app| {
            let view = view.read(app);
            let last = view.groups.last().unwrap();
            assert_eq!(last.heading, IN_MESSAGES);
            assert_eq!(last.rows[0].title, "Newer");
        });
    }

    #[test]
    fn a_message_match_is_marked_on_one_line() {
        let (text, marks) = marked("a <b>\n<mark>zébra</mark> ran");
        assert_eq!(text, "a <b> zébra ran");
        assert_eq!(marks.len(), 1);
        assert_eq!(&text[marks[0].clone()], "zébra");
    }

    #[test]
    fn linear_url_formats_and_trims() {
        assert_eq!(
            linear_url("acme").as_deref(),
            Some("https://linear.app/acme")
        );
        assert_eq!(
            linear_url(" /acme/ ").as_deref(),
            Some("https://linear.app/acme")
        );
        assert_eq!(linear_url("  "), None);
    }

    #[test]
    fn jira_url_formats_and_strips_scheme() {
        assert_eq!(
            jira_url("acme.atlassian.net").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            jira_url(" http://acme.atlassian.net/ ").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(jira_url(""), None);
    }
}
