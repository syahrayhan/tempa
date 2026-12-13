//! The main window: project and thread sidebar, the chat transcript with its
//! composer, and the review, memory and terminal surfaces around it.
//!
//! The view owns presentation state only. Everything durable goes through
//! [`tempa_engine::Engine`]; agent processes are reached through
//! [`tempa_acp::AgentConnection`] and their events are folded into history by
//! the engine's [`TurnRecorder`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, ThemeMode, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    diff::DiffMode,
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    list::ListItem,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel, v_resizable},
    spinner::Spinner,
    text::TextView,
    v_flex,
};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, KeyBinding, MouseButton, ParentElement as _, PathPromptOptions, Pixels, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    WeakEntity, Window, div, img, prelude::FluentBuilder as _, px,
};
use tempa_acp::{
    AgentConnection, AgentEvent, ConfigOption, PermissionDecision, PermissionKind,
    PermissionOption, SessionConfig, ToolKind,
};
use tempa_core::{
    Item, ItemId, ItemKind, ItemStatus, Memory, MemoryFreshness, MemoryScope, Project, ProjectId,
    ProviderSession, Thread, ThreadId, ThreadStatus, now_ms,
};
use tempa_engine::{
    AgentChoice, AppSettings, DiffLayout, Engine, InteractionMode, Isolation, ProjectOrder,
    QuitShortcut, RuntimeMode, SendShortcut, SidebarDensity, StreamingMode, TurnPlan, TurnRecorder,
};
use tempa_git::{BranchInfo, FileChange, PullRequestInfo};

use crate::command_palette::{CommandPaletteView, PaletteEvent};
use crate::device_view::{DeviceEvent, DeviceView};
use crate::file_explorer::{FileExplorerEvent, FileExplorerView};
use crate::onboarding::{OnboardingEvent, OnboardingView};
use crate::pr_view::{PrView, PrViewEvent};
use crate::preview_view::{PreviewEvent, PreviewView};
use crate::review_view::{ReviewEvent, ReviewView};
use crate::settings_view::{SettingsEvent, SettingsView};
use crate::terminal_view::TerminalView;
use crate::theme::{self, Palette};

gpui_kit::actions!(
    tempa,
    [
        ToggleTerminal,
        NewChat,
        ToggleAppearance,
        ToggleFileExplorer,
        OpenCommandPalette,
        OpenSettings,
        ToggleSidebar,
        QuitApp
    ]
);

const KEY_CONTEXT: &str = "Tempa";
const UNTITLED: &str = "New chat";
/// Narrowest chat column the width setting can ask for.
const MIN_CHAT_WIDTH: u16 = 520;
/// Sentinel menu value of the "pin / unpin current model" entry.
/// Element-id section of pinned thread rows.
const PINNED_SECTION: &str = "pinned";
const TOGGLE_FAVORITE: &str = "\u{0}toggle-favorite";
const EXPLORER_WIDTH: f32 = 340.;
/// Default width of the resizable sidebar.
const SIDEBAR_WIDTH: f32 = 256.;
/// Label of the "show in file manager" project menu entry.
#[cfg(target_os = "macos")]
const REVEAL_LABEL: &str = "Reveal in Finder";
#[cfg(not(target_os = "macos"))]
const REVEAL_LABEL: &str = "Reveal in file manager";
/// Prepended to a prompt sent in plan mode.
const PLAN_PREFIX: &str = "[Plan mode: propose a step-by-step plan before making edits.]\n\n";
/// Config option ids or categories shown as the effort / thinking selector.
const TUNING_OPTIONS: [&str; 4] = ["thought_level", "effort", "variant", "agent"];

/// A second quit press within this long confirms [`QuitShortcut::DoublePress`].
const QUIT_CONFIRM: Duration = Duration::from_secs(2);

/// Registers the window's keyboard shortcuts. Call once at startup.
pub fn init(cx: &mut App) {
    #[cfg(target_os = "macos")]
    let keys = [
        "cmd-j",
        "cmd-n",
        "cmd-shift-l",
        "cmd-b",
        "cmd-k",
        "cmd-,",
        "cmd-\\",
        "cmd-q",
    ];
    #[cfg(not(target_os = "macos"))]
    let keys = [
        "ctrl-j",
        "ctrl-n",
        "ctrl-shift-l",
        "ctrl-b",
        "ctrl-k",
        "ctrl-,",
        "ctrl-\\",
        "ctrl-q",
    ];
    cx.bind_keys([
        KeyBinding::new(keys[0], ToggleTerminal, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[1], NewChat, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[2], ToggleAppearance, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[3], ToggleFileExplorer, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[4], OpenCommandPalette, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[5], OpenSettings, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[6], ToggleSidebar, Some(KEY_CONTEXT)),
        KeyBinding::new(keys[7], QuitApp, Some(KEY_CONTEXT)),
    ]);
}

/// A project and its threads, as the sidebar lists them.
struct ProjectEntry {
    project: Project,
    threads: Vec<Thread>,
}

/// How the sidebar groups threads.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SidebarGroupBy {
    #[default]
    Projects,
    Recent,
    Status,
}

/// A running agent process and the turn it is working on, if any.
struct Live {
    connection: AgentConnection,
    /// Distinguishes this process from an earlier one under the same key.
    generation: u64,
    thread_id: ThreadId,
    /// The provider's session id, once the agent has started one.
    native: Option<String>,
    recorder: Option<TurnRecorder>,
    /// The prompt to send as soon as the native session exists.
    pending_prompt: Option<String>,
    /// Permission requests the user has already answered this turn.
    answered: HashSet<String>,
    /// Tool call kinds seen this turn, keyed by `tool_call_id`.
    tool_kinds: HashMap<String, ToolKind>,
    /// Models, modes and options the agent reported for its latest session.
    session_config: Option<SessionConfig>,
    /// Model the latest session was requested with (`None`: the agent's own).
    model: Option<String>,
    /// Option values to apply as soon as the session starts.
    options: Vec<(String, String)>,
}

impl Live {
    /// The permission request still waiting for the user, if any.
    fn permission(&self) -> Option<Permission> {
        let pending = self.recorder.as_ref()?.pending_permission()?;
        if self.answered.contains(&pending.request_id) {
            return None;
        }
        Some(Permission {
            request_id: pending.request_id.clone(),
            title: pending.title.clone().into(),
            options: pending
                .options
                .iter()
                .map(|option| (option.id.clone(), option.label.clone().into()))
                .collect(),
        })
    }
}

/// Starter prompts offered on an empty chat.
const STARTER_PROMPTS: [(IconName, &str); 4] = [
    (IconName::FileText, "Explain this codebase architecture"),
    (IconName::GitBranch, "Review recent git changes & diff"),
    (IconName::CircleAlert, "Find potential bugs in this project"),
    (IconName::Play, "Write unit tests for recent code"),
];

/// `PR #12`, or `PR #12 (3/3)` once CI checks are known.
fn pr_badge(number: u64, checks: &[tempa_git::PrCheck]) -> String {
    if checks.is_empty() {
        return format!("PR #{number}");
    }
    let passing = checks
        .iter()
        .filter(|check| check.state.eq_ignore_ascii_case("success"))
        .count();
    format!("PR #{number} ({passing}/{})", checks.len())
}

/// A permission decision the agent is waiting for.
#[derive(Clone)]
struct Permission {
    request_id: String,
    title: SharedString,
    options: Vec<(String, SharedString)>,
}

/// The thread shown in the main area.
struct OpenThread {
    thread: Thread,
    project: Project,
    workdir: PathBuf,
    items: Vec<Item>,
    sessions: Vec<ProviderSession>,
    changes: Vec<FileChange>,
    branches: Vec<BranchInfo>,
    current_pr: Option<PullRequestInfo>,
    /// CI checks of `current_pr`.
    pr_checks: Vec<tempa_git::PrCheck>,
    /// Trace rows the reader has expanded.
    expanded: HashSet<ItemId>,
    /// Whether the changed-files summary card in the chat is expanded.
    changes_expanded: bool,
    permission: Option<Permission>,
    /// Key into [`Workspace::live`] while a turn is running.
    running: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Chat,
    Review,
    Memory,
    Settings,
    CommandPalette,
    Onboarding,
    Prs,
    Devices,
    Preview,
}

/// The root view of a Tempa window.
pub struct Workspace {
    engine: Engine,
    data_dir: PathBuf,
    agents: Vec<AgentChoice>,
    agent_ix: usize,
    projects: Vec<ProjectEntry>,
    open: Option<OpenThread>,
    panel: Panel,
    composer: Entity<TextareaState>,
    memory_text: Entity<InputState>,
    memory_anchor: Entity<InputState>,
    transcript_scroll: ScrollHandle,
    review: Option<(Entity<ReviewView>, Subscription)>,
    settings_view: Option<(Entity<SettingsView>, Subscription)>,
    palette: Option<(Entity<CommandPaletteView>, Subscription)>,
    onboarding: Option<(Entity<OnboardingView>, Subscription)>,
    pr_view: Option<(Entity<PrView>, Subscription)>,
    device_view: Option<(Entity<DeviceView>, Subscription)>,
    preview_view: Option<(Entity<PreviewView>, Subscription)>,
    /// Unsent composer text per thread, restored when the thread is reopened.
    drafts: HashMap<ThreadId, String>,
    file_explorer: Option<(Entity<FileExplorerView>, Subscription)>,
    explorer_open: bool,
    sidebar_filter: Entity<InputState>,
    sidebar_open: bool,
    group_by: SidebarGroupBy,
    /// Projects whose thread list is folded in the sidebar.
    collapsed_projects: HashSet<ProjectId>,
    /// Archived threads with their project, for the sidebar drawer.
    archived: Vec<(Project, Thread)>,
    archived_open: bool,
    /// Lower-cased text of `sidebar_filter`.
    sidebar_query: String,
    selected_model: Option<String>,
    selected_options: HashMap<String, String>,
    runtime_mode: RuntimeMode,
    interaction_mode: InteractionMode,
    /// Shells per working directory, kept while their thread is off screen.
    terminals: HashMap<PathBuf, Vec<Entity<TerminalView>>>,
    active_terminal: HashMap<PathBuf, usize>,
    terminal_open: bool,
    memories: Vec<Memory>,
    live: HashMap<String, Live>,
    generation: u64,
    /// Threads whose turn is being planned or whose agent is starting.
    preparing: HashSet<ThreadId>,
    /// A chat is being created.
    creating: bool,
    notice: Option<SharedString>,
    /// Bumped when the open thread changes, so late background results are dropped.
    revision: usize,
    /// The saved preferences, kept current by the settings view and toggles.
    settings: AppSettings,
    window_handle: AnyWindowHandle,
    /// Files picked with the paperclip, sent to the agent as `@path` references.
    attached_files: Vec<String>,
    /// A follow-up typed while the agent was busy, sent when its turn ends.
    queued_prompt: Option<(ThreadId, String)>,
    /// The sidebar thread whose title is being edited in place.
    renaming_thread: Option<ThreadId>,
    rename_input: Entity<InputState>,
    /// The new-branch bar above the composer is open.
    branch_bar_open: bool,
    branch_input: Entity<InputState>,
    /// The delegate-subagent bar above the composer is open.
    delegate_bar_open: bool,
    delegate_input: Entity<InputState>,
    /// When quit was last pressed, for [`QuitShortcut::DoublePress`].
    last_quit_press: Option<std::time::Instant>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(
        engine: Engine,
        data_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("Ask the agent to change, explain or run something")
        });
        let memory_text =
            cx.new(|cx| InputState::new(window, cx).placeholder("What should agents remember?"));
        let memory_anchor = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Code it is about, e.g. src/lib.rs::add")
        });
        let sidebar_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter chats"));
        let rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("Thread name"));
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("New branch name"));
        let delegate_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Task for the subagent (runs in a child thread)")
        });
        let settings = engine.settings().unwrap_or_default();
        composer.update(cx, |state, cx| {
            state.set_submit_on_enter(settings.send_shortcut == SendShortcut::Enter, cx)
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &composer,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { secondary, shift } => {
                        let submit = match this.settings.send_shortcut {
                            SendShortcut::Enter => !*shift,
                            SendShortcut::CmdEnter => *secondary,
                        };
                        if submit {
                            this.submit(window, cx);
                        }
                    }
                    // The slash menu follows the text.
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &rename_input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.commit_rename(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &branch_input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.create_branch_from_input(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &delegate_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.delegate_from_input(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &sidebar_filter,
                window,
                |this, state, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.sidebar_query = state.read(cx).value().trim().to_lowercase();
                        cx.notify();
                    }
                },
            ),
        ];
        let agents = engine.agents();
        let agent_ix = settings
            .default_provider_id
            .as_ref()
            .and_then(|id| {
                agents
                    .iter()
                    .position(|agent| &agent.id == id && agent.available)
            })
            .or_else(|| {
                agents
                    .iter()
                    .position(|agent| agent.available && !agent.offline)
            })
            .or_else(|| agents.iter().position(|agent| agent.available))
            .unwrap_or(0);
        let mut this = Self {
            engine,
            data_dir,
            agents,
            agent_ix,
            projects: Vec::new(),
            open: None,
            panel: Panel::Chat,
            composer,
            memory_text,
            memory_anchor,
            transcript_scroll: ScrollHandle::new(),
            review: None,
            settings_view: None,
            palette: None,
            onboarding: None,
            pr_view: None,
            device_view: None,
            preview_view: None,
            drafts: HashMap::new(),
            file_explorer: None,
            explorer_open: false,
            sidebar_filter,
            sidebar_open: true,
            group_by: SidebarGroupBy::default(),
            collapsed_projects: HashSet::new(),
            archived: Vec::new(),
            archived_open: false,
            sidebar_query: String::new(),
            selected_model: settings.default_model_id.clone(),
            selected_options: HashMap::new(),
            runtime_mode: settings.runtime_mode,
            interaction_mode: settings.interaction_mode,
            terminals: HashMap::new(),
            active_terminal: HashMap::new(),
            terminal_open: false,
            memories: Vec::new(),
            live: HashMap::new(),
            generation: 0,
            preparing: HashSet::new(),
            creating: false,
            notice: None,
            revision: 0,
            window_handle: window.window_handle(),
            attached_files: Vec::new(),
            queued_prompt: None,
            renaming_thread: None,
            rename_input,
            branch_bar_open: false,
            branch_input,
            delegate_bar_open: false,
            delegate_input,
            last_quit_press: None,
            settings,
            _subscriptions: subscriptions,
        };
        this.reload_projects();
        if let Some(thread_id) = this.latest_thread_id() {
            this.open_thread(&thread_id, window, cx);
        }
        if !this.settings.onboarding_completed && this.projects.is_empty() {
            this.open_onboarding(window, cx);
        }
        this
    }

    // ---- data -----------------------------------------------------------

    fn fail(&mut self, context: &str, error: impl std::fmt::Display) {
        self.notice = Some(format!("{context}: {error}").into());
    }

    fn latest_thread_id(&self) -> Option<ThreadId> {
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| thread.id.clone())
    }

    fn reload_projects(&mut self) {
        match self.engine.projects() {
            Ok(projects) => {
                self.archived = projects
                    .iter()
                    .flat_map(|project| {
                        self.engine
                            .archived_threads(&project.id)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|thread| (project.clone(), thread))
                    })
                    .collect();
                self.projects = projects
                    .into_iter()
                    .map(|project| {
                        let threads = self.engine.threads(&project.id).unwrap_or_default();
                        ProjectEntry { project, threads }
                    })
                    .collect();
            }
            Err(error) => self.fail("Couldn't read projects", error),
        }
    }

    fn open_thread(&mut self, thread_id: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let view = match self.engine.thread_view(thread_id) {
            Ok(view) => view,
            Err(error) => {
                self.fail("Couldn't open the thread", error);
                cx.notify();
                return;
            }
        };
        let workdir = self
            .engine
            .workdir(&view.thread)
            .unwrap_or_else(|_| PathBuf::from(&view.project.root_path));
        // A turn may have kept running while another thread was on screen.
        let running = self
            .live
            .iter()
            .find(|(_, live)| live.thread_id == view.thread.id && live.recorder.is_some());
        let permission = running.and_then(|(_, live)| live.permission());
        let running = running.map(|(key, _)| key.clone());
        window.set_window_title(&format!("{} — Tempa", view.thread.title));
        // Keep what was typed for the thread being left.
        if let Some(previous) = &self.open {
            let text = self.composer.read(cx).value().to_string();
            if text.trim().is_empty() {
                self.drafts.remove(&previous.thread.id);
            } else {
                self.drafts.insert(previous.thread.id.clone(), text);
            }
        }
        let draft = self
            .drafts
            .get(&view.thread.id)
            .cloned()
            .unwrap_or_default();
        self.revision += 1;
        self.open = Some(OpenThread {
            thread: view.thread,
            project: view.project,
            workdir,
            items: view.items,
            sessions: view.sessions,
            changes: Vec::new(),
            branches: Vec::new(),
            current_pr: None,
            pr_checks: Vec::new(),
            expanded: HashSet::new(),
            changes_expanded: false,
            permission,
            running,
        });
        self.panel = Panel::Chat;
        self.review = None;
        self.pr_view = None;
        self.preview_view = None;
        self.memories.clear();
        self.renaming_thread = None;
        self.branch_bar_open = false;
        self.delegate_bar_open = false;
        if self.terminal_open {
            self.ensure_terminal(window, cx);
        }
        if let Some((explorer, _)) = &self.file_explorer {
            let root = self.open.as_ref().map(|open| open.workdir.clone());
            if let Some(root) = root {
                explorer.update(cx, |explorer, cx| explorer.set_root(root, Vec::new(), cx));
            }
        } else if self.explorer_open {
            self.ensure_explorer(window, cx);
        }
        self.composer.update(cx, |state, cx| {
            state.set_value(draft, window, cx);
            state.focus(window, cx);
        });
        self.refresh_side_data(cx);
        self.start_auto_fetch(cx);
        self.transcript_scroll.scroll_to_bottom();
        // A follow-up queued for this thread waits for it to be on screen.
        if self.queued_prompt.as_ref().is_some_and(|(queued_for, _)| {
            self.open
                .as_ref()
                .is_some_and(|open| open.thread.id == *queued_for && open.running.is_none())
        }) {
            self.dispatch_queued(window, cx);
        }
        cx.notify();
    }

    /// Reloads the working-tree changes and the project's memories off the UI thread.
    fn refresh_side_data(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let project_id = open.project.id.clone();
        let workdir = open.workdir.clone();
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let (changes, memories) = cx
                .background_spawn(async move {
                    (
                        engine.changes(&thread_id).unwrap_or_default(),
                        engine.memories(&project_id, &workdir).unwrap_or_default(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                if let Some(open) = &mut this.open {
                    // The changes card sits at the end of the transcript.
                    if open.changes.len() != changes.len() {
                        this.transcript_scroll.scroll_to_bottom();
                    }
                    open.changes = changes.clone();
                }
                if let Some((explorer, _)) = &this.file_explorer {
                    explorer.update(cx, |explorer, cx| explorer.set_changes(changes, cx));
                }
                this.memories = memories;
                cx.notify();
            });
        })
        .detach();

        // Branches and the pull request come from git and the forge CLI; keep
        // them off the path of the changes so a slow `gh` never delays those.
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        cx.spawn(async move |this, cx| {
            let (branches, pr, checks) = cx
                .background_spawn(async move {
                    let pr = engine.current_pr(&thread_id).unwrap_or_default();
                    let checks = if pr.is_some() {
                        tempa_git::pr_checks(&workdir).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (engine.branches(&thread_id).unwrap_or_default(), pr, checks)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                if let Some(open) = &mut this.open {
                    open.branches = branches;
                    open.current_pr = pr;
                    open.pr_checks = checks;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Creates a chat in `project` and opens it. `prepare` runs first, off the
    /// UI thread, and yields the project: creating a worktree checks files out,
    /// which takes a while in a large repository.
    fn create_chat(
        &mut self,
        context: &'static str,
        prepare: impl FnOnce(&Engine) -> tempa_engine::Result<ProjectId> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_chat_with(context, prepare, None, window, cx);
    }

    /// Like [`Self::create_chat`]; `isolation` overrides the default-worktree setting.
    fn create_chat_with(
        &mut self,
        context: &'static str,
        prepare: impl FnOnce(&Engine) -> tempa_engine::Result<ProjectId> + Send + 'static,
        isolation: Option<Isolation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.creating {
            return;
        }
        self.creating = true;
        cx.notify();
        let engine = self.engine.clone();
        let isolation = isolation.unwrap_or_else(|| {
            self.engine
                .settings()
                .map(|settings| {
                    if settings.default_worktree {
                        Isolation::Worktree
                    } else {
                        Isolation::ProjectRoot
                    }
                })
                .unwrap_or(Isolation::Worktree)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let project_id = prepare(&engine)?;
                    engine.create_thread(&project_id, UNTITLED, isolation)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.creating = false;
                this.reload_projects();
                match result {
                    Ok(thread) => {
                        this.open_thread(&thread.id, window, cx);
                        this.composer
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                    Err(error) => this.fail(context, error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_thread(&mut self, project_id: &ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        // Already looking at an empty chat of this project: just refocus it.
        if self.open.as_ref().is_some_and(|open| {
            open.project.id == *project_id && open.items.is_empty() && open.running.is_none()
        }) {
            self.panel = Panel::Chat;
            self.attached_files.clear();
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
            return;
        }
        // Reuse an idle chat with no messages instead of piling up empty ones.
        if let Some(existing) = self.empty_idle_thread(project_id) {
            self.open_thread(&existing, window, cx);
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
            return;
        }
        let project_id = project_id.clone();
        self.create_chat(
            "Couldn't create the chat",
            move |_| Ok(project_id),
            window,
            cx,
        );
    }

    /// The most recent idle thread of `project_id` that has no messages.
    fn empty_idle_thread(&self, project_id: &ProjectId) -> Option<ThreadId> {
        let entry = self
            .projects
            .iter()
            .find(|entry| entry.project.id == *project_id)?;
        let mut threads: Vec<&Thread> = entry.threads.iter().collect();
        threads.sort_by_key(|thread| std::cmp::Reverse(thread.updated_at));
        threads
            .into_iter()
            .find(|thread| {
                thread.status == ThreadStatus::Idle
                    && self
                        .engine
                        .store()
                        .list_items(&thread.id)
                        .is_ok_and(|items| items.is_empty())
            })
            .map(|thread| thread.id.clone())
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = self
            .open
            .as_ref()
            .map(|open| open.project.id.clone())
            .or_else(|| self.projects.first().map(|entry| entry.project.id.clone()));
        match project_id {
            Some(project_id) => self.new_thread(&project_id, window, cx),
            None => self.open_folder(window, cx),
        }
    }

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.create_chat(
                    "Couldn't open the folder",
                    move |engine| Ok(engine.add_project(&path)?.id),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn open_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.data_dir.join("demo-project");
        self.create_chat(
            "Couldn't create the demo project",
            move |engine| {
                let project = if dir.join(".git").exists() {
                    engine.add_project(&dir)?
                } else {
                    engine.create_demo_project(&dir)?
                };
                Ok(project.id)
            },
            window,
            cx,
        );
    }

    // ---- turns ----------------------------------------------------------

    /// Whether a turn is being planned for the open thread.
    fn preparing_open(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| self.preparing.contains(&open.thread.id))
    }

    /// Enter (or the shortcut the setting picks) in the composer: runs a
    /// complete slash command, otherwise sends the message.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if self.settings.show_slash_menu
            && let Some(command) = slash_exact(&text)
        {
            self.run_slash(command, window, cx);
            return;
        }
        self.send(window, cx);
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() || self.preparing_open() {
            return;
        }
        let Some(open) = &self.open else { return };
        let text = with_attachments(&text, &self.attached_files);
        if open.running.is_some() {
            if self.settings.queue_follow_ups {
                self.queue_follow_up(open.thread.id.clone(), text, window, cx);
            }
            return;
        }
        if self.start_turn(text, window, cx) {
            self.composer
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.attached_files.clear();
        }
    }

    /// Holds `text` back until the running turn of `thread_id` ends.
    fn queue_follow_up(
        &mut self,
        thread_id: ThreadId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match self.queued_prompt.take() {
            Some((queued_for, earlier)) if queued_for == thread_id => {
                format!("{earlier}\n\n{text}")
            }
            _ => text,
        };
        self.queued_prompt = Some((thread_id, text));
        self.attached_files.clear();
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    /// Sends the queued follow-up if its thread is on screen and idle.
    fn dispatch_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread_id, text)) = self.queued_prompt.take() else {
            return;
        };
        let ready = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread_id && open.running.is_none());
        if !ready || self.preparing.contains(&thread_id) {
            self.queued_prompt = Some((thread_id, text));
            return;
        }
        if !self.start_turn(text.clone(), window, cx) {
            // Keep the words: the agent can't take them right now.
            self.queued_prompt = Some((thread_id, text));
        }
        cx.notify();
    }

    /// Runs `dispatch_queued` once the current update ends: events arrive
    /// without a window, which starting a turn needs.
    fn dispatch_queued_soon(&mut self, cx: &mut Context<Self>) {
        let handle = self.window_handle;
        let this = cx.entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| this.dispatch_queued(window, cx))
            });
        });
    }

    /// Starts a turn on the open thread with `text`. Returns `false`, with a
    /// notice, when no agent can take it.
    fn start_turn(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(open) = &self.open else {
            return false;
        };
        let Some(choice) = self.agents.get(self.agent_ix).cloned() else {
            return false;
        };
        if !choice.available {
            self.notice = Some(
                format!(
                    "{} isn't installed on this machine. Pick another agent.",
                    choice.label
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        self.notice = None;

        // Each (provider, model) pair is its own session; a model switch needs a
        // fresh native session, so the old one doesn't count as alive.
        let model = self.selected_model.clone();
        let turn_choice = choice.with_model(model.clone().unwrap_or_else(|| choice.model.clone()));
        let key = format!("{}:{}", open.thread.id, choice.id);
        let existing = self.live.get(&key);
        let native_alive =
            existing.is_some_and(|live| live.native.is_some() && live.model == model);
        let needs_connection = existing.is_none();
        let options: Vec<(String, String)> = self
            .selected_options
            .iter()
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        let prompt = with_plan_prefix(&text, self.interaction_mode);
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        // The agent must work in this thread's checkout whatever is on screen
        // by the time it starts, so the folder travels with the request.
        let workdir = open.workdir.clone();
        self.preparing.insert(thread_id.clone());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let planned = thread_id.clone();
            let agent_dir = workdir.clone();
            let draft = prompt;
            let outcome = cx
                .background_spawn(async move {
                    let plan = engine.begin_turn(&planned, &turn_choice, &draft, native_alive)?;
                    let connection = if needs_connection {
                        Some(engine.connect(&turn_choice, &agent_dir))
                    } else {
                        None
                    };
                    Ok::<_, tempa_engine::Error>((plan, connection))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&thread_id);
                match outcome {
                    Ok((plan, connection)) => {
                        this.turn_started(key, plan, connection, workdir, (model, options), cx)
                    }
                    Err(error) => {
                        this.fail("Couldn't start the turn", error);
                        this.reload_open_thread();
                        this.reload_projects();
                        // Hand the words back so they aren't lost.
                        let still_open = this
                            .open
                            .as_ref()
                            .is_some_and(|open| open.thread.id == thread_id);
                        if still_open && this.composer.read(cx).value().is_empty() {
                            this.composer
                                .update(cx, |state, cx| state.set_value(text, window, cx));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    fn turn_started(
        &mut self,
        key: String,
        plan: TurnPlan,
        connection: Option<
            tempa_engine::Result<(AgentConnection, async_channel::Receiver<AgentEvent>)>,
        >,
        workdir: PathBuf,
        (model, options): (Option<String>, Vec<(String, String)>),
        cx: &mut Context<Self>,
    ) {
        let mut recorder = self.engine.recorder(&plan);
        for warning in &plan.warnings {
            log::warn!("turn planning: {warning}");
        }

        // A new chat takes its title from the first prompt, on screen or not.
        let stored = self.engine.store().get_thread(&plan.thread_id);
        if let Ok(Some(thread)) = stored
            && thread.title == UNTITLED
        {
            let title = title_from(&plan.user_item.text);
            if self.engine.rename_thread(&plan.thread_id, &title).is_ok()
                && let Some(open) = &mut self.open
                && open.thread.id == plan.thread_id
            {
                open.thread.title = title;
            }
        }
        // Show what planning added: the user's message and any handoff marker.
        if let Some(open) = &mut self.open
            && open.thread.id == plan.thread_id
        {
            for item in &plan.new_items {
                upsert(&mut open.items, item.clone());
            }
        }

        match connection {
            Some(Ok((connection, events))) => {
                self.generation += 1;
                let generation = self.generation;
                self.live.insert(
                    key.clone(),
                    Live {
                        connection,
                        generation,
                        thread_id: plan.thread_id.clone(),
                        native: None,
                        recorder: None,
                        pending_prompt: None,
                        answered: HashSet::new(),
                        tool_kinds: HashMap::new(),
                        session_config: None,
                        model: None,
                        options: Vec::new(),
                    },
                );
                let event_key = key.clone();
                cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        let alive = this
                            .update(cx, |this, cx| {
                                this.on_agent_event(&event_key, generation, event, cx)
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                })
                .detach();
            }
            Some(Err(error)) => {
                recorder.finish_if_needed();
                self.fail("Couldn't start the agent", error);
                self.reload_open_thread();
                self.reload_projects();
                return;
            }
            None => {}
        }

        let Some(live) = self.live.get_mut(&key) else {
            // The agent exited between sending and planning.
            recorder.finish_if_needed();
            self.fail(
                "Couldn't start the turn",
                "the agent stopped. Send again to restart it.",
            );
            self.reload_open_thread();
            self.reload_projects();
            return;
        };
        live.recorder = Some(recorder);
        live.answered.clear();
        live.model = model;
        live.options = options;
        let sent = match (&live.native, plan.needs_new_native_session) {
            (Some(native), false) => live.connection.prompt(native, &plan.prompt_text),
            _ => {
                live.native = None;
                live.pending_prompt = Some(plan.prompt_text.clone());
                live.connection
                    .new_session_with_mcp(workdir, &self.engine.enabled_mcp_specs())
            }
        };
        if let Err(error) = sent {
            if let Some(mut live) = self.live.remove(&key)
                && let Some(mut recorder) = live.recorder.take()
            {
                recorder.finish_if_needed();
            }
            self.fail("Couldn't reach the agent", error);
            self.reload_open_thread();
        } else if let Some(open) = &mut self.open
            && open.thread.id == plan.thread_id
        {
            open.running = Some(key);
            open.thread.status = ThreadStatus::Running;
        }
        self.reload_projects();
        self.transcript_scroll.scroll_to_bottom();
    }

    fn on_agent_event(
        &mut self,
        key: &str,
        generation: u64,
        event: AgentEvent,
        cx: &mut Context<Self>,
    ) {
        // Events are routed by key, and a restarted agent reuses its key: the
        // generation tells a dead process's last words from the live one's.
        let Some(live) = self
            .live
            .get_mut(key)
            .filter(|live| live.generation == generation)
        else {
            return;
        };
        if let AgentEvent::SessionStarted { session_id } = &event {
            live.native = Some(session_id.clone());
            // The session's config arrives before this event, so the mode and
            // model are applied now, ahead of the first prompt.
            let wanted_model = live.model.as_deref().filter(|model| *model != "default");
            let model_option = live
                .session_config
                .as_ref()
                .and_then(|config| config.config_options.iter().find(|o| is_model_option(o)));
            // Best effort: an agent that can't switch model or option just says so.
            match (wanted_model, model_option) {
                (Some(model), Some(option)) => {
                    if option.current_value != model {
                        let _ = live
                            .connection
                            .set_config_option(session_id, &option.id, model);
                    }
                }
                (Some(model), None) => {
                    let _ = live.connection.set_model(session_id, model);
                }
                _ => {}
            }
            if let Some(config) = &live.session_config
                && let Some(mode) = acp_mode_for(self.runtime_mode, self.interaction_mode, config)
                && config.current_mode_id.as_deref() != Some(mode.as_str())
            {
                let _ = live.connection.set_mode(session_id, mode);
            }
            for (id, value) in &live.options {
                let _ = live.connection.set_config_option(session_id, id, value);
            }
        }
        let in_turn = live.recorder.is_some();
        let mut changes = Vec::new();
        let mut finished = false;
        if let Some(recorder) = live.recorder.as_mut() {
            changes = recorder.apply(&event);
            finished = recorder.is_finished();
        }
        let mut notice = None;
        match &event {
            AgentEvent::SessionStarted { session_id } => {
                if let Some(prompt) = live.pending_prompt.take()
                    && let Err(error) = live.connection.prompt(session_id, &prompt)
                {
                    notice = Some(format!("Couldn't reach the agent: {error}"));
                    if let Some(recorder) = live.recorder.as_mut() {
                        recorder.finish_if_needed();
                        finished = true;
                    }
                }
            }
            // The session never started, so no result will follow this error.
            AgentEvent::Error { .. } if live.pending_prompt.take().is_some() => {
                if let Some(recorder) = live.recorder.as_mut() {
                    recorder.finish_if_needed();
                    finished = true;
                }
            }
            AgentEvent::SessionConfig { session_id, config } => {
                if let Some(model) = live.model.as_deref().filter(|model| *model != "default")
                    && let Some(opt) = config.config_options.iter().find(|o| o.id == "model")
                    && opt.current_value != model
                {
                    let _ = live
                        .connection
                        .set_config_option(session_id, "model", model);
                }
                if let Some(mode) = acp_mode_for(self.runtime_mode, self.interaction_mode, config)
                    && config.current_mode_id.as_deref() != Some(mode.as_str())
                {
                    let _ = live.connection.set_mode(session_id, mode);
                }
                live.session_config = Some(config.clone());
            }
            AgentEvent::ConfigOptionsUpdated { config_options, .. } => {
                if let Some(config) = &mut live.session_config {
                    config.config_options = config_options.clone();
                }
            }
            AgentEvent::ModeUpdated { mode_id, .. } => {
                if let Some(config) = &mut live.session_config {
                    config.current_mode_id = Some(mode_id.clone());
                }
            }
            AgentEvent::ToolCall {
                tool_call_id, kind, ..
            } => {
                live.tool_kinds.insert(tool_call_id.clone(), *kind);
            }
            AgentEvent::PermissionRequest {
                request_id,
                tool_call_id,
                options,
                ..
            } => {
                let kind = live.tool_kinds.get(tool_call_id).copied();
                if let Some(option_id) = auto_permission(self.runtime_mode, kind, options)
                    && live
                        .connection
                        .respond_permission(request_id, PermissionDecision::Selected(option_id))
                        .is_ok()
                {
                    live.answered.insert(request_id.clone());
                }
            }
            AgentEvent::Exited { .. } => {
                if let Some(recorder) = live.recorder.as_mut() {
                    recorder.finish_if_needed();
                    finished = true;
                }
            }
            _ => {}
        }
        if finished {
            live.recorder = None;
            live.tool_kinds.clear();
        }
        let permission = live.permission();
        let needs_approval =
            permission.is_some() && matches!(event, AgentEvent::PermissionRequest { .. });
        let thread_id = live.thread_id.clone();
        if matches!(event, AgentEvent::Exited { .. }) {
            self.live.remove(key);
        }
        if let Some(notice) = notice {
            self.notice = Some(notice.into());
        }
        if !in_turn {
            if matches!(
                event,
                AgentEvent::SessionConfig { .. }
                    | AgentEvent::ConfigOptionsUpdated { .. }
                    | AgentEvent::ModeUpdated { .. }
            ) {
                cx.notify();
            }
            return;
        }

        let mut approval_changed = false;
        if let Some(open) = &mut self.open
            && open.thread.id == thread_id
        {
            for change in changes {
                upsert(&mut open.items, change.item);
            }
            // Only the agent running this turn owns the turn's state.
            if open.running.as_deref() == Some(key) {
                approval_changed = open.permission.is_some() != permission.is_some();
                open.permission = permission;
                if finished {
                    open.running = None;
                    open.permission = None;
                }
            }
            self.transcript_scroll.scroll_to_bottom();
        } else {
            // Off screen, the sidebar is the only place the state shows.
            approval_changed = true;
        }
        if needs_approval {
            self.notify_thread(&thread_id, "needs your approval", cx);
        }
        if finished {
            self.reload_open_thread();
            self.reload_projects();
            self.refresh_side_data(cx);
            if let Some((review, _)) = &self.review {
                review.update(cx, |review, cx| review.refresh(cx));
            }
            self.notify_thread(&thread_id, "finished", cx);
            let queued_here = self
                .queued_prompt
                .as_ref()
                .is_some_and(|(queued_for, _)| *queued_for == thread_id);
            if queued_here {
                self.dispatch_queued_soon(cx);
            }
        } else if approval_changed
            && matches!(
                event,
                AgentEvent::PermissionRequest { .. } | AgentEvent::ToolCallUpdate { .. }
            )
        {
            self.reload_projects();
        }
        cx.notify();
    }

    /// Tells the user, off the UI thread, that `thread_id` `what`.
    fn notify_thread(&self, thread_id: &ThreadId, what: &str, cx: &mut Context<Self>) {
        if !self.settings.desktop_notifications {
            return;
        }
        let title = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == *thread_id)
            .map(|thread| thread.title.as_str())
            .unwrap_or(UNTITLED);
        let body = format!("{title} {what}");
        let engine = self.engine.clone();
        cx.background_spawn(async move { engine.notify_desktop("Tempa", &body) })
            .detach();
    }

    /// Re-reads the open thread's record, items and sessions from the store.
    fn reload_open_thread(&mut self) {
        let Some(open) = &mut self.open else { return };
        if let Ok(view) = self.engine.thread_view(&open.thread.id) {
            open.thread = view.thread;
            open.sessions = view.sessions;
            if open.running.is_none() {
                open.items = view.items;
            }
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let Some(key) = &open.running else { return };
        if let Some(live) = self.live.get(key) {
            match &live.native {
                Some(native) => {
                    if let Err(error) = live.connection.cancel(native) {
                        self.notice = Some(format!("Couldn't stop the agent: {error}").into());
                    }
                }
                // No session to cancel yet: end the process, which fails the turn.
                None => live.connection.shutdown(),
            }
        }
        cx.notify();
    }

    fn answer_permission(&mut self, option_id: Option<String>, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        let (Some(key), Some(permission)) = (&open.running, open.permission.take()) else {
            return;
        };
        if let Some(live) = self.live.get_mut(key) {
            let decision = match option_id {
                Some(id) => PermissionDecision::Selected(id),
                None => PermissionDecision::Cancelled,
            };
            // The recorder keeps the request until the agent moves on; remember
            // the answer so the buttons don't come back in between.
            live.answered.insert(permission.request_id.clone());
            if let Err(error) = live
                .connection
                .respond_permission(&permission.request_id, decision)
            {
                self.notice = Some(format!("Couldn't send your answer: {error}").into());
            }
        }
        cx.notify();
    }

    fn fork(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let title = format!("{} (fork)", open.thread.title);
        match self.engine.fork_thread(&open.thread.id, None, &title) {
            Ok(thread) => {
                self.reload_projects();
                self.open_thread(&thread.id, window, cx);
            }
            Err(error) => {
                self.fail("Couldn't fork the thread", error);
                cx.notify();
            }
        }
    }

    /// Forks any thread of the sidebar by opening it first.
    fn fork_thread_id(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_thread(thread_id, window, cx);
        match &self.open {
            Some(open) if open.thread.id == *thread_id => {
                if open.running.is_some() || open.items.is_empty() {
                    self.notice = Some("Only an idle thread with messages can be forked.".into());
                    cx.notify();
                } else {
                    self.fork(window, cx);
                }
            }
            _ => cx.notify(),
        }
    }

    fn merge_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        match self.engine.merge_back(&open.thread.id) {
            Ok(merge) => {
                self.reload_projects();
                self.open_thread(&merge.parent_thread_id, window, cx);
                self.notice = Some(
                    format!(
                        "Merged {} {} back into this thread.",
                        merge.items_added,
                        if merge.items_added == 1 {
                            "item"
                        } else {
                            "items"
                        }
                    )
                    .into(),
                );
            }
            Err(error) => self.fail("Couldn't merge back", error),
        }
        cx.notify();
    }

    // ---- panels ---------------------------------------------------------

    fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let review = cx.new(|cx| ReviewView::new(open.workdir.clone(), window, cx));
        let mode = diff_mode_for(self.settings.default_diff_layout);
        review.update(cx, |review, cx| review.set_diff_mode(mode, cx));
        let subscription = cx.subscribe_in(
            &review,
            window,
            |this, _, event: &ReviewEvent, window, cx| {
                match event {
                    ReviewEvent::Closed => this.panel = Panel::Chat,
                    ReviewEvent::ChangesReverted => this.refresh_side_data(cx),
                    ReviewEvent::SendReviewComments(formatted) => {
                        this.panel = Panel::Chat;
                        let current = this.composer.read(cx).value().to_string();
                        let text = if current.trim().is_empty() {
                            formatted.clone()
                        } else {
                            format!("{current}\n\n{formatted}")
                        };
                        this.composer.update(cx, |state, cx| {
                            state.set_value(text, window, cx);
                            state.focus(window, cx);
                        });
                    }
                }
                cx.notify();
            },
        );
        self.review = Some((review, subscription));
        self.panel = Panel::Review;
        cx.notify();
    }

    /// Toggles the pull / merge request panel for the open thread's checkout.
    fn open_prs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Prs {
            self.panel = Panel::Chat;
            cx.notify();
            return;
        }
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let view = cx.new(|cx| PrView::new(workdir, window, cx));
        let subscription = cx.subscribe_in(&view, window, |this, _, event: &PrViewEvent, _, cx| {
            match event {
                PrViewEvent::Close => this.panel = Panel::Chat,
                PrViewEvent::CheckedOut(_) => {
                    this.reload_open_thread();
                    this.refresh_side_data(cx);
                }
            }
            cx.notify();
        });
        self.pr_view = Some((view, subscription));
        self.panel = Panel::Prs;
        cx.notify();
    }

    /// Toggles the iOS Simulator / Android device panel.
    fn open_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Devices {
            self.panel = Panel::Chat;
            cx.notify();
            return;
        }
        let dir = self.data_dir.join("screenshots");
        let view = cx.new(|cx| DeviceView::new(dir, window, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event: &DeviceEvent, window, cx| {
                match event {
                    DeviceEvent::Close => this.panel = Panel::Chat,
                    DeviceEvent::AttachScreenshot(path) => {
                        let workdir = this.terminal_dir();
                        let shown = attachment_label(path, &workdir);
                        if !this.attached_files.contains(&shown) {
                            this.attached_files.push(shown);
                        }
                        this.panel = Panel::Chat;
                        this.composer
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                }
                cx.notify();
            });
        self.device_view = Some((view, subscription));
        self.panel = Panel::Devices;
        cx.notify();
    }

    /// Opens the rich file preview, on `file` when given. Toggles off when the
    /// panel is already showing and no file is asked for.
    fn open_preview(&mut self, file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Preview && file.is_none() {
            self.panel = Panel::Chat;
            cx.notify();
            return;
        }
        let Some(open) = &self.open else { return };
        let root = open.workdir.clone();
        let view = cx.new(|cx| PreviewView::new(root, file, window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &PreviewEvent, window, cx| {
                match event {
                    PreviewEvent::Close => this.panel = Panel::Chat,
                    PreviewEvent::MentionFile(rel) => {
                        this.mention_file(rel, window, cx);
                        this.panel = Panel::Chat;
                        this.composer
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                }
                cx.notify();
            },
        );
        self.preview_view = Some((view, subscription));
        self.panel = Panel::Preview;
        cx.notify();
    }

    fn toggle_delegate_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        self.panel = Panel::Chat;
        self.delegate_bar_open = !self.delegate_bar_open;
        if self.delegate_bar_open {
            self.delegate_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.delegate_input
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// Forks the open thread into a child, switches to it and sends the task.
    fn delegate_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.delegate_input.read(cx).value().trim().to_string();
        let Some(open) = &self.open else { return };
        if task.is_empty() {
            return;
        }
        let title = format!("Subagent: {}", title_from(&task));
        match self.engine.fork_thread(&open.thread.id, None, &title) {
            Ok(child) => {
                self.delegate_bar_open = false;
                self.reload_projects();
                self.open_thread(&child.id, window, cx);
                self.composer
                    .update(cx, |state, cx| state.set_value(task, window, cx));
                self.send(window, cx);
            }
            Err(error) => self.fail("Couldn't delegate to a subagent", error),
        }
        cx.notify();
    }

    /// Quits at once, or on a second press within [`QUIT_CONFIRM`] when the
    /// preference asks for a double press.
    fn quit_pressed(&mut self, cx: &mut Context<Self>) {
        let confirmed = self
            .last_quit_press
            .is_some_and(|at| at.elapsed() <= QUIT_CONFIRM);
        if self.settings.quit_shortcut == QuitShortcut::Direct || confirmed {
            cx.quit();
            return;
        }
        self.last_quit_press = Some(std::time::Instant::now());
        self.notice = Some("Press ⌘Q again to quit".into());
        cx.notify();
    }

    /// Where the terminal for the current screen runs.
    fn terminal_dir(&self) -> PathBuf {
        self.open
            .as_ref()
            .map(|open| open.workdir.clone())
            .unwrap_or_else(|| self.data_dir.clone())
    }

    /// Makes sure the current directory has at least one shell.
    fn ensure_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        if self
            .terminals
            .get(&cwd)
            .is_some_and(|tabs| !tabs.is_empty())
        {
            return;
        }
        self.push_terminal(cwd, window, cx);
    }

    fn push_terminal(&mut self, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| TerminalView::new(cwd.clone(), window, cx));
        let tabs = self.terminals.entry(cwd.clone()).or_default();
        tabs.push(view);
        self.active_terminal.insert(cwd, tabs.len() - 1);
    }

    /// The shell tab on screen for the current directory.
    fn active_terminal_view(&self) -> Option<&Entity<TerminalView>> {
        let cwd = self.terminal_dir();
        let tabs = self.terminals.get(&cwd)?;
        let ix = self.active_terminal.get(&cwd).copied().unwrap_or(0);
        tabs.get(ix.min(tabs.len().checked_sub(1)?))
    }

    fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.active_terminal_view() {
            terminal.read(cx).focus_handle().focus(window, cx);
        }
    }

    fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            self.ensure_terminal(window, cx);
            self.focus_terminal(window, cx);
        }
        cx.notify();
    }

    fn add_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        self.push_terminal(cwd, window, cx);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    fn select_terminal_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        self.active_terminal.insert(cwd, ix);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// Closes shell tab `ix`; closing the last one hides the drawer.
    fn close_terminal_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        let Some(tabs) = self.terminals.get_mut(&cwd) else {
            return;
        };
        if ix < tabs.len() {
            tabs.remove(ix);
        }
        if tabs.is_empty() {
            self.terminals.remove(&cwd);
            self.active_terminal.remove(&cwd);
            self.terminal_open = false;
        } else {
            let last = tabs.len() - 1;
            let active = self.active_terminal.entry(cwd).or_insert(0);
            if ix < *active {
                *active -= 1;
            }
            *active = (*active).min(last);
        }
        cx.notify();
    }

    fn ensure_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_explorer.is_some() {
            return;
        }
        let Some(open) = &self.open else { return };
        let (root, changes) = (open.workdir.clone(), open.changes.clone());
        let view = cx.new(|cx| FileExplorerView::new(root, changes, window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &FileExplorerEvent, window, cx| {
                match event {
                    FileExplorerEvent::MentionFile(path) => this.mention_file(path, window, cx),
                    FileExplorerEvent::OpenPreview(path) => {
                        this.open_preview(Some(path.clone()), window, cx)
                    }
                    FileExplorerEvent::Close => this.explorer_open = false,
                }
                cx.notify();
            },
        );
        self.file_explorer = Some((view, subscription));
    }

    fn toggle_file_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.explorer_open = !self.explorer_open;
        if self.explorer_open {
            self.ensure_explorer(window, cx);
        }
        cx.notify();
    }

    /// Appends ` @path ` to the composer.
    fn mention_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.composer.read(cx).value().to_string();
        let gap = if current.is_empty() || current.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let text = format!("{current}{gap}{} ", mention_ref(path));
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings {
            self.panel = Panel::Chat;
            cx.notify();
            return;
        }
        let view = cx.new(|cx| SettingsView::new(self.engine.clone(), window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SettingsEvent, window, cx| {
                match event {
                    SettingsEvent::Close => this.panel = Panel::Chat,
                    SettingsEvent::SettingsChanged(settings) => {
                        this.apply_settings((**settings).clone(), cx)
                    }
                    SettingsEvent::ProvidersChanged => this.reload_agents(),
                    SettingsEvent::OpenOnboarding => this.open_onboarding(window, cx),
                    SettingsEvent::RunWorkflow(id) => this.run_workflow(id.clone(), window, cx),
                }
                cx.notify();
            },
        );
        self.settings_view = Some((view, subscription));
        self.panel = Panel::Settings;
        cx.notify();
    }

    /// Takes `settings` live: the composer, the chat column and the sidebar
    /// read them on every render.
    fn apply_settings(&mut self, settings: AppSettings, cx: &mut Context<Self>) {
        self.runtime_mode = settings.runtime_mode;
        self.interaction_mode = settings.interaction_mode;
        let enter_sends = settings.send_shortcut == SendShortcut::Enter;
        self.composer
            .update(cx, |state, cx| state.set_submit_on_enter(enter_sends, cx));
        if !settings.queue_follow_ups {
            self.queued_prompt = None;
        }
        self.settings = settings;
    }

    /// Widest the transcript and composer column may grow.
    fn chat_max_width(&self) -> Pixels {
        px(f32::from(self.settings.chat_width.max(MIN_CHAT_WIDTH)))
    }

    /// Re-reads the agent list, keeping the current pick when it still exists.
    fn reload_agents(&mut self) {
        let current = self.agents.get(self.agent_ix).map(|agent| agent.id.clone());
        self.agents = self.engine.agents();
        self.agent_ix = current
            .and_then(|id| self.agents.iter().position(|agent| agent.id == id))
            .or_else(|| self.agents.iter().position(|agent| agent.available))
            .unwrap_or(0);
    }

    fn open_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| OnboardingView::new(self.engine.clone(), window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &OnboardingEvent, window, cx| {
                match event {
                    OnboardingEvent::SettingsChanged(settings) => {
                        this.apply_settings((**settings).clone(), cx);
                        if let Some(id) = &settings.default_provider_id
                            && let Some(ix) = this
                                .agents
                                .iter()
                                .position(|agent| &agent.id == id && agent.available)
                        {
                            this.agent_ix = ix;
                        }
                    }
                    OnboardingEvent::OpenFolder => {
                        this.panel = Panel::Chat;
                        this.onboarding = None;
                        this.open_folder(window, cx);
                    }
                    OnboardingEvent::OpenDemo => {
                        this.panel = Panel::Chat;
                        this.onboarding = None;
                        this.open_demo(window, cx);
                    }
                    OnboardingEvent::Finish => {
                        this.panel = Panel::Chat;
                        this.onboarding = None;
                    }
                }
                cx.notify();
            },
        );
        self.onboarding = Some((view, subscription));
        self.panel = Panel::Onboarding;
        cx.notify();
    }

    /// Starts a thread for the saved workflow `workflow_id` and sends its prompt.
    fn run_workflow(&mut self, workflow_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = self
            .open
            .as_ref()
            .map(|open| open.project.id.clone())
            .or_else(|| self.projects.first().map(|entry| entry.project.id.clone()));
        let Some(project_id) = project_id else {
            self.notice = Some("Open a project before running a workflow.".into());
            self.panel = Panel::Chat;
            cx.notify();
            return;
        };
        self.panel = Panel::Chat;
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { engine.start_workflow_thread(&workflow_id, &project_id) },
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match result {
                    Ok((thread, prompt)) => {
                        this.open_thread(&thread.id, window, cx);
                        this.composer
                            .update(cx, |state, cx| state.set_value(prompt, window, cx));
                        this.send(window, cx);
                    }
                    Err(error) => this.fail("Couldn't run the workflow", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Fetches origin on the `auto_fetch_secs` interval while the current
    /// thread stays open; a newer `revision` ends the loop.
    fn start_auto_fetch(&mut self, cx: &mut Context<Self>) {
        let secs = u64::from(self.settings.auto_fetch_secs);
        let Some(open) = &self.open else { return };
        if secs == 0 {
            return;
        }
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(secs))
                    .await;
                let alive = this
                    .update(cx, |this, _| {
                        this.revision == revision && this.settings.auto_fetch_secs > 0
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                let (engine, id) = (engine.clone(), thread_id.clone());
                // Best effort: offline or remote-less repos just skip the round.
                let _ = cx
                    .background_spawn(async move { engine.fetch_origin(&id) })
                    .await;
                let refreshed = this.update(cx, |this, cx| {
                    if this.revision == revision {
                        this.refresh_side_data(cx);
                    }
                });
                if refreshed.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::CommandPalette {
            self.panel = Panel::Chat;
            cx.notify();
            return;
        }
        let view = cx.new(|cx| CommandPaletteView::new(self.engine.clone(), window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &PaletteEvent, window, cx| {
                this.panel = Panel::Chat;
                match event {
                    PaletteEvent::Close => {}
                    PaletteEvent::OpenThread(id) => this.open_thread(id, window, cx),
                    PaletteEvent::NewChat => this.new_chat(window, cx),
                    PaletteEvent::OpenFolder => this.open_folder(window, cx),
                    PaletteEvent::ToggleTerminal => this.toggle_terminal(window, cx),
                    PaletteEvent::ToggleFileExplorer => this.toggle_file_explorer(window, cx),
                    PaletteEvent::OpenReview => this.open_review(window, cx),
                    PaletteEvent::OpenPrs => this.open_prs(window, cx),
                    PaletteEvent::OpenDevices => this.open_devices(window, cx),
                    PaletteEvent::OpenPreview => this.open_preview(None, window, cx),
                    PaletteEvent::DelegateSubagent => this.toggle_delegate_bar(window, cx),
                    PaletteEvent::OpenMemory => {
                        this.panel = Panel::Memory;
                        this.refresh_side_data(cx);
                    }
                    PaletteEvent::OpenSettings => this.open_settings(window, cx),
                    PaletteEvent::ToggleAppearance => this.toggle_appearance(window, cx),
                    PaletteEvent::OpenOnboarding => this.open_onboarding(window, cx),
                    PaletteEvent::RunWorkflow(id) => this.run_workflow(id.clone(), window, cx),
                }
                cx.notify();
            },
        );
        self.palette = Some((view, subscription));
        self.panel = Panel::CommandPalette;
        cx.notify();
    }

    fn toggle_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if cx.theme().is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        theme::apply_preset(theme::active_preset(), mode, Some(window), cx);
        let mut settings = self.engine.settings().unwrap_or_default();
        settings.dark_mode = mode == ThemeMode::Dark;
        self.settings.dark_mode = settings.dark_mode;
        // Best effort: the toggle still works when the preference can't be saved.
        let _ = self.engine.save_settings(&settings);
        cx.notify();
    }

    fn add_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let text = self.memory_text.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let anchor_text = self.memory_anchor.read(cx).value().trim().to_string();
        let anchor = (!anchor_text.is_empty()).then(|| match anchor_text.split_once("::") {
            Some((path, symbol)) => (path.to_string(), Some(symbol.to_string())),
            None => (anchor_text.clone(), None),
        });
        // Anchored to this thread's checkout, the one freshness is checked against.
        let result = self.engine.add_memory_in(
            &open.project.id,
            &open.workdir,
            &text,
            anchor
                .as_ref()
                .map(|(path, symbol)| (path.as_str(), symbol.as_deref())),
            MemoryScope::Project,
            Some(&open.thread.id),
        );
        match result {
            Ok(_) => {
                self.memory_text
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.memory_anchor
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.notice = None;
                self.refresh_side_data(cx);
            }
            Err(error) => self.fail("Couldn't save the memory", error),
        }
        cx.notify();
    }

    fn verify_memory(&mut self, memory: &Memory, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if let Err(error) = self.engine.verify_memory(&memory.id, &open.workdir) {
            self.fail("Couldn't verify the memory", error);
        }
        self.refresh_side_data(cx);
        cx.notify();
    }

    fn forget_memory(&mut self, memory: &Memory, cx: &mut Context<Self>) {
        if let Err(error) = self.engine.forget_memory(&memory.id) {
            self.fail("Couldn't remove the memory", error);
        }
        self.refresh_side_data(cx);
        cx.notify();
    }

    fn stale_memories(&self) -> usize {
        self.memories
            .iter()
            .filter(|memory| {
                matches!(
                    memory.freshness,
                    MemoryFreshness::Stale | MemoryFreshness::Orphaned
                )
            })
            .count()
    }

    // ---- composer: model, options, modes ----------------------------------

    /// The running agent for the open thread and the picked provider, if any.
    fn active_live(&self) -> Option<&Live> {
        let open = self.open.as_ref()?;
        let choice = self.agents.get(self.agent_ix)?;
        self.live.get(&format!("{}:{}", open.thread.id, choice.id))
    }

    /// The model the next turn runs on.
    fn active_model(&self) -> Option<String> {
        self.selected_model
            .clone()
            .or_else(|| self.agents.get(self.agent_ix).map(|c| c.model.clone()))
    }

    /// Models to offer: what the live agent reports, then the preset's list.
    fn model_choices(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut push = |id: &str, label: &str| {
            if !out.iter().any(|(known, _)| known == id) {
                out.push((id.to_string(), label.to_string()));
            }
        };
        if let Some(config) = self
            .active_live()
            .and_then(|live| live.session_config.as_ref())
        {
            for model in &config.available_models {
                push(&model.id, &model.name);
            }
            for option in config.config_options.iter().filter(|o| is_model_option(o)) {
                for choice in &option.options {
                    push(&choice.value, &choice.name);
                }
            }
        }
        if let Some(choice) = self.agents.get(self.agent_ix) {
            for model in &choice.models {
                push(&model.id, &model.label);
            }
            push(&choice.model, &model_label(&choice.model));
        }
        out
    }

    /// Effort / thinking style options for the picked provider.
    fn option_specs(&self) -> Vec<OptionSpec> {
        let mut out: Vec<OptionSpec> = Vec::new();
        let live = self
            .active_live()
            .and_then(|live| live.session_config.as_ref());
        for option in live
            .into_iter()
            .flat_map(|config| config.config_options.iter())
            .filter(|option| is_tuning_option(&option.id, option.category.as_deref()))
        {
            out.push(OptionSpec {
                id: option.id.clone(),
                label: option.name.clone(),
                current: self
                    .selected_options
                    .get(&option.id)
                    .cloned()
                    .unwrap_or_else(|| option.current_value.clone()),
                values: option
                    .options
                    .iter()
                    .map(|choice| (choice.value.clone(), choice.name.clone()))
                    .collect(),
            });
        }
        if let Some(choice) = self.agents.get(self.agent_ix) {
            for option in &choice.options {
                if out.iter().any(|spec| spec.id == option.id)
                    || !is_tuning_option(&option.id, None)
                {
                    continue;
                }
                out.push(OptionSpec {
                    id: option.id.clone(),
                    label: option.label.clone(),
                    current: self
                        .selected_options
                        .get(&option.id)
                        .cloned()
                        .unwrap_or_else(|| option.default.clone()),
                    values: option
                        .values
                        .iter()
                        .map(|v| (v.clone(), v.clone()))
                        .collect(),
                });
            }
        }
        out
    }

    fn select_agent(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix != self.agent_ix {
            // Model ids and option values belong to one provider.
            self.agent_ix = ix;
            self.selected_model = None;
            self.selected_options.clear();
        }
        cx.notify();
    }

    fn select_model(&mut self, id: String, cx: &mut Context<Self>) {
        self.selected_model = Some(id.clone());
        if let Some(live) = self.active_live()
            && let Some(native) = &live.native
        {
            let option = live
                .session_config
                .as_ref()
                .and_then(|config| config.config_options.iter().find(|o| is_model_option(o)))
                .map(|option| option.id.clone());
            // Best effort: an agent that can't switch live takes it next session.
            let _ = match option {
                Some(option) => live.connection.set_config_option(native, option, &id),
                None => live.connection.set_model(native, &id),
            };
        }
        cx.notify();
    }

    fn select_option(&mut self, id: String, value: String, cx: &mut Context<Self>) {
        if let Some(live) = self.active_live()
            && let Some(native) = &live.native
        {
            let _ = live.connection.set_config_option(native, &id, &value);
        }
        self.selected_options.insert(id, value);
        cx.notify();
    }

    fn set_runtime_mode(&mut self, mode: RuntimeMode, cx: &mut Context<Self>) {
        self.runtime_mode = mode;
        self.persist_modes();
        self.push_mode_to_live();
        cx.notify();
    }

    fn set_interaction_mode(&mut self, mode: InteractionMode, cx: &mut Context<Self>) {
        self.interaction_mode = mode;
        self.persist_modes();
        self.push_mode_to_live();
        cx.notify();
    }

    fn persist_modes(&mut self) {
        let mut settings = self.engine.settings().unwrap_or_default();
        settings.runtime_mode = self.runtime_mode;
        settings.interaction_mode = self.interaction_mode;
        self.settings.runtime_mode = self.runtime_mode;
        self.settings.interaction_mode = self.interaction_mode;
        if let Err(error) = self.engine.save_settings(&settings) {
            self.fail("Couldn't save the setting", error);
        }
    }

    /// Asks the live agent to switch to the mode the two selectors imply.
    fn push_mode_to_live(&self) {
        let Some(live) = self.active_live() else {
            return;
        };
        let (Some(native), Some(config)) = (&live.native, &live.session_config) else {
            return;
        };
        if let Some(mode) = acp_mode_for(self.runtime_mode, self.interaction_mode, config)
            && config.current_mode_id.as_deref() != Some(mode.as_str())
        {
            let _ = live.connection.set_mode(native, mode);
        }
    }

    // ---- git: branch, push -----------------------------------------------

    fn checkout(&mut self, branch: String, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        self.notice = Some(format!("Switching to {branch}…").into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.checkout_branch(&thread_id, &branch).map(|_| branch)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(branch) => {
                        this.notice = Some(format!("Switched to {branch}.").into());
                        if this.revision == revision {
                            this.reload_open_thread();
                            this.refresh_side_data(cx);
                        }
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't switch branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn push_branch(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        self.notice = Some("Pushing…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.push_branch(&thread_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(output) => {
                        let line = output.lines().find(|line| !line.trim().is_empty());
                        this.notice = Some(match line {
                            Some(line) => format!("Pushed. {}", line.trim()).into(),
                            None => "Pushed.".into(),
                        });
                        this.refresh_side_data(cx);
                    }
                    Err(error) => this.fail("Couldn't push", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the new-branch bar, or closes it.
    fn toggle_branch_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_bar_open = !self.branch_bar_open;
        if self.branch_bar_open {
            self.branch_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.branch_input
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    fn create_branch_from_input(&mut self, cx: &mut Context<Self>) {
        let name = self.branch_input.read(cx).value().trim().to_string();
        let Some(open) = &self.open else { return };
        if name.is_empty() {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        self.branch_bar_open = false;
        self.notice = Some(format!("Creating {name}…").into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.create_branch(&thread_id, &name, None).map(|_| name)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(name) => {
                        this.notice = Some(format!("Created and switched to {name}.").into());
                        if this.revision == revision {
                            this.reload_open_thread();
                            this.refresh_side_data(cx);
                        }
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't create the branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn fetch_origin(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        self.notice = Some("Fetching origin…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.fetch_origin(&thread_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.notice = Some("Fetched origin.".into());
                        if this.revision == revision {
                            this.refresh_side_data(cx);
                        }
                    }
                    Err(error) => this.fail("Couldn't fetch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Pushes the branch, then opens a pull request for it.
    fn create_pr(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let title = open.thread.title.clone();
        let revision = self.revision;
        self.notice = Some("Pushing and creating the pull request…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.push_branch(&thread_id)?;
                    engine.create_pr(&thread_id, &title, "", false)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(url) => {
                        this.notice = Some(format!("Pull request created: {url}").into());
                        if this.settings.open_pr_in_browser {
                            cx.open_url(&url);
                        }
                        if this.revision == revision {
                            this.refresh_side_data(cx);
                        }
                    }
                    Err(error) => this.fail("Couldn't create the pull request", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- composer: slash commands, attachments, favorites ---------------------

    /// Clears the composer and carries out a slash command.
    fn run_slash(&mut self, command: SlashCommand, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        match command {
            SlashCommand::Plan => self.set_interaction_mode(InteractionMode::Plan, cx),
            SlashCommand::Default => self.set_interaction_mode(InteractionMode::Default, cx),
            SlashCommand::Review => self.open_review(window, cx),
            SlashCommand::Memory => {
                if self.open.is_some() {
                    self.panel = Panel::Memory;
                    self.refresh_side_data(cx);
                }
            }
            SlashCommand::Explorer => self.toggle_file_explorer(window, cx),
            SlashCommand::Terminal => self.toggle_terminal(window, cx),
            SlashCommand::Settings => self.open_settings(window, cx),
            SlashCommand::Fork => self.fork(window, cx),
            SlashCommand::Push => self.push_branch(cx),
            SlashCommand::New => self.new_chat(window, cx),
            SlashCommand::Delegate => self.toggle_delegate_bar(window, cx),
        }
        cx.notify();
    }

    /// Asks for files to attach to the next message.
    fn attach_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    let shown = attachment_label(&path, &workdir);
                    if !this.attached_files.contains(&shown) {
                        this.attached_files.push(shown);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Pins or unpins the model on screen in the model picker.
    fn toggle_favorite_model(&mut self, cx: &mut Context<Self>) {
        let (Some(choice), Some(model)) = (self.agents.get(self.agent_ix), self.active_model())
        else {
            return;
        };
        let key = favorite_key(&choice.provider, &model);
        match self.engine.toggle_favorite_model(&key) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't save the favorite", error),
        }
        cx.notify();
    }

    // ---- sidebar: pin, rename ---------------------------------------------------

    fn toggle_pin(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        match self.engine.toggle_pin_thread(thread_id.as_str()) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't pin the thread", error),
        }
        cx.notify();
    }

    fn start_rename(&mut self, thread_id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let title = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == thread_id)
            .map(|thread| thread.title.clone())
            .unwrap_or_default();
        self.renaming_thread = Some(thread_id);
        self.rename_input
            .update(cx, |state, cx| state.set_value(title, window, cx));
        self.rename_input
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(thread_id) = self.renaming_thread.take() else {
            return;
        };
        let title = self.rename_input.read(cx).value().trim().to_string();
        if !title.is_empty() {
            match self.engine.rename_thread(&thread_id, &title) {
                Ok(()) => {
                    if let Some(open) = &mut self.open
                        && open.thread.id == thread_id
                    {
                        open.thread.title = title;
                    }
                    self.reload_projects();
                }
                Err(error) => self.fail("Couldn't rename the thread", error),
            }
        }
        cx.notify();
    }

    // ---- thread management -------------------------------------------------

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        cx.notify();
    }

    fn toggle_project_collapsed(&mut self, project_id: &ProjectId, cx: &mut Context<Self>) {
        if !self.collapsed_projects.remove(project_id) {
            self.collapsed_projects.insert(project_id.clone());
        }
        cx.notify();
    }

    /// Starts a chat in `project_id` with an explicit isolation choice.
    fn new_chat_isolated(
        &mut self,
        project_id: &ProjectId,
        isolation: Isolation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_id = project_id.clone();
        self.create_chat_with(
            "Couldn't create the chat",
            move |_| Ok(project_id),
            Some(isolation),
            window,
            cx,
        );
    }

    fn restore_thread(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        match self.engine.unarchive_thread(thread_id) {
            Ok(()) => self.reload_projects(),
            Err(error) => self.fail("Couldn't restore the thread", error),
        }
        cx.notify();
    }

    /// Removes a project (and its chat history) from Tempa; disk files stay.
    fn remove_project(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doomed: HashSet<ThreadId> = self
            .projects
            .iter()
            .filter(|entry| entry.project.id == project_id)
            .flat_map(|entry| entry.threads.iter().map(|thread| thread.id.clone()))
            .chain(
                self.archived
                    .iter()
                    .filter(|(project, _)| project.id == project_id)
                    .map(|(_, thread)| thread.id.clone()),
            )
            .collect();
        let busy = doomed.iter().any(|id| self.preparing.contains(id))
            || self
                .live
                .values()
                .any(|live| doomed.contains(&live.thread_id) && live.recorder.is_some());
        if busy {
            self.notice = Some("Stop the agents before removing this project.".into());
            cx.notify();
            return;
        }
        if let Err(error) = self.engine.remove_project(&project_id) {
            self.fail("Couldn't remove the project", error);
            cx.notify();
            return;
        }
        let keys: Vec<String> = self
            .live
            .iter()
            .filter(|(_, live)| doomed.contains(&live.thread_id))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(live) = self.live.remove(&key) {
                live.connection.shutdown();
            }
        }
        self.collapsed_projects.remove(&project_id);
        self.reload_projects();
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.project.id == project_id)
        {
            match self.latest_thread_id() {
                Some(next) => self.open_thread(&next, window, cx),
                None => {
                    self.open = None;
                    self.review = None;
                    self.panel = Panel::Chat;
                    window.set_window_title("Tempa");
                }
            }
        }
        cx.notify();
    }

    /// Archives (`delete == false`) or deletes a thread off the UI thread.
    fn remove_thread(
        &mut self,
        thread_id: ThreadId,
        delete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let busy = self.preparing.contains(&thread_id)
            || self
                .live
                .values()
                .any(|live| live.thread_id == thread_id && live.recorder.is_some());
        if busy {
            self.notice = Some("Stop the agent before removing this thread.".into());
            cx.notify();
            return;
        }
        let engine = self.engine.clone();
        let target = thread_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if delete {
                        engine.delete_thread(&target, true)
                    } else {
                        engine.archive_thread(&target, false)
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.thread_removed(&thread_id, window, cx),
                    Err(error) => this.fail(
                        if delete {
                            "Couldn't delete the thread"
                        } else {
                            "Couldn't archive the thread"
                        },
                        error,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn thread_removed(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys: Vec<String> = self
            .live
            .iter()
            .filter(|(_, live)| &live.thread_id == thread_id)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(live) = self.live.remove(&key) {
                live.connection.shutdown();
            }
        }
        self.reload_projects();
        if self
            .open
            .as_ref()
            .is_none_or(|open| &open.thread.id != thread_id)
        {
            return;
        }
        match self.latest_thread_id() {
            Some(next) => self.open_thread(&next, window, cx),
            None => {
                self.open = None;
                self.review = None;
                self.panel = Panel::Chat;
                window.set_window_title("Tempa");
            }
        }
    }

    fn agent_label(&self, provider: &str, model: &str) -> SharedString {
        self.agents
            .iter()
            .find(|agent| agent.provider == provider && agent.model == model)
            .map(|agent| agent.label.clone().into())
            .unwrap_or_else(|| format!("{provider} {model}").into())
    }

    // ---- rendering ------------------------------------------------------

    fn render_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let title: SharedString = self
            .open
            .as_ref()
            .map(|open| open.thread.title.clone().into())
            .unwrap_or_else(|| "Tempa".into());
        let is_fork = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.parent_thread_id.is_some());
        let idle = !self.preparing_open()
            && self
                .open
                .as_ref()
                .is_some_and(|open| open.running.is_none() && !open.items.is_empty());
        let dark = cx.theme().is_dark();
        TitleBar::new()
            .child(
                h_flex()
                    .size_full()
                    .pl_1()
                    .pr_2()
                    .gap_2()
                    .child(
                        Button::new("toggle-sidebar")
                            .ghost()
                            .small()
                            .icon(IconName::PanelLeft)
                            .toggled(self.sidebar_open)
                            .accessibility_label("Toggle sidebar")
                            .tooltip_with_action(
                                "Toggle sidebar",
                                &ToggleSidebar,
                                Some(KEY_CONTEXT),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    )
                    .child(
                        img(theme::logo_image())
                            .size(px(18.))
                            .flex_none()
                            .rounded(px(4.)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_medium()
                            .text_color(theme::palette(cx).text_secondary)
                            .child(title),
                    )
                    .child(div().flex_1())
                    .when(is_fork && idle, |this| {
                        this.child(
                            Button::new("merge-back")
                                .outline()
                                .small()
                                .icon(IconName::GitMerge)
                                .label("Merge back")
                                .tooltip("Copy this fork's work into its parent thread")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.merge_back(window, cx)),
                                ),
                        )
                    })
                    .when(idle, |this| {
                        this.child(
                            Button::new("fork")
                                .ghost()
                                .small()
                                .icon(IconName::GitFork)
                                .accessibility_label("Fork thread")
                                .tooltip("Fork this thread")
                                .on_click(cx.listener(|this, _, window, cx| this.fork(window, cx))),
                        )
                    })
                    .child(
                        Button::new("toggle-explorer")
                            .ghost()
                            .small()
                            .icon(IconName::Folder)
                            .toggled(self.explorer_open)
                            .accessibility_label("File explorer")
                            .tooltip_with_action(
                                "File explorer",
                                &ToggleFileExplorer,
                                Some(KEY_CONTEXT),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_file_explorer(window, cx)
                            })),
                    )
                    .child(
                        Button::new("open-palette")
                            .ghost()
                            .small()
                            .icon(IconName::Search)
                            .toggled(self.panel == Panel::CommandPalette)
                            .accessibility_label("Command palette")
                            .tooltip_with_action(
                                "Command palette",
                                &OpenCommandPalette,
                                Some(KEY_CONTEXT),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_command_palette(window, cx)
                            })),
                    )
                    .child(
                        Button::new("open-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .toggled(self.panel == Panel::Settings)
                            .accessibility_label("Settings")
                            .tooltip_with_action("Settings", &OpenSettings, Some(KEY_CONTEXT))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
                            ),
                    )
                    .when(self.open.is_some(), |this| {
                        this.child(
                            Button::new("open-prs")
                                .ghost()
                                .small()
                                .icon(IconName::GitPullRequest)
                                .toggled(self.panel == Panel::Prs)
                                .accessibility_label("Pull requests")
                                .tooltip("Pull requests")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open_prs(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("open-preview")
                                .ghost()
                                .small()
                                .icon(IconName::Eye)
                                .toggled(self.panel == Panel::Preview)
                                .accessibility_label("Rich file preview")
                                .tooltip("Rich file preview")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_preview(None, window, cx)
                                })),
                        )
                        .child(
                            Button::new("toggle-delegate")
                                .ghost()
                                .small()
                                .icon(IconName::Bot)
                                .toggled(self.delegate_bar_open)
                                .accessibility_label("Delegate subagent")
                                .tooltip("Delegate a task to a subagent thread")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_delegate_bar(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("open-devices")
                            .ghost()
                            .small()
                            .icon(IconName::Monitor)
                            .toggled(self.panel == Panel::Devices)
                            .accessibility_label("Devices")
                            .tooltip("iOS / Android devices")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_devices(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("toggle-terminal")
                            .ghost()
                            .small()
                            .icon(IconName::SquareTerminal)
                            .toggled(self.terminal_open)
                            .accessibility_label("Terminal")
                            .tooltip_with_action("Terminal", &ToggleTerminal, Some(KEY_CONTEXT))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_terminal(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("toggle-appearance")
                            .ghost()
                            .small()
                            .icon(if dark { IconName::Sun } else { IconName::Moon })
                            .accessibility_label(if dark {
                                "Switch to light mode"
                            } else {
                                "Switch to dark mode"
                            })
                            .tooltip(if dark {
                                "Switch to light mode"
                            } else {
                                "Switch to dark mode"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_appearance(window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let stale = self.stale_memories();
        let open_id = self.open.as_ref().map(|open| open.thread.id.clone());
        let now = now_ms();

        let query = self.sidebar_query.as_str();
        let row_h = self.row_height();
        let matches = |thread: &Thread, project: &Project| {
            query.is_empty()
                || project.name.to_lowercase().contains(query)
                || thread.title.to_lowercase().contains(query)
        };
        let is_pinned = |thread: &Thread| {
            self.settings
                .pinned_threads
                .iter()
                .any(|id| id == thread.id.as_str())
        };
        let mut rows: Vec<AnyElement> = Vec::new();

        let pinned: Vec<(&Thread, &Project)> = self
            .projects
            .iter()
            .flat_map(|entry| {
                entry
                    .threads
                    .iter()
                    .filter(|thread| matches(thread, &entry.project) && is_pinned(thread))
                    .map(|thread| (thread, &entry.project))
            })
            .collect();
        if !pinned.is_empty() {
            rows.push(self.section_label("Pinned", None, cx));
            for (thread, project) in pinned {
                let tag = (self.group_by != SidebarGroupBy::Projects).then_some(&*project.name);
                rows.push(self.render_thread_row(
                    thread,
                    PINNED_SECTION,
                    tag,
                    open_id.as_ref(),
                    now,
                    cx,
                ));
            }
        }

        match self.group_by {
            SidebarGroupBy::Projects => {
                let keys: Vec<ProjectKey> = self
                    .projects
                    .iter()
                    .map(|entry| ProjectKey {
                        name: entry.project.name.to_lowercase(),
                        created_at: entry.project.created_at,
                        last_used: entry
                            .threads
                            .iter()
                            .map(|thread| thread.updated_at)
                            .max()
                            .unwrap_or(entry.project.created_at),
                    })
                    .collect();
                for ix in project_order(&keys, self.settings.project_order) {
                    let entry = &self.projects[ix];
                    let threads: Vec<&Thread> = entry
                        .threads
                        .iter()
                        .filter(|thread| matches(thread, &entry.project) && !is_pinned(thread))
                        .collect();
                    if !query.is_empty() && threads.is_empty() {
                        continue;
                    }
                    // A project whose threads are all pinned still shows its header.
                    let collapsed =
                        query.is_empty() && self.collapsed_projects.contains(&entry.project.id);
                    rows.push(self.render_project_header(entry, collapsed, cx));
                    if collapsed {
                        continue;
                    }
                    if entry.threads.is_empty() && query.is_empty() {
                        rows.push(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(palette.text_faint)
                                .child("No chats yet")
                                .into_any_element(),
                        );
                    }
                    for thread in threads {
                        rows.push(self.render_thread_row(
                            thread,
                            "thread",
                            None,
                            open_id.as_ref(),
                            now,
                            cx,
                        ));
                    }
                }
            }
            SidebarGroupBy::Recent | SidebarGroupBy::Status => {
                let mut all: Vec<(&Thread, &Project)> = self
                    .projects
                    .iter()
                    .flat_map(|entry| {
                        entry
                            .threads
                            .iter()
                            .filter(|thread| matches(thread, &entry.project) && !is_pinned(thread))
                            .map(|thread| (thread, &entry.project))
                    })
                    .collect();
                all.sort_by_key(|(thread, _)| std::cmp::Reverse(thread.updated_at));
                let groups: Vec<(&'static str, Vec<(&Thread, &Project)>)> = if self.group_by
                    == SidebarGroupBy::Recent
                {
                    TimeBucket::ALL
                        .into_iter()
                        .map(|bucket| {
                            let members = all
                                .iter()
                                .copied()
                                .filter(|(thread, _)| time_bucket(now, thread.updated_at) == bucket)
                                .collect();
                            (bucket.label(), members)
                        })
                        .collect()
                } else {
                    StatusGroup::ALL
                        .into_iter()
                        .map(|group| {
                            let members = all
                                .iter()
                                .copied()
                                .filter(|(thread, _)| status_group(thread.status) == group)
                                .collect();
                            (group.label(), members)
                        })
                        .collect()
                };
                for (label, members) in groups {
                    if members.is_empty() {
                        continue;
                    }
                    rows.push(self.section_label(label, Some(members.len()), cx));
                    for (thread, project) in members {
                        rows.push(self.render_thread_row(
                            thread,
                            label,
                            Some(&project.name),
                            open_id.as_ref(),
                            now,
                            cx,
                        ));
                    }
                }
            }
        }

        let group_pill = |id: &'static str, label: &'static str, value: SidebarGroupBy| {
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .toggled(self.group_by == value)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.group_by = value;
                    cx.notify();
                }))
        };

        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .p_2()
            .gap_px()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(Input::new(&self.sidebar_filter).small())
            .child(
                h_flex()
                    .py_1()
                    .gap_1()
                    .child(group_pill(
                        "group-projects",
                        "Projects",
                        SidebarGroupBy::Projects,
                    ))
                    .child(group_pill("group-recent", "Recent", SidebarGroupBy::Recent))
                    .child(group_pill("group-status", "Status", SidebarGroupBy::Status)),
            )
            .child(
                ListItem::new("new-chat")
                    .h(row_h)
                    .px_2()
                    .rounded(cx.theme().radius)
                    .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx)))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::Plus).small())
                            .child(div().text_sm().child("New chat")),
                    ),
            )
            .child(
                ListItem::new("shared-memory")
                    .h(row_h)
                    .px_2()
                    .rounded(cx.theme().radius)
                    .selected(self.panel == Panel::Memory)
                    .disabled(self.open.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.panel = Panel::Memory;
                        // Code may have changed since the last check.
                        this.refresh_side_data(cx);
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(Icon::new(IconName::Database).small())
                            .child(div().flex_1().text_sm().child("Shared memory"))
                            .when(stale > 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.warning)
                                        .child(format!("{stale} to verify")),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id("thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().gap_px().children(rows)),
            )
            .children(self.render_archived_drawer(cx))
            .child(
                ListItem::new("open-folder")
                    .h(row_h)
                    .px_2()
                    .rounded(cx.theme().radius)
                    .on_click(cx.listener(|this, _, window, cx| this.open_folder(window, cx)))
                    .child(
                        h_flex()
                            .gap_2()
                            .text_color(cx.theme().muted_foreground)
                            .child(Icon::new(IconName::FolderOpen).small())
                            .child(div().text_sm().child("Open folder…")),
                    ),
            )
            .into_any_element()
    }

    /// A small non-collapsible group label, with an optional count.
    fn section_label(
        &self,
        label: &str,
        count: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .mt_2()
            .h(px(26.))
            .pl_2()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(cx.theme().muted_foreground)
                    .child(label.to_owned()),
            )
            .when_some(count, |this, count| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme::palette(cx).text_faint)
                        .child(count.to_string()),
                )
            })
            .into_any_element()
    }

    /// A collapsible project header: chevron, name, count, "+" and "…" menu.
    fn render_project_header(
        &self,
        entry: &ProjectEntry,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let project = entry.project.clone();
        let project_id = project.id.clone();
        let toggle_id = project.id.clone();
        let new_id = project.id.clone();
        let menu_project = project.clone();
        let context_project = project.clone();
        let (menu_owner, context_owner) = (owner.clone(), owner);
        h_flex()
            .mt_2()
            .h(px(26.))
            .pr_1()
            .gap_1()
            .child(
                h_flex()
                    .id(SharedString::from(format!("project-toggle-{project_id}")))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl_1()
                    .gap_1()
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().sidebar_accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_project_collapsed(&toggle_id, cx)
                    }))
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .xsmall()
                        .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        Icon::new(IconName::Folder)
                            .xsmall()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground)
                            .child(project.name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme::palette(cx).text_faint)
                            .child(entry.threads.len().to_string()),
                    )
                    .context_menu(move |menu, _, _| {
                        Self::project_menu(menu, &context_owner, &context_project)
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("new-in-{project_id}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .accessibility_label(format!("New chat in {}", project.name))
                    .tooltip("New chat in this project")
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.new_thread(&new_id, window, cx)
                        }),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("project-menu-{project_id}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .accessibility_label("Project menu")
                    .tooltip("Project menu")
                    .dropdown_menu(move |menu, _, _| {
                        Self::project_menu(menu, &menu_owner, &menu_project)
                    }),
            )
            .into_any_element()
    }

    /// The new-chat / reveal / remove menu of a project.
    fn project_menu(menu: PopupMenu, owner: &WeakEntity<Self>, project: &Project) -> PopupMenu {
        let (wt_owner, wt_id) = (owner.clone(), project.id.clone());
        let (root_owner, root_id) = (owner.clone(), project.id.clone());
        let path = project.root_path.clone();
        let (rm_owner, rm_project) = (owner.clone(), project.clone());
        menu.item(
            PopupMenuItem::new("New chat (Worktree)").on_click(move |_, window, cx| {
                let _ = wt_owner.update(cx, |this, cx| {
                    this.new_chat_isolated(&wt_id, Isolation::Worktree, window, cx)
                });
            }),
        )
        .item(
            PopupMenuItem::new("New chat (Project root)").on_click(move |_, window, cx| {
                let _ = root_owner.update(cx, |this, cx| {
                    this.new_chat_isolated(&root_id, Isolation::ProjectRoot, window, cx)
                });
            }),
        )
        .separator()
        .item(
            PopupMenuItem::new(REVEAL_LABEL).on_click(move |_, _, _| reveal_in_file_manager(&path)),
        )
        .separator()
        .item(
            PopupMenuItem::new("Remove project from Tempa…").on_click(move |_, window, cx| {
                Self::ask_remove_project(&rm_owner, rm_project.clone(), window, cx);
            }),
        )
    }

    /// The "Archived (N)" toggle and, when open, the archived threads.
    fn render_archived_drawer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.archived.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        let owner = cx.entity().downgrade();
        let confirm_delete = self.settings.confirm_delete;
        let row_h = self.row_height();
        let mut drawer = v_flex().gap_px().child(
            ListItem::new("archived-toggle")
                .h(row_h)
                .px_2()
                .rounded(cx.theme().radius)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.archived_open = !this.archived_open;
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            Icon::new(if self.archived_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall(),
                        )
                        .child(
                            div()
                                .text_sm()
                                .child(format!("Archived ({})", self.archived.len())),
                        ),
                ),
        );
        if self.archived_open {
            let mut list = v_flex().gap_px();
            for (project, thread) in &self.archived {
                let (restore_id, delete_id) = (thread.id.clone(), thread.id.clone());
                let delete_owner = owner.clone();
                list = list.child(
                    h_flex()
                        .h(row_h)
                        .pl_4()
                        .pr_1()
                        .gap_1()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().text_sm().child(thread.title.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(palette.text_faint)
                                        .child(project.name.clone()),
                                ),
                        )
                        .child(
                            Button::new(SharedString::from(format!("restore-{}", thread.id)))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Undo)
                                .accessibility_label("Restore thread")
                                .tooltip("Restore")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.restore_thread(&restore_id, cx)
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "delete-archived-{}",
                                thread.id
                            )))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Trash)
                            .accessibility_label("Delete thread")
                            .tooltip("Delete")
                            .on_click(move |_, window, cx| {
                                Self::ask_remove(
                                    &delete_owner,
                                    delete_id.clone(),
                                    true,
                                    confirm_delete,
                                    window,
                                    cx,
                                )
                            }),
                        ),
                );
            }
            drawer = drawer.child(
                div()
                    .id("archived-list")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .child(list),
            );
        }
        Some(drawer.into_any_element())
    }

    /// Sidebar row height for the density preference.
    fn row_height(&self) -> Pixels {
        match self.settings.sidebar_density {
            SidebarDensity::Compact => px(26.),
            SidebarDensity::Comfortable => px(30.),
        }
    }

    /// One thread in the sidebar. `section` keeps element ids unique between
    /// the pinned list and its project; `tag` is a project-name label for
    /// views that mix projects.
    fn render_thread_row(
        &self,
        thread: &Thread,
        section: &str,
        tag: Option<&str>,
        open_id: Option<&ThreadId>,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let pinned = self
            .settings
            .pinned_threads
            .iter()
            .any(|id| id == thread.id.as_str());
        let row_h = self.row_height();
        let thread_id = thread.id.clone();
        let selected = open_id == Some(&thread.id);
        if self.renaming_thread.as_ref() == Some(&thread.id) {
            return h_flex()
                .h(row_h)
                .px_1()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.rename_input).xsmall()),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "rename-cancel-{section}-{}",
                        thread.id
                    )))
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Cancel rename")
                    .tooltip("Cancel rename")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.renaming_thread = None;
                        cx.notify();
                    })),
                )
                .into_any_element();
        }
        let status = match thread.status {
            ThreadStatus::Running => Some(("Working", cx.theme().muted_foreground)),
            ThreadStatus::NeedsApproval => Some(("Needs approval", palette.warning)),
            ThreadStatus::Failed => Some(("Failed", palette.removed)),
            _ => None,
        };
        let group = SharedString::from(format!("row-{section}-{}", thread.id));
        let owner = cx.entity().downgrade();
        let (confirm_archive, confirm_delete) =
            (self.settings.confirm_archive, self.settings.confirm_delete);
        let (menu_owner, menu_id) = (owner.clone(), thread.id.clone());
        let (context_owner, context_id) = (owner.clone(), thread.id.clone());
        let (delete_owner, delete_id) = (owner, thread.id.clone());
        // Clicking an action must never fall through to the row's own click.
        let actions = h_flex()
            .flex_none()
            .gap_px()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!selected, |this| {
                this.hidden()
                    .group_hover(group.clone(), |style| style.flex())
            })
            .child(
                Button::new(SharedString::from(format!(
                    "thread-delete-{section}-{}",
                    thread.id
                )))
                .ghost()
                .xsmall()
                .icon(IconName::Trash)
                .accessibility_label("Delete thread")
                .tooltip("Delete thread")
                .on_click(move |_, window, cx| {
                    Self::ask_remove(
                        &delete_owner,
                        delete_id.clone(),
                        true,
                        confirm_delete,
                        window,
                        cx,
                    )
                }),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "thread-actions-{section}-{}",
                    thread.id
                )))
                .ghost()
                .xsmall()
                .icon(IconName::Ellipsis)
                .accessibility_label("Thread actions")
                .tooltip("Thread actions")
                .dropdown_menu(move |menu, _, _| {
                    Self::thread_menu(
                        menu,
                        &menu_owner,
                        &menu_id,
                        pinned,
                        confirm_archive,
                        confirm_delete,
                    )
                }),
            );
        ListItem::new(SharedString::from(format!("{section}-{}", thread.id)))
            .h(row_h)
            .px_2()
            .rounded(cx.theme().radius)
            .selected(selected)
            .accessibility_label(thread.title.clone())
            .on_click(
                cx.listener(move |this, _, window, cx| this.open_thread(&thread_id, window, cx)),
            )
            .child(
                h_flex()
                    .group(group.clone())
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .when(thread.parent_thread_id.is_some(), |this| {
                        this.child(
                            Icon::new(IconName::GitFork)
                                .xsmall()
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(thread.title.clone()),
                    )
                    .when_some(tag, |this, tag| {
                        this.child(
                            div()
                                .flex_none()
                                .max_w(px(72.))
                                .truncate()
                                .text_xs()
                                .text_color(palette.text_faint)
                                .child(tag.to_owned()),
                        )
                    })
                    .map(|this| match status {
                        Some((label, color)) => {
                            this.child(div().flex_none().text_xs().text_color(color).child(label))
                        }
                        None => this.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(palette.text_faint)
                                .when(!selected, |this| {
                                    this.group_hover(group.clone(), |style| style.hidden())
                                })
                                .child(age(now, thread.updated_at)),
                        ),
                    })
                    .child(actions),
            )
            .context_menu(move |menu, _, _| {
                Self::thread_menu(
                    menu,
                    &context_owner,
                    &context_id,
                    pinned,
                    confirm_archive,
                    confirm_delete,
                )
            })
            .into_any_element()
    }

    /// Asks (when `confirm`) before archiving or deleting `id`, then does it.
    fn ask_remove(
        owner: &WeakEntity<Self>,
        id: ThreadId,
        delete: bool,
        confirm: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !confirm {
            let _ = owner.update(cx, |this, cx| this.remove_thread(id, delete, window, cx));
            return;
        }
        let owner = owner.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let owner = owner.clone();
            let id = id.clone();
            let alert = if delete {
                alert
                    .title("Delete thread?")
                    .description(
                        "This permanently deletes the thread history. A clean worktree is \
                         removed; a worktree with uncommitted changes stays on disk.",
                    )
                    .ok_text("Delete")
                    .ok_variant(ButtonVariant::Danger)
            } else {
                alert
                    .title("Archive thread?")
                    .description(
                        "The thread leaves the sidebar. Restore it from Archived at any time.",
                    )
                    .ok_text("Archive")
            };
            alert.confirm().on_ok(move |_, window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.remove_thread(id.clone(), delete, window, cx)
                });
                true
            })
        });
    }

    /// Always asks before removing a project from Tempa.
    fn ask_remove_project(
        owner: &WeakEntity<Self>,
        project: Project,
        window: &mut Window,
        cx: &mut App,
    ) {
        let owner = owner.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let owner = owner.clone();
            let id = project.id.clone();
            alert
                .title(format!("Remove {} from Tempa?", project.name))
                .description(
                    "The project and its chat history leave Tempa. Files on disk, including \
                     worktrees, are not touched.",
                )
                .ok_text("Remove")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, window, cx| {
                    let _ =
                        owner.update(cx, |this, cx| this.remove_project(id.clone(), window, cx));
                    true
                })
        });
    }

    /// The pin / rename / fork / archive / delete menu of a thread row, used by
    /// both the "…" button and the right-click menu.
    fn thread_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        pinned: bool,
        confirm_archive: bool,
        confirm_delete: bool,
    ) -> PopupMenu {
        let (pin_owner, pin_id) = (owner.clone(), thread_id.clone());
        let (rename_owner, rename_id) = (owner.clone(), thread_id.clone());
        let (fork_owner, fork_id) = (owner.clone(), thread_id.clone());
        let (archive_owner, archive_id) = (owner.clone(), thread_id.clone());
        let (delete_owner, delete_id) = (owner.clone(), thread_id.clone());
        menu.item(
            PopupMenuItem::new(if pinned { "Unpin thread" } else { "Pin thread" }).on_click(
                move |_, _, cx| {
                    let _ = pin_owner.update(cx, |this, cx| this.toggle_pin(&pin_id, cx));
                },
            ),
        )
        .item(
            PopupMenuItem::new("Rename thread").on_click(move |_, window, cx| {
                let _ = rename_owner.update(cx, |this, cx| {
                    this.start_rename(rename_id.clone(), window, cx)
                });
            }),
        )
        .item(
            PopupMenuItem::new("Fork thread").on_click(move |_, window, cx| {
                let _ = fork_owner.update(cx, |this, cx| this.fork_thread_id(&fork_id, window, cx));
            }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Archive thread").on_click(move |_, window, cx| {
                Self::ask_remove(
                    &archive_owner,
                    archive_id.clone(),
                    false,
                    confirm_archive,
                    window,
                    cx,
                );
            }),
        )
        .item(
            PopupMenuItem::new("Delete thread…").on_click(move |_, window, cx| {
                Self::ask_remove(
                    &delete_owner,
                    delete_id.clone(),
                    true,
                    confirm_delete,
                    window,
                    cx,
                );
            }),
        )
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                img(theme::logo_image())
                    .size(px(72.))
                    .rounded(px(16.))
                    .shadow_md(),
            )
            .child(div().mt_2().text_2xl().font_semibold().child("Tempa"))
            .child(
                div()
                    .text_lg()
                    .font_medium()
                    .child("Open a folder to start"),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Each chat works in its own git worktree, and its history follows you \
                         when you switch agents mid-thread.",
                    ),
            )
            .child(
                h_flex()
                    .mt_3()
                    .gap_2()
                    .child(
                        Button::new("welcome-open")
                            .primary()
                            .label("Open folder…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_folder(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("welcome-demo")
                            .outline()
                            .label("Try the demo project")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_demo(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_item(&self, open: &OpenThread, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let expanded = open.expanded.contains(&item.id);
        let item_id = item.id.clone();
        let toggle = cx.listener(move |this, _, _, cx| {
            if let Some(open) = &mut this.open {
                if !open.expanded.remove(&item_id) {
                    open.expanded.insert(item_id.clone());
                }
                cx.notify();
            }
        });
        let element_id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));

        match item.kind {
            ItemKind::UserMessage => div()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(cx.theme().border)
                .bg(palette.surface)
                .shadow_xs()
                .text_sm()
                .child(item.text.clone())
                .into_any_element(),
            ItemKind::AssistantMessage => {
                let streaming = open.running.is_some() && item.status == ItemStatus::InProgress;
                let text = if streaming {
                    streamed_text(self.settings.streaming_mode, &item.text)
                } else {
                    &item.text
                };
                div()
                    .text_sm()
                    .when(!text.is_empty(), |this| {
                        this.child(
                            TextView::markdown(element_id("message"), text.to_string())
                                .selectable(true),
                        )
                    })
                    .into_any_element()
            }
            ItemKind::Reasoning => trace_row(
                element_id("thought"),
                "Thought".into(),
                None,
                expanded.then(|| item.text.clone().into()),
                false,
                &palette,
                cx,
            )
            .on_click(toggle)
            .into_any_element(),
            ItemKind::CommandExecution => {
                let title = item.text.lines().next().unwrap_or_default();
                // Agents title these "Run `cmd`"; the row's verb already says that.
                let command = title
                    .strip_prefix("Run ")
                    .unwrap_or(title)
                    .trim_matches('`');
                let output = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("output"))
                    .and_then(|output| output.as_str())
                    .map(str::to_owned);
                let label = if item.status == ItemStatus::InProgress {
                    "Running"
                } else {
                    "Ran"
                };
                trace_row(
                    element_id("command"),
                    label.into(),
                    Some(command.to_string().into()),
                    expanded.then(|| {
                        output
                            .filter(|output| !output.trim().is_empty())
                            .unwrap_or_else(|| "No output".into())
                            .into()
                    }),
                    item.status == ItemStatus::Failed,
                    &palette,
                    cx,
                )
                .on_click(toggle)
                .into_any_element()
            }
            ItemKind::ToolCall => trace_row(
                element_id("tool"),
                "Used".into(),
                Some(
                    item.text
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string()
                        .into(),
                ),
                None,
                item.status == ItemStatus::Failed,
                &palette,
                cx,
            )
            .into_any_element(),
            ItemKind::FileChange => {
                let path = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("path"))
                    .and_then(|path| path.as_str())
                    .unwrap_or(&item.text)
                    .to_string();
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(palette.text_secondary)
                    .child(
                        Icon::new(IconName::FileText)
                            .small()
                            .text_color(palette.file),
                    )
                    .child(match item.status {
                        ItemStatus::Completed => "Edited",
                        ItemStatus::Failed => "Didn't edit",
                        _ => "Editing",
                    })
                    .child(div().font_family(mono).text_xs().child(path))
                    .into_any_element()
            }
            ItemKind::ProposedPlan => {
                let entries: Vec<(String, String)> = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("entries"))
                    .and_then(|entries| entries.as_array())
                    .map(|entries| {
                        entries
                            .iter()
                            .map(|entry| {
                                let field = |name: &str| {
                                    entry
                                        .get(name)
                                        .and_then(|value| value.as_str())
                                        .unwrap_or_default()
                                        .to_string()
                                };
                                (field("content"), field("status"))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if entries.is_empty() {
                    return div()
                        .text_sm()
                        .text_color(palette.text_secondary)
                        .child(item.text.clone())
                        .into_any_element();
                }
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Plan"),
                    )
                    .children(entries.into_iter().map(|(content, status)| {
                        let done = status == "completed";
                        h_flex()
                            .items_start()
                            .gap_2()
                            .text_sm()
                            .text_color(if done {
                                cx.theme().muted_foreground
                            } else {
                                palette.text_secondary
                            })
                            .child(
                                Icon::new(if done {
                                    IconName::CircleCheck
                                } else if status == "in_progress" {
                                    IconName::CircleDot
                                } else {
                                    IconName::Circle
                                })
                                .small()
                                .mt_0p5(),
                            )
                            .child(div().min_w_0().child(content))
                    }))
                    .into_any_element()
            }
            ItemKind::Error => h_flex()
                .items_start()
                .gap_2()
                .text_sm()
                .text_color(palette.removed)
                .child(Icon::new(IconName::CircleAlert).small().mt_0p5())
                .child(div().min_w_0().child(item.text.clone()))
                .into_any_element(),
            ItemKind::RunInterruptResult => div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Stopped before finishing.")
                .into_any_element(),
            ItemKind::HandoffMarker => self.render_handoff(item, expanded, toggle, cx),
        }
    }

    fn render_handoff(
        &self,
        item: &Item,
        expanded: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let detail = item.detail.clone().unwrap_or_default();
        let text = |name: &str| detail.get(name).and_then(|value| value.as_str());
        let number = |name: &str| detail.get(name).and_then(|value| value.as_u64());
        let Some(to_provider) = text("to_provider") else {
            // A merge-back marker carries only its summary line.
            return h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .rounded(cx.theme().radius)
                .bg(palette.inset)
                .text_xs()
                .text_color(palette.text_secondary)
                .child(Icon::new(IconName::GitMerge).small())
                .child(item.text.clone())
                .into_any_element();
        };
        let target = self.agent_label(to_provider, text("to_model").unwrap_or_default());
        let strategy = match text("strategy") {
            Some("delta_since_target_last_seen") => "Only what it missed since its last turn",
            Some("fork_delta_summary") => "The fork's work, merged back",
            _ => "The whole thread, within budget",
        };
        let micros = number("elapsed_micros").unwrap_or(0);
        let omitted = number("omitted").unwrap_or(0);
        v_flex()
            .rounded(cx.theme().radius)
            .bg(palette.inset)
            .child(
                h_flex()
                    .id(SharedString::from(format!("handoff-{}", item.id)))
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .cursor_pointer()
                    .on_click(toggle)
                    .child(Icon::new(IconName::Repeat).small())
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child("Handed off to")
                            .child(div().font_medium().text_color(cx.theme().foreground).child(target)),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_3()
                            .font_family(mono)
                            .child(format!(
                                "{} / {} tok",
                                compact(number("tokens").unwrap_or(0)),
                                compact(tempa_engine_token_cap())
                            ))
                            .child(format!("{:.1} ms", micros as f64 / 1000.)),
                    ),
            )
            .when(expanded, |this| {
                this.child(
                    v_flex()
                        .px_3()
                        .pb_2()
                        .gap_0p5()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(strategy)
                        .child(format!(
                            "{} items carried intact, {} left out. Nothing was summarised by a model.",
                            number("items").unwrap_or(0),
                            omitted
                        ))
                        .when(omitted > 0, |this| {
                            this.child("The new agent can read left-out items on demand.")
                        }),
                )
            })
            .into_any_element()
    }

    fn render_changes_card(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let count = open.changes.len();
        let (total_add, total_del) = open.changes.iter().fold((0u64, 0u64), |(a, d), c| {
            (a + u64::from(c.additions), d + u64::from(c.deletions))
        });
        let shown = 6;
        let expanded = open.changes_expanded;
        v_flex()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(palette.surface)
            .shadow_xs()
            .child(
                h_flex()
                    .h(px(34.))
                    .pl_3()
                    .pr_1p5()
                    .gap_2()
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child(
                        Icon::new(IconName::FileText)
                            .xsmall()
                            .text_color(palette.file),
                    )
                    .child(div().flex_1().child(format!(
                        "{count} {} changed",
                        if count == 1 { "file" } else { "files" }
                    )))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1p5()
                            .font_family(mono.clone())
                            .when(total_add > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(palette.added)
                                        .child(format!("+{total_add}")),
                                )
                            })
                            .when(total_del > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(palette.removed)
                                        .child(format!("\u{2212}{total_del}")),
                                )
                            }),
                    )
                    .child(
                        Button::new("toggle-changes-card")
                            .ghost()
                            .xsmall()
                            .label(if expanded { "Hide" } else { "Show" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(open) = &mut this.open {
                                    open.changes_expanded = !open.changes_expanded;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("review-changes")
                            .ghost()
                            .xsmall()
                            .label("Review")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_review(window, cx)),
                            ),
                    ),
            )
            .when(expanded, |card| {
                card.children(open.changes.iter().take(shown).map(|change| {
                    h_flex()
                        .h(px(30.))
                        .px_3()
                        .gap_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Icon::new(IconName::FileText)
                                .xsmall()
                                .text_color(palette.file),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(mono.clone())
                                .child(change.path.clone()),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_2()
                                .text_xs()
                                .font_family(mono.clone())
                                .when(change.additions > 0, |this| {
                                    this.child(
                                        div()
                                            .text_color(palette.added)
                                            .child(format!("+{}", change.additions)),
                                    )
                                })
                                .when(change.deletions > 0, |this| {
                                    this.child(
                                        div()
                                            .text_color(palette.removed)
                                            .child(format!("\u{2212}{}", change.deletions)),
                                    )
                                }),
                        )
                }))
                .when(count > shown, |this| {
                    this.child(
                        div()
                            .h(px(28.))
                            .px_3()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("and {} more", count - shown)),
                    )
                })
            })
            .into_any_element()
    }

    fn render_permission(&self, permission: &Permission, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        v_flex()
            .p_3()
            .gap_2()
            .rounded(cx.theme().radius_lg)
            .bg(palette.warning_surface)
            .child(
                div()
                    .text_sm()
                    .child(format!("The agent wants to: {}", permission.title)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .children(
                        permission
                            .options
                            .iter()
                            .enumerate()
                            .map(|(ix, (id, label))| {
                                let id = id.clone();
                                let button =
                                    Button::new(SharedString::from(format!("permission-{id}")))
                                        .small()
                                        .label(label.clone())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.answer_permission(Some(id.clone()), cx)
                                        }));
                                if ix == 0 {
                                    button.primary()
                                } else {
                                    button.outline()
                                }
                            }),
                    )
                    // An agent that offers no choices can still be turned down.
                    .when(permission.options.is_empty(), |this| {
                        this.child(
                            Button::new("permission-cancel")
                                .outline()
                                .small()
                                .label("Don't allow")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.answer_permission(None, cx)),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// A ghost dropdown button that picks one of `choices` and calls `on_select`.
    fn selector(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        tooltip: &'static str,
        choices: Vec<MenuChoice>,
        disabled: bool,
        cx: &mut Context<Self>,
        on_select: impl Fn(&mut Self, String, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let on_select = Rc::new(on_select);
        Button::new(id.into())
            .ghost()
            .small()
            .label(label)
            .dropdown_caret(true)
            .disabled(disabled)
            .tooltip(tooltip)
            .dropdown_menu(move |mut menu, _, _| {
                for choice in &choices {
                    let owner = owner.clone();
                    let on_select = on_select.clone();
                    let value = choice.value.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.label.clone())
                            .checked(choice.checked)
                            .disabled(choice.disabled)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    owner.update(cx, |this, cx| on_select(this, value.clone(), cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// The branch indicator: a menu of branches and push when the thread has git.
    fn render_branch(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let location = match &open.thread.branch {
            Some(branch) => branch.clone(),
            None => "project folder".to_string(),
        };
        if open.branches.is_empty() {
            return h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(IconName::GitBranch).xsmall())
                .child(div().min_w_0().truncate().font_family(mono).child(location))
                .into_any_element();
        }
        let branches: Vec<(String, SharedString, bool)> = open
            .branches
            .iter()
            .map(|branch| {
                let mut label = branch.name.clone();
                if branch.ahead > 0 {
                    label.push_str(&format!("  \u{2191}{}", branch.ahead));
                }
                if branch.behind > 0 {
                    label.push_str(&format!("  \u{2193}{}", branch.behind));
                }
                (branch.name.clone(), label.into(), branch.is_current)
            })
            .collect();
        let running = open.running.is_some() || self.preparing_open();
        let owner = cx.entity().downgrade();
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                Button::new("branch-picker")
                    .ghost()
                    .xsmall()
                    .icon(IconName::GitBranch)
                    .label(location)
                    .dropdown_caret(true)
                    .disabled(running)
                    .tooltip("Switch branch or push")
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu.max_h(px(320.)).scrollable(true);
                        for (name, label, current) in &branches {
                            let owner = owner.clone();
                            let name = name.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label.clone())
                                    .checked(*current)
                                    .disabled(*current)
                                    .on_click(move |_, _, cx| {
                                        let _ = owner
                                            .update(cx, |this, cx| this.checkout(name.clone(), cx));
                                    }),
                            );
                        }
                        let (new_owner, fetch_owner, push_owner, pr_owner) =
                            (owner.clone(), owner.clone(), owner.clone(), owner.clone());
                        menu.separator()
                            .item(PopupMenuItem::new("New branch…").on_click(
                                move |_, window, cx| {
                                    let _ = new_owner
                                        .update(cx, |this, cx| this.toggle_branch_bar(window, cx));
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Fetch origin").on_click(move |_, _, cx| {
                                    let _ =
                                        fetch_owner.update(cx, |this, cx| this.fetch_origin(cx));
                                }),
                            )
                            .item(PopupMenuItem::new("Push branch").on_click(move |_, _, cx| {
                                let _ = push_owner.update(cx, |this, cx| this.push_branch(cx));
                            }))
                            .item(PopupMenuItem::new("Create PR").on_click(move |_, _, cx| {
                                let _ = pr_owner.update(cx, |this, cx| this.create_pr(cx));
                            }))
                    }),
            )
            .when_some(open.current_pr.clone(), |this, pr| {
                this.child(
                    Button::new("current-pr")
                        .ghost()
                        .xsmall()
                        .label(pr_badge(pr.number, &open.pr_checks))
                        .tooltip(pr.title.clone())
                        .on_click(move |_, _, cx| cx.open_url(&pr.url)),
                )
            })
            .into_any_element()
    }

    fn render_composer(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let running = open.running.is_some() || self.preparing_open();
        let choice = self.agents.get(self.agent_ix);
        let agent_choices: Vec<MenuChoice> = self
            .agents
            .iter()
            .enumerate()
            .map(|(ix, agent)| MenuChoice {
                value: ix.to_string(),
                label: if agent.available {
                    agent.label.clone()
                } else {
                    format!("{} (not installed)", agent.label)
                }
                .into(),
                checked: ix == self.agent_ix,
                disabled: !agent.available,
            })
            .collect();
        let usage = choice.and_then(|choice| {
            open.sessions
                .iter()
                .find(|session| {
                    session.provider == choice.provider && session.model == choice.model
                })
                .and_then(|session| Some((session.used_tokens?, session.context_window?)))
        });

        let active_model = self.active_model().unwrap_or_default();
        let provider = choice
            .map(|choice| choice.provider.clone())
            .unwrap_or_default();
        let models = arrange_models(
            self.model_choices(),
            &self.settings.favorite_models,
            &provider,
        );
        let model_label = models
            .iter()
            .find(|(id, _, _)| *id == active_model)
            .map(|(_, label, _)| label.clone())
            .unwrap_or_else(|| model_label(&active_model));
        let active_is_favorite = self
            .settings
            .favorite_models
            .contains(&favorite_key(&provider, &active_model));
        let mut model_choices: Vec<MenuChoice> = models
            .into_iter()
            .map(|(id, label, favorite)| MenuChoice {
                checked: id == active_model,
                value: id,
                label: if favorite {
                    format!("\u{2605} {label}")
                } else {
                    label
                }
                .into(),
                disabled: false,
            })
            .collect();
        model_choices.push(MenuChoice {
            value: TOGGLE_FAVORITE.to_string(),
            label: if active_is_favorite {
                "\u{2605} Unpin current model"
            } else {
                "\u{2605} Pin current model"
            }
            .into(),
            checked: false,
            disabled: active_model.is_empty(),
        });

        let options = self.option_specs();
        let runtime_choices: Vec<MenuChoice> = RuntimeMode::ALL
            .iter()
            .map(|mode| MenuChoice {
                value: mode.id().to_string(),
                label: format!("{} \u{2014} {}", mode.label(), mode.description()).into(),
                checked: *mode == self.runtime_mode,
                disabled: false,
            })
            .collect();
        let interaction_choices: Vec<MenuChoice> = InteractionMode::ALL
            .iter()
            .map(|mode| MenuChoice {
                value: mode.id().to_string(),
                label: mode.label().into(),
                checked: *mode == self.interaction_mode,
                disabled: false,
            })
            .collect();

        let mut selectors = h_flex().gap_0p5().flex_wrap();
        selectors = selectors
            .child(Self::selector(
                "agent-picker",
                choice
                    .map(|choice| choice.label.clone())
                    .unwrap_or_else(|| "No agent".into()),
                "Switching agents hands the thread's history over",
                agent_choices,
                running,
                cx,
                |this, value, cx| {
                    if let Ok(ix) = value.parse() {
                        this.select_agent(ix, cx);
                    }
                },
            ))
            .child(Self::selector(
                "model-picker",
                model_label,
                "Model",
                model_choices,
                running,
                cx,
                |this, value, cx| {
                    if value == TOGGLE_FAVORITE {
                        this.toggle_favorite_model(cx);
                    } else {
                        this.select_model(value, cx);
                    }
                },
            ));
        for spec in options {
            let id = spec.id.clone();
            let choices = spec
                .values
                .iter()
                .map(|(value, label)| MenuChoice {
                    value: value.clone(),
                    label: label.clone().into(),
                    checked: *value == spec.current,
                    disabled: false,
                })
                .collect();
            let current = spec
                .values
                .iter()
                .find(|(value, _)| *value == spec.current)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| spec.current.clone());
            selectors = selectors.child(Self::selector(
                format!("option-{}", spec.id),
                format!("{}: {current}", spec.label),
                "Effort and thinking",
                choices,
                running,
                cx,
                move |this, value, cx| this.select_option(id.clone(), value, cx),
            ));
        }
        selectors = selectors
            .child(Self::selector(
                "runtime-mode",
                self.runtime_mode.label(),
                "How permission requests are handled",
                runtime_choices,
                false,
                cx,
                |this, value, cx| this.set_runtime_mode(RuntimeMode::from_id(&value), cx),
            ))
            .child(Self::selector(
                "interaction-mode",
                self.interaction_mode.label(),
                "Plan mode asks the agent for a plan before it edits",
                interaction_choices,
                false,
                cx,
                |this, value, cx| this.set_interaction_mode(InteractionMode::from_id(&value), cx),
            ));

        v_flex()
            .px_3()
            .pt_2()
            .pb_1p5()
            .gap_1()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().input)
            .bg(palette.surface)
            .shadow_xs()
            .when(!self.attached_files.is_empty(), |this| {
                this.child(h_flex().flex_wrap().gap_1().children(
                    self.attached_files.iter().enumerate().map(|(ix, file)| {
                        h_flex()
                            .h(px(22.))
                            .pl_2()
                            .pr_0p5()
                            .gap_1()
                            .rounded(cx.theme().radius)
                            .bg(palette.inset)
                            .text_xs()
                            .font_family(mono.clone())
                            .text_color(palette.text_secondary)
                            .child(div().max_w(px(220.)).truncate().child(file.clone()))
                            .child(
                                Button::new(SharedString::from(format!("detach-{ix}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Remove attachment")
                                    .tooltip("Remove attachment")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if ix < this.attached_files.len() {
                                            this.attached_files.remove(ix);
                                        }
                                        cx.notify();
                                    })),
                            )
                    }),
                ))
            })
            .child(Textarea::new(&self.composer).appearance(false))
            .child(selectors)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("attach")
                            .ghost()
                            .small()
                            .icon(IconName::Paperclip)
                            .accessibility_label("Attach files")
                            .tooltip("Attach files")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.attach_files(window, cx)),
                            ),
                    )
                    .child(self.render_branch(open, cx))
                    .when_some(usage, |this, (used, window_size)| {
                        let percent = (used as f64 / window_size.max(1) as f64 * 100.).round();
                        this.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{percent:.0}% context")),
                        )
                    })
                    .when(running && self.settings.queue_follow_ups, |this| {
                        this.child(
                            Button::new("queue")
                                .outline()
                                .small()
                                .label("Queue")
                                .tooltip("Send this when the agent finishes")
                                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                        )
                    })
                    .child(if running {
                        Button::new("stop")
                            .outline()
                            .small()
                            .icon(IconName::Square)
                            .accessibility_label("Stop")
                            .tooltip("Stop the agent")
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    } else {
                        Button::new("send")
                            .primary()
                            .small()
                            .icon(IconName::ArrowUp)
                            .loading(self.preparing_open())
                            .accessibility_label("Send")
                            .tooltip("Send")
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
                    }),
            )
            .into_any_element()
    }

    /// Cards that sit right above the composer: the slash menu, the queued
    /// follow-up and the new-branch bar.
    fn render_composer_extras(&self, open: &OpenThread, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let mut out: Vec<AnyElement> = Vec::new();

        if self.settings.show_slash_menu {
            let commands = slash_matches(self.composer.read(cx).value().as_ref());
            if !commands.is_empty() {
                out.push(
                    v_flex()
                        .p_1()
                        .rounded(cx.theme().radius_lg)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(palette.surface)
                        .shadow_md()
                        .children(commands.into_iter().map(|command| {
                            ListItem::new(SharedString::from(format!("slash-{}", command.name())))
                                .h(px(28.))
                                .px_2()
                                .rounded(cx.theme().radius)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_slash(command, window, cx)
                                }))
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .child(
                                            div()
                                                .w(px(84.))
                                                .flex_none()
                                                .text_sm()
                                                .font_family(mono.clone())
                                                .child(command.name()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(command.description()),
                                        ),
                                )
                        }))
                        .into_any_element(),
                );
            }
        }

        if let Some((queued_for, text)) = &self.queued_prompt
            && *queued_for == open.thread.id
        {
            let preview = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("");
            out.push(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .bg(palette.inset)
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child(div().flex_none().font_medium().child("Queued follow-up"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(preview.to_string()),
                    )
                    .child(
                        Button::new("cancel-queued")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Cancel queued follow-up")
                            .tooltip("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.queued_prompt = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }

        if self.delegate_bar_open {
            out.push(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .child(Icon::new(IconName::Bot).xsmall())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.delegate_input).small()),
                    )
                    .child(
                        Button::new("delegate-submit")
                            .primary()
                            .xsmall()
                            .label("Delegate Subagent")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delegate_from_input(window, cx)
                            })),
                    )
                    .child(
                        Button::new("delegate-cancel")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.delegate_bar_open = false;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }

        if self.branch_bar_open {
            out.push(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .child(Icon::new(IconName::GitBranch).xsmall())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.branch_input).small()),
                    )
                    .child(
                        Button::new("branch-create")
                            .primary()
                            .xsmall()
                            .label("Create")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.create_branch_from_input(cx)),
                            ),
                    )
                    .child(
                        Button::new("branch-cancel")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.branch_bar_open = false;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// The empty-chat start screen: guardrail pill and starter prompts.
    fn render_start_screen(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let branch = open
            .branches
            .iter()
            .find(|branch| branch.is_current)
            .map(|branch| branch.name.clone())
            .or_else(|| open.thread.branch.clone())
            .unwrap_or_else(|| "project folder".to_string());
        let pill = h_flex()
            .gap_1p5()
            .items_center()
            .px_2p5()
            .py_1()
            .rounded(px(999.))
            .border_1()
            .border_color(palette.accent)
            .bg(palette.accent_surface)
            .text_xs()
            .child(
                Icon::new(IconName::Settings)
                    .xsmall()
                    .text_color(palette.accent),
            )
            .child(format!(
                "{} \u{b7} {}",
                self.runtime_mode.label(),
                self.interaction_mode.label()
            ));
        let cards = STARTER_PROMPTS
            .iter()
            .enumerate()
            .map(|(ix, (icon, prompt))| {
                let text = *prompt;
                h_flex()
                    .id(SharedString::from(format!("starter-{ix}")))
                    .cursor_pointer()
                    .gap_2()
                    .items_center()
                    .p_3()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .hover(|this| this.bg(palette.accent_surface).border_color(palette.accent))
                    .child(Icon::new(*icon).small().text_color(palette.accent))
                    .child(div().flex_1().min_w_0().text_sm().child(text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.composer.update(cx, |state, cx| {
                            state.set_value(text, window, cx);
                            state.focus(window, cx);
                        });
                    }))
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap_3()
            .px_5()
            .child(img(theme::logo_image()).size(px(40.)).rounded(px(10.)))
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child("What should we forge?"),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_sm()
                    .text_color(muted)
                    .child(open.project.name.clone())
                    .child(Icon::new(IconName::GitBranch).xsmall())
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(branch),
                    ),
            )
            .child(pill)
            .child(
                div()
                    .mt_2()
                    .w_full()
                    .max_w(px(560.))
                    .grid()
                    .grid_cols(2)
                    .gap_2()
                    .children(cards),
            )
            .into_any_element()
    }

    /// A "Subagents (N)" strip of the open thread's child threads.
    fn render_subagents(&self, open: &OpenThread, cx: &mut Context<Self>) -> Option<AnyElement> {
        let children: Vec<&Thread> = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|child| child.parent_thread_id.as_ref() == Some(&open.thread.id))
            .collect();
        if children.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        let chips = children.into_iter().map(|child| {
            let (status, color) = match child.status {
                ThreadStatus::Running => ("Working", cx.theme().muted_foreground),
                ThreadStatus::NeedsApproval => ("Needs approval", palette.warning),
                ThreadStatus::Failed => ("Failed", palette.removed),
                ThreadStatus::Archived => ("Archived", palette.text_faint),
                ThreadStatus::Idle => ("Idle", palette.added),
            };
            let id = child.id.clone();
            h_flex()
                .id(SharedString::from(format!("subagent-{}", child.id)))
                .flex_none()
                .max_w(px(260.))
                .px_2()
                .py_0p5()
                .gap_1p5()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(palette.surface)
                .cursor_pointer()
                .child(Icon::new(IconName::Bot).xsmall())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .child(child.title.clone()),
                )
                .child(div().flex_none().text_xs().text_color(color).child(status))
                .on_click(cx.listener(move |this, _, window, cx| this.open_thread(&id, window, cx)))
        });
        let count = chips.len();
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px_5()
                .pt_2()
                .gap_2()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_medium()
                        .text_color(palette.text_secondary)
                        .child(format!("Subagents ({count})")),
                )
                .children(chips)
                .into_any_element(),
        )
    }

    fn render_chat(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let max_width = self.chat_max_width();
        let column = || v_flex().w_full().max_w(max_width).mx_auto();
        let empty = open.items.is_empty();

        let mut transcript = column().px_5().pt_4().pb_3().gap_3();
        for item in &open.items {
            transcript = transcript.child(self.render_item(open, item, cx));
        }
        if open.running.is_some() && open.permission.is_none() {
            transcript = transcript.child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().small())
                    .child("Working"),
            );
        }
        if let Some(permission) = &open.permission {
            transcript = transcript.child(self.render_permission(permission, cx));
        }
        if !open.changes.is_empty() && open.running.is_none() {
            transcript = transcript.child(self.render_changes_card(open, cx));
        }

        let subagents = self.render_subagents(open, cx);
        v_flex()
            .size_full()
            .min_h_0()
            .children(subagents)
            .child(if empty {
                self.render_start_screen(open, cx)
            } else {
                div()
                    .id("transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.transcript_scroll)
                    .child(transcript)
                    .into_any_element()
            })
            .when_some(self.notice.clone(), |this, notice| {
                this.child(
                    column().px_5().pb_2().child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .rounded(cx.theme().radius)
                            .bg(palette.inset)
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(div().flex_1().min_w_0().child(notice))
                            .child(
                                Button::new("dismiss-notice")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.notice = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
                )
            })
            .child(
                column()
                    .px_5()
                    .pb_4()
                    .gap_2()
                    .children(self.render_composer_extras(open, cx))
                    .child(self.render_composer(open, cx)),
            )
            .into_any_element()
    }

    fn render_memory(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let rows = self.memories.iter().map(|memory| {
            let (status, color) = match memory.freshness {
                MemoryFreshness::Fresh => ("Up to date", palette.added),
                MemoryFreshness::Stale => ("Code changed", palette.warning),
                MemoryFreshness::Orphaned => ("Code removed", palette.removed),
                MemoryFreshness::Unanchored => ("Not tied to code", cx.theme().muted_foreground),
            };
            let anchor = memory.anchor.as_ref().map(|anchor| match &anchor.symbol {
                Some(symbol) => format!("{}::{symbol}", anchor.path),
                None => anchor.path.clone(),
            });
            let needs_check = matches!(memory.freshness, MemoryFreshness::Stale);
            let verify_target = memory.clone();
            let forget_target = memory.clone();
            h_flex()
                .items_start()
                .px_3()
                .py_2p5()
                .gap_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(div().text_sm().child(memory.text.clone()))
                        .child(
                            h_flex()
                                .gap_3()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(div().text_color(color).child(status))
                                .when_some(anchor, |this, anchor| {
                                    this.child(div().font_family(mono.clone()).child(anchor))
                                }),
                        ),
                )
                .when(needs_check, |this| {
                    this.child(
                        Button::new(SharedString::from(format!("verify-{}", memory.id)))
                            .outline()
                            .small()
                            .label("Still true")
                            .tooltip("Keep this memory and anchor it to the current code")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.verify_memory(&verify_target, cx)
                            })),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("forget-{}", memory.id)))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .accessibility_label("Forget this memory")
                        .tooltip("Forget")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.forget_memory(&forget_target, cx)
                        })),
                )
        });

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(40.))
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("memory-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .accessibility_label("Back to chat")
                            .tooltip("Back to chat")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.panel = Panel::Chat;
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().font_medium().child("Shared memory"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Given to every agent that joins a thread in this project"),
                    ),
            )
            .child(
                div()
                    .id("memory-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(self.chat_max_width())
                            .mx_auto()
                            .px_5()
                            .py_4()
                            .gap_3()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.memory_text)))
                                    .child(div().w(px(250.)).child(Input::new(&self.memory_anchor)))
                                    .child(
                                        Button::new("memory-add")
                                            .primary()
                                            .label("Remember")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add_memory(window, cx)
                                            })),
                                    ),
                            )
                            .when_some(self.notice.clone(), |this, notice| {
                                this.child(
                                    div().text_xs().text_color(palette.removed).child(notice),
                                )
                            })
                            .child(if self.memories.is_empty() {
                                v_flex()
                                    .py_8()
                                    .items_center()
                                    .gap_1()
                                    .child(div().text_sm().child("Nothing remembered yet"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(
                                                "Tie a memory to a function and Tempa flags it \
                                                 when that code changes.",
                                            ),
                                    )
                                    .into_any_element()
                            } else {
                                v_flex()
                                    .rounded(cx.theme().radius_lg)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(palette.surface)
                                    .children(rows)
                                    .into_any_element()
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.terminal_open {
            return None;
        }
        let cwd = &self.terminal_dir();
        let terminal = self.active_terminal_view()?;
        let tabs = self.terminals.get(cwd)?.len();
        let active = self
            .active_terminal
            .get(cwd)
            .copied()
            .unwrap_or(0)
            .min(tabs - 1);
        let palette = theme::palette(cx);
        Some(
            v_flex()
                .size_full()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(palette.terminal)
                .child(
                    h_flex()
                        .h(px(30.))
                        .flex_none()
                        .pl_2()
                        .pr_1()
                        .gap_1()
                        .children((0..tabs).map(|ix| {
                            h_flex()
                                .gap_0p5()
                                .child(
                                    Button::new(SharedString::from(format!("terminal-tab-{ix}")))
                                        .ghost()
                                        .xsmall()
                                        .label(format!("Shell {}", ix + 1))
                                        .toggled(ix == active)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_terminal_tab(ix, window, cx)
                                        })),
                                )
                                .when(ix == active, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "terminal-tab-close-{ix}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::X)
                                        .accessibility_label("Close shell")
                                        .tooltip("Close this shell")
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.close_terminal_tab(ix, cx)
                                            }),
                                        ),
                                    )
                                })
                        }))
                        .child(
                            Button::new("terminal-add")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .accessibility_label("New shell")
                                .tooltip("New shell")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_terminal_tab(window, cx)
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .pl_2()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(short_path(cwd)),
                        )
                        .child(
                            Button::new("terminal-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label("Hide terminal")
                                .tooltip("Hide terminal")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_terminal(window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px_3()
                        .pb_2()
                        .child(terminal.clone()),
                )
                .into_any_element(),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = match (&self.open, self.panel) {
            (_, Panel::Settings) => match &self.settings_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Onboarding) => match &self.onboarding {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::CommandPalette) => match &self.palette {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Prs) => match &self.pr_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Devices) => match &self.device_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Preview) => match &self.preview_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (None, _) => self.render_welcome(cx),
            (Some(_), Panel::Memory) => self.render_memory(cx),
            (Some(open), Panel::Review) => match &self.review {
                Some((review, _)) => review.clone().into_any_element(),
                None => self.render_chat(open, cx),
            },
            (Some(open), Panel::Chat) => self.render_chat(open, cx),
        };
        let terminal = self.render_terminal(cx);
        let explorer = self
            .explorer_open
            .then_some(self.file_explorer.as_ref())
            .flatten()
            .map(|(explorer, _)| explorer.clone());
        v_flex()
            .id("tempa")
            .key_context(KEY_CONTEXT)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(
                cx.listener(|this, _: &ToggleTerminal, window, cx| {
                    this.toggle_terminal(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &NewChat, window, cx| this.new_chat(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleAppearance, window, cx| {
                this.toggle_appearance(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleFileExplorer, window, cx| {
                this.toggle_file_explorer(window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.open_command_palette(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(cx.listener(|this, _: &QuitApp, _, cx| this.quit_pressed(cx)))
            .child(self.render_title_bar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("tempa-layout")
                        .child(
                            resizable_panel()
                                .visible(self.sidebar_open)
                                .size(px(SIDEBAR_WIDTH))
                                .size_range(px(190.)..px(380.))
                                .child(self.render_sidebar(cx)),
                        )
                        .child(
                            resizable_panel().size_range(px(360.)..px(8000.)).child(
                                div().size_full().min_w_0().min_h_0().child(
                                    v_resizable("tempa-terminal-split")
                                        .child(
                                            resizable_panel()
                                                .size_range(px(160.)..px(8000.))
                                                .child(div().size_full().min_h_0().child(main)),
                                        )
                                        .child(
                                            resizable_panel()
                                                .visible(terminal.is_some())
                                                .size(px(240.))
                                                .size_range(px(140.)..px(560.))
                                                .children(terminal),
                                        ),
                                ),
                            ),
                        )
                        .child(
                            resizable_panel()
                                .visible(explorer.is_some())
                                .size(px(EXPLORER_WIDTH))
                                .size_range(px(240.)..px(480.))
                                .child(
                                    div()
                                        .size_full()
                                        .min_h_0()
                                        .border_l_1()
                                        .border_color(cx.theme().border)
                                        .children(explorer),
                                ),
                        ),
                ),
            )
    }
}

/// One entry of a composer dropdown.
struct MenuChoice {
    value: String,
    label: SharedString,
    checked: bool,
    disabled: bool,
}

/// An effort / thinking style option and its allowed values.
struct OptionSpec {
    id: String,
    label: String,
    current: String,
    /// `(value, label)` pairs.
    values: Vec<(String, String)>,
}

fn is_model_option(option: &ConfigOption) -> bool {
    option.id == "model" || option.category.as_deref() == Some("model")
}

fn is_tuning_option(id: &str, category: Option<&str>) -> bool {
    TUNING_OPTIONS.contains(&id)
        || category.is_some_and(|category| TUNING_OPTIONS.contains(&category))
}

/// A readable name for a model id that has no label.
fn model_label(id: &str) -> String {
    if id == "default" {
        "Default model".to_string()
    } else {
        id.to_string()
    }
}

/// `text` with the plan-mode instruction in front, unless it already has it.
fn with_plan_prefix(text: &str, mode: InteractionMode) -> String {
    if mode == InteractionMode::Plan && !text.starts_with(PLAN_PREFIX) {
        format!("{PLAN_PREFIX}{text}")
    } else {
        text.to_string()
    }
}

/// The option id to pick for a permission request the runtime mode answers on
/// its own, or `None` when the user must decide.
///
/// Only selects `AllowOnce` so a temporary runtime mode never grants a lasting
/// `AllowAlways` inside the agent, and never falls back to an unknown option.
/// `AutoAcceptEdits` only approves verified `ToolKind::Edit` calls, never by
/// substring-matching untrusted title text.
fn auto_permission(
    mode: RuntimeMode,
    tool_kind: Option<ToolKind>,
    options: &[PermissionOption],
) -> Option<String> {
    let approve = match mode {
        RuntimeMode::ApprovalRequired => false,
        RuntimeMode::Auto | RuntimeMode::FullAccess => true,
        RuntimeMode::AutoAcceptEdits => tool_kind == Some(ToolKind::Edit),
    };
    if !approve {
        return None;
    }
    options
        .iter()
        .find(|option| option.kind == PermissionKind::AllowOnce)
        .map(|option| option.id.clone())
}

/// The agent's session mode that best matches the two selectors, if it has one.
/// shortcut: matches mode ids and names by keyword, since ACP defines no standard ids.
fn acp_mode_for(
    runtime: RuntimeMode,
    interaction: InteractionMode,
    config: &SessionConfig,
) -> Option<String> {
    let find = |words: &[&str]| {
        config
            .available_modes
            .iter()
            .find(|mode| {
                let id = mode.id.to_lowercase();
                let name = mode.name.to_lowercase();
                words
                    .iter()
                    .any(|word| id.contains(word) || name.contains(word))
            })
            .map(|mode| mode.id.clone())
    };
    if interaction == InteractionMode::Plan
        && let Some(mode) = find(&["plan"])
    {
        return Some(mode);
    }
    match runtime {
        RuntimeMode::FullAccess => find(&["bypass", "full", "yolo"]),
        RuntimeMode::AutoAcceptEdits => find(&["accept", "edit"]),
        RuntimeMode::Auto => find(&["auto"]),
        RuntimeMode::ApprovalRequired => find(&["default", "ask", "approval"]),
    }
}

/// A quiet one-line trace row: a verb, an optional monospace subject, and an
/// optional expanded body.
fn trace_row(
    id: SharedString,
    verb: SharedString,
    subject: Option<SharedString>,
    body: Option<SharedString>,
    failed: bool,
    palette: &Palette,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let mono = cx.theme().mono_font_family.clone();
    v_flex()
        .id(id)
        .gap_1p5()
        .cursor_pointer()
        .child(
            h_flex()
                .gap_1p5()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .flex_none()
                        .text_color(if failed {
                            palette.removed
                        } else {
                            palette.text_secondary
                        })
                        .child(verb),
                )
                .when_some(subject, |this, subject| {
                    this.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(mono.clone())
                            .child(subject),
                    )
                }),
        )
        .when_some(body, |this, body| {
            this.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(palette.inset)
                    .text_xs()
                    .font_family(mono)
                    .text_color(palette.text_secondary)
                    .child(body),
            )
        })
}

/// Replaces the entry with the same id, or inserts `item` where its creation
/// time puts it: an item first seen late (a tool call that was already running
/// when the thread was reopened) still lands in reading order.
fn upsert(items: &mut Vec<Item>, item: Item) {
    if let Some(existing) = items.iter_mut().find(|existing| existing.id == item.id) {
        *existing = item;
        return;
    }
    let at = items.partition_point(|existing| existing.created_at <= item.created_at);
    items.insert(at, item);
}

/// A thread title from the first prompt: its first line, shortened.
fn title_from(text: &str) -> String {
    let text = text.strip_prefix(PLAN_PREFIX).unwrap_or(text);
    let text = without_attachment_line(text);
    let line = text.lines().next().unwrap_or_default().trim();
    let mut title: String = line.chars().take(48).collect();
    if line.chars().count() > 48 {
        title.push('…');
    }
    if title.is_empty() {
        UNTITLED.to_string()
    } else {
        title
    }
}

/// An `@path` reference; a path with whitespace is quoted as `@"path"`.
fn mention_ref(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// `text` behind a line of `@path` references for the attached files.
fn with_attachments(text: &str, files: &[String]) -> String {
    if files.is_empty() {
        return text.to_string();
    }
    let refs: Vec<String> = files.iter().map(|file| mention_ref(file)).collect();
    format!("{}\n\n{text}", refs.join(" "))
}

/// Whether `line` is made only of `@path` / `@"path with space"` references.
fn only_mentions(line: &str) -> bool {
    let mut rest = line.trim();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('@') else {
            return false;
        };
        let (name, tail) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.split_once('"') {
                Some(split) => split,
                None => return false,
            },
            None => after.split_once(char::is_whitespace).unwrap_or((after, "")),
        };
        if name.is_empty() {
            return false;
        }
        rest = tail.trim_start();
    }
    true
}

/// The part of a streaming assistant message that `mode` shows.
fn streamed_text(mode: StreamingMode, text: &str) -> &str {
    match mode {
        StreamingMode::Live => text,
        StreamingMode::Paragraphs => text.rfind("\n\n").map_or("", |end| &text[..end]),
        StreamingMode::OnFinish => "",
    }
}

/// `text` without a leading line made only of `@path` references, when words
/// follow it.
fn without_attachment_line(text: &str) -> &str {
    let Some((first, rest)) = text.split_once('\n') else {
        return text;
    };
    let only_refs = only_mentions(first);
    if only_refs && !rest.trim().is_empty() {
        rest.trim_start()
    } else {
        text
    }
}

/// How an attached file is named in the prompt: relative to the checkout when
/// it lives there.
fn attachment_label(path: &std::path::Path, workdir: &std::path::Path) -> String {
    path.strip_prefix(workdir)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// The viewer layout a saved preference opens the review with.
fn diff_mode_for(layout: DiffLayout) -> DiffMode {
    match layout {
        DiffLayout::Unified => DiffMode::Unified,
        DiffLayout::Split => DiffMode::Split,
    }
}

/// The key a favorite model is saved under.
fn favorite_key(provider: &str, model_id: &str) -> String {
    format!("{provider}/{model_id}")
}

/// `(id, label, favorite)` for each model, favorites first.
fn arrange_models(
    models: Vec<(String, String)>,
    favorites: &[String],
    provider: &str,
) -> Vec<(String, String, bool)> {
    let (starred, rest): (Vec<_>, Vec<_>) = models
        .into_iter()
        .map(|(id, label)| {
            let favorite = favorites.contains(&favorite_key(provider, &id));
            (id, label, favorite)
        })
        .partition(|(_, _, favorite)| *favorite);
    starred.into_iter().chain(rest).collect()
}

/// What the sidebar sorts a project by.
struct ProjectKey {
    /// Lower-cased name.
    name: String,
    created_at: i64,
    last_used: i64,
}

/// Indexes of `keys` in the order the preference asks for.
fn project_order(keys: &[ProjectKey], order: ProjectOrder) -> Vec<usize> {
    let mut ix: Vec<usize> = (0..keys.len()).collect();
    match order {
        ProjectOrder::Oldest => ix.sort_by_key(|&i| keys[i].created_at),
        ProjectOrder::Name => ix.sort_by(|&a, &b| keys[a].name.cmp(&keys[b].name)),
        ProjectOrder::Recent => ix.sort_by_key(|&i| std::cmp::Reverse(keys[i].last_used)),
    }
    ix
}

/// A command typed in the composer after `/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlashCommand {
    Plan,
    Default,
    Review,
    Memory,
    Explorer,
    Terminal,
    Settings,
    Fork,
    Push,
    New,
    Delegate,
}

impl SlashCommand {
    const ALL: [SlashCommand; 11] = [
        SlashCommand::Plan,
        SlashCommand::Default,
        SlashCommand::Review,
        SlashCommand::Memory,
        SlashCommand::Explorer,
        SlashCommand::Terminal,
        SlashCommand::Settings,
        SlashCommand::Fork,
        SlashCommand::Push,
        SlashCommand::New,
        SlashCommand::Delegate,
    ];

    fn name(self) -> &'static str {
        match self {
            SlashCommand::Plan => "/plan",
            SlashCommand::Default => "/default",
            SlashCommand::Review => "/review",
            SlashCommand::Memory => "/memory",
            SlashCommand::Explorer => "/explorer",
            SlashCommand::Terminal => "/terminal",
            SlashCommand::Settings => "/settings",
            SlashCommand::Fork => "/fork",
            SlashCommand::Push => "/push",
            SlashCommand::New => "/new",
            SlashCommand::Delegate => "/delegate",
        }
    }

    fn description(self) -> &'static str {
        match self {
            SlashCommand::Plan => "Switch to Plan mode",
            SlashCommand::Default => "Switch to Default mode",
            SlashCommand::Review => "Open Diff Review",
            SlashCommand::Memory => "Open Shared Memory",
            SlashCommand::Explorer => "Toggle the file explorer",
            SlashCommand::Terminal => "Toggle the terminal",
            SlashCommand::Settings => "Open Settings",
            SlashCommand::Fork => "Fork the current thread",
            SlashCommand::Push => "Push the current branch",
            SlashCommand::New => "Start a new chat",
            SlashCommand::Delegate => "Delegate a task to a subagent thread",
        }
    }
}

/// The commands `text` could still become: one line, starting with `/`, no
/// space yet.
fn slash_matches(text: &str) -> Vec<SlashCommand> {
    let typed = text.trim().to_lowercase();
    if !typed.starts_with('/') || typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    SlashCommand::ALL
        .into_iter()
        .filter(|command| command.name().starts_with(&typed))
        .collect()
}

/// The command `text` spells out in full.
fn slash_exact(text: &str) -> Option<SlashCommand> {
    let typed = text.trim().to_lowercase();
    SlashCommand::ALL
        .into_iter()
        .find(|command| command.name() == typed)
}

const DAY_MS: i64 = 86_400_000;

/// Age bucket of the "Recent" sidebar view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TimeBucket {
    Today,
    Yesterday,
    Last7Days,
    Older,
}

impl TimeBucket {
    const ALL: [TimeBucket; 4] = [Self::Today, Self::Yesterday, Self::Last7Days, Self::Older];

    fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::Last7Days => "Last 7 days",
            Self::Older => "Older",
        }
    }
}

/// Seconds east of UTC from a `date +%z` value such as `+0530` or `-0800`.
fn parse_utc_offset(text: &str) -> Option<i64> {
    let text = text.trim();
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = &text[1..];
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// The machine's UTC offset in milliseconds, read once. Falls back to UTC.
fn local_offset_ms() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::process::Command::new("date")
            .arg("+%z")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| parse_utc_offset(&String::from_utf8_lossy(&out.stdout)))
            .map_or(0, |seconds| seconds * 1000)
    })
}

/// The bucket of a thread last updated at `then`, by local calendar days.
/// shortcut: the offset is read once at first use, so a DST change needs a restart.
fn time_bucket(now: i64, then: i64) -> TimeBucket {
    time_bucket_at(now, then, local_offset_ms())
}

/// [`time_bucket`] for a fixed UTC offset in milliseconds.
fn time_bucket_at(now: i64, then: i64, offset_ms: i64) -> TimeBucket {
    let (now, then) = (now + offset_ms, then + offset_ms);
    match now.div_euclid(DAY_MS) - then.div_euclid(DAY_MS) {
        ..=0 => TimeBucket::Today,
        1 => TimeBucket::Yesterday,
        2..=7 => TimeBucket::Last7Days,
        _ => TimeBucket::Older,
    }
}

/// Group of the "Status" sidebar view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StatusGroup {
    NeedsAttention,
    Working,
    Idle,
}

impl StatusGroup {
    const ALL: [StatusGroup; 3] = [Self::NeedsAttention, Self::Working, Self::Idle];

    fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "Needs Attention",
            Self::Working => "Working",
            Self::Idle => "Idle",
        }
    }
}

fn status_group(status: ThreadStatus) -> StatusGroup {
    match status {
        ThreadStatus::NeedsApproval | ThreadStatus::Failed => StatusGroup::NeedsAttention,
        ThreadStatus::Running => StatusGroup::Working,
        _ => StatusGroup::Idle,
    }
}

/// Opens `path` in the system file manager.
fn reveal_in_file_manager(path: &str) {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    if let Err(error) = std::process::Command::new(program).arg(path).spawn() {
        log::warn!("could not reveal {path}: {error}");
    }
}

/// How long ago `then` was, as the sidebar shows it.
fn age(now: i64, then: i64) -> String {
    let minutes = (now - then).max(0) / 60_000;
    match minutes {
        0 => "now".to_string(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// The last two components of `path`, enough to tell worktrees apart.
fn short_path(path: &std::path::Path) -> String {
    let parts: Vec<_> = path
        .components()
        .rev()
        .take(2)
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// `6800` as `6.8k`.
fn compact(value: u64) -> String {
    if value >= 1000 {
        format!("{:.1}k", value as f64 / 1000.)
    } else {
        value.to_string()
    }
}

/// The handoff token cap in effect, for the "used / cap" readout.
fn tempa_engine_token_cap() -> u64 {
    tempa_handoff::token_cap_from_env() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr_badge_counts_passing_checks() {
        let check = |state: &str| tempa_git::PrCheck {
            name: "ci".into(),
            state: state.into(),
            link: None,
        };
        assert_eq!(pr_badge(12, &[]), "PR #12");
        let checks = [check("SUCCESS"), check("SUCCESS"), check("FAILURE")];
        assert_eq!(pr_badge(12, &checks), "PR #12 (2/3)");
    }

    #[test]
    fn starter_prompts_are_unique_and_non_empty() {
        let mut seen = HashSet::new();
        for (_, prompt) in &STARTER_PROMPTS {
            assert!(!prompt.is_empty() && seen.insert(*prompt));
        }
    }

    #[test]
    fn threads_fall_into_time_buckets() {
        let now = 100 * DAY_MS + 5_000;
        let at = |then| time_bucket_at(now, then, 0);
        assert_eq!(at(now), TimeBucket::Today);
        assert_eq!(at(100 * DAY_MS), TimeBucket::Today);
        assert_eq!(at(99 * DAY_MS + 1), TimeBucket::Yesterday);
        assert_eq!(at(98 * DAY_MS), TimeBucket::Last7Days);
        assert_eq!(at(93 * DAY_MS), TimeBucket::Last7Days);
        assert_eq!(at(92 * DAY_MS), TimeBucket::Older);
        assert_eq!(at(0), TimeBucket::Older);
    }

    #[test]
    fn buckets_follow_the_local_day() {
        let hour = 3_600_000;
        // 23:00 UTC is already the next day at +02:00.
        let then = 100 * DAY_MS + 23 * hour;
        let now = 101 * DAY_MS + hour;
        assert_eq!(time_bucket_at(now, then, 0), TimeBucket::Yesterday);
        assert_eq!(time_bucket_at(now, then, 2 * hour), TimeBucket::Today);
        // In the west both stamps fall on the earlier local day.
        assert_eq!(time_bucket_at(now, then, -2 * hour), TimeBucket::Today);
    }

    #[test]
    fn utc_offsets_parse_from_date_output() {
        assert_eq!(parse_utc_offset("+0700\n"), Some(25_200));
        assert_eq!(parse_utc_offset("-0530"), Some(-19_800));
        assert_eq!(parse_utc_offset("+0000"), Some(0));
        assert_eq!(parse_utc_offset("UTC"), None);
        assert_eq!(parse_utc_offset("+07"), None);
        assert_eq!(parse_utc_offset(""), None);
    }

    #[test]
    fn streaming_modes_reveal_text_differently() {
        let text = "First.\n\nSecond is still comi";
        assert_eq!(streamed_text(StreamingMode::Live, text), text);
        assert_eq!(streamed_text(StreamingMode::Paragraphs, text), "First.");
        assert_eq!(streamed_text(StreamingMode::Paragraphs, "one para"), "");
        assert_eq!(streamed_text(StreamingMode::OnFinish, text), "");
    }

    #[test]
    fn statuses_map_to_sidebar_groups() {
        assert_eq!(
            status_group(ThreadStatus::NeedsApproval),
            StatusGroup::NeedsAttention
        );
        assert_eq!(
            status_group(ThreadStatus::Failed),
            StatusGroup::NeedsAttention
        );
        assert_eq!(status_group(ThreadStatus::Running), StatusGroup::Working);
        assert_eq!(status_group(ThreadStatus::Idle), StatusGroup::Idle);
    }

    #[test]
    fn titles_come_from_the_first_line() {
        assert_eq!(
            title_from("Fix the flaky test\nmore detail"),
            "Fix the flaky test"
        );
        assert_eq!(title_from("   "), UNTITLED);
        let long = "a".repeat(60);
        assert_eq!(title_from(&long).chars().count(), 49);
    }

    #[test]
    fn ages_are_compact() {
        assert_eq!(age(0, 0), "now");
        assert_eq!(age(5 * 60_000, 0), "5m");
        assert_eq!(age(3 * 3_600_000, 0), "3h");
        assert_eq!(age(2 * 86_400_000, 0), "2d");
    }

    fn item(created_at: i64) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: String::new(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at,
        }
    }

    #[test]
    fn upsert_replaces_by_id_and_keeps_reading_order() {
        let (first, mut second, third) = (item(10), item(20), item(30));
        let mut items = vec![first.clone(), third.clone()];

        // An item first seen late lands where its creation time puts it.
        upsert(&mut items, second.clone());
        let ids: Vec<_> = items.iter().map(|item| item.id.clone()).collect();
        assert_eq!(ids, [first.id.clone(), second.id.clone(), third.id.clone()]);

        second.text = "updated".into();
        upsert(&mut items, second.clone());
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].text, "updated");

        let last = item(30);
        upsert(&mut items, last.clone());
        assert_eq!(items[3].id, last.id, "ties keep arrival order");
    }

    #[test]
    fn short_paths_keep_the_last_two_parts() {
        let path = std::path::Path::new("/data/worktrees/demo/new-chat-1");
        assert_eq!(short_path(path), "demo/new-chat-1");
    }

    fn permission_options() -> Vec<PermissionOption> {
        let option = |id: &str, kind| PermissionOption {
            id: id.into(),
            label: id.into(),
            kind,
        };
        vec![
            option("no", PermissionKind::RejectOnce),
            option("yes", PermissionKind::AllowOnce),
        ]
    }

    #[test]
    fn runtime_mode_decides_which_permissions_answer_themselves() {
        let options = permission_options();
        assert_eq!(
            auto_permission(
                RuntimeMode::ApprovalRequired,
                Some(ToolKind::Edit),
                &options
            ),
            None
        );
        assert_eq!(
            auto_permission(RuntimeMode::FullAccess, Some(ToolKind::Execute), &options).as_deref(),
            Some("yes")
        );
        assert_eq!(
            auto_permission(RuntimeMode::Auto, Some(ToolKind::Execute), &options).as_deref(),
            Some("yes")
        );
        assert_eq!(
            auto_permission(RuntimeMode::AutoAcceptEdits, Some(ToolKind::Edit), &options)
                .as_deref(),
            Some("yes")
        );
        assert_eq!(
            auto_permission(
                RuntimeMode::AutoAcceptEdits,
                Some(ToolKind::Execute),
                &options
            ),
            None
        );
        assert_eq!(
            auto_permission(RuntimeMode::AutoAcceptEdits, None, &options),
            None
        );
        // Never auto-selects reject or AllowAlways when AllowOnce is absent.
        assert_eq!(
            auto_permission(RuntimeMode::FullAccess, Some(ToolKind::Edit), &options[..1]),
            None
        );
        assert_eq!(
            auto_permission(RuntimeMode::FullAccess, Some(ToolKind::Edit), &[]),
            None
        );
    }

    #[test]
    fn plan_prefix_is_added_once() {
        let once = with_plan_prefix("fix it", InteractionMode::Plan);
        assert!(once.starts_with(PLAN_PREFIX));
        assert_eq!(with_plan_prefix(&once, InteractionMode::Plan), once);
        assert_eq!(
            with_plan_prefix("fix it", InteractionMode::Default),
            "fix it"
        );
        assert_eq!(title_from(&once), "fix it");
    }

    #[test]
    fn modes_map_to_agent_modes_by_keyword() {
        use tempa_acp::ModeOption;
        let mode = |id: &str| ModeOption {
            id: id.into(),
            name: id.into(),
            description: None,
        };
        let config = SessionConfig {
            available_modes: vec![
                mode("default"),
                mode("acceptEdits"),
                mode("plan"),
                mode("bypassPermissions"),
            ],
            ..SessionConfig::default()
        };
        let pick = |runtime, interaction| acp_mode_for(runtime, interaction, &config);
        assert_eq!(
            pick(RuntimeMode::FullAccess, InteractionMode::Default).as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            pick(RuntimeMode::AutoAcceptEdits, InteractionMode::Default).as_deref(),
            Some("acceptEdits")
        );
        assert_eq!(
            pick(RuntimeMode::FullAccess, InteractionMode::Plan).as_deref(),
            Some("plan")
        );
        assert_eq!(
            pick(RuntimeMode::ApprovalRequired, InteractionMode::Default).as_deref(),
            Some("default")
        );
        assert_eq!(pick(RuntimeMode::Auto, InteractionMode::Default), None);
    }

    #[test]
    fn slash_menu_matches_by_prefix_on_one_word() {
        assert_eq!(slash_matches("/").len(), SlashCommand::ALL.len());
        assert_eq!(slash_matches("/pl"), [SlashCommand::Plan]);
        assert_eq!(slash_matches("  /PL"), [SlashCommand::Plan]);
        assert_eq!(
            slash_matches("/p"),
            [SlashCommand::Plan, SlashCommand::Push]
        );
        assert!(slash_matches("/nope").is_empty());
        assert!(slash_matches("plan").is_empty());
        assert!(slash_matches("/plan it").is_empty());
        assert!(slash_matches("/plan\nmore").is_empty());
        assert!(slash_matches("").is_empty());
    }

    #[test]
    fn slash_exact_needs_the_whole_command() {
        assert_eq!(slash_exact("/review"), Some(SlashCommand::Review));
        assert_eq!(slash_exact(" /New "), Some(SlashCommand::New));
        assert_eq!(slash_exact("/re"), None);
        assert_eq!(slash_exact("/review please"), None);
        for command in SlashCommand::ALL {
            assert_eq!(slash_exact(command.name()), Some(command));
        }
    }

    #[test]
    fn favorite_models_are_keyed_by_provider_and_sorted_first() {
        assert_eq!(favorite_key("claude", "opus"), "claude/opus");
        let models = vec![
            ("sonnet".to_string(), "Sonnet".to_string()),
            ("opus".to_string(), "Opus".to_string()),
            ("haiku".to_string(), "Haiku".to_string()),
        ];
        let favorites = vec!["claude/opus".to_string(), "codex/haiku".to_string()];
        let arranged = arrange_models(models, &favorites, "claude");
        let ids: Vec<&str> = arranged.iter().map(|(id, _, _)| id.as_str()).collect();
        assert_eq!(ids, ["opus", "sonnet", "haiku"]);
        assert_eq!(
            arranged.iter().map(|(_, _, fav)| *fav).collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    #[test]
    fn attachments_prefix_the_prompt_without_spoiling_the_title() {
        let files = vec!["src/lib.rs".to_string(), "README.md".to_string()];
        let prompt = with_attachments("explain these", &files);
        assert_eq!(prompt, "@src/lib.rs @README.md\n\nexplain these");
        assert_eq!(with_attachments("hi", &[]), "hi");
        assert_eq!(title_from(&prompt), "explain these");
        assert_eq!(
            title_from(&with_plan_prefix(&prompt, InteractionMode::Plan)),
            "explain these"
        );
        // A real first line that merely starts with a mention stays.
        assert_eq!(title_from("@bob fix this"), "@bob fix this");
        assert_eq!(title_from("@a @b"), "@a @b");
    }

    #[test]
    fn paths_with_spaces_are_quoted_in_mentions() {
        assert_eq!(mention_ref("src/lib.rs"), "@src/lib.rs");
        assert_eq!(mention_ref("my docs/a b.md"), "@\"my docs/a b.md\"");
        let files = vec!["my docs/a b.md".to_string(), "README.md".to_string()];
        let prompt = with_attachments("explain these", &files);
        assert_eq!(prompt, "@\"my docs/a b.md\" @README.md\n\nexplain these");
        assert_eq!(title_from(&prompt), "explain these");
        assert!(!only_mentions("@\"unclosed path"));
        assert!(!only_mentions("@\"\""));
    }

    #[test]
    fn attachments_are_named_relative_to_the_checkout() {
        let workdir = std::path::Path::new("/work/demo");
        assert_eq!(
            attachment_label(std::path::Path::new("/work/demo/src/lib.rs"), workdir),
            "src/lib.rs"
        );
        assert_eq!(
            attachment_label(std::path::Path::new("/elsewhere/a.txt"), workdir),
            "/elsewhere/a.txt"
        );
    }

    #[test]
    fn projects_sort_by_the_preference() {
        let key = |name: &str, created_at, last_used| ProjectKey {
            name: name.into(),
            created_at,
            last_used,
        };
        let keys = [key("beta", 1, 50), key("alpha", 3, 10), key("gamma", 2, 90)];
        assert_eq!(project_order(&keys, ProjectOrder::Oldest), [0, 2, 1]);
        assert_eq!(project_order(&keys, ProjectOrder::Name), [1, 0, 2]);
        assert_eq!(project_order(&keys, ProjectOrder::Recent), [2, 0, 1]);
    }

    #[test]
    fn diff_layout_maps_to_a_viewer_mode() {
        assert!(matches!(
            diff_mode_for(DiffLayout::Unified),
            DiffMode::Unified
        ));
        assert!(matches!(diff_mode_for(DiffLayout::Split), DiffMode::Split));
    }

    #[test]
    fn token_counts_are_compact() {
        assert_eq!(compact(940), "940");
        assert_eq!(compact(6_800), "6.8k");
    }
}
