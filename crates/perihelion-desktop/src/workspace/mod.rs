//! The main window: project and thread sidebar, the chat transcript with its
//! composer, and the review, memory and terminal surfaces around it.
//!
//! The view owns presentation state only. Everything durable goes through
//! [`perihelion_engine::Engine`]; agent processes are reached through
//! [`perihelion_acp::AgentConnection`] and their events are folded into history by
//! the engine's [`TurnRecorder`].

use crate::motion::{self, Button};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    ThemeMode, TitleBar,
    button::{ButtonVariant, ButtonVariants as _},
    diff::DiffMode,
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    popover::Popover,
    resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    spinner::Spinner,
    text::TextView,
    v_flex,
};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _,
    PathPromptOptions, Pixels, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, div, img, prelude::FluentBuilder as _, px,
};
use perihelion_acp::{
    AgentConnection, AgentEvent, ConfigOption, PermissionDecision, PermissionKind,
    PermissionOption, PromptBlock, SessionConfig, ToolKind,
};
use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, Memory, MemoryFreshness, MemoryId, MemoryScope, Project,
    ProjectId, ProviderSession, Thread, ThreadId, ThreadStatus, now_ms,
};
use perihelion_engine::{
    AgentChoice, AppSettings, DiffLayout, Engine, InteractionMode, Isolation, McpRequest,
    ProjectOrder, PullNow, QuitShortcut, RuleAction, RuntimeMode, SendShortcut, StreamingMode,
    TurnPlan, TurnRecorder, WorkspaceChoice, acp_mode_for, decide_permission, mode_permission,
    parse_permission_rules,
};
use perihelion_git::{BranchInfo, FileChange, PullRequestInfo};

use crate::browser_view::BrowserView;
use crate::command_palette::{CommandPaletteView, PaletteContext, PaletteEvent, SearchMode};
use crate::device_view::{DeviceEvent, DeviceView};
use crate::file_explorer::{FileExplorerEvent, FileExplorerView};
use crate::notifications::NoticeKind;
use crate::onboarding::{OnboardingEvent, OnboardingView};
use crate::pr_view::{IssueKey, PageKind, PrLayout, PrView, PrViewEvent};
use crate::review_comment::{CommentBox, PendingComments};
use crate::review_view::{
    ANOTHER_GIT_STEP, GitBusy, ReviewEvent, ReviewView, ViewChange, git_busy, release_git,
};
use crate::settings_view::{SettingsEvent, SettingsView};
use crate::terminal_view::{
    NextTerminal, PreviousTerminal, SplitTerminal, SplitTerminalVertical, TerminalView,
};
use crate::theme;
use crate::working_copy::{Recovery, init_recovery, save_pending};

use right_panel::Surface;
pub(crate) use shortcuts::{
    ChangeTheme, ComposerMode, CopyPullRequest, CopyPullRequestNumber, CycleAppearance,
    FocusNextArea, FocusPreviousArea, JumpThread1, JumpThread2, JumpThread3, JumpThread4,
    JumpThread5, JumpThread6, JumpThread7, JumpThread8, JumpThread9, NavigateBack, NavigateForward,
    NextThread, OpenBranchMenu, OpenUsage, OpenWorkspaceMenu, PopOutThread, PreviousThread,
    PreviousWorktree, ReopenClosedPanel, StopTurn, UndoThreadAction,
};
pub(crate) use turn::kept_models;
pub(crate) use util::{age, favorite_key, local_clock, short_path};

gpui_kit::actions!(
    perihelion,
    [
        ToggleTerminal,
        NewChat,
        NewLocalChat,
        NewScratchChat,
        ToggleAppearance,
        ToggleFileExplorer,
        OpenCommandPalette,
        OpenFilePicker,
        OpenProjectSearch,
        OpenThreadFind,
        OpenRootThreadFind,
        OpenSettings,
        OpenWelcome,
        ToggleSidebar,
        ToggleBrowser,
        ToggleDetails,
        ToggleDiff,
        ToggleRightPanel,
        TogglePanelSize,
        NewPanelTab,
        CloseTab,
        QuitApp,
        ToggleSideChat,
        ToggleThemeEditor,
        SendAlternate,
        SendInBackground,
        SendAndNewThread,
        SendAndNextThread,
        MinimizeWindow,
        ZoomWindow,
        CloseWindow,
        CiteSelection
    ]
);

pub(crate) const KEY_CONTEXT: &str = "Perihelion";
pub(crate) const UNTITLED: &str = "New chat";
/// Narrowest chat column the width setting can ask for.
/// Element-id section of pinned thread rows.
const PINNED_SECTION: &str = "pinned";
/// Label of the "show in file manager" project menu entry.
#[cfg(target_os = "macos")]
const REVEAL_LABEL: &str = "Reveal in Finder";
#[cfg(not(target_os = "macos"))]
const REVEAL_LABEL: &str = "Reveal in file manager";
/// Prepended to a prompt sent in plan mode.
const PLAN_PREFIX: &str = perihelion_core::COMPOSER_PLAN_PREFIX;
/// Config option ids or categories shown as the effort / thinking selector.
/// Ids and categories of the agent's options the model picker offers.
const TUNING_OPTIONS: [&str; 10] = [
    "thought_level",
    "effort",
    "variant",
    "agent",
    // Speed: Codex and Claude by category, Fx by id.
    "speed",
    "fast",
    "ultrafast",
    // Claude's Ultracode, Kiro's reasoning level and Fx's backend.
    "model_config",
    "effortLevel",
    "provider",
];

/// Registers the default shortcuts (used by the native workspace tests).
pub fn init(cx: &mut App) {
    init_with_settings(&AppSettings::default(), cx);
}

/// Registers workspace shortcuts and native menus at application startup.
pub fn init_with_settings(settings: &AppSettings, cx: &mut App) {
    crate::command_palette::init(cx);
    thread_find::init(cx);
    crate::motion::init(cx);
    render::permission_menu::init(cx);
    clone_jobs::init(cx);
    usage_page::init(cx);
    toasts::init(cx);
    crate::review_view::init(cx);
    app_menu::init(cx);
    #[cfg(target_os = "macos")]
    crate::browser_view::finish_recordings_on_quit(cx);
    // Only so the menu shows the key: the window reads it itself, to tell a
    // tap from a hold. No element has this context.
    cx.bind_keys([KeyBinding::new(
        crate::keybindings::quit_key(),
        QuitApp,
        Some("PerihelionMenuBar"),
    )]);
    // Keep macOS window shortcuts separate from user-configurable commands.
    #[cfg(target_os = "macos")]
    cx.bind_keys([KeyBinding::new("cmd-m", MinimizeWindow, Some(KEY_CONTEXT))]);
    // The text box binds no Shift variant of its own modifier Enter.
    cx.bind_keys([KeyBinding::new(
        if cfg!(target_os = "macos") {
            "cmd-shift-enter"
        } else {
            "ctrl-shift-enter"
        },
        gpui_kit::component::input::Enter {
            secondary: true,
            shift: true,
        },
        Some("PerihelionComposer"),
    )]);
    let stored = crate::keybindings::rules_from(&settings.keybindings).0;
    crate::keybindings::install_for(&stored, settings.send_shortcut, cx);
}

/// A project and its threads, as the sidebar lists them.
struct ProjectEntry {
    project: Project,
    threads: Vec<Thread>,
    /// Other repositories linked to the project.
    repos: Vec<perihelion_engine::LinkedRepo>,
    meta: perihelion_engine::ProjectMeta,
    /// The "No project" entry.
    scratch: bool,
}

/// A running agent process and the turn it is working on, if any.
struct Live {
    quota: Option<account_quota::LiveQuota>,
    connection: AgentConnection,
    /// Distinguishes this process from an earlier one under the same key.
    generation: u64,
    thread_id: ThreadId,
    /// The provider's session id, once the agent has started one.
    native: Option<String>,
    recorder: Option<TurnRecorder>,
    /// A cancellation was sent, but the agent has not reported its outcome yet.
    stop_requested: bool,
    /// The prompt to send as soon as the native session exists.
    pending_prompt: Option<String>,
    /// The pending prompt is a command that waits for plan mode to be confirmed.
    held_for_plan: bool,
    /// Editable input kept until the agent completes or rejects this prompt.
    submitted_draft: Option<ComposerDraft>,
    /// Images sent along with `pending_prompt`.
    pending_images: Vec<PromptBlock>,
    /// Permission requests the user has already answered this turn.
    answered: HashSet<String>,
    /// The agent's provider, which decides what a permission mode means.
    provider: String,
    /// What each tool call this turn says it changes, for Auto-accept edits.
    tool_changes: HashMap<String, perihelion_engine::ToolChange>,
    /// What each tool call this turn is about, for permission rules.
    tool_subjects: HashMap<String, perihelion_engine::RequestSubject>,
    /// The request a hook was found for, and the card's lines naming it.
    push_hook: Option<(String, Vec<SharedString>)>,
    /// The directory the agent works in.
    workdir: PathBuf,
    /// What the adapter stated about MCP calls and approvals this turn, keyed
    /// by `tool_call_id`.
    mcp: McpSeen,
    /// Models, modes and options the agent reported for its latest session.
    session_config: Option<SessionConfig>,
    /// A mode switch in flight, see `plan_hold`.
    mode: turn::ModeState,
    /// Model the latest session was requested with (`None`: the agent's own).
    model: Option<String>,
    /// Option values to apply as soon as the session starts.
    options: Vec<(String, String)>,
    /// What the prompt waits for before the picks are in, see `turn/picks.rs`.
    picking: Option<turn::Picking>,
}

impl Live {
    /// The permission request still waiting for the user, if any.
    fn permission(&self) -> Option<Permission> {
        let recorder = self.recorder.as_ref()?;
        // Subagents ask beside each other; the card shows one at a time.
        let pending = recorder
            .permissions()
            .find(|pending| !self.answered.contains(&pending.request_id))?;
        let title = match recorder.subagent_name(&pending.session_id) {
            Some(name) => format!("{name} (subagent): {}", pending.title),
            None => pending.title.clone(),
        };
        let mut options: Vec<(String, SharedString)> = pending
            .options
            .iter()
            .map(|option| (option.id.clone(), option.label.clone().into()))
            .collect();
        if self.mcp.offers.contains_key(&pending.request_id) {
            options.push((ALWAYS_ALLOW.into(), "Always allow in this project".into()));
        }
        Some(Permission {
            hook: self
                .push_hook
                .as_ref()
                .filter(|(request, _)| *request == pending.request_id)
                .map(|(_, rows)| rows.clone())
                .unwrap_or_default(),
            request_id: pending.request_id.clone(),
            title: title.into(),
            options,
        })
    }
}

/// The card's own answer, beside the agent's: keep this tool approval.
const ALWAYS_ALLOW: &str = "perihelion:always-allow-project";

/// See [`Live::mcp`].
#[derive(Default)]
struct McpSeen {
    /// The session was handed Perihelion's own MCP server.
    own_server: bool,
    /// Lets that server reach this app, for as long as the session lives.
    bridge: Option<std::sync::Arc<perihelion_engine::BridgeSession>>,
    /// The agent said it runs something else under that name.
    replaced: bool,
    calls: HashMap<String, (String, String)>,
    approvals: HashMap<String, Option<(String, String)>>,
    /// The waiting requests that may be kept, each with the Perihelion tool it
    /// is for. Subagents ask beside each other, so there can be several.
    offers: HashMap<String, String>,
}

/// A permission decision the agent is waiting for.
#[derive(Clone)]
struct Permission {
    request_id: String,
    title: SharedString,
    options: Vec<(String, SharedString)>,
    /// What a push would run, see [`push_hooks`].
    hook: Vec<SharedString>,
}

/// The thread shown in the main area.
struct OpenThread {
    thread: Thread,
    project: Project,
    workdir: PathBuf,
    items: Vec<Item>,
    runs: Vec<perihelion_core::Run>,
    transcript: transcript::Index,
    sessions: Vec<ProviderSession>,
    changes: Vec<FileChange>,
    branches: Vec<BranchInfo>,
    current_pr: Option<PullRequestInfo>,
    /// The project's linked repositories and those this chat leaves out.
    linked_repos: thread_repos::Linked,
    /// CI checks of `current_pr`.
    pr_checks: Vec<perihelion_git::PrCheck>,
    /// Whether the chat can be archived now that `current_pr` merged.
    merged: Option<perihelion_engine::MergedCleanup>,
    /// The chat spotlit in this chat's project, if any.
    spotlight: Option<perihelion_engine::Spotlight>,
    /// Trace rows the reader has expanded.
    expanded: HashSet<ItemId>,
    /// What the reader unfolded: trace runs by their first item, the work of
    /// a finished turn by its last reply.
    expanded_runs: HashSet<ItemId>,
    /// Prompts the reader bookmarked from the marker rail.
    bookmarks: HashSet<ItemId>,
    /// Whether the folders of the changed-files card are open by default.
    changes_expanded: bool,
    /// What the latest turn changed in each repository, for a chat with several.
    repo_changes: Option<Vec<perihelion_engine::RepoTurnChanges>>,
    /// Folders of that card the reader flipped away from the default.
    change_folders: HashSet<String>,
    permission: Option<Permission>,
    /// Key into [`Workspace::live`] while a turn is running.
    running: Option<String>,
    /// Setup and run scripts from `perihelion.json` with their environment;
    /// `None` until loaded.
    scripts: Option<perihelion_engine::WorktreeScripts>,
    /// Where the chat works, or will from its first message on.
    workspace: WorkspaceChoice,
    /// Whether the chat can no longer move to another folder.
    workspace_locked: bool,
    /// Whether `workdir` is inside a Git repository, once looked up.
    repository: Option<bool>,
    /// Whether the project has other repositories linked, which Changes can show.
    linked_repositories: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Panel {
    Chat,
    Memory,
    Settings,
    Onboarding,
    Prs,
    Issues,
    Board,
    Usage,
}

/// Only the new supported named providers get the strict disconnected
/// binding behavior; legacy Antigravity retains its current picker flow.
fn both_notices(first: Option<SharedString>, second: Option<SharedString>) -> Option<SharedString> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first} {second}").into()),
        (first, second) => first.or(second),
    }
}

fn guarded_named_scope(scope: &str) -> bool {
    scope.split_once('@').is_some_and(|(provider, id)| {
        !id.is_empty() && perihelion_engine::supported_named_provider(provider)
    })
}

/// Installed legacy/terminal providers keep their existing launch contract. Named
/// Codex/Claude profiles are selectable only with a scoped positive receipt;
/// this UI snapshot does not replace launch-time account validation.
fn composer_pick_allowed(engine: &Engine, agent: &AgentChoice) -> bool {
    agent.available
        && !agent.needs_account
        && agent.account_id().is_none_or(|id| {
            !perihelion_engine::supported_named_provider(&agent.provider)
                || engine
                    .supported_account_last_verified(&agent.provider, id)
                    .unwrap_or(false)
        })
}

fn composer_scopes(engine: &Engine, agents: &[AgentChoice]) -> HashSet<String> {
    agents
        .iter()
        .filter(|agent| composer_pick_allowed(engine, agent))
        .map(AgentChoice::provider_scope)
        .collect()
}

/// The agent a chat starts on: the default from settings when installed,
/// else the first installed online agent, else any installed one.
fn default_agent_ix(settings: &AppSettings, agents: &[AgentChoice], off: &[String]) -> usize {
    let on = |agent: &AgentChoice| agent.available && !off.contains(&agent.provider);
    settings
        .default_provider_id
        .as_deref()
        .and_then(|id| default_agent_position(id, agents))
        .filter(|&ix| on(&agents[ix]))
        .or_else(|| agents.iter().position(|agent| on(agent) && !agent.offline))
        .or_else(|| agents.iter().position(on))
        .unwrap_or(0)
}

/// The installed agent a saved default names. The default is a provider
/// scope (`provider@account`), or a bare provider from onboarding and older
/// settings. An account that is gone still lands on its provider, since menu
/// ids change with the number of accounts.
fn default_agent_position(id: &str, agents: &[AgentChoice]) -> Option<usize> {
    let provider = id.split_once('@').map_or(id, |(provider, _)| provider);
    agents
        .iter()
        .position(|agent| (agent.provider_scope() == id || agent.id == id) && agent.available)
        .or_else(|| {
            agents
                .iter()
                .position(|agent| agent.provider == provider && agent.available)
        })
}

/// Composer picks that belong to one chat, not the whole workspace.
#[derive(Clone)]
struct ChatModelChoice {
    agent_id: String,
    model: Option<String>,
    options: HashMap<String, String>,
}

#[derive(Default)]
struct WorkspaceMotion {
    page: motion::Surface<(Panel, Option<ThreadId>)>,
    sidebar: motion::Slide<()>,
    terminal: motion::Slide<(Panel, Option<ThreadId>)>,
    dock: motion::Slide<(Panel, Option<ThreadId>, bool)>,
    split: motion::Surface<()>,
    palette: motion::Surface<()>,
    model_picker: motion::Surface<()>,
    permission: motion::Surface<(ThreadId, String)>,
}

/// The root view of a Perihelion window.
pub struct Workspace {
    engine: Engine,
    data_dir: PathBuf,
    agents: Vec<AgentChoice>,
    // Menu eligibility is cached outside render; a click revalidates its exact account.
    composer_scopes: HashSet<String>,
    /// Providers the open chat's project turned off.
    off_providers: Vec<String>,
    /// The providers the open project turns on although Settings turns them off.
    project_agents: std::collections::BTreeSet<String>,
    agent_ix: usize,
    /// A missing named Codex or Claude binding is not permission to use another account.
    blocked_named_scope: Option<String>,
    projects: Vec<ProjectEntry>,
    open: Option<OpenThread>,
    panel: Panel,
    /// What Settings lies over, to come back to.
    behind_settings: Panel,
    board_failures: HashMap<ThreadId, (perihelion_core::RunId, ItemId)>,
    motion: WorkspaceMotion,
    composer: Entity<TextareaState>,
    memory_text: Entity<InputState>,
    /// The memory being rewritten in the panel, with its text in `memory_edit_input`.
    editing_memory: Option<MemoryId>,
    memory_edit_input: Entity<InputState>,
    memory_filter: Entity<InputState>,
    /// Lower-cased text of `memory_filter`.
    memory_query: String,
    transcript_scroll: gpui_kit::ListState,
    transcript_wheel_revision: u64,
    /// One cancellable animation for both the bottom button and the prompt rail.
    scroll_anim: Option<(scroll::Destination, gpui_kit::Task<()>)>,
    deferred_upward_wheel: Option<scroll::DeferredUpwardWheel>,
    /// The marker-rail dash under the pointer, whose hover card is open.
    hovered_marker: Option<ItemId>,
    marker_wheel: markers::MarkerWheel,
    review: Option<(Entity<ReviewView>, Subscription)>,
    /// Review views by the chat folder they were opened from, kept past a chat
    /// switch or a closed tab while they hold something the user typed.
    reviews: Vec<(PathBuf, Entity<ReviewView>)>,
    settings_view: Option<(Entity<SettingsView>, Subscription)>,
    palette: Option<(
        Entity<CommandPaletteView>,
        Subscription,
        Option<gpui_kit::WeakFocusHandle>,
    )>,
    /// Focus target of the workspace root, so its key bindings keep working
    /// when the focused element (such as the palette's input) goes away.
    focus_handle: gpui_kit::FocusHandle,
    onboarding: Option<(Entity<OnboardingView>, Subscription)>,
    pr_view: Option<(Entity<PrView>, Subscription)>,
    list_pages: list_pages::ListPages,
    /// Pull request views, kept as `reviews` are.
    pull_requests: Vec<(PathBuf, Entity<PrView>)>,
    devices: devices::DeviceTabs,
    /// The browser tabs agents drive.
    agent_browsers: agent_browser::AgentBrowsers,
    secret_cards: secret_cards::SecretCards,
    key_chips: secret_keys::KeyChips,
    visuals: visuals::Visuals,
    /// The browser pane beside the chat, created when first opened.
    browser: Option<(Entity<BrowserView>, Subscription)>,
    right: right_panel::RightPanel,
    /// Widths of the sidebar, the chat and the right panel.
    columns: Entity<ResizableState>,
    /// Heights of the chat and the terminal under it.
    rows: Entity<ResizableState>,
    /// Pages the user chose in the browser pane, per working directory; a
    /// directory without one shows its own app.
    browser_urls: HashMap<PathBuf, String>,
    /// Dev server addresses the Run tab printed, per working directory.
    browser_run_urls: HashMap<PathBuf, String>,
    /// Directories whose Run was just started: the pane opens once the
    /// script prints an address.
    browser_open_on_url: HashSet<PathBuf>,
    /// The text and files of off-screen chats. The visible draft lives in the editor.
    drafts: HashMap<ThreadId, ComposerDraft>,
    /// The chats nothing was sent in, as they were last read.
    unsent: HashSet<ThreadId>,
    /// What the open chat's draft was called when the chat was opened.
    opened_draft: Option<SharedString>,
    _persist_draft: gpui_kit::Task<()>,
    /// Additional unsent drafts. Never dispatch these automatically.
    spare_drafts: HashMap<ThreadId, std::collections::VecDeque<ComposerDraft>>,
    file_explorer: Option<(Entity<FileExplorerView>, Subscription)>,
    sidebar_search: sidebar_search::SidebarSearch,
    sidebar_open: bool,
    /// The width it was last seen with.
    sidebar_width: Pixels,
    /// Whether the sidebar and the right panel had a column in the last frame.
    columns_shown: (bool, bool),
    /// The pointer went down on its edge and is still down.
    sidebar_drag: bool,
    /// The projects whose chats the sidebar lists.
    project_filter: project_filter::ProjectFilter,
    /// Projects whose thread list is folded in the sidebar.
    collapsed_projects: HashSet<ProjectId>,
    /// Folders that list all their chats, not only the first few.
    whole_folders: HashSet<ProjectId>,
    /// Archived threads with their project, for the sidebar drawer.
    archived: Vec<(Project, Thread)>,
    /// Which sections of the sidebar are unfolded.
    archived_open: bool,
    snoozed_open: bool,
    working_open: bool,
    settled_open: bool,
    /// How many settled chats are listed before "Show more".
    settled_shown: usize,
    /// The provider each chat talks to, for its mark in the sidebar.
    thread_providers: HashMap<ThreadId, String>,
    /// When the turn of each running chat started.
    working_since: HashMap<ThreadId, i64>,
    /// How many of each chat's own agent subagents run now.
    native_subagents: HashMap<ThreadId, usize>,
    /// What is known of the chat on screen when it is a subagent's.
    open_subagent: Option<perihelion_engine::Subagent>,
    /// The chat on screen was made from a subagent's, which takes nothing back.
    beside_subagent: bool,
    /// The chats shown in tabs of the panel, followed like a split pane.
    tab_panes: HashMap<ThreadId, split::SplitPane>,
    subagent_list: subagents_panel::SubagentList,
    details_rows: details_rows::DetailsRows,
    thread_groups: Vec<perihelion_engine::ThreadGroup>,
    /// Where each grouped chat is: its group's place in `thread_groups` and its
    /// own in the group. The sidebar asks this of every chat it lists.
    group_places: HashMap<ThreadId, (usize, usize)>,
    /// Chats visited before and after the one on screen, latest last.
    visited_before: Vec<ThreadId>,
    visited_after: Vec<ThreadId>,
    recent: recent_threads::RecentThreads,
    swipe: history_swipe::SwipeState,
    selected_model: Option<String>,
    model_fallback: model_fallback::ModelFallback,
    selected_options: HashMap<String, String>,
    /// Composer picks per thread, restored when the thread is reopened.
    thread_models: HashMap<ThreadId, ChatModelChoice>,
    view_positions: HashMap<ThreadId, view_position::ViewPosition>,
    /// Last session config each provider reported, by provider id, so the
    /// model picker has a list before the chat's own agent starts.
    known_configs: HashMap<String, SessionConfig>,
    /// Commands the agents offered, by project and provider scope.
    known_commands: HashMap<String, Vec<perihelion_acp::AgentCommand>>,
    /// The picked agent's skills, read when the composer asks.
    skills: agent_commands::SkillList,
    /// Providers whose model list is being fetched in the background.
    probing_models: HashSet<String>,
    /// The search box of the model picker, its lower-cased text, and whether
    /// the picker is open.
    model_search: Entity<InputState>,
    project_picker: render::draft_hero::ProjectPicker,
    /// The blank chat whose message moves to the one being opened.
    moving_draft: Option<ThreadId>,
    /// Set while a new chat is made that the user did not ask for.
    stand_in: Option<onward::StandIn>,
    /// The new chat the user asked for while that one was made.
    asked: Option<onward::Asked>,
    /// The agent and model the next created chat starts with.
    carried_pick: Option<ChatModelChoice>,
    /// The permission mode picked for the next draft while a sent chat showed.
    carried_mode: Option<RuntimeMode>,
    /// The new chats that send to several models, and which.
    multi_models: HashMap<ThreadId, Vec<multi_model::ModelPick>>,
    /// What each chat last ran with in this session.
    last_runs: HashMap<ThreadId, last_run::LastRun>,
    /// Chats whose saved draft is a message on its way, so it is not overwritten.
    sending_draft: HashSet<ThreadId>,
    /// The chat whose folder was last found missing.
    missing_folder: Option<ThreadId>,
    /// Projects whose folder is being looked through for repositories.
    scanning: HashSet<ProjectId>,
    clones: Vec<clone_jobs::CloneJob>,
    model_query: String,
    model_menu_open: bool,
    permission_menu_open: bool,
    /// The mode the permission menu describes before it is picked.
    permission_preview: Option<RuntimeMode>,
    permission_focus: gpui_kit::FocusHandle,
    /// What the picker's rail shows instead of the picked agent's models:
    /// another agent's scope, or the favorites.
    model_rail: Option<String>,
    runtime_mode: RuntimeMode,
    interaction_mode: InteractionMode,
    /// Shells per working directory, kept while their thread is off screen.
    terminals: HashMap<PathBuf, Vec<Entity<TerminalView>>>,
    active_terminal: HashMap<PathBuf, usize>,
    /// Which of them share the screen, and where the open group is scrolled to.
    terminal_groups: HashMap<PathBuf, terminal_groups::Groups<gpui_kit::EntityId>>,
    terminal_scroll: ScrollHandle,
    /// The active pane when the group was last drawn: it scrolls to a new one.
    terminal_shown: std::cell::Cell<Option<gpui_kit::EntityId>>,
    terminal_open: bool,
    memories: Vec<Memory>,
    live: HashMap<String, Live>,
    generation: u64,
    quota_profile_revision: u64,
    usage_overview: usage_overview::UsageOverview,
    /// The line under the composer.
    strip: render::context_strip::Strip,
    /// Threads whose turn is being planned or whose agent is starting.
    preparing: HashSet<ThreadId>,
    /// Picks made while a turn was being planned, by live session key.
    late_picks: HashMap<String, turn::LatePicks>,
    /// Picks a session refused or does not report, by live session key: the
    /// next message waits for them, see `turn/picks.rs`.
    unconfirmed: HashMap<String, Vec<(String, String)>>,
    /// Those of `preparing` whose files are being put back.
    rewinding: HashSet<ThreadId>,
    awake: perihelion_engine::KeepAwake,
    /// Chats whose checks the ship and CI watches are waiting for.
    ship_waiting: HashSet<ThreadId>,
    ci_waiting: HashSet<ThreadId>,
    /// Asks the computer about its screen and power; tests answer for it.
    host_power: fn() -> perihelion_engine::HostPower,
    /// How the sweep asks for a chat's pull request.
    current_pr: ci::PrOfThread,
    /// The `git fetch` loop of the open chat.
    _auto_fetch: gpui_kit::Task<()>,
    /// Chats being archived because their pull request merged.
    archiving_merged: HashSet<ThreadId>,
    /// A chat is being created.
    creating: bool,
    /// What the last action said. Heard by [`Self::toasts`] each frame.
    notice: Option<SharedString>,
    toasts: toasts::Toasts,
    link_menu: Option<file_links::LinkMenu>,
    file_dialog: Option<file_dialog::FileDialog>,
    /// Cites of this run, so a pasted marker brings its chip.
    cites_made: Vec<references::ChatReference>,
    cite_comment: Option<cite::CiteComment>,
    /// The reply and words last drawn as selected, for the cite shortcut.
    citable: std::cell::RefCell<Option<(ItemId, String)>>,
    /// A popover, menu, list or dialog is open, as of the frame being drawn;
    /// `None` before the first one. See [`Self::note_popups`].
    popup_open: Option<bool>,
    /// Bumped when the open thread changes, so late background results are dropped.
    revision: usize,
    /// The saved preferences, kept current by the settings view and toggles.
    keys: shortcuts::KeyState,
    undo: undo::UndoState,
    settings: AppSettings,
    window_handle: AnyWindowHandle,
    /// Files picked with the paperclip, sent to the agent as `@path` references.
    attached_files: Vec<String>,
    attachment_origins: composer_attachments::AttachmentOrigins,
    areas: focus::Areas,
    /// The window's title as last set.
    window_title: String,
    voice: announcer::Voice,
    /// The preview of the sidebar chat being dragged, while it lasts.
    dragged_row: Option<WeakEntity<drag::DraggedThread>>,
    /// A drag from a row's "Settle", "Bring back" or "Wake", while it lasts.
    sweep: Option<WeakEntity<settle_sweep::Sweep>>,
    selection: selection::Selection,
    attachment_previews: composer_attachments::DraftAttachmentPreviews,
    attached_references: Vec<references::ChatReference>,
    reply_draft: Option<reply::ReplyDraft>,
    /// Line comments of the unsent message.
    review_comments: PendingComments,
    /// The comment being typed on a diff, and the one on a file.
    diff_box: Entity<CommentBox>,
    file_box: Entity<CommentBox>,
    find_input: Entity<InputState>,
    thread_find: Option<thread_find::Finder>,
    reference_picker: Option<references::ReferencePicker>,
    /// The pull requests `#` in the composer offers.
    pulls: pull_mentions::PullMentions,
    /// The checkout's files for `@` suggestions, and the checkout they list.
    mention_files: Option<(PathBuf, Rc<Vec<String>>)>,
    /// The checkout whose files are being listed.
    mention_loading: Option<PathBuf>,
    suggestion_menu: suggestions::SuggestionMenu,
    stash: stash::StashState,
    dictation: dictation::Dictation,
    read_aloud: read_aloud::ReadAloud,
    paste: composer_paste::PasteState,
    next_prompt: next_prompt::NextPrompt,
    rich_text: composer_rich::RichText,
    /// The sent message the up arrow brought back into the composer.
    recalled_prompt: Option<prompt_history::Recalled>,
    /// Threads waiting to continue after a usage limit.
    resumes: HashMap<ThreadId, resume::PendingResume>,
    /// Chats whose last turn Perihelion's closing cut off, until it is continued
    /// or dismissed.
    interrupted: HashMap<ThreadId, perihelion_engine::InterruptedTurn>,
    /// Projects whose unapproved scripts card was put off for this session.
    scripts_put_off: HashSet<ProjectId>,
    scripts_read: scripts::ScriptsRead,
    /// New worktree threads whose setup script waits for the user to allow it.
    setup_waiting: HashSet<ThreadId>,
    /// The open picker of an agent's earlier sessions.
    importer: Option<import::ImportPicker>,
    /// Threads whose latest turn finished while another was on screen.
    unseen: HashSet<ThreadId>,
    /// `unseen` as last written.
    unseen_saved: HashSet<ThreadId>,
    /// A follow-up typed while the agent was busy, sent when its turn ends.
    queue: queue::FollowUpQueue,
    idle_compaction: idle_compaction::IdleCompactions,
    /// The sidebar thread whose title is being edited in place.
    renaming_thread: Option<ThreadId>,
    /// Chats whose title is being written again.
    regenerating_titles: HashSet<ThreadId>,
    /// The title is edited in the header instead of its sidebar row.
    renaming_in_header: bool,
    /// The sidebar row under the pointer (`row-{section}-{id}`), which shows its actions.
    hovered_row: Option<SharedString>,
    /// The sidebar row whose snooze menu is open, by its element id.
    snoozing_row: Option<SharedString>,
    /// That row still drew its snooze button in the last frame.
    snoozing_row_drawn: Cell<bool>,
    /// Terminals at work per folder, as the sidebar's rows last showed them.
    busy_terminals: RefCell<HashMap<PathBuf, usize>>,
    actions: run_actions::Actions,
    /// Width of the chat's area at its last layout.
    chat_area: Rc<Cell<Pixels>>,
    /// The details card is open over a chat too narrow to sit beside.
    details_over_chat: bool,
    /// Room the card took from the messages at the last render.
    card_inset: Cell<Pixels>,
    /// Chats whose branch is being committed, pushed or opened as a PR.
    publishing: HashSet<ThreadId>,
    /// Project folders whose repository is being created on a source host.
    publishing_repositories: HashSet<PathBuf>,
    /// Folders with a git step running, shared with the review views.
    git_busy: GitBusy,
    /// Plans (by the user message that asked for them) whose approval card
    /// was put away with Keep planning.
    plans_dismissed: HashSet<ItemId>,
    /// Splits (by the user message that asked for them) already run or
    /// dismissed, so their card stays away.
    splits_handled: HashSet<ItemId>,
    /// The latest check of each thread that ran one.
    checks: HashMap<ThreadId, checks::CheckView>,
    /// Threads in goal mode.
    goals: HashMap<ThreadId, checks::Goal>,
    rename_input: Entity<InputState>,
    /// The new-branch bar above the composer is open.
    branch_bar_open: bool,
    branch_input: Entity<InputState>,
    /// The delegate-subagent bar above the composer is open.
    delegate_bar_open: bool,
    delegate_input: Entity<InputState>,
    /// The compare-agents bar above the composer is open.
    compare_bar_open: bool,
    /// The task the compare bar sends to every picked agent.
    compare_input: Entity<InputState>,
    /// Ids of the agents the compare bar will run, in the order they were picked.
    compare_picks: Vec<String>,
    /// The best-of-N comparison the open thread is a candidate of.
    open_comparison: Option<perihelion_engine::Comparison>,
    /// The quit keys held or pressed once; see [`quit`].
    quit_keys: quit::QuitKeys,
    /// Side chats (`/btw`) per thread; each has its own read-only agent.
    side_chats: HashMap<ThreadId, side_chat::SideChat>,
    /// What running turns ask, the oldest first.
    cards: Vec<asking::Card>,
    /// A passage quoted into a chat's side chat and not asked yet.
    side_quotes: HashMap<ThreadId, String>,
    /// The message each side chat was opened from.
    side_sources: HashMap<ThreadId, ItemId>,
    side_chat_input: Entity<InputState>,
    /// A second chat shown beside the open one.
    split: Option<split::SplitPane>,
    popouts: HashMap<ThreadId, popout::Popout>,
    _subscriptions: Vec<Subscription>,
    /// The call a dialog asks the user about, for an outside MCP client. It goes with the dialog.
    asking_for_client: std::rc::Weak<std::cell::RefCell<Option<perihelion_engine::AppCall>>>,
    /// Goes with the dialog that asks to add the folder of a link.
    asking_to_add: std::rc::Weak<()>,
}

mod account_quota;
mod add_project;
mod agent_browser;
mod agent_commands;
mod agent_devices;
mod agent_images;
mod agent_queue;
mod agent_requests;
mod agent_tools;
mod announcer;
mod archive;
mod asking;
mod at_mentions;
mod auto_pull;
mod background;
mod background_activity;
pub(crate) use background_activity::background_work;
mod board;
mod browser;
#[cfg(target_os = "macos")]
mod browser_cleanup;
#[cfg(target_os = "macos")]
mod browser_recording;
mod checks;
mod ci;
mod clone_jobs;
mod close_guard;
mod code_block;
mod code_workspace;
mod compare;
mod composer_attachments;
mod composer_limits;
mod composer_paste;
mod composer_rich;
mod conflicts;
mod cross_review;
pub(crate) mod details_rows;
mod devices;
mod snapshot_card;
pub use devices::stop_devices_on_quit;
mod agent_theme;
mod cite;
mod dictation;
mod discover;
mod drafts;
mod drag;
mod edit_from_here;
mod effort_bars;
mod file_dialog;
mod file_links;
mod file_tabs;
mod focus;
mod folders;
mod fresh_session;
mod git;
mod header;
mod history_swipe;
mod html_preview;
mod idle_compaction;
mod settle_sweep;
pub(crate) use history_swipe::scrolls_sideways;
mod identity;
pub(crate) use identity::{account_accent, provider_mark};
mod import;
mod incoming;
mod outside_calls;
mod popout;
pub(crate) use incoming::incoming_window;
pub use incoming::{Incoming, opening_failed, opening_window, receive, take_incoming};
mod inline_media;
pub(crate) use identity::project_tile;
pub(crate) use inline_media::assistant_markdown;
mod interrupted;
mod keep_awake;
mod last_run;
mod linked;
mod linked_panel;
mod list_pages;
pub(crate) use list_pages::sidebar_order;
mod markers;
mod mcp_apps;
mod mcp_sign_in;
mod media_viewer;
pub(crate) use media_viewer::open_diagram;
mod mentions;
pub(crate) use mentions::rank_paths_by_words;
mod app_menu;
mod merged;
mod missing_folder;
mod model_fallback;
mod move_project;
mod multi_model;
mod multitask;
mod needs_you;
mod next_prompt;
mod onward;
pub(crate) mod open_in;
mod opened_pages;
mod palette_extras;
mod panels;
mod plan;
mod proactive;
mod question_card;
pub(crate) use app_menu::{
    About, BringAllToFront, CheckForUpdates, Hide, HideOthers, ShowAll, ToggleFullScreen,
};
pub use opened_pages::opened_page;
mod processes;
mod project_actions;
mod project_defaults;
mod project_filter;
mod project_github;
mod project_icon;
pub(crate) mod project_overrides;
mod prompt_history;
mod publish_repository;
mod pull_mentions;
mod push_hooks;
mod queue;
mod quit;
mod read_aloud;
mod recent_threads;
mod restart_session;
pub(crate) use recent_threads::{RecentThreadNext, RecentThreadPrevious};
mod cleanup_preview;
mod key_actions;
mod keybindings_watch;
pub(crate) use key_actions::*;
mod read_state;
mod references;
mod render;
mod reply;
mod repos;
mod resume;
mod review;
mod review_comments;
mod rewind;
mod right_panel;
mod run_actions;
mod runs;
mod scheduled_tasks;
mod scratch;
mod scripts;
pub(crate) use scripts::rows as command_rows;
mod scroll;
mod secret_cards;
mod secret_keys;
mod selection;
mod selection_menu;
mod send_keys;
use send_keys::SendKey;
#[cfg(test)]
mod settings_tests;
mod ship;
mod shortcuts;
mod side_actions;
mod side_chat;
mod sidebar;
mod sidebar_edge;
mod sidebar_search;
mod snapshots;
mod snooze;
mod spec;
mod split;
mod spotlight;
mod stash;
mod storage_cleanup;
mod subagent_view;
mod subagents_panel;
mod suggestions;
mod terminal_context;
mod terminal_groups;
mod terminal_panes;
mod thread_find;
mod thread_groups;
mod thread_menu;
mod thread_repos;
pub(crate) mod thread_row;
mod threads;
mod toasts;
mod tool_pruning;
mod transcript;
mod triage;
mod turn;
mod undo;
#[cfg(test)]
mod unsaved_tests;
mod update_button;
mod usage_overview;
mod usage_page;
pub(crate) use usage_page::{
    CONTEXT as USAGE_CONTEXT, PastDay, PastMonth, PastQuarter, PastWeek, ShowCost, ShowLimits,
    ShowTokens,
};
mod usage_prices;
mod util;
mod view_position;
mod visuals;
pub use visuals::remove_visual_copies;
#[cfg(test)]
mod welcome_tests;
mod workspace_choice;
mod written_text;

use drafts::{ComposerDraft, TurnMessage};
use git::has_open_pr;
pub use header::traffic_light_position;
use turn::catalog_scope;
use util::*;

/// An effort / thinking style option and its allowed values.
struct OptionSpec {
    id: String,
    label: String,
    current: String,
    /// `(value, label)` pairs.
    values: Vec<(String, String)>,
}

/// What the sidebar sorts a project by.
struct ProjectKey {
    /// Lower-cased name.
    name: String,
    created_at: i64,
    last_used: i64,
    meta: perihelion_engine::ProjectMeta,
}

impl Workspace {
    /// The window as the app starts it: a new chat in the project used last.
    pub fn at_home(
        engine: Engine,
        data_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(engine, data_dir, true, window, cx)
    }

    /// The window with the newest chat open.
    pub fn new(
        engine: Engine,
        data_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(engine, data_dir, false, window, cx)
    }

    fn build(
        engine: Engine,
        data_dir: PathBuf,
        home: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let stash = stash::StashState::load(&engine);
        let unseen = read_state::saved_unseen(&engine);
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(next_prompt::PLACEHOLDER)
        });
        let memory_text = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Add a note for all agents… (Enter to save)")
        });
        let memory_edit_input = cx.new(|cx| InputState::new(window, cx));
        let memory_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter memories"));
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in thread"));
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("Thread name"));
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("New branch name"));
        let delegate_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Task for the subagent (runs in a child thread)")
        });
        let compare_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Task for every picked agent (each gets its own worktree)")
        });
        let side_chat_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Ask about this thread (/btw)"));
        // Before the settings are read: it moves stored shortcuts out of them.
        crate::keybindings_file::load(&engine, cx);
        let (mut settings, settings_error) = match engine.settings() {
            Ok(settings) => (settings, None),
            Err(error) => (
                AppSettings::default(),
                Some(SharedString::from(format!(
                    "Settings could not be loaded (corrupt JSON backed up): {error}"
                ))),
            ),
        };
        theme::update_older_settings(&engine, &mut settings);
        perihelion_engine::set_time_format(settings.time_format);
        composer.update(cx, |state, cx| {
            state.set_submit_on_enter(settings.send_shortcut == SendShortcut::Enter, cx)
        });
        init_recovery(data_dir.join("recovery"), cx);
        Self::guard_close(window, cx);
        let startup_notice = both_notices(
            settings_error.clone(),
            cx.global::<Recovery>().notice.clone(),
        );
        let subscriptions = vec![
            cx.observe_global::<Recovery>(move |this, cx| {
                let Some(recovery) = cx.global::<Recovery>().notice.clone() else {
                    return;
                };
                // The settings problem stays beside it while it is still showing.
                let shown = settings_error.clone().filter(|error| {
                    this.notice
                        .as_ref()
                        .is_some_and(|notice| notice.starts_with(error.as_ref()))
                });
                let notice = both_notices(shown, Some(recovery));
                if this.notice != notice {
                    this.notice = notice;
                    cx.notify();
                }
            }),
            cx.on_app_quit(|this, cx| {
                this.awake.set(false);
                let mut busy = this.end_all_dictation();
                busy |= this.end_reading_for_quit(cx);
                if let Some((settings, _)) = &this.settings_view {
                    busy |= settings.update(cx, |settings, _| settings.end_preview());
                }
                this.flush_composer_draft(cx);
                // Time for a stopped request to remove its file.
                let wait = Duration::from_millis(if busy { 90 } else { 0 });
                cx.background_executor().timer(wait)
            }),
            // macOS can close its only window without quitting.
            cx.on_release(|this, cx| this.flush_composer_draft(cx)),
            cx.subscribe_in(
                &find_input,
                window,
                |this, state, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let text = state.read(cx).value();
                        this.find_typed(&text, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &composer,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { secondary, shift } => {
                        this.composer_enter(*secondary, *shift, window, cx)
                    }
                    // The slash and `@` menus follow the text.
                    InputEvent::Change => {
                        this.composer_word_changed(cx);
                        this.sync_cites(cx);
                        this.schedule_composer_draft_save(cx);
                        cx.notify()
                    }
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
                &compare_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.run_comparison_from_input(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &side_chat_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.ask_from_side_input(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &memory_text,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.add_memory(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &memory_edit_input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.commit_memory_edit(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &memory_filter,
                window,
                |this, state, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.memory_query = state.read(cx).value().trim().to_lowercase();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &model_search,
                window,
                |this, state, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        this.model_query = state.read(cx).value().trim().to_lowercase();
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift, .. } => this.pick_first_match(*shift, cx),
                    _ => {}
                },
            ),
        ];
        let project_filter = project_filter::ProjectFilter::new(&engine, window, cx);
        let sidebar_search = sidebar_search::SidebarSearch::new(&engine, window, cx);
        let agents = engine.workspace_agents();
        let composer_scopes = composer_scopes(&engine, &agents);
        let agent_ix = default_agent_ix(&settings, &agents, &[]);
        let review_comments: PendingComments = cx.new(|_| Vec::new());
        let diff_box = CommentBox::new(review_comments.clone(), window, cx);
        let file_box = CommentBox::new(review_comments.clone(), window, cx);
        // Comments travel with the composer draft, so a change saves it.
        cx.observe(&review_comments, |this, _, cx| {
            this.schedule_composer_draft_save(cx);
            cx.notify();
        })
        .detach();
        for comment_box in [&diff_box, &file_box] {
            cx.observe(comment_box, |this, _, cx| {
                this.schedule_composer_draft_save(cx)
            })
            .detach();
        }
        let sidebar = sidebar_edge::SavedSidebar::load(&engine);
        let collapsed_projects = Self::load_collapsed(&engine);
        let mut this = Self {
            engine,
            data_dir,
            agents,
            composer_scopes,
            off_providers: Vec::new(),
            project_agents: Default::default(),
            agent_ix,
            blocked_named_scope: None,
            projects: Vec::new(),
            open: None,
            panel: Panel::Chat,
            behind_settings: Panel::Chat,
            board_failures: HashMap::new(),
            motion: WorkspaceMotion::default(),
            composer,
            memory_text,
            editing_memory: None,
            memory_edit_input,
            memory_filter,
            memory_query: String::new(),
            transcript_scroll: {
                let state = gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, px(160.));
                state.set_scroll_handler(cx.listener(|this, _, _, cx| {
                    this.scroll_anim = None;
                    cx.notify();
                }));
                state
            },
            scroll_anim: None,
            transcript_wheel_revision: 0,
            deferred_upward_wheel: None,
            hovered_marker: None,
            marker_wheel: markers::MarkerWheel::default(),
            review: None,
            reviews: Vec::new(),
            settings_view: None,
            palette: None,
            onboarding: None,
            focus_handle: cx.focus_handle(),
            pr_view: None,
            list_pages: Default::default(),
            pull_requests: Vec::new(),
            devices: Default::default(),
            agent_browsers: Default::default(),
            secret_cards: Default::default(),
            key_chips: Default::default(),
            visuals: Default::default(),
            browser: None,
            right: right_panel::RightPanel::new(cx),
            columns: sidebar.columns(cx),
            rows: cx.new(|_| ResizableState::default()),
            browser_urls: HashMap::new(),
            browser_run_urls: HashMap::new(),
            browser_open_on_url: HashSet::new(),
            drafts: HashMap::new(),
            unsent: HashSet::new(),
            opened_draft: None,
            _persist_draft: gpui_kit::Task::ready(()),
            spare_drafts: HashMap::new(),
            file_explorer: None,
            sidebar_search,
            sidebar_open: sidebar.open,
            sidebar_width: px(sidebar.width),
            columns_shown: (sidebar.open, false),
            sidebar_drag: false,
            project_filter,
            collapsed_projects,
            whole_folders: HashSet::new(),
            archived: Vec::new(),
            archived_open: false,
            snoozed_open: false,
            working_open: true,
            settled_open: true,
            settled_shown: sidebar::SETTLED_PAGE,
            thread_providers: HashMap::new(),
            working_since: HashMap::new(),
            native_subagents: HashMap::new(),
            open_subagent: None,
            beside_subagent: false,
            tab_panes: HashMap::new(),
            subagent_list: Default::default(),
            details_rows: Default::default(),
            thread_groups: Vec::new(),
            group_places: HashMap::new(),
            visited_before: Vec::new(),
            visited_after: Vec::new(),
            recent: Default::default(),
            swipe: Default::default(),
            selected_model: settings.default_model_id.clone(),
            model_fallback: Default::default(),
            selected_options: HashMap::new(),
            thread_models: HashMap::new(),
            view_positions: HashMap::new(),
            known_configs: HashMap::new(),
            known_commands: HashMap::new(),
            skills: Default::default(),
            probing_models: HashSet::new(),
            model_search,
            project_picker: render::draft_hero::ProjectPicker::new(window, cx),
            moving_draft: None,
            asked: None,
            stand_in: None,
            carried_pick: None,
            carried_mode: None,
            multi_models: HashMap::new(),
            last_runs: HashMap::new(),
            sending_draft: HashSet::new(),
            missing_folder: None,
            scanning: HashSet::new(),
            clones: Vec::new(),
            model_query: String::new(),
            model_menu_open: false,
            permission_menu_open: false,
            permission_preview: None,
            permission_focus: cx.focus_handle(),
            model_rail: None,
            runtime_mode: settings.runtime_mode,
            interaction_mode: settings.interaction_mode,
            terminals: HashMap::new(),
            active_terminal: HashMap::new(),
            terminal_groups: HashMap::new(),
            terminal_scroll: ScrollHandle::new(),
            terminal_shown: Default::default(),
            terminal_open: false,
            memories: Vec::new(),
            live: HashMap::new(),
            generation: 0,
            quota_profile_revision: 0,
            usage_overview: usage_overview::UsageOverview::new(&settings),
            strip: render::context_strip::Strip::new(window, cx),
            preparing: HashSet::new(),
            late_picks: HashMap::new(),
            unconfirmed: HashMap::new(),
            rewinding: HashSet::new(),
            awake: Default::default(),
            ship_waiting: HashSet::new(),
            ci_waiting: HashSet::new(),
            host_power: perihelion_engine::host_power,
            current_pr: Engine::current_pr,
            _auto_fetch: gpui_kit::Task::ready(()),
            archiving_merged: HashSet::new(),
            creating: false,
            notice: startup_notice,
            toasts: toasts::Toasts::new(cx),
            link_menu: None,
            file_dialog: None,
            cites_made: Vec::new(),
            cite_comment: None,
            citable: Default::default(),
            popup_open: None,
            revision: 0,
            window_handle: window.window_handle(),
            attached_files: Vec::new(),
            attachment_origins: Default::default(),
            areas: focus::Areas::new(cx),
            window_title: String::new(),
            voice: Default::default(),
            dragged_row: None,
            sweep: None,
            selection: Default::default(),
            attachment_previews: Default::default(),
            attached_references: Vec::new(),
            reply_draft: None,
            review_comments,
            diff_box,
            file_box,
            find_input,
            thread_find: None,
            reference_picker: None,
            pulls: Default::default(),
            mention_files: None,
            mention_loading: None,
            suggestion_menu: Default::default(),
            recalled_prompt: None,
            stash,
            dictation: Default::default(),
            read_aloud: Default::default(),
            paste: Default::default(),
            next_prompt: Default::default(),
            rich_text: Default::default(),
            resumes: HashMap::new(),
            interrupted: HashMap::new(),
            scripts_put_off: HashSet::new(),
            scripts_read: Default::default(),
            setup_waiting: HashSet::new(),
            importer: None,
            unseen_saved: unseen.clone(),
            unseen,
            queue: queue::FollowUpQueue::default(),
            idle_compaction: Default::default(),
            renaming_thread: None,
            regenerating_titles: HashSet::new(),
            renaming_in_header: false,
            hovered_row: None,
            snoozing_row: None,
            snoozing_row_drawn: Cell::default(),
            busy_terminals: RefCell::default(),
            actions: Default::default(),
            chat_area: Rc::default(),
            details_over_chat: false,
            card_inset: Cell::new(px(0.)),
            publishing: HashSet::new(),
            publishing_repositories: HashSet::new(),
            git_busy: {
                let busy = git_busy(cx);
                cx.observe(&busy, |_, _, cx| cx.notify()).detach();
                busy
            },
            plans_dismissed: HashSet::new(),
            splits_handled: HashSet::new(),
            checks: HashMap::new(),
            goals: HashMap::new(),
            rename_input,
            branch_bar_open: false,
            branch_input,
            delegate_bar_open: false,
            delegate_input,
            compare_bar_open: false,
            compare_input,
            compare_picks: Vec::new(),
            open_comparison: None,
            quit_keys: Default::default(),
            side_chats: HashMap::new(),
            cards: Vec::new(),
            side_quotes: HashMap::new(),
            side_sources: HashMap::new(),
            side_chat_input,
            split: None,
            popouts: HashMap::new(),
            settings,
            asking_for_client: Default::default(),
            asking_to_add: Default::default(),
            keys: Default::default(),
            undo: Default::default(),
            _subscriptions: subscriptions,
        };
        #[cfg(target_os = "macos")]
        if let Some(written) = browser_recording::left_recording(cx) {
            this.say_recording(&written);
        }
        this.reload_projects();
        this.load_saved_drafts();
        if home {
            this.go_home(window, cx);
        } else if let Some(thread_id) = this.latest_thread_id() {
            this.open_thread(&thread_id, window, cx);
        }
        if !this.settings.onboarding_completed && this.projects.is_empty() {
            this.open_onboarding(window, cx);
        }
        this.start_interrupted(window, cx);
        this.start_ci_watch(window, cx);
        this.start_agent_requests(window, cx);
        this.start_ship_watch(window, cx);
        this.start_task_clock(window, cx);
        this.start_idle_compaction_clock(window, cx);
        this.start_browser_watch(window, cx);
        this.start_agent_browser(window, cx);
        this.start_shortcuts(window, cx);
        cx.observe_self(Self::leave_theme_editor).detach();
        cx.observe_self(Self::leave_welcome).detach();
        this.watch_window_title(window, cx);
        this.start_snooze_watch(window, cx);
        this.start_settle_watch(window, cx);
        this.start_keep_awake(cx);
        crate::snapshot::sync(&this.settings.snap_shot, cx);
        this.start_provider_health(cx);
        this.watch_keybindings(cx);
        this.start_auto_pull(cx);
        this.start_cleanup(cx);
        this.ensure_model_list(cx);
        this.watch_updates(cx);
        Self::watch_servers(cx);
        #[cfg(target_os = "macos")]
        this.remove_left_stores(cx);
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async {
                read_local_offset();
                read_system_clock();
                open_in::find_installed();
            })
            .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        this
    }

    fn latest_thread_id(&self) -> Option<ThreadId> {
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| thread.id.clone())
    }

    fn reload_projects(&mut self) {
        self.load_thread_groups();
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
                        let repos = self.engine.linked_repos(&project.id).unwrap_or_default();
                        let meta = self.engine.project_meta(&project.id).unwrap_or_default();
                        ProjectEntry {
                            scratch: self.engine.is_scratch_project(&project),
                            project,
                            threads,
                            repos,
                            meta,
                        }
                    })
                    .collect();
                // Pinned projects come first in every picker.
                self.projects.sort_by_key(|entry| !entry.meta.pinned);
                self.reload_row_details();
                let projects = &self.projects;
                self.selection.retain(|id| {
                    let mut threads = projects.iter().flat_map(|entry| &entry.threads);
                    threads.any(|thread| thread.id == *id)
                });
                self.reload_thread_repos();
                self.refresh_sidebar_search();
                if self.page() == Panel::Board {
                    self.refresh_board_failures();
                }
            }
            Err(error) => self.fail("Couldn't read projects", error),
        }
    }

    /// What the sidebar shows of each chat beyond the chat itself.
    fn reload_row_details(&mut self) {
        let store = self.engine.store();
        let threads = self.projects.iter().flat_map(|entry| &entry.threads);
        let (mut providers, mut working) = (HashMap::new(), HashMap::new());
        for thread in threads {
            let picked = self
                .saved_chat_pick(&thread.id)
                .map(|choice| choice.agent_id);
            let provider = picked.or_else(|| {
                let id = thread.active_session_id.as_ref()?;
                Some(store.get_session(id).ok()??.provider_scope())
            });
            if let Some(provider) = provider {
                providers.insert(thread.id.clone(), provider);
            }
            if thread.status == ThreadStatus::Running
                && let Ok(Some(run)) = store.latest_run(&thread.id)
            {
                working.insert(thread.id.clone(), run.started_at);
            }
        }
        self.unsent = store.unsent_threads(UNTITLED).unwrap_or_default();
        // One an agent wrote to is not blank, though the message still waits.
        for request in self.engine.pending_agent_requests().unwrap_or_default() {
            self.unsent.remove(&request.thread_id);
        }
        self.thread_providers = providers;
        self.working_since = working;
        self.native_subagents = self.engine.running_subagents().unwrap_or_default();
        self.refresh_subagent_list();
        self.drop_working_order();
    }

    fn open_thread(&mut self, thread_id: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_thread_inner(thread_id, true, window, cx);
        self.settle_model_fallback(cx);
    }

    /// Inspecting an activity should not start queued work. Ordinary chat navigation retains its previous behavior.
    fn open_thread_inner(
        &mut self,
        thread_id: &ThreadId,
        dispatch_queue: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.unseen.remove(thread_id);
        self.recent.visit(thread_id);
        // A chat is never shown in both halves of the split.
        self.drop_split(|split| split == thread_id);
        let view = match self.engine.thread_view(thread_id) {
            Ok(view) => view,
            Err(error) => {
                self.fail("Couldn't open the thread", error);
                cx.notify();
                return;
            }
        };
        // Find is transient; never carry selection/cache across a replaced transcript.
        if let Some(find) = self.thread_find.take() {
            find.clear_marks(cx);
        }
        let workdir = self
            .engine
            .workdir(&view.thread)
            .unwrap_or_else(|_| PathBuf::from(&view.project.root_path));
        self.check_folder(&view.thread.id, &workdir);
        let subagent = |id| self.engine.subagent(id).ok().flatten();
        self.beside_subagent = (view.thread.parent_thread_id.as_ref())
            .is_some_and(|parent| subagent(parent).is_some());
        self.open_subagent = subagent(&view.thread.id);
        self.refresh_repos(&view.project.id, cx);
        // A turn may have kept running while another thread was on screen.
        let running = self
            .live
            .iter()
            .find(|(_, live)| live.thread_id == view.thread.id && live.recorder.is_some());
        let permission = running.and_then(|(_, live)| live.permission());
        let running = running.map(|(key, _)| key.clone());
        self.scroll_anim = None;
        self.deferred_upward_wheel = None;
        self.park_view_position();
        // Keep what was typed and picked for the thread being left.
        self.park_open_draft(cx);
        if let Some(previous) = &self.open
            // A sent chat keeps the pick it was sent with, not the next draft's.
            && self.moving_draft.as_ref() != Some(&previous.thread.id)
            && !self.on_model_fallback()
        {
            self.thread_models.insert(
                previous.thread.id.clone(),
                ChatModelChoice {
                    agent_id: self
                        .blocked_named_scope
                        .clone()
                        .or_else(|| {
                            self.agents
                                .get(self.agent_ix)
                                .map(AgentChoice::provider_scope)
                        })
                        .unwrap_or_default(),
                    model: self.selected_model.clone(),
                    options: self.selected_options.clone(),
                },
            );
        }
        // Each chat keeps its own picks: nothing carries over from the chat
        // just left, not even its agent. Start from the saved defaults, then
        // let the chat's own pick, session or project default replace them.
        self.blocked_named_scope = None;
        self.off_providers = self
            .engine
            .providers_off(&view.thread.project_id)
            .unwrap_or_default();
        self.sync_project_agents(&view.thread.project_id);
        self.agent_ix = default_agent_ix(&self.settings, &self.agents, &self.off_providers);
        self.selected_model = None;
        self.selected_options.clear();
        let mut skip_project_model_probe = false;
        if let Some(choice) = self.saved_chat_pick(thread_id) {
            if let Some(ix) = self
                .agents
                .iter()
                .position(|agent| agent.provider_scope() == choice.agent_id)
            {
                self.agent_ix = ix;
                self.selected_model = choice.model;
                self.selected_options = choice.options;
            } else if guarded_named_scope(&choice.agent_id) {
                self.blocked_named_scope = Some(choice.agent_id);
            }
        } else if let Some(session) = view
            .sessions
            .iter()
            .find(|session| Some(&session.id) == view.thread.active_session_id.as_ref())
        {
            // After a restart or session import, recover the chat's actual
            // account rather than whichever was open just before it.
            if let Some(ix) = self.agents.iter().position(|agent| {
                agent.provider == session.provider
                    && agent.account_id() == session.account_id.as_deref()
            }) {
                self.agent_ix = ix;
                self.selected_model = Some(session.model.clone());
            } else if perihelion_engine::supported_named_provider(&session.provider)
                && session.account_id.is_some()
            {
                self.blocked_named_scope = Some(session.provider_scope());
            } else if let Some(ix) = self
                .agents
                .iter()
                .position(|agent| agent.provider == session.provider && agent.available)
            {
                // An account the menu no longer lists still keeps the chat on
                // its own provider and model.
                self.agent_ix = ix;
                self.selected_model = Some(session.model.clone());
            }
        } else if view.items.is_empty() && view.sessions.is_empty() {
            match self.engine.new_chat_project_default(thread_id) {
                Ok(Some(default)) => {
                    skip_project_model_probe = true;
                    let scope = default.scope();
                    if self.project_default_is_available(&default)
                        && let Some(index) =
                            self.agents.iter().position(|c| c.provider_scope() == scope)
                    {
                        self.agent_ix = index;
                        self.selected_model = default.model;
                    } else {
                        // If the account still exists but its authentication or model
                        // is missing, a catalog reload must not silently unblock it.
                        self.blocked_named_scope = Some(
                            if self
                                .agents
                                .iter()
                                .any(|agent| agent.provider_scope() == scope)
                            {
                                format!("{scope}:unavailable-project-default")
                            } else {
                                scope
                            },
                        );
                        self.notice = Some("The saved project account or model is unavailable. Choose an account before sending.".into());
                    }
                }
                // The saved model belongs to the saved default agent only.
                Ok(None) => {
                    if self.agents.get(self.agent_ix).is_some_and(|agent| {
                        self.settings.default_provider_id.as_deref()
                            == Some(agent.provider_scope().as_str())
                    }) {
                        self.selected_model = self.settings.default_model_id.clone();
                    }
                }
                Err(error) => {
                    skip_project_model_probe = true;
                    self.blocked_named_scope = Some("codex@unresolved-project-default".into());
                    self.fail("Couldn't read the saved project account", error);
                }
            }
        }
        if self.blocked_named_scope.is_some() {
            self.agent_ix = usize::MAX;
        }
        let draft = self
            .drafts
            .remove(&view.thread.id)
            .unwrap_or_else(|| self.restore_composer_draft(&view.thread.id, &view.items));
        self.load_spare_drafts(&view.thread.id, &view.items);
        self.revision += 1;
        let previous = self.open.as_ref().map(|open| &open.thread.id);
        let moved = previous != Some(thread_id);
        if moved {
            self.opened_draft = draft.label().or_else(|| self.draft_beside(&view.thread.id));
        }
        if let Some(previous) = previous
            && previous != thread_id
        {
            self.visited_before.push(previous.clone());
            self.visited_after.clear();
            self.close_composer_menus(window, cx);
        }
        // Or the same one in another folder.
        let other_chat = self
            .open
            .as_ref()
            .is_none_or(|open| open.thread.id != view.thread.id || open.workdir != workdir);
        self.open = Some(OpenThread {
            thread: view.thread,
            project: view.project,
            workdir,
            items: view.items,
            linked_repos: Default::default(),
            runs: view.runs,
            transcript: transcript::Index::new(self.settings.tool_calls),
            sessions: view.sessions,
            changes: Vec::new(),
            branches: Vec::new(),
            current_pr: None,
            pr_checks: Vec::new(),
            merged: None,
            spotlight: None,
            expanded: HashSet::new(),
            expanded_runs: HashSet::new(),
            bookmarks: view.bookmarked_items.into_iter().collect(),
            changes_expanded: false,
            repo_changes: None,
            change_folders: HashSet::new(),
            permission,
            running,
            scripts: None,
            workspace: self
                .engine
                .workspace_choice(thread_id)
                .unwrap_or(WorkspaceChoice::Current),
            workspace_locked: self.engine.workspace_locked(thread_id).unwrap_or(true),
            repository: None,
            linked_repositories: false,
        });
        if moved {
            self.widen_project_scope(cx);
        }
        self.reload_thread_repos();
        // A followed chat left mid-turn keeps what was sent to it.
        self.reload_popouts();
        self.show_chat_modes();
        self.restore_view_position(other_chat);
        if !skip_project_model_probe {
            self.ensure_model_list(cx);
        }
        self.panel = Panel::Chat;
        self.review = None;
        self.pr_view = None;
        // The palette lists the chat and the folder it was opened over, so it
        // goes with them.
        if other_chat && self.palette.take().is_some() {
            self.focus_content(window, cx);
        }
        self.memories.clear();
        self.editing_memory = None;
        self.renaming_thread = None;
        self.hovered_marker = None;
        self.marker_wheel = markers::MarkerWheel::default();
        self.branch_bar_open = false;
        self.delegate_bar_open = false;
        self.compare_bar_open = false;
        self.load_open_comparison();
        if self.terminal_open {
            self.ensure_terminal(window, cx);
        }
        if let Some((explorer, _)) = &self.file_explorer {
            let root = self.open.as_ref().map(|open| open.workdir.clone());
            if let Some(root) = root {
                explorer.update(cx, |explorer, cx| explorer.set_root(root, Vec::new(), cx));
            }
        }
        self.ensure_surface(window, cx);
        self.refresh_subagent_list();
        self.sample_servers(cx);
        self.right.note(thread_id);
        self.sync_browser(cx);
        self.apply_composer_draft(draft, true, window, cx);
        self.refresh_side_data(cx);
        self.start_auto_fetch(false, cx);
        self.scroll_anim = None;
        // A follow-up waits for an ordinary visit; an inspection is read-only.
        if dispatch_queue
            && self
                .open
                .as_ref()
                .is_some_and(|open| open.running.is_none() && self.queue.has(&open.thread.id))
        {
            self.dispatch_queued(window, cx);
        }
        cx.notify();
    }

    /// Reloads the working-tree changes and the project's memories off the UI thread.
    fn refresh_side_data(&mut self, cx: &mut Context<Self>) {
        self.load_scripts(cx);
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread = open.thread.clone();
        let project_id = open.project.id.clone();
        let workdir = open.workdir.clone();
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let (changes, memories, repository, linked) = cx
                .background_spawn(async move {
                    (
                        engine.changes(&thread.id).unwrap_or_default(),
                        engine.memories(&project_id, &workdir).unwrap_or_default(),
                        perihelion_git::Repo::discover(&workdir).is_ok(),
                        engine
                            .thread_repos(&thread)
                            .is_ok_and(|repos| !repos.is_empty()),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                if let Some(open) = &mut this.open {
                    // The virtual footer is remeasured when visible; tail-follow
                    // keeps the changes card in view only if the reader is at the end.
                    open.changes = changes.clone();
                    open.repository = Some(repository);
                    open.linked_repositories = linked;
                }
                if let Some(dialog) = &this.file_dialog {
                    dialog.view.update(cx, |view, cx| {
                        view.set_changes(changes.clone(), cx);
                        view.refresh(cx);
                    });
                }
                if let Some((explorer, _)) = &this.file_explorer {
                    explorer.update(cx, |explorer, cx| explorer.set_changes(changes, cx));
                }
                this.memories = memories;
                cx.notify();
            });
        })
        .detach();

        // One diff per repository; many of them must not hold up the rest.
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        cx.spawn(async move |this, cx| {
            let by_repo = cx
                .background_spawn(async move { engine.repo_turn_changes(&thread_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision
                    && let Some(open) = &mut this.open
                {
                    open.repo_changes = by_repo.unwrap_or_default();
                    cx.notify();
                }
            });
        })
        .detach();

        // Branches and the pull request come from git and the forge CLI; keep
        // them off the path of the changes so a slow `gh` never delays those.
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let project_id = open.project.id.clone();
        let workdir = open.workdir.clone();
        cx.spawn(async move |this, cx| {
            let (branches, pr, checks, merged, spotlight) = cx
                .background_spawn(async move {
                    let pr = engine.current_pr(&thread_id).unwrap_or_default();
                    let checks = if pr.is_some() {
                        perihelion_git::pr_checks(&workdir).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let merged = pr
                        .as_ref()
                        .and_then(|pr| engine.merged_cleanup(&thread_id, pr).ok());
                    let branches = engine.branches(&thread_id).unwrap_or_default();
                    let spotlight = engine.spotlight(&project_id).unwrap_or_default();
                    (branches, pr, checks, merged, spotlight)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                if let (Some(open), Some(pr)) = (&this.open, &pr) {
                    let id = open.thread.id.clone();
                    this.settle_for_pr(&id, &PullNow::from(pr));
                }
                let mut archive = None;
                if let Some(open) = &mut this.open {
                    open.branches = branches;
                    open.current_pr = pr;
                    open.pr_checks = checks;
                    open.merged = merged;
                    open.spotlight = spotlight;
                    if this.settings.archive_merged_chats
                        && open.merged.as_ref().is_some_and(|m| m.is_ready())
                        && let Some(pr) = open.current_pr.clone()
                    {
                        archive = Some((open.thread.id.clone(), pr));
                    }
                }
                if let Some((thread_id, pr)) = archive {
                    // Tried again with each refresh, so it waits in silence.
                    let notice = this.notice.clone();
                    this.archive_merged(thread_id.clone(), pr, cx);
                    if !this.archiving_merged.contains(&thread_id) {
                        this.notice = notice;
                    }
                }
                this.offer_pull_requests(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
fn cache_agents_for_test(engine: &Engine) {
    for agent in engine.workspace_agents() {
        engine
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                &serde_json::to_string(&SessionConfig::default()).unwrap(),
            )
            .unwrap();
    }
}

#[cfg(test)]
mod composer_scope_tests {
    use super::*;

    #[test]
    fn only_installed_usable_scopes_are_offered_without_blocking_legacy_antigravity() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let first = engine.add_provider_account("codex", "First").unwrap();
        let other = engine.add_provider_account("codex", "Other").unwrap();
        let legacy = engine
            .add_provider_account("antigravity", "Legacy")
            .unwrap();
        engine
            .record_supported_account_status("codex", &first.id, true)
            .unwrap();
        let mut agents = engine.workspace_agents();
        // Use fixture availability, not CLIs installed on the test runner.
        for agent in &mut agents {
            agent.available = true;
        }
        let first_scope = perihelion_core::provider_scope("codex", Some(&first.id));
        let other_scope = perihelion_core::provider_scope("codex", Some(&other.id));
        let legacy_scope = perihelion_core::provider_scope("antigravity", Some(&legacy.id));
        let initial = composer_scopes(&engine, &agents);
        assert!(initial.contains(&first_scope));
        assert!(!initial.contains(&other_scope));
        assert!(initial.contains(&legacy_scope));
        assert!(!initial.contains("claude-code"));
        agents.reverse();
        assert_eq!(initial, composer_scopes(&engine, &agents));

        engine
            .record_supported_account_status("codex", &first.id, false)
            .unwrap();
        assert!(!composer_scopes(&engine, &agents).contains(&first_scope));
        for agent in &mut agents {
            agent.available = false;
        }
        assert!(composer_scopes(&engine, &agents).is_empty());
    }
}
