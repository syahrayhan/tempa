//! Global command palette and search overlay (`Cmd+K` / `Ctrl+K`).
//!
//! Combines quick workspace commands, jumping to any thread across projects,
//! and full-text search over thread messages and memories via [`Engine::search`].

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
    list::ListItem,
    live_region::LiveRegion,
    v_flex,
};
use gpui_kit::{
    Action, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, KeyUpEvent, NoAction,
    ParentElement as _, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use tempa_core::{Memory, Project, ProjectId, ThreadId};
use tempa_engine::{Engine, SearchHit};

use crate::theme;
use crate::workspace::{
    ChangeTheme, CycleAppearance, KEY_CONTEXT, NewChat, NewLocalChat, NewScratchChat, OpenSettings,
    ToggleAppearance, ToggleBrowser, ToggleFileExplorer, ToggleSideChat, ToggleSidebar,
    ToggleTerminal, short_path,
};

const PALETTE_CONTEXT: &str = "TempaCommandPalette";

pub(crate) fn init(cx: &mut App) {
    // These keys belong to the palette's single-line input while it's open.
    // Mask the normal Input actions in this scope so the raw handlers can see
    // key repeats and key releases. Editing shortcuts keep their usual bindings.
    cx.bind_keys(
        ["up", "down", "enter", "escape", "tab", "shift-tab"]
            .into_iter()
            .map(|key| KeyBinding::new(key, NoAction, Some("TempaCommandPalette > Input"))),
    );
}

/// Actions emitted when the user picks an entry in [`CommandPaletteView`].
#[derive(Clone, Debug)]
pub enum PaletteEvent {
    Close,
    OpenThread(ThreadId),
    NewChat,
    /// Opens the list of projects to start a chat in.
    ChooseProject,
    NewChatIn(ProjectId),
    AddProject,
    NewProject,
    PublishRepository,
    NewScratchChat,
    InitializeGit,
    MoveThread,
    RegenerateTitle,
    ToggleTerminal,
    ToggleFileExplorer,
    ToggleBrowser,
    ToggleSideChat,
    ToggleSidebar,
    OpenReview,
    OpenPrs,
    OpenUsage,
    OpenDevices,
    OpenPreview,
    DelegateSubagent,
    OpenMemory,
    OpenSettings,
    ToggleAppearance,
    /// Opens the list of appearance modes.
    ChooseAppearance,
    /// `None` follows the system; otherwise whether to be dark.
    SetAppearance(Option<bool>),
    ChooseTheme,
    SetTheme(String),
    OpenOnboarding,
    RunWorkflow(String),
}

impl PaletteEvent {
    fn shortcut_action(&self) -> Option<&dyn Action> {
        match self {
            Self::NewChat => Some(&NewLocalChat),
            Self::ChooseProject => Some(&NewChat),
            Self::NewScratchChat => Some(&NewScratchChat),
            Self::ToggleFileExplorer => Some(&ToggleFileExplorer),
            Self::ToggleTerminal => Some(&ToggleTerminal),
            Self::ToggleBrowser => Some(&ToggleBrowser),
            Self::ToggleSideChat => Some(&ToggleSideChat),
            Self::ToggleSidebar => Some(&ToggleSidebar),
            Self::OpenSettings => Some(&OpenSettings),
            Self::ToggleAppearance => Some(&ToggleAppearance),
            Self::ChooseAppearance => Some(&CycleAppearance),
            Self::ChooseTheme => Some(&ChangeTheme),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Picker {
    Themes,
    Appearance,
    Projects,
}

#[derive(Clone, Debug)]
struct ThreadSummary {
    id: ThreadId,
    title: String,
    project_name: String,
}

#[derive(Clone, Debug)]
enum PaletteEntry {
    Command {
        label: &'static str,
        icon: IconName,
        event: PaletteEvent,
    },
    Thread(ThreadSummary),
    /// A row of one of the pickers.
    Choice {
        label: String,
        detail: Option<String>,
        icon: IconName,
        event: PaletteEvent,
    },
    Workflow {
        id: String,
        name: String,
    },
    SearchHit {
        thread_id: ThreadId,
        snippet: String,
        kind: &'static str,
    },
    MemoryHit {
        text: String,
    },
    /// Opens an external URL (Linear / Jira), then closes the palette.
    Link {
        label: String,
        url: String,
    },
}

impl PaletteEntry {
    fn label(&self) -> SharedString {
        match self {
            Self::Command { label, .. } => (*label).into(),
            Self::Thread(thread) => format!("{}, {}", thread.title, thread.project_name).into(),
            Self::Workflow { name, .. } => format!("Workflow: {name}").into(),
            Self::Choice {
                label,
                detail: Some(detail),
                ..
            } => format!("{label}, {detail}").into(),
            Self::Choice { label, .. } => label.clone().into(),
            Self::SearchHit { snippet, .. } => format!("Message: {snippet}").into(),
            Self::MemoryHit { text } => format!("Memory: {text}").into(),
            Self::Link { label, .. } => label.clone().into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SearchState {
    #[default]
    Ready,
    Loading,
    Failed,
}

impl SearchState {
    fn message(self, has_results: bool) -> &'static str {
        match self {
            Self::Loading => "Searching messages and memories…",
            Self::Failed => "Couldn't search all messages and memories. Try again.",
            Self::Ready if !has_results => "No matches. Try a different search.",
            Self::Ready => "",
        }
    }
}

/// `https://linear.app/<workspace>`; `None` when the workspace is blank.
fn linear_url(workspace: &str) -> Option<String> {
    let ws = workspace.trim().trim_matches('/');
    (!ws.is_empty()).then(|| format!("https://linear.app/{ws}"))
}

/// `https://<site>`; a pasted scheme is kept out of the result. `None` when blank.
fn jira_url(site: &str) -> Option<String> {
    let site = site.trim();
    let site = site
        .strip_prefix("https://")
        .or_else(|| site.strip_prefix("http://"))
        .unwrap_or(site)
        .trim_matches('/');
    (!site.is_empty()).then(|| format!("https://{site}"))
}

/// Interactive command palette and FTS5 search view.
pub struct CommandPaletteView {
    engine: Engine,
    /// Memory search stays inside this project when set.
    project_id: Option<ProjectId>,
    query: Entity<InputState>,
    threads: Vec<ThreadSummary>,
    /// The projects of its picker, the current one first.
    projects: Vec<Project>,
    /// Lists only themes, appearance modes or projects, as their commands do.
    picker: Option<Picker>,
    search_state: SearchState,
    selected: usize,
    scroll: ScrollHandle,
    enter_armed: bool,
    activated: bool,
    hits: Vec<SearchHit>,
    memory_hits: Vec<Memory>,
    /// Bumped by every search; older answers are dropped.
    search_revision: u64,
    _search_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for CommandPaletteView {}

impl CommandPaletteView {
    pub fn new(
        engine: Engine,
        project_id: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search threads, messages, or commands…")
        });
        query.read(cx).focus_handle(cx).focus(window, cx);

        let sub = cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_search(cx);
            }
        });

        let mut this = Self {
            engine,
            project_id,
            query,
            threads: Vec::new(),
            projects: Vec::new(),
            picker: None,
            search_state: SearchState::default(),
            selected: 0,
            scroll: ScrollHandle::new(),
            enter_armed: false,
            activated: false,
            hits: Vec::new(),
            memory_hits: Vec::new(),
            search_revision: 0,
            _search_task: Task::ready(()),
            _subscriptions: vec![sub],
        };
        this.reload_threads();
        this
    }

    /// Turns the palette into the theme picker.
    pub(crate) fn show_themes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_picker(Picker::Themes, "Search themes…", window, cx);
    }

    /// Turns the palette into the System, Light and Dark list.
    pub(crate) fn show_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_picker(Picker::Appearance, "Change appearance…", window, cx);
    }

    /// Turns the palette into the list of projects a new chat can start in.
    pub(crate) fn show_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut projects = self.engine.projects().unwrap_or_default();
        projects.retain(|project| {
            let meta = self.engine.project_meta(&project.id).unwrap_or_default();
            !meta.archived && !self.engine.is_scratch_project(project)
        });
        projects.sort_by_key(|project| self.project_id.as_ref() != Some(&project.id));
        self.projects = projects;
        self.show_picker(Picker::Projects, "New chat in…", window, cx);
    }

    /// The open projects, the current one first, and "No project" last.
    fn projects(&self, query: &str) -> Vec<PaletteEntry> {
        self.projects
            .iter()
            .filter(|project| {
                project.name.to_lowercase().contains(query)
                    || project.root_path.to_lowercase().contains(query)
            })
            .map(|project| {
                // The end of a path tells projects of one name apart.
                let path = short_path(Path::new(&project.root_path));
                PaletteEntry::Choice {
                    label: project.name.clone(),
                    detail: Some(if self.project_id.as_ref() == Some(&project.id) {
                        format!("Current · {path}")
                    } else {
                        path
                    }),
                    icon: IconName::Folder,
                    event: PaletteEvent::NewChatIn(project.id.clone()),
                }
            })
            .chain("no project".contains(query).then(|| PaletteEntry::Choice {
                label: "No project".into(),
                detail: None,
                icon: IconName::SquarePen,
                event: PaletteEvent::NewScratchChat,
            }))
            .collect()
    }

    fn show_picker(
        &mut self,
        picker: Picker,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = Some(picker);
        self.query.update(cx, |query, cx| {
            query.set_value("", window, cx);
            query.set_placeholder(placeholder, window, cx);
            query.focus(window, cx);
        });
        self.run_search(cx);
    }

    fn themes(&self, query: &str, cx: &App) -> Vec<PaletteEntry> {
        let settings = self.engine.settings().unwrap_or_default();
        let custom = self.engine.custom_themes().unwrap_or_default();
        let current = theme::theme_for(&settings, &custom, cx.theme().is_dark());
        let presets = theme::ThemePreset::all()
            .iter()
            .map(|preset| (preset.id().to_owned(), preset.label().to_owned()));
        let own = custom.iter().map(|theme| {
            let id = format!("{}{}", theme::CUSTOM_PREFIX, theme.id);
            (id, theme.name.clone())
        });
        presets
            .chain(own)
            .filter(|(_, label)| label.to_lowercase().contains(query))
            .map(|(id, label)| {
                let only = match theme::theme_modes(&id, &custom) {
                    (true, false) => Some("For light mode"),
                    (false, true) => Some("For dark mode"),
                    _ => None,
                };
                let detail = [only, (id == current).then_some("Current")]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                PaletteEntry::Choice {
                    label,
                    detail: (!detail.is_empty()).then_some(detail),
                    icon: IconName::Palette,
                    event: PaletteEvent::SetTheme(id),
                }
            })
            .collect()
    }

    fn appearances(&self, query: &str) -> Vec<PaletteEntry> {
        let settings = self.engine.settings().unwrap_or_default();
        let current = (!settings.follow_system_appearance).then_some(settings.dark_mode);
        [
            (None, "System", IconName::Monitor),
            (Some(false), "Light", IconName::Sun),
            (Some(true), "Dark", IconName::Moon),
        ]
        .into_iter()
        .filter(|(_, label, _)| label.to_lowercase().contains(query))
        .map(|(mode, label, icon)| PaletteEntry::Choice {
            label: label.to_owned(),
            detail: (mode == current).then(|| "Current".to_owned()),
            icon,
            event: PaletteEvent::SetAppearance(mode),
        })
        .collect()
    }

    pub fn reload_threads(&mut self) {
        let mut out = Vec::new();
        if let Ok(projects) = self.engine.projects() {
            for project in projects {
                if let Ok(threads) = self.engine.threads(&project.id) {
                    for thread in threads {
                        out.push(ThreadSummary {
                            id: thread.id,
                            title: thread.title,
                            project_name: project.name.clone(),
                        });
                    }
                }
            }
        }
        self.threads = out;
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.search_revision += 1;
        self.selected = 0;
        self.scroll.set_offset(Default::default());
        self.enter_armed = false;
        // Stale full-text results must not be visible or actionable while
        // newer results are loading. Local commands and threads stay usable.
        self.hits.clear();
        self.memory_hits.clear();
        let revision = self.search_revision;
        let text = self.query.read(cx).value().trim().to_string();
        if text.chars().take(2).count() < 2 {
            self.search_state = SearchState::Ready;
            self._search_task = Task::ready(());
            cx.notify();
            return;
        }
        self.search_state = SearchState::Loading;
        let engine = self.engine.clone();
        let project_id = self.project_id.clone();
        self._search_task = cx.spawn(async move |this, cx| {
            let (hits, memories) = cx
                .background_spawn(async move {
                    (
                        engine.search(&text, 12),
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
                this.hits = hits.unwrap_or_default();
                this.memory_hits = memories.unwrap_or_default();
                cx.notify();
            });
        });
        cx.notify();
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        self.enter_armed = false;
        let count = self.entries(cx).len();
        if count == 0 {
            return;
        }
        self.selected = if down {
            (self.selected + 1) % count
        } else {
            self.selected.checked_sub(1).unwrap_or(count - 1)
        };
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn activate(&mut self, entry: PaletteEntry, cx: &mut Context<Self>) {
        if self.activated {
            return;
        }
        let event = match entry {
            PaletteEntry::Command { event, .. } | PaletteEntry::Choice { event, .. } => event,
            PaletteEntry::Thread(thread) => PaletteEvent::OpenThread(thread.id),
            PaletteEntry::Workflow { id, .. } => PaletteEvent::RunWorkflow(id),
            PaletteEntry::SearchHit { thread_id, .. } => PaletteEvent::OpenThread(thread_id),
            PaletteEntry::MemoryHit { .. } => PaletteEvent::OpenMemory,
            PaletteEntry::Link { url, .. } => {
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

    fn builtin_commands() -> Vec<PaletteEntry> {
        vec![
            PaletteEntry::Command {
                label: "New chat",
                icon: IconName::Plus,
                event: PaletteEvent::NewChat,
            },
            PaletteEntry::Command {
                label: "New chat in…",
                icon: IconName::SquarePen,
                event: PaletteEvent::ChooseProject,
            },
            PaletteEntry::Command {
                label: "Add project",
                icon: IconName::FolderPlus,
                event: PaletteEvent::AddProject,
            },
            PaletteEntry::Command {
                label: "New project",
                icon: IconName::FolderGit2,
                event: PaletteEvent::NewProject,
            },
            PaletteEntry::Command {
                label: "Publish repository",
                icon: IconName::Globe,
                event: PaletteEvent::PublishRepository,
            },
            PaletteEntry::Command {
                label: "New chat without project",
                icon: IconName::SquarePen,
                event: PaletteEvent::NewScratchChat,
            },
            PaletteEntry::Command {
                label: "Initialize Git",
                icon: IconName::GitBranch,
                event: PaletteEvent::InitializeGit,
            },
            PaletteEntry::Command {
                label: "Regenerate title",
                icon: IconName::Redo,
                event: PaletteEvent::RegenerateTitle,
            },
            PaletteEntry::Command {
                label: "Move to project…",
                icon: IconName::Folder,
                event: PaletteEvent::MoveThread,
            },
            PaletteEntry::Command {
                label: "Toggle File Explorer",
                icon: IconName::Folder,
                event: PaletteEvent::ToggleFileExplorer,
            },
            PaletteEntry::Command {
                label: "Toggle Terminal",
                icon: IconName::SquareTerminal,
                event: PaletteEvent::ToggleTerminal,
            },
            PaletteEntry::Command {
                label: "Toggle Browser",
                icon: IconName::Globe,
                event: PaletteEvent::ToggleBrowser,
            },
            PaletteEntry::Command {
                label: "Toggle Side Chat",
                icon: IconName::MessageSquare,
                event: PaletteEvent::ToggleSideChat,
            },
            PaletteEntry::Command {
                label: "Open Diff Review",
                icon: IconName::GitCompare,
                event: PaletteEvent::OpenReview,
            },
            PaletteEntry::Command {
                label: "Open Pull Requests",
                icon: IconName::GitPullRequest,
                event: PaletteEvent::OpenPrs,
            },
            PaletteEntry::Command {
                label: "Open Usage",
                icon: IconName::ChartNoAxesColumn,
                event: PaletteEvent::OpenUsage,
            },
            PaletteEntry::Command {
                label: "Open Device Panel (iOS / Android)",
                icon: IconName::Monitor,
                event: PaletteEvent::OpenDevices,
            },
            PaletteEntry::Command {
                label: "Open Rich File Preview",
                icon: IconName::Eye,
                event: PaletteEvent::OpenPreview,
            },
            PaletteEntry::Command {
                label: "Delegate Subagent Thread",
                icon: IconName::Bot,
                event: PaletteEvent::DelegateSubagent,
            },
            PaletteEntry::Command {
                label: "Open Project Memory",
                icon: IconName::Database,
                event: PaletteEvent::OpenMemory,
            },
            PaletteEntry::Command {
                label: "Open Settings",
                icon: IconName::Settings,
                event: PaletteEvent::OpenSettings,
            },
            PaletteEntry::Command {
                label: "Run Onboarding Setup Wizard",
                icon: IconName::Rocket,
                event: PaletteEvent::OpenOnboarding,
            },
            PaletteEntry::Command {
                label: "Change theme",
                icon: IconName::Palette,
                event: PaletteEvent::ChooseTheme,
            },
            PaletteEntry::Command {
                label: "Change appearance",
                icon: IconName::Monitor,
                event: PaletteEvent::ChooseAppearance,
            },
            PaletteEntry::Command {
                label: "Toggle Light / Dark Mode",
                icon: IconName::Sun,
                event: PaletteEvent::ToggleAppearance,
            },
            PaletteEntry::Command {
                label: "Toggle Sidebar",
                icon: IconName::PanelLeft,
                event: PaletteEvent::ToggleSidebar,
            },
        ]
    }

    fn entries(&self, cx: &Context<Self>) -> Vec<PaletteEntry> {
        let q = self.query.read(cx).value().trim().to_lowercase();
        match self.picker {
            Some(Picker::Themes) => return self.themes(&q, cx),
            Some(Picker::Appearance) => return self.appearances(&q),
            Some(Picker::Projects) => return self.projects(&q),
            None => {}
        }
        let mut items = Vec::new();

        for cmd in Self::builtin_commands() {
            if let PaletteEntry::Command { label, .. } = &cmd
                && (q.is_empty() || label.to_lowercase().contains(&q))
            {
                items.push(cmd);
            }
        }

        let settings = self.engine.settings().unwrap_or_default();
        let links = [
            (
                "Linear",
                &settings.linear_workspace,
                linear_url(&settings.linear_workspace),
            ),
            ("Jira", &settings.jira_site, jira_url(&settings.jira_site)),
        ];
        for (name, id, url) in links {
            if let Some(url) = url {
                let label = format!("Open {name} ({})", id.trim());
                if q.is_empty() || label.to_lowercase().contains(&q) {
                    items.push(PaletteEntry::Link { label, url });
                }
            }
        }

        for wf in settings.workflows {
            if wf.enabled
                && (q.is_empty() || format!("workflow: {}", wf.name).to_lowercase().contains(&q))
            {
                items.push(PaletteEntry::Workflow {
                    id: wf.id,
                    name: wf.name,
                });
            }
        }

        for thread in &self.threads {
            if q.is_empty()
                || thread.title.to_lowercase().contains(&q)
                || thread.project_name.to_lowercase().contains(&q)
            {
                items.push(PaletteEntry::Thread(thread.clone()));
            }
        }

        for hit in &self.hits {
            let clean = hit.snippet.replace("<mark>", "").replace("</mark>", "");
            items.push(PaletteEntry::SearchHit {
                thread_id: hit.item.thread_id.clone(),
                snippet: clean,
                kind: "message",
            });
        }

        for memory in &self.memory_hits {
            items.push(PaletteEntry::MemoryHit {
                text: memory.text.replace('\n', " "),
            });
        }

        items
    }
}

impl Render for CommandPaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries(cx);
        let status = self.search_state.message(!entries.is_empty());
        let selected = self.selected;
        let revision = self.search_revision;
        let announcement = entries
            .get(selected)
            .map(|entry| format!("{}, {} of {}", entry.label(), selected + 1, entries.len()))
            .unwrap_or_default();

        let rows = entries.into_iter().enumerate().map(|(index, entry)| {
            let label = entry.label();
            let (icon, title, detail, shortcut) = match &entry {
                PaletteEntry::Command { label, icon, event } => (
                    *icon,
                    (*label).into(),
                    None,
                    event.shortcut_action().and_then(|action| {
                        Kbd::binding_for_action(action, Some(KEY_CONTEXT), window)
                            .map(|kbd| kbd.appearance(false))
                    }),
                ),
                PaletteEntry::Thread(thread) => (
                    IconName::MessageSquare,
                    thread.title.clone(),
                    Some(thread.project_name.clone()),
                    None,
                ),
                PaletteEntry::Workflow { name, .. } => {
                    (IconName::Play, format!("Workflow: {name}"), None, None)
                }
                PaletteEntry::Choice {
                    label,
                    detail,
                    icon,
                    ..
                } => (*icon, label.clone(), detail.clone(), None),
                PaletteEntry::SearchHit { snippet, kind, .. } => (
                    IconName::Search,
                    snippet.clone(),
                    Some((*kind).into()),
                    None,
                ),
                PaletteEntry::MemoryHit { text } => (
                    IconName::Database,
                    text.clone(),
                    Some("memory".into()),
                    None,
                ),
                PaletteEntry::Link { label, .. } => {
                    (IconName::ExternalLink, label.clone(), None, None)
                }
            };

            ListItem::new(("palette-row", index))
                .h(theme::layout::palette_row_h())
                .px_3()
                .rounded(cx.theme().radius)
                .selected(index == selected)
                .role(Role::ListBoxOption)
                .aria_selected(index == selected)
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.search_revision == revision {
                        this.activate(entry.clone(), cx);
                    }
                }))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2p5()
                        .child(Icon::new(icon).small())
                        .child(div().flex_1().min_w_0().truncate().text_sm().child(title))
                        .when_some(detail, |row, detail| {
                            row.child(
                                div()
                                    .max_w_40()
                                    .truncate()
                                    .text_xs()
                                    .when(index != selected, |text| {
                                        text.text_color(cx.theme().muted_foreground)
                                    })
                                    .child(detail),
                            )
                        })
                        .children(shortcut),
                )
        });

        v_flex()
            .id("command-palette")
            .relative()
            .size_full()
            .min_h_0()
            .role(Role::Dialog)
            .aria_label("Command palette")
            .aria_description(
                "Type to search. Use Up and Down to select, Enter to open, or Escape to close.",
            )
            .key_context(PALETTE_CONTEXT)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.query.read(cx).is_composing() {
                    return;
                }
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key == "tab"
                    && !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                    && !modifiers.function
                {
                    // The search field is the only tab stop in this dialog.
                    cx.stop_propagation();
                    return;
                }
                if modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "up" => this.move_selection(false, cx),
                    "down" => this.move_selection(true, cx),
                    "enter" => {
                        // Activate on key-up so holding Enter can't repeat the
                        // command or send the draft in the newly focused composer.
                        if !event.is_held {
                            this.enter_armed = !this.entries(cx).is_empty();
                        }
                    }
                    "escape" => this.finish(PaletteEvent::Close, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .capture_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                if event.keystroke.key == "enter"
                    && std::mem::take(&mut this.enter_armed)
                    && !event.keystroke.modifiers.modified()
                    && !this.query.read(cx).is_composing()
                {
                    if let Some(entry) = this.entries(cx).into_iter().nth(this.selected) {
                        this.activate(entry, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .flex_none()
                    .px_4()
                    .py_3p5()
                    .gap_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Input::new(&self.query)
                            .id("palette-search")
                            .accessibility_id("palette-search")
                            .aria_label("Search commands, threads, messages, and memories")
                            .appearance(false)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("palette-results")
                    .role(Role::ListBox)
                    .aria_label("Search results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_2()
                    .gap_0p5()
                    .children(rows),
            )
            // Keep actual focus on the editor while announcing the highlighted
            // sibling row to assistive technology.
            .child(
                LiveRegion::new("palette-selection", announcement)
                    .absolute()
                    .size_0()
                    .overflow_hidden(),
            )
            .child(LiveRegion::new("palette-status", status).map(|region| {
                if status.is_empty() {
                    region.absolute().size_0().overflow_hidden()
                } else {
                    region
                        .flex_none()
                        .px_4()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                }
            }))
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("↑ ↓ Select    Enter Open    Esc Close"),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use gpui_kit::{
        InputEvent as _, Keystroke, TestAppContext, base::Root, px, size, test::TestWindowExt as _,
    };
    use std::{cell::RefCell, rc::Rc};
    use tempa_core::MemoryScope;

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
            let last = CommandPaletteView::builtin_commands().len() - 1;
            window.press("up", app);
            assert_eq!(palette.read(app).selected, last);
            assert_eq!(window.find(("palette-row", last)).selected(), Some(true));
            assert!(palette.read(app).scroll.offset().y < px(0.));
            window.press("down", app);
            assert_eq!(window.find(("palette-row", 0usize)).selected(), Some(true));
            window.press("down", app);
            assert_eq!(window.find(("palette-row", 1usize)).selected(), Some(true));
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
            [PaletteEvent::ChooseProject]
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
            assert_eq!(palette.read(app).memory_hits.len(), 1);
            assert_eq!(
                window.find(("palette-row", 0usize)).label(),
                Some("Memory: stargazer")
            );
            window.input("q", app);
        })
        .unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(palette.read(app).memory_hits.is_empty());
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

    #[gpui_kit::test]
    fn the_pickers_mark_what_is_in_use(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine
            .add_custom_theme(tempa_engine::CustomTheme {
                name: "Ink".into(),
                dark: Some(Default::default()),
                ..Default::default()
            })
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(480.), px(300.)), |window, app| {
            let palette = app.new(|cx| CommandPaletteView::new(engine, None, window, cx));
            view = Some(palette.clone());
            Root::new(palette, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, _, app| {
            let labels = |entries: Vec<PaletteEntry>| {
                entries
                    .iter()
                    .map(|entry| entry.label().to_string())
                    .collect::<Vec<_>>()
            };
            let palette = view.read(app);
            assert_eq!(labels(palette.themes("ink", app)), ["Ink, For dark mode"]);
            assert_eq!(labels(palette.themes("tempa forge", app)).len(), 1);
            // New settings follow the system's appearance.
            assert_eq!(
                labels(palette.appearances("")),
                ["System, Current", "Light", "Dark"]
            );
        })
        .unwrap();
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
