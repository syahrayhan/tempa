//! What the palette can list, read once when it opens so that typing never
//! touches the database: actions, the lists inside it, projects, settings and
//! chats, with the words that find each.

use std::path::Path;
use std::sync::Arc;

use gpui_kit::Action;
use gpui_kit::assets::IconName;
use gpui_kit::{App, SharedString, component::ActiveTheme as _};
use perihelion_core::{Project, ProjectId, ThreadId, ThreadStatus, now_ms};
use perihelion_engine::Engine;
use perihelion_engine::ProjectIcon;
use perihelion_engine::palette_search::{SearchText, ThreadSubject};

use super::{AddSource, PaletteContext, PaletteEvent, SearchMode};
use crate::settings_view::setting_entries;
use crate::theme;
use crate::workspace::{
    ChangeTheme, CycleAppearance, FocusNextArea, FocusPreviousArea, NewChat, NewLocalChat,
    NewScratchChat, OpenFilePicker, OpenProjectSearch, OpenSettings, OpenThreadFind, OpenUsage,
    ToggleAppearance, ToggleBrowser, ToggleFileExplorer, ToggleSideChat, ToggleSidebar,
    ToggleTerminal, ToggleThemeEditor, UNTITLED, age, short_path,
};

/// A list that opens inside the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum List {
    Projects,
    Themes,
    Appearance,
    AddProject,
    MoveTo,
}

impl List {
    pub(super) const ALL: [Self; 5] = [
        Self::Projects,
        Self::Themes,
        Self::Appearance,
        Self::AddProject,
        Self::MoveTo,
    ];

    pub(super) fn heading(self) -> &'static str {
        match self {
            Self::Projects => "Projects",
            Self::Themes => "Themes",
            Self::Appearance => "Appearance",
            Self::AddProject => "Add project",
            Self::MoveTo => "Move to project",
        }
    }

    pub(super) fn placeholder(self) -> &'static str {
        match self {
            Self::Projects => "New chat in…",
            Self::Themes => "Search themes…",
            Self::Appearance => "Change appearance…",
            Self::AddProject => "Add project…",
            Self::MoveTo => "Move to project…",
        }
    }

    /// How one of its options reads among the results of the first page.
    fn suggestion(self, option: &str) -> String {
        match self {
            Self::Projects => format!("New chat in {option}"),
            Self::Themes => format!("Change theme: {option}"),
            Self::Appearance => format!("Change appearance: {option}"),
            Self::AddProject => format!("Add project: {option}"),
            Self::MoveTo => format!("Move to project: {option}"),
        }
    }
}

#[derive(Clone)]
pub(super) enum Glyph {
    Icon(IconName),
    Project(SharedString, Option<ProjectIcon>),
    Status(ThreadStatus),
}

#[derive(Clone, Debug)]
pub(super) enum Run {
    Emit(PaletteEvent),
    Open(List),
    Search(SearchMode),
    Link(String),
}

#[derive(Clone)]
pub(super) struct Row {
    pub title: SharedString,
    /// The second line.
    pub detail: Option<SharedString>,
    /// Byte ranges of the second line to mark as matched.
    pub marks: Vec<std::ops::Range<usize>>,
    /// The same for the first line.
    pub title_marks: Vec<std::ops::Range<usize>>,
    pub glyph: Glyph,
    pub run: Run,
    pub time: Option<SharedString>,
    /// A project that can be pinned, and whether it is.
    pub pin: Option<(ProjectId, bool)>,
    /// Its shortcut is shown at the right.
    pub action: Option<&'static (dyn Action + Sync)>,
    /// A line of a file: the title is the line, shown after its number.
    pub line: Option<u32>,
}

impl Row {
    pub(super) fn new(title: impl Into<SharedString>, icon: IconName, run: Run) -> Self {
        Self {
            title: title.into(),
            detail: None,
            marks: Vec::new(),
            title_marks: Vec::new(),
            glyph: Glyph::Icon(icon),
            run,
            time: None,
            pin: None,
            action: None,
            line: None,
        }
    }

    pub(super) fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// What a screen reader says for the row.
    pub(super) fn label(&self) -> String {
        if let Some(line) = self.line {
            return format!("Line {line}, {}", self.title);
        }
        match &self.detail {
            Some(detail) => format!("{}, {detail}", self.title),
            None => self.title.to_string(),
        }
    }
}

/// A row and the words that find it, the name it shows first.
pub(super) struct Item {
    pub row: Row,
    pub terms: Vec<SearchText>,
}

impl Item {
    fn new(row: Row, words: &[&str]) -> Self {
        let terms = std::iter::once(row.title.as_ref())
            .chain(words.iter().copied())
            .map(SearchText::new)
            .collect();
        Self { row, terms }
    }
}

pub(super) struct Chat {
    pub id: ThreadId,
    pub row: Row,
    pub subject: ThreadSubject,
}

#[derive(Default)]
pub(super) struct Catalog {
    pub actions: Vec<Item>,
    /// In [`List::ALL`]'s order.
    pub lists: [Vec<Item>; 5],
    /// The lists' options as they read on the first page.
    pub suggestions: Vec<Item>,
    pub projects: Vec<Item>,
    pub settings: Vec<Item>,
    /// Newest first. Read off the UI thread: see [`chats`].
    pub chats: Arc<Vec<Chat>>,
}

/// `https://linear.app/<workspace>`; `None` when the workspace is blank.
pub(super) fn linear_url(workspace: &str) -> Option<String> {
    let ws = workspace.trim().trim_matches('/');
    (!ws.is_empty()).then(|| format!("https://linear.app/{ws}"))
}

/// `https://<site>`; a pasted scheme is kept out of the result. `None` when blank.
pub(super) fn jira_url(site: &str) -> Option<String> {
    let site = site.trim();
    let site = site
        .strip_prefix("https://")
        .or_else(|| site.strip_prefix("http://"))
        .unwrap_or(site)
        .trim_matches('/');
    (!site.is_empty()).then(|| format!("https://{site}"))
}

/// A project's folder without the home folder, so the user's name does not
/// match every project.
fn path_term(path: &str) -> &str {
    std::env::var_os("HOME")
        .and_then(|home| Path::new(path).strip_prefix(home).ok())
        .and_then(|rest| rest.to_str())
        .unwrap_or(path)
}

/// The end of a path tells projects of one name apart.
fn project_detail(project: &Project, current: Option<&ProjectId>) -> String {
    let path = short_path(Path::new(&project.root_path));
    if current == Some(&project.id) {
        format!("Current · {path}")
    } else {
        path
    }
}

fn actions(engine: &Engine, context: &PaletteContext, current: Option<&Project>) -> Vec<Item> {
    let mut out = Vec::new();
    let mut add = |title: &str,
                   icon: IconName,
                   run: Run,
                   action: Option<&'static (dyn Action + Sync)>,
                   words: &[&str]| {
        let mut row = Row::new(title.to_string(), icon, run);
        row.action = action;
        out.push(Item::new(row, words));
    };
    let emit = |event: PaletteEvent| Run::Emit(event);
    let chat = context.thread.is_some();
    add(
        "New chat",
        IconName::Plus,
        emit(PaletteEvent::NewChat),
        Some(&NewLocalChat),
        &["new thread", "create", "draft"],
    );
    add(
        "New chat in…",
        IconName::SquarePen,
        Run::Open(List::Projects),
        Some(&NewChat),
        &["new thread", "project", "pick", "choose", "select"],
    );
    add(
        "New chat without project",
        IconName::SquarePen,
        emit(PaletteEvent::NewScratchChat),
        Some(&NewScratchChat),
        &["new thread", "no project", "none", "chat"],
    );
    add(
        "Open workflows",
        IconName::Play,
        emit(PaletteEvent::OpenWorkflows),
        None,
        &[
            "workflows",
            "runs",
            "automation",
            "scheduled tasks",
            "schedule",
        ],
    );
    if chat && let Some(project) = &context.project {
        for action in engine.project_actions(project).unwrap_or_default() {
            add(
                &format!("Run {}", action.name),
                crate::script_keys::icon(action.icon),
                emit(PaletteEvent::RunAction(action.id)),
                None,
                &["action", "script"],
            );
        }
    }
    if chat {
        add(
            "Find in current chat",
            IconName::Search,
            emit(PaletteEvent::FindInThread),
            Some(&OpenThreadFind),
            &["find", "search", "messages", "plans", "thread"],
        );
    }
    if context.browser {
        add(
            "Find on page in browser",
            IconName::Search,
            emit(PaletteEvent::FindOnPage),
            None,
            &["find", "search", "browser", "preview", "page"],
        );
    }
    if chat {
        add(
            "Copy link or chat ID",
            IconName::Copy,
            emit(PaletteEvent::CopyChatLink),
            Some(&crate::workspace::CopyPullRequest),
            &[
                "copy",
                "share",
                "link",
                "thread",
                "reference",
                "pull request",
            ],
        );
        if context.written {
            add(
                "Copy prompt link",
                IconName::Link,
                emit(PaletteEvent::CopyPromptLink(false)),
                None,
                &["copy", "share", "prompt", "link"],
            );
            if current.is_some() {
                add(
                    "Copy prompt link with repo and model",
                    IconName::Link,
                    emit(PaletteEvent::CopyPromptLink(true)),
                    None,
                    &["copy", "share", "prompt", "link", "repository", "model"],
                );
            }
        }
        if context.popout {
            add(
                "Pop out into window",
                IconName::ExternalLink,
                emit(PaletteEvent::PopOut),
                Some(&crate::workspace::PopOutThread),
                &["pop out", "popout", "window", "thread", "chat"],
            );
        }
        if context.subagents {
            add(
                "Show subagents",
                IconName::Bot,
                emit(PaletteEvent::ShowSubagents),
                None,
                &["subagents", "agents", "lineage", "delegated", "children"],
            );
        }
        add(
            "Delegate subagent thread",
            IconName::Bot,
            emit(PaletteEvent::DelegateSubagent),
            None,
            &["subagent", "delegate"],
        );
        if !context.busy {
            add(
                "Restart agent session",
                IconName::Redo,
                emit(PaletteEvent::RestartAgentSession),
                None,
                &[
                    "restart", "reset", "reload", "agent", "session", "skills", "plugins", "mcp",
                ],
            );
            add(
                "Move to project…",
                IconName::Folder,
                Run::Open(List::MoveTo),
                None,
                &["move", "thread", "project"],
            );
        }
        if let Some((thread, unread)) = context.thread.as_ref().zip(context.unread) {
            add(
                if unread {
                    "Mark as read"
                } else {
                    "Mark unread"
                },
                IconName::Mail,
                emit(PaletteEvent::ToggleRead(thread.clone())),
                None,
                &["read", "unread", "seen", "thread"],
            );
        }
        if let Some(thread) = &context.thread {
            add(
                "Regenerate title",
                IconName::Redo,
                emit(PaletteEvent::RegenerateTitle(thread.clone())),
                None,
                &["rename", "title", "thread"],
            );
            add(
                "Initialize Git",
                IconName::GitBranch,
                emit(PaletteEvent::InitializeGit(thread.clone())),
                None,
                &["git init", "repository"],
            );
        }
    }
    add(
        "Go to file",
        IconName::File,
        Run::Search(SearchMode::Files),
        Some(&OpenFilePicker),
        &["open file", "file picker", "find file", "quick open"],
    );
    add(
        "Search project contents",
        IconName::Search,
        Run::Search(SearchMode::Contents),
        Some(&OpenProjectSearch),
        &[
            "search project",
            "find in files",
            "grep",
            "content search",
            "text search",
        ],
    );
    add(
        "New project",
        IconName::FolderGit2,
        emit(PaletteEvent::AddProjectFrom(AddSource::New)),
        None,
        &["create project", "empty", "repository", "repo", "git init"],
    );
    add(
        "Add project",
        IconName::FolderPlus,
        Run::Open(List::AddProject),
        None,
        &[
            "folder",
            "directory",
            "browse",
            "clone",
            "remote",
            "repository",
            "repo",
            "git",
            "url",
        ],
    );
    if current.is_some() {
        add(
            "Publish repository",
            IconName::Globe,
            emit(PaletteEvent::PublishRepository),
            None,
            &["github", "remote", "push"],
        );
    }
    add(
        "Change theme",
        IconName::Palette,
        Run::Open(List::Themes),
        Some(&ChangeTheme),
        &["theme", "colors", "appearance"],
    );
    add(
        "Change appearance",
        IconName::Monitor,
        Run::Open(List::Appearance),
        Some(&CycleAppearance),
        &["appearance", "light", "dark", "system", "mode"],
    );
    add(
        "Toggle theme editor",
        IconName::Paintbrush,
        emit(PaletteEvent::ToggleThemeEditor),
        Some(&ToggleThemeEditor),
        &["theme", "appearance", "colors", "palette", "customize"],
    );
    add(
        if context.grouped {
            "Stop grouping threads by project"
        } else {
            "Group threads by project"
        },
        IconName::Folder,
        emit(PaletteEvent::ToggleThreadGrouping),
        None,
        &["group by project", "project folders", "sidebar"],
    );
    add(
        "Toggle light or dark mode",
        IconName::Sun,
        emit(PaletteEvent::ToggleAppearance),
        Some(&ToggleAppearance),
        &["appearance", "theme"],
    );
    add(
        "Toggle sidebar",
        IconName::PanelLeft,
        emit(PaletteEvent::ToggleSidebar),
        Some(&ToggleSidebar),
        &["hide", "show"],
    );
    add(
        "Toggle file explorer",
        IconName::Folder,
        emit(PaletteEvent::ToggleFileExplorer),
        Some(&ToggleFileExplorer),
        &["files", "panel"],
    );
    add(
        "Toggle terminal",
        IconName::SquareTerminal,
        emit(PaletteEvent::ToggleTerminal),
        Some(&ToggleTerminal),
        &["shell", "console"],
    );
    add(
        "Toggle browser",
        IconName::Globe,
        emit(PaletteEvent::ToggleBrowser),
        Some(&ToggleBrowser),
        &["preview", "web"],
    );
    add(
        "Toggle side chat",
        IconName::MessageSquare,
        emit(PaletteEvent::ToggleSideChat),
        Some(&ToggleSideChat),
        &["side", "question"],
    );
    add(
        "Open diff review",
        IconName::GitCompare,
        emit(PaletteEvent::OpenReview),
        None,
        &["changes", "diff"],
    );
    add(
        "Open pull requests",
        IconName::GitPullRequest,
        emit(PaletteEvent::OpenPrs),
        None,
        &["pull requests", "merge requests", "prs", "mrs"],
    );
    add(
        "Open issues",
        IconName::CircleDot,
        emit(PaletteEvent::OpenIssues),
        None,
        &["issues", "issue", "bugs", "tracker", "github", "triage"],
    );
    add(
        "Open device panel",
        IconName::Monitor,
        emit(PaletteEvent::OpenDevices),
        None,
        &["ios", "android", "simulator", "emulator"],
    );
    add(
        "Open rich file preview",
        IconName::Eye,
        emit(PaletteEvent::OpenPreview),
        None,
        &["file", "preview", "markdown", "image"],
    );
    add(
        "Open project memory",
        IconName::Database,
        emit(PaletteEvent::OpenMemory),
        None,
        &["memory", "notes"],
    );
    add(
        "Open usage",
        IconName::ChartColumn,
        emit(PaletteEvent::OpenUsage),
        Some(&OpenUsage),
        &[
            "usage",
            "tokens",
            "cost",
            "spend",
            "limits",
            "stats",
            "analytics",
        ],
    );
    for (title, forward, action) in [
        (
            "Focus next workspace area",
            true,
            &FocusNextArea as &(dyn Action + Sync),
        ),
        ("Focus previous workspace area", false, &FocusPreviousArea),
    ]
    .into_iter()
    // Settings covers the areas.
    .filter(|_| !context.settings)
    {
        add(
            title,
            IconName::Monitor,
            emit(PaletteEvent::FocusArea(forward)),
            Some(action),
            &["accessibility", "navigation", "focus", "f6"],
        );
    }
    add(
        "Open settings",
        IconName::Settings,
        emit(PaletteEvent::OpenSettings),
        Some(&OpenSettings),
        &["preferences", "configuration", "keybindings"],
    );
    if let Some(project) = current {
        let pinned = engine.project_meta(&project.id).unwrap_or_default().pinned;
        let title = if pinned {
            "Unpin project"
        } else {
            "Pin project"
        };
        let mut row = Row::new(
            title,
            IconName::Pin,
            emit(PaletteEvent::PinProject(project.id.clone(), !pinned)),
        );
        row = row.detail(project.name.clone());
        out.push(Item::new(row, &["pin", "unpin", "favorite"]));
        let row = Row::new(
            "Project settings",
            IconName::Settings,
            emit(PaletteEvent::ProjectSettings(project.id.clone())),
        )
        .detail(project.name.clone());
        out.push(Item::new(
            row,
            &["name", "icon", "scripts", "model", "workspace", "remove"],
        ));
    }
    let mut add = |title: String, icon: IconName, run: Run, words: &[&str]| {
        out.push(Item::new(Row::new(title, icon, run), words));
    };
    add(
        "Welcome page".into(),
        IconName::Rocket,
        Run::Emit(PaletteEvent::OpenOnboarding),
        &["setup", "onboarding"],
    );
    let settings = engine.settings().unwrap_or_default();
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
            add(
                format!("Open {name} ({})", id.trim()),
                IconName::ExternalLink,
                Run::Link(url),
                &["issues", "tracker"],
            );
        }
    }
    for workflow in settings.workflows.into_iter().filter(|w| w.enabled) {
        add(
            format!("Workflow: {}", workflow.name),
            IconName::Play,
            Run::Emit(PaletteEvent::RunWorkflow(workflow.id)),
            &["run"],
        );
    }
    // It runs in a chat without a project.
    if engine.scratch_available() {
        let row = Row::new(
            "Triage an issue",
            IconName::Bug,
            emit(PaletteEvent::TriageIssue),
        )
        .detail("An agent investigates a Perihelion problem and helps file an issue");
        out.push(Item::new(
            row,
            &[
                "triage", "bug", "issue", "report", "broken", "debug", "help", "support",
            ],
        ));
    }
    out
}

/// Every chat that is not archived, newest first: the part of the catalog that grows,
/// so it is read in the background.
pub(super) fn chats(engine: &Engine, context: &PaletteContext) -> Vec<Chat> {
    let settings = engine.settings().unwrap_or_default();
    let unsent = engine.store().unsent_threads(UNTITLED).unwrap_or_default();
    let mut chats = Vec::new();
    let now = now_ms();
    for project in engine.projects().unwrap_or_default() {
        let meta = engine.project_meta(&project.id).unwrap_or_default();
        for thread in engine.threads(&project.id).unwrap_or_default() {
            if thread.status == ThreadStatus::Archived || unsent.contains(&thread.id) {
                continue;
            }
            let detail = [
                Some(project.name.clone()),
                thread.branch.as_ref().map(|branch| format!("#{branch}")),
                (context.thread.as_ref() == Some(&thread.id)).then(|| "Current thread".to_string()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let mut row = Row::new(
                thread.title.clone(),
                IconName::MessageSquare,
                Run::Emit(PaletteEvent::OpenThread(thread.id.clone())),
            )
            .detail(detail);
            row.glyph = Glyph::Status(thread.status);
            row.time = Some(age(now, thread.updated_at).into());
            chats.push(Chat {
                subject: ThreadSubject {
                    title: SearchText::new(&thread.title),
                    branch: SearchText::new(
                        thread
                            .branch
                            .as_deref()
                            .map(|b| b.strip_prefix("perihelion/").unwrap_or(b))
                            .unwrap_or_default(),
                    ),
                    project: SearchText::new(if meta.archived { "" } else { &project.name }),
                    activity_at: thread.updated_at,
                    pinned: settings
                        .pinned_threads
                        .iter()
                        .any(|id| id == thread.id.as_str()),
                },
                id: thread.id,
                row,
            });
        }
    }
    chats.sort_by_key(|chat| std::cmp::Reverse(chat.subject.activity_at));
    chats
}

pub(super) fn themes(engine: &Engine, cx: &App) -> Vec<Item> {
    let settings = engine.settings().unwrap_or_default();
    let custom = engine.custom_themes().unwrap_or_default();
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
            let mut row = Row::new(
                label,
                IconName::Palette,
                Run::Emit(PaletteEvent::SetTheme(id)),
            );
            row.detail = (!detail.is_empty()).then(|| detail.into());
            Item::new(row, &[])
        })
        .collect()
}

fn appearances(engine: &Engine) -> Vec<Item> {
    let settings = engine.settings().unwrap_or_default();
    let current = (!settings.follow_system_appearance).then_some(settings.dark_mode);
    [
        (None, "System", IconName::Monitor),
        (Some(false), "Light", IconName::Sun),
        (Some(true), "Dark", IconName::Moon),
    ]
    .into_iter()
    .map(|(mode, label, icon)| {
        let mut row = Row::new(label, icon, Run::Emit(PaletteEvent::SetAppearance(mode)));
        row.detail = (mode == current).then(|| "Current".into());
        Item::new(row, &[])
    })
    .collect()
}

fn add_sources() -> Vec<Item> {
    [
        (
            "Local folder",
            IconName::FolderOpen,
            AddSource::Folder,
            ["directory", "browse", "local"],
        ),
        (
            "New project",
            IconName::FolderGit2,
            AddSource::New,
            ["create", "empty", "git init"],
        ),
        (
            "Clone repository",
            IconName::Globe,
            AddSource::Clone,
            ["remote", "git", "url"],
        ),
    ]
    .into_iter()
    .map(|(title, icon, source, words)| {
        let run = Run::Emit(PaletteEvent::AddProjectFrom(source));
        Item::new(Row::new(title, icon, run), &words)
    })
    .collect()
}

impl Catalog {
    /// Everything but the chats, which `known` stands in for.
    pub(super) fn load(
        engine: &Engine,
        context: &PaletteContext,
        known: Arc<Vec<Chat>>,
        cx: &App,
    ) -> Self {
        let projects: Vec<(Project, perihelion_engine::ProjectMeta)> = engine
            .projects()
            .unwrap_or_default()
            .into_iter()
            .map(|project| {
                let meta = engine.project_meta(&project.id).unwrap_or_default();
                (project, meta)
            })
            .collect();
        let current = context.project.as_ref();

        // The open pickers leave archived projects and the scratch folder out;
        // the current one comes first.
        let mut open: Vec<&(Project, perihelion_engine::ProjectMeta)> = projects
            .iter()
            .filter(|(project, meta)| !meta.archived && !engine.is_scratch_project(project))
            .collect();
        open.sort_by_key(|(project, _)| current != Some(&project.id));

        let project_row = |project: &Project, meta: &perihelion_engine::ProjectMeta, run: Run| {
            let mut row = Row::new(project.name.clone(), IconName::Folder, run)
                .detail(project_detail(project, current));
            row.glyph = Glyph::Project(project.name.clone().into(), meta.icon.clone());
            row
        };
        let mut new_chat_in: Vec<Item> = open
            .iter()
            .map(|(project, meta)| {
                let run = Run::Emit(PaletteEvent::NewChatIn(project.id.clone()));
                Item::new(
                    project_row(project, meta, run),
                    &[path_term(&project.root_path)],
                )
            })
            .collect();
        new_chat_in.push(Item::new(
            Row::new(
                "No project",
                IconName::SquarePen,
                Run::Emit(PaletteEvent::NewScratchChat),
            ),
            &["without project"],
        ));

        let project_rows = open
            .iter()
            .map(|(project, meta)| {
                let run = Run::Emit(PaletteEvent::OpenProject(project.id.clone()));
                let mut row = project_row(project, meta, run);
                row.pin = Some((project.id.clone(), meta.pinned));
                Item::new(row, &[path_term(&project.root_path)])
            })
            .collect();

        let mut move_to = Vec::new();
        if let Some(thread) = context.thread.as_ref().filter(|_| !context.busy) {
            for (project, meta) in open.iter().filter(|(p, _)| current != Some(&p.id)) {
                let run = Run::Emit(PaletteEvent::MoveTo(
                    thread.clone(),
                    Some(project.id.clone()),
                ));
                move_to.push(Item::new(
                    project_row(project, meta, run),
                    &[path_term(&project.root_path)],
                ));
            }
            let moving_from_scratch = projects
                .iter()
                .any(|(p, _)| current == Some(&p.id) && engine.is_scratch_project(p));
            if !moving_from_scratch && engine.scratch_available() {
                move_to.push(Item::new(
                    Row::new(
                        perihelion_engine::SCRATCH_PROJECT_NAME,
                        IconName::SquarePen,
                        Run::Emit(PaletteEvent::MoveTo(thread.clone(), None)),
                    ),
                    &[],
                ));
            }
        }

        let lists = [
            new_chat_in,
            themes(engine, cx),
            appearances(engine),
            add_sources(),
            move_to,
        ];
        let current_project = projects
            .iter()
            .map(|(project, _)| project)
            .find(|project| current == Some(&project.id) && !engine.is_scratch_project(project));
        let actions = actions(engine, context, current_project);
        let suggestions = List::ALL
            .iter()
            .zip(&lists)
            // Moving a chat is offered only where the chat can be moved.
            .filter(|(list, _)| {
                **list != List::MoveTo || (context.thread.is_some() && !context.busy)
            })
            .flat_map(|(list, items)| {
                items.iter().map(move |item| {
                    let mut row = item.row.clone();
                    let name = row.title.clone();
                    row.title = list.suggestion(&name).into();
                    Item::new(row, &[&name])
                })
            })
            .collect();
        let settings_rows = setting_entries()
            .into_iter()
            .map(|entry| {
                let row = Row::new(
                    entry.title,
                    IconName::Settings,
                    Run::Emit(PaletteEvent::OpenSetting(entry.key)),
                )
                .detail(format!("Settings · {}", entry.page));
                Item::new(row, &[&entry.words])
            })
            .collect();
        Self {
            actions,
            lists,
            suggestions,
            projects: project_rows,
            settings: settings_rows,
            chats: known,
        }
    }
}
