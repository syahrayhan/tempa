//! Settings (`Cmd+,` / `Ctrl+,`): a list of pages beside the open page, laid
//! out like T3 Code's. The workspace draws it over whatever was open.

mod accent;
mod app_updates;
mod appearance;
mod archive;
mod browser;
mod browser_profiles;
mod command_line;
mod device_sources;
mod devices;
mod diagnostics;
mod key_conditions;
mod keyboard;
mod labs;
mod licenses;
mod maintenance;
mod managed;
mod mcp;
mod navigation;
mod navigation_entries;
mod new_projects;
mod otlp;
mod outside_agents;
mod pages;
mod palette;
pub use palette::SettingKey;
pub(crate) use palette::setting_entries;
mod contrast;
mod panel_animations;
mod portable;
mod portable_interface;
mod processes;
mod project_actions;
mod provider_instance;
mod provider_models;
mod provider_updates;
mod provider_usage;
mod resource_history;
mod thread_details;
pub(crate) use provider_usage::VerifiedCodex;
pub(crate) use providers::{WelcomeAgent, WelcomeState, extract_email};
mod github;
mod health_interval;
mod idle_compaction;
mod providers;
mod registry;
mod row_layout;
mod scheduled_tasks;
mod scope;
mod scope_agents;
mod scope_rows;
mod scope_tools;
mod secrets;
mod settle_days;
mod snapshot_recorder;
mod snapshots;
mod snooze_options;
mod source_hosts;
pub(crate) use source_hosts::host_state;
mod storage;
mod tabs;
mod theme_search;
mod theme_usage;
mod tool_approvals;
mod trackers;
mod unfinished;
mod usage_access;
mod usage_sources;
mod voice;
mod worktrees;
mod writing;

use crate::motion::Button;
use std::sync::Arc;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Icon, Sizable as _, StyledExt as _,
    button::{ButtonVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState, MoveDown, MoveUp, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle,
    Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_acp::AgentLaunch;
use perihelion_acp::AuthStatus;
use perihelion_core::{Project, ProjectId};
use perihelion_engine::{
    AgentChoice, AppSettings, CustomProviderConfig, Engine, ProviderAccount, StorageStats,
};

use managed::{managed_block, managed_note};
use navigation::{Found, Group};
use pages::SettingsTab;
type Sections = Vec<(Group, AnyElement)>;

use crate::terminal_view::TerminalView;
use crate::theme;

/// What happened to a sign-in.
#[derive(Clone, Debug)]
pub enum AccountStatus {
    /// A sign-in or sign-out started or ended. `None`: a shell, which can
    /// reach any agent.
    Acted(Option<String>),
    /// What a probe of one sign-in found.
    Probed {
        provider: String,
        key: String,
        status: AuthStatus,
        /// The user asked for this check: "Refresh" or "Check status".
        asked: bool,
    },
}

/// Events emitted by [`SettingsView`].
#[derive(Clone, Debug)]
pub enum SettingsEvent {
    Close,
    SettingsChanged(Box<AppSettings>),
    /// Refresh appearance without resetting a running chat's session controls.
    PortableAppearanceChanged(Box<AppSettings>),
    /// A shortcut edit should not reset the active chat’s permission or send mode.
    ProvidersChanged,
    /// A sign-in moved or was probed: the profiles the composer can offer and
    /// the limits shown may be out of date.
    AccountStatusChanged(AccountStatus),
    /// Which agents' usage may be read changed.
    UsageAccessChanged,
    /// Open the Welcome page again.
    OpenOnboarding,
    /// Start a thread for the workflow with this id.
    RunWorkflow(String),
    /// Run the scheduled task with this id now.
    RunTask(String),
    OpenThread(perihelion_core::ThreadId),
    /// Run the cleanup rules; the workspace knows which folders are in use.
    CleanUpNow,
    /// Remove the worktrees no live chat uses, keeping clear of those in use.
    RemoveUnused,
    /// The open process list asks for a fresh sample.
    ReadProcesses,
    RestoreArchived(perihelion_core::ThreadId),
    DeleteArchived(perihelion_core::ThreadId),
}

const CLI_TOOLS: [&str; 3] = ["git", "gh", "glab"];

/// Colours and metrics shared by every card.
struct Look {
    bg: Hsla,
    sidebar: Hsla,
    border: Hsla,
    surface: Hsla,
    fg: Hsla,
    muted: Hsla,
    sidebar_fg: Hsla,
    sidebar_muted: Hsla,
    accent: Hsla,
    active: Hsla,
    /// The open page in the navigation.
    row: Hsla,
    radius: Pixels,
    mono: SharedString,
    added: Hsla,
    faint: Hsla,
    /// The row or section a search result led to.
    target: Option<Target>,
    /// The layers icons of the page being drawn.
    marks: Option<Rc<scope_rows::Marks>>,
}

impl Look {
    fn new(cx: &App) -> Self {
        let palette = theme::palette(cx);
        let theme = cx.theme();
        Self {
            bg: theme.background,
            sidebar: theme.sidebar,
            border: theme.border,
            surface: palette.surface,
            fg: theme.foreground,
            muted: theme.muted_foreground,
            sidebar_fg: theme.sidebar_foreground,
            sidebar_muted: palette.sidebar_muted,
            accent: palette.accent,
            active: theme.list_active,
            row: palette.row_active,
            radius: crate::theme::layout::radius_lg(),
            mono: theme.mono_font_family.clone(),
            added: palette.added,
            faint: palette.text_faint,
            target: None,
            marks: None,
        }
    }

    /// Whether the search led to the row or section titled `title`.
    fn found(&self, title: &str) -> Option<Target> {
        self.target.clone().filter(|target| target.title == title)
    }
}

/// The row or section a search result leads to. It scrolls into view once and
/// stays marked until another page opens.
#[derive(Clone)]
struct Target {
    title: &'static str,
    scroll: ScrollHandle,
    reached: Rc<Cell<bool>>,
}

impl Target {
    /// Moves the page so that `row` is in the middle of it.
    fn reach(&self, row: Bounds<Pixels>, window: &mut Window) {
        if self.reached.replace(true) {
            return;
        }
        let mut offset = self.scroll.offset();
        let middle = self.scroll.bounds().center().y - row.center().y;
        offset.y = (offset.y + middle).clamp(-self.scroll.max_offset().y, px(0.));
        self.scroll.set_offset(offset);
        window.on_next_frame(|window, _| window.refresh());
    }
}

/// A bordered card whose rows are split by hairlines.
fn card(look: &Look, rows: Vec<AnyElement>) -> AnyElement {
    let border = look.border;
    v_flex()
        .rounded(look.radius)
        .border_1()
        .border_color(border)
        .bg(look.surface)
        .children(rows.into_iter().enumerate().map(|(ix, row)| {
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(border))
                .child(row)
        }))
        .into_any_element()
}

/// A titled group with an optional right-aligned action (e.g. "+ Add" or "Refresh").
fn section_with_action(
    look: &Look,
    title: &'static str,
    action: Option<AnyElement>,
    body: AnyElement,
) -> AnyElement {
    v_flex()
        .gap_2p5()
        .child(
            h_flex()
                .px_4()
                .min_h(px(28.))
                .items_center()
                .when_some(look.found(title), |row, target| {
                    row.rounded(look.radius)
                        .bg(look.active)
                        .on_prepaint(move |bounds, window, _| target.reach(bounds, window))
                })
                .child(div().flex_1().text_base().font_semibold().child(title))
                .when_some(action, |row, act| row.child(act)),
        )
        .child(body)
        .into_any_element()
}

/// A collapsible disclosure card: header row toggles `open`; body renders below a hairline.
#[allow(clippy::too_many_arguments)]
fn disclosure(
    id: &'static str,
    title: &'static str,
    badge: Option<SharedString>,
    open: bool,
    on_toggle: impl Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    body: impl FnOnce(&mut Context<SettingsView>) -> AnyElement,
    look: &Look,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let border = look.border;
    let muted = look.muted;
    let chevron = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let toggle_listener = cx.listener(move |this, _, _, cx| {
        on_toggle(this, cx);
        cx.notify();
    });
    let content = open.then(|| body(cx));
    let found = look.found(title);
    v_flex()
        .rounded(look.radius)
        .border_1()
        .border_color(border)
        .bg(look.surface)
        .overflow_hidden()
        .child(
            Button::new(id)
                .ghost()
                .w_full()
                .h_auto()
                .px_4()
                .py_3()
                .accessibility_label(title)
                .aria_expanded(open)
                .when_some(found, |header, target| {
                    header
                        .bg(look.active)
                        .on_prepaint(move |bounds, window, _| target.reach(bounds, window))
                })
                .on_click(toggle_listener)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(chevron).xsmall().text_color(muted))
                        .child(div().flex_1().text_sm().font_medium().child(title))
                        .when_some(badge, |row, badge| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(look.bg)
                                    .border_1()
                                    .border_color(border)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(badge),
                            )
                        }),
                ),
        )
        .when_some(content, |card, content| {
            card.child(div().border_t_1().border_color(border).p_4().child(content))
        })
        .into_any_element()
}

/// A label that stays visible after typing; wrapping parents can flow fields to another line.
fn labeled_field(look: &Look, label: &'static str, input: &Entity<InputState>) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w(px(140.))
        .gap_1()
        .child(div().text_xs().text_color(look.muted).child(label))
        .child(
            Input::new(input)
                .aria_label(label)
                .px_3()
                .h(theme::layout::input_h()),
        )
        .into_any_element()
}

#[cfg(test)]
thread_local! {
    /// The titles drawn so far, to check that the search knows them.
    static ROWS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A settings row: title and optional description on the left, control on the right.
fn setting_row(
    look: &Look,
    title: &'static str,
    desc: Option<SharedString>,
    control: impl IntoElement,
) -> AnyElement {
    #[cfg(test)]
    ROWS.with_borrow_mut(|rows| rows.push(title));
    let scoped = scope_rows::row(look, title, control.into_any_element());
    let muted = look.muted;
    let mark = look.active;
    h_flex()
        .px_4()
        .py_3()
        .flex_wrap()
        .gap_x_8()
        .gap_y_2()
        .items_center()
        .when_some(look.found(title), |row, target| {
            row.rounded(look.radius)
                .bg(mark)
                .on_prepaint(move |bounds, window, _| target.reach(bounds, window))
        })
        .child(
            v_flex()
                .flex_1()
                .min_w(px(200.))
                .gap_1()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().text_sm().font_medium().child(title))
                        .children(scoped.beside),
                )
                .when_some(desc, |this, desc| {
                    this.child(
                        div()
                            .max_w(px(672.))
                            .text_xs()
                            .text_color(muted)
                            .child(desc),
                    )
                })
                .children((scoped.note).map(|note| div().text_xs().text_color(muted).child(note))),
        )
        .child(scoped.control)
        .into_any_element()
}

fn read_text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_string()
}

fn clear_input(input: &Entity<InputState>, window: &mut Window, cx: &mut Context<SettingsView>) {
    input.update(cx, |state, cx| state.set_value("", window, cx));
}

/// Escape empties a search box that has text; an empty one lets it close Settings.
fn escape_clears(search: &Entity<InputState>, cx: &mut Context<SettingsView>) {
    search.update(cx, |state, _| {
        let typed = !state.value().is_empty();
        state.set_clean_on_escape(typed);
    });
}

fn new_input(
    window: &mut Window,
    cx: &mut Context<SettingsView>,
    placeholder: &'static str,
    initial: &str,
) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    if !initial.is_empty() {
        input.update(cx, |state, cx| {
            state.set_value(initial.to_owned(), window, cx)
        });
    }
    input
}

/// Binary-size text: bytes, KB or MB (GB past 1024 MB).
pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.2} GB", b / (KB * KB * KB))
    }
}

/// A `codex login --with-api-key` on its way, for one account.
struct KeySignIn {
    cancel: Arc<perihelion_acp::Cancel>,
    /// Closes once the CLI has ended.
    ended: async_channel::Receiver<()>,
}

/// What the last status probe of a built-in provider found.
struct AuthProbe {
    /// The vendor CLI, `None` when it is not installed.
    cli: Option<std::path::PathBuf>,
    status: AuthStatus,
}

/// The inline terminal that runs a vendor CLI sign-in or sign-out.
struct AuthTerminal {
    /// Human-readable label shown in the sign-in card header (e.g. "Claude Code · Account 1").
    label: SharedString,
    /// The command shown when the raw terminal is expanded.
    title: SharedString,
    view: Entity<TerminalView>,
    /// Re-probes the provider when the CLI exits. Dropping it unsubscribes.
    _exited: Option<Subscription>,
    /// Re-renders SettingsView when terminal output / detected URL updates.
    _observed: Subscription,
    /// Non-zero exit code if the CLI failed before finishing sign-in.
    exit_error: Option<i32>,
    cancelling: bool,
    _profile_use: Option<perihelion_engine::ProviderProfileUse>,
}

/// Settings view rendered inside the main workspace area.
pub struct SettingsView {
    engine: Engine,
    tab: SettingsTab,
    /// The project the pages edit.
    scope: scope::Scope,
    /// A field holds text that was not saved: the next frame puts it back.
    refused_write: bool,
    search: Entity<InputState>,
    /// The search result Enter opens.
    picked: usize,
    _search_changed: Subscription,
    focus: FocusHandle,
    trap: FocusHandle,
    scroll: ScrollHandle,
    nav_scroll: ScrollHandle,
    /// The row or section the last search result led to.
    target: Option<Target>,
    keyboard: keyboard::KeyboardEditor,
    portable: portable::PortablePanel,
    devices: devices::DevicePage,
    snooze: snooze_options::SnoozeEditor,
    accents: accent::AccentPickers,
    settings: AppSettings,
    /// The settings as last loaded or saved here, to tell which fields this
    /// view changed from those another part of the app saved meanwhile.
    saved_settings: AppSettings,
    custom_providers: Vec<CustomProviderConfig>,
    /// Providers being removed, so their buttons can't start it twice.
    removing: HashSet<String>,
    agents: Vec<AgentChoice>,
    /// The scheduled tasks as last read; `None` until the first read ends.
    tasks: Option<Vec<perihelion_engine::ScheduledTask>>,
    tasks_load: Task<()>,
    clis: Vec<(&'static str, bool)>,
    // Providers
    usage: provider_usage::UsageAuthRevision,
    /// Counts presses on the usage history choices.
    retention_press: u64,
    updates: gpui_kit::Entity<crate::updates::Updates>,
    /// What `updates` last found, for rows drawn without the app at hand.
    releases: HashMap<
        perihelion_acp::provider_release::Vendor,
        perihelion_acp::provider_release::ReleaseCheck,
    >,
    new_label: Entity<InputState>,
    new_program: Entity<InputState>,
    new_args: Entity<TextareaState>,
    new_model: Entity<InputState>,
    /// The forms of the shown provider.
    instance: provider_instance::ProviderInstancePanel,
    /// Which provider the Providers page shows.
    page: providers::ProviderPage,
    auth_terminal: Option<AuthTerminal>,
    /// Native input for pasting OAuth verification codes or callback URLs into the sign-in CLI.
    auth_code_input: Entity<InputState>,
    _auth_code_enter: Subscription,
    /// Whether the raw terminal output is expanded inside the sign-in card (hidden by default).
    show_auth_terminal: bool,
    /// The open "Add provider" dialog.
    wizard: Option<providers::Wizard>,
    /// Latest status probe per built-in provider id. A new probe keeps the
    /// previous result (and its CLI path) until it finishes.
    auth: HashMap<String, AuthProbe>,
    /// Probe in flight per auth key; removed when the probe finishes.
    auth_tasks: HashMap<String, Task<()>>,
    /// Auth keys currently being probed.
    probing: HashSet<String>,
    /// Of those, the ones the user asked for.
    asked: HashSet<String>,
    /// Auth key (see `providers::auth_key`) whose sign-out awaits confirmation.
    confirm_signout: Option<String>,
    /// The variables each status in `auth` was asked with, without their secrets.
    probed_vars: HashMap<String, Vec<perihelion_engine::EnvVar>>,
    /// Perihelion's own accounts per managed provider id.
    accounts: HashMap<String, Vec<ProviderAccount>>,
    /// Auth key of the account whose removal awaits confirmation.
    confirm_remove: Option<String>,
    /// Target of the active CLI auth terminal, if any.
    auth_terminal_target: Option<providers::AuthTarget>,
    /// The ACP Registry: what was read, what is being added, sign-ins.
    registry: registry::RegistryState,
    project_actions: project_actions::ProjectActionsPage,
    registry_search: Entity<InputState>,
    _registry_search_changed: Subscription,
    // Appearance
    appearance: appearance::AppearancePanel,
    // Text generation
    writing: writing::WritingPanel,
    voice: voice::VoicePanel,
    snapshots: snapshots::SnapShotsPanel,
    panel_animations: panel_animations::PanelAnimations,
    contrast: contrast::Contrast,
    // Threads
    /// "Terminal shell", saved as it is typed.
    terminal_shell: Entity<InputState>,
    settle_days: settle_days::SettleDays,
    health_interval: health_interval::HealthInterval,
    new_projects: new_projects::NewProjects,
    _terminal_shell_changed: Subscription,
    /// "Custom search URL", saved as it is typed.
    browser_search_url: Entity<InputState>,
    _browser_search_url_changed: Subscription,
    /// Width and height of a sized default browser viewport.
    browser_size: crate::browser_view::size_fields::SizeFields,
    browser_profiles: browser_profiles::ProfilesUi,
    permission_rules: Entity<TextareaState>,
    // Integrations
    mcp: mcp::McpPanel,
    wf_name: Entity<InputState>,
    wf_trigger: Entity<InputState>,
    wf_prompt: Entity<InputState>,
    /// Project open when settings were opened; a new scheduled workflow
    /// starts its threads there.
    current_project: Option<ProjectId>,
    /// Known projects, to name the project of each scheduled workflow.
    projects: Vec<Project>,
    linear: Entity<InputState>,
    jira: Entity<InputState>,
    trackers: trackers::TrackerPanel,
    github: github::GithubPanel,
    hosts: source_hosts::HostsPanel,
    // Storage
    stats: Option<StorageStats>,
    stats_error: Option<SharedString>,
    pruning: bool,
    _stats_task: Task<()>,
    _prune_task: Task<()>,
    command_line: command_line::CommandLine,
    outside: outside_agents::OutsideAgents,
    secrets: secrets::SecretsPage,
    otlp: otlp::OtlpRows,
    diagnostics: diagnostics::DiagnosticsPanel,
    /// Sign-out or account removal in flight per auth key.
    signout_tasks: HashMap<String, Task<()>>,
    /// Auth keys currently signing out or being removed.
    signing_out: HashSet<String>,
    /// Codex accounts that an API key is being stored for.
    key_sign_ins: HashMap<String, KeySignIn>,
    /// The instance whose sign-in is loading its variables before it starts.
    auth_starting: Option<(String, Task<()>)>,
    /// Error text, shown in the error colour.
    notice: Option<SharedString>,
    /// Neutral confirmation text.
    status: Option<SharedString>,
    /// The status that says something was started, whose toast spins.
    pub(crate) busy: Option<SharedString>,
    /// Shows only the provider sign-in (agents, accounts and the auth
    /// terminal), for the onboarding's sign-in step.
    sign_in_only: bool,
    // Progressive disclosure toggles (collapsed by default to keep settings calm).
    show_permission_rules: bool,
    show_quick_auth: bool,
    /// A new provider being saved.
    adding_provider: Option<Task<()>>,
    show_add_mcp: bool,
    /// A cleanup is running.
    cleaning: bool,
    last_cleanup: Option<perihelion_engine::CleanupReport>,
    processes: processes::ProcessPanel,
    resources: resource_history::ResourcePanel,
    archive: archive::ArchivePanel,
    licenses: licenses::LicensePanel,
    show_background_advanced: bool,
    show_chat_advanced: bool,
    show_add_workflow: bool,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(
        engine: Engine,
        current_project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new_unprobed(engine, current_project, window, cx);
        view.refresh_agents();
        view.probe_all_auth(cx);
        view.open_registry(cx);
        view.load_mcp_sign_ins(cx);
        view.look_for_mcp_servers(cx);
        command_line::look(window, cx);
        view
    }

    /// Composer handoff: open the connection form without fetching the ACP registry.
    pub(crate) fn provider_setup(
        engine: Engine,
        current_project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new_unprobed(engine, current_project, window, cx);
        view.tab = SettingsTab::Providers;
        view.refresh_agents();
        if !cfg!(test) {
            view.probe_all_auth(cx);
        }
        view
    }

    /// Build the settings form before starting vendor CLI probes and registry I/O.
    fn new_unprobed(
        engine: Engine,
        current_project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = engine.settings().unwrap_or_default();
        let otlp_endpoint = settings.otlp.endpoint.clone();
        let saved_settings = settings.clone();
        // Not in `saved_settings`: what the launch could not save goes out with the next save.
        theme::update_older_settings(&engine, &mut settings);
        let search = new_input(window, cx, "Search", "");
        let search_changed = cx.subscribe_in(
            &search,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.picked = 0;
                    this.secrets.forget_saved();
                    escape_clears(&this.search, cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(&found) = this.search_results(cx).get(this.picked) {
                        this.open_found(found, window, cx);
                    }
                }
                _ => {}
            },
        );
        let projects = engine.projects().unwrap_or_default();
        let custom_providers = engine.custom_providers().unwrap_or_default();
        let new_label = new_input(window, cx, "Display name (e.g. My Agent)", "");
        let new_program = new_input(window, cx, "Binary or path (e.g. my-acp)", "");
        let new_args = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("One argument per line, e.g.\n--profile\nacp")
        });
        let new_model = new_input(window, cx, "Default model (default)", "");
        let auth_code_input = new_input(window, cx, "Paste verification code or callback URL…", "");
        let auth_code_enter = cx.subscribe_in(
            &auth_code_input,
            window,
            |this, _, event: &gpui_kit::component::input::InputEvent, window, cx| {
                if matches!(
                    event,
                    gpui_kit::component::input::InputEvent::PressEnter { .. }
                ) {
                    this.submit_auth_code(window, cx);
                }
            },
        );
        let registry_search = new_input(window, cx, "Search the registry (name, author, …)", "");
        let registry_search_changed = cx.subscribe_in(
            &registry_search,
            window,
            |this: &mut Self, _, event: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    escape_clears(&this.registry_search, cx);
                    cx.notify();
                }
            },
        );
        let settle_days = settle_days::SettleDays::new(window, cx, settings.auto_settle_days);
        let health_interval = health_interval::HealthInterval::new(window, cx, &settings);
        let new_projects = new_projects::NewProjects::new(window, cx, &settings.add_project_base);
        let terminal_shell = new_input(window, cx, "Login shell", &settings.terminal_shell);
        let terminal_shell_changed = cx.subscribe_in(
            &terminal_shell,
            window,
            |this, input, event: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    let shell = read_text(input, cx);
                    this.set(cx, |s| s.terminal_shell = shell);
                }
            },
        );
        let browser_search_url = new_input(
            window,
            cx,
            "https://example.com/search?q=%s",
            &settings.browser_search_url,
        );
        let browser_search_url_changed = cx.subscribe_in(
            &browser_search_url,
            window,
            |this, input, event: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    let url = read_text(input, cx);
                    this.set(cx, |s| s.browser_search_url = url);
                }
            },
        );
        let permission_rules = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 12)
                .placeholder("allow execute cargo test*\ndeny execute rm -rf*\ndeny edit *.env")
        });
        if !settings.permission_rules.is_empty() {
            permission_rules.update(cx, |state, cx| {
                state.set_value(settings.permission_rules.clone(), window, cx)
            });
        }
        let appearance = appearance::AppearancePanel::new(&engine, &settings, window, cx);
        let writing = writing::WritingPanel::new(&settings, window, cx);
        let voice_panel = voice::VoicePanel::new(&settings, window, cx);
        let snapshots_panel = snapshots::SnapShotsPanel::new(engine.clone(), window, cx);
        let panel_animations = panel_animations::PanelAnimations::new(&settings, window, cx);
        let contrast = contrast::Contrast::new(&settings, window, cx);
        let wf_name = new_input(window, cx, "Name", "");
        let wf_trigger = new_input(
            window,
            cx,
            "Trigger (e.g. /review; words after it fill $ARGUMENTS)",
            "",
        );
        let wf_prompt = new_input(window, cx, "Prompt", "");
        let linear = new_input(
            window,
            cx,
            "Linear workspace (e.g. acme)",
            &settings.linear_workspace,
        );
        let jira = new_input(
            window,
            cx,
            "Jira site (e.g. acme.atlassian.net)",
            &settings.jira_site,
        );

        let updates = crate::updates::shared(&engine, cx);
        // The child of a sign-in does not outlive this view or the app.
        cx.on_release(|this, _| {
            this.key_sign_ins.values().for_each(|s| s.cancel.cancel());
        })
        .detach();
        cx.on_app_quit(|this, _| {
            this.key_sign_ins
                .values()
                .for_each(|s| s.cancel.cancel_now());
            async {}
        })
        .detach();
        cx.observe(&updates, |this: &mut Self, updates, cx| {
            this.releases = updates.read(cx).checks();
            cx.notify();
        })
        .detach();
        let releases = updates.read(cx).checks();

        let last_cleanup = engine.last_cleanup().unwrap_or_default();
        let mut view = Self {
            engine,
            tab: SettingsTab::General,
            scope: scope::Scope::new(window, cx),
            refused_write: false,
            search,
            picked: 0,
            _search_changed: search_changed,
            focus: cx.focus_handle(),
            trap: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            nav_scroll: ScrollHandle::new(),
            target: None,
            keyboard: keyboard::KeyboardEditor::new(window, cx),
            portable: portable::PortablePanel::new(window, cx),
            devices: devices::DevicePage::new(window, cx),
            snooze: Default::default(),
            accents: Default::default(),
            saved_settings,
            settings,
            custom_providers,
            removing: HashSet::new(),
            agents: Vec::new(),
            tasks: None,
            tasks_load: Task::ready(()),
            clis: Vec::new(),
            new_label,
            new_program,
            new_args,
            new_model,
            instance: provider_instance::ProviderInstancePanel::new(window, cx),
            page: Default::default(),
            auth_terminal: None,
            auth_code_input,
            _auth_code_enter: auth_code_enter,
            show_auth_terminal: false,
            wizard: None,
            usage: provider_usage::UsageAuthRevision::default(),
            retention_press: 0,
            updates,
            releases,
            auth: HashMap::new(),
            auth_tasks: HashMap::new(),
            probing: HashSet::new(),
            asked: HashSet::new(),
            confirm_signout: None,
            probed_vars: HashMap::new(),
            accounts: HashMap::new(),
            confirm_remove: None,
            auth_terminal_target: None,
            registry: registry::RegistryState::default(),
            project_actions: project_actions::ProjectActionsPage::default(),
            registry_search,
            _registry_search_changed: registry_search_changed,
            appearance,
            writing,
            voice: voice_panel,
            snapshots: snapshots_panel,
            panel_animations,
            contrast,
            settle_days,
            health_interval,
            new_projects,
            terminal_shell,
            _terminal_shell_changed: terminal_shell_changed,
            browser_search_url,
            _browser_search_url_changed: browser_search_url_changed,
            browser_profiles: Default::default(),
            browser_size: crate::browser_view::size_fields::SizeFields::new(
                window,
                cx,
                |this: &mut Self, viewport, cx| {
                    this.set(cx, |s| s.browser_viewport = viewport);
                },
            ),
            permission_rules,
            mcp: mcp::McpPanel::new(window, cx),
            wf_name,
            wf_trigger,
            wf_prompt,
            current_project,
            projects,
            linear,
            jira,
            trackers: trackers::TrackerPanel::new(window, cx),
            github: github::GithubPanel::default(),
            hosts: source_hosts::HostsPanel::default(),
            stats: None,
            stats_error: None,
            pruning: false,
            _stats_task: Task::ready(()),
            _prune_task: Task::ready(()),
            command_line: Default::default(),
            outside: outside_agents::OutsideAgents::new(window, cx),
            secrets: secrets::SecretsPage::new(window, cx),
            otlp: otlp::OtlpRows::new(&otlp_endpoint, window, cx),
            diagnostics: diagnostics::DiagnosticsPanel::default(),
            signout_tasks: HashMap::new(),
            signing_out: HashSet::new(),
            key_sign_ins: HashMap::new(),
            auth_starting: None,
            notice: None,
            status: None,
            busy: None,
            sign_in_only: false,
            show_permission_rules: false,
            show_quick_auth: false,
            adding_provider: None,
            show_add_mcp: false,
            cleaning: false,
            last_cleanup,
            processes: Default::default(),
            resources: Default::default(),
            archive: archive::ArchivePanel::new(window, cx),
            licenses: licenses::LicensePanel::new(window, cx),
            show_background_advanced: false,
            show_chat_advanced: false,
            show_add_workflow: false,
        };
        view.reload_tasks(cx);
        view
    }

    /// The provider sign-in alone: the same agents, Perihelion accounts and
    /// sign-in terminal as Settings → Providers, without the rest of Settings.
    pub fn sign_in_panel(engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            sign_in_only: true,
            ..Self::new_unprobed(engine, None, window, cx)
        };
        view.refresh_agents();
        view.probe_all_auth(cx);
        view
    }

    fn refresh_agents(&mut self) {
        self.usage.close();
        let agents = std::mem::replace(&mut self.agents, self.engine.agents());
        let accounts = std::mem::take(&mut self.accounts);
        self.writing.refresh_agents(&self.engine);
        self.accounts = perihelion_engine::MULTI_ACCOUNT_PROVIDERS
            .iter()
            .map(|&id| {
                let list = self.engine.provider_accounts(id).unwrap_or_else(|e| {
                    log::warn!("reading {id} accounts failed: {e}");
                    Vec::new()
                });
                (id.to_owned(), list)
            })
            .collect();
        self.keep_removed(agents, accounts);
        self.clis = CLI_TOOLS
            .iter()
            .map(|&tool| {
                let launch = AgentLaunch {
                    name: tool.to_owned(),
                    program: tool.to_owned(),
                    args: Vec::new(),
                    env: Vec::new(),
                    env_remove: Vec::new(),
                };
                (tool, perihelion_acp::is_available(&launch))
            })
            .collect();
    }

    /// Opens the page of a section and scrolls to it.
    fn open_group(&mut self, group: Group, window: &mut Window, cx: &mut Context<Self>) {
        let title = group.title();
        self.open_found(Found { group, title }, window, cx);
    }

    /// Opens the page of a search result, scrolls to it and marks it.
    fn open_found(&mut self, found: Found, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(found.group.tab(), window, cx);
        self.target = Some(Target {
            title: found.title,
            scroll: self.scroll.clone(),
            reached: Rc::default(),
        });
        match found.group {
            Group::Rules => self.show_permission_rules = true,
            Group::Login => self.show_quick_auth = true,
            // Rows that only show under "Advanced".
            Group::Activity
                if !matches!(
                    found.title,
                    "Background activity" | "Keep awake while agents work"
                ) =>
            {
                self.show_background_advanced = true;
            }
            Group::Composer if found.title == "Show skills in slash menu" => {
                self.show_chat_advanced = true;
            }
            // These are steps of the "Add provider" dialog.
            Group::Registry => self.open_wizard(true, false, window, cx),
            Group::Custom => self.open_wizard(false, true, window, cx),
            _ => self.reveal_provider(found),
        }
        cx.notify();
    }

    fn select_tab(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.health_interval.show(&self.settings, window, cx);
        self.secrets.forget_saved();
        if !self.search.read(cx).value().is_empty() {
            clear_input(&self.search.clone(), window, cx);
            escape_clears(&self.search, cx);
        }
        self.target = None;
        self.scroll = ScrollHandle::new();
        self.usage.close();
        self.keyboard.pending = None;
        self.tab = tab;
        self.scope.stale = true;
        self.status = None;
        self.confirm_signout = None;
        self.confirm_remove = None;
        match tab {
            SettingsTab::Providers => {
                self.refresh_agents();
                self.probe_all_auth(cx);
                self.open_registry(cx);
            }
            SettingsTab::SourceControl => {
                self.refresh_agents();
                self.refresh_trackers(cx);
                self.refresh_github(cx);
                self.refresh_source_hosts(cx);
            }
            SettingsTab::Appearance => self.restore_theme_editor(window, cx),
            SettingsTab::Devices => self.check_devices(cx),
            SettingsTab::Voice => {
                self.refresh_microphones(cx);
                self.load_speech_catalog(cx);
            }
            SettingsTab::Maintenance => {
                self.refresh_stats(cx);
                self.diagnostic_request(
                    perihelion_engine::diagnostics::DiagnosticControl::Preview,
                    cx,
                );
            }
            _ => {}
        }
        cx.notify();
    }

    /// Puts the cursor in the search box; the keys `/` and find on this page do.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Takes the keyboard without putting a ring on any control.
    pub(crate) fn focus_surface(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn look(&self, cx: &App) -> Look {
        Look {
            target: self.target.clone(),
            marks: self.scope.marks.clone(),
            ..Look::new(cx)
        }
    }

    /// Asks before putting the interface preferences back, naming each of them.
    fn confirm_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut labels = Group::restore_all(&mut self.settings.clone());
        labels.extend(crate::keybindings_file::customized(cx));
        if labels.is_empty() {
            self.status = Some("Every preference already has its default.".into());
            cx.notify();
            return;
        }
        let view = cx.weak_entity();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title("Restore defaults?")
                .description(format!("This resets: {}.", labels.join(", ")))
                .ok_text("Restore defaults")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.restore_defaults(window, cx));
                    true
                })
        });
    }

    fn restore_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        Group::restore_all(&mut self.settings);
        // The defaults follow the system: show the mode it has now.
        if self.settings.follow_system_appearance {
            self.settings.dark_mode = theme::system_is_dark(window);
        }
        if !self.try_save_settings(cx) {
            self.settings = before;
            return;
        }
        clear_input(&self.terminal_shell.clone(), window, cx);
        self.settle_days
            .show(self.settings.auto_settle_days, window, cx);
        self.new_projects
            .show(&self.settings.add_project_base, window, cx);
        self.appearance.show_fonts(&self.settings, window, cx);
        self.writing.show(&self.settings, window, cx);
        self.panel_animations
            .show(self.settings.panel_animation_ms, window, cx);
        self.contrast
            .show(self.settings.appearance_contrast, window, cx);
        theme::apply_fonts(&self.settings, cx);
        crate::motion_preference::choose(self.settings.always_reduce_motion, cx);
        self.apply_themes(window, cx);
        theme::apply_typography(self.settings.font_size, self.settings.mono_font_size, cx);
        match crate::keybindings_file::reset_all(&self.engine, cx) {
            Ok(()) => self.status = Some("Defaults restored.".into()),
            Err(error) => self.notice = Some(error.into()),
        }
        cx.notify();
    }

    /// Persists `self.settings` and tells the workspace.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        self.try_save_settings(cx);
    }

    fn try_save_settings(&mut self, cx: &mut Context<Self>) -> bool {
        // A page of one project never writes what all of them share.
        if self.scoped().is_some() {
            self.settings = self.saved_settings.clone();
            self.refused_write = true;
            self.notice = Some("Pick All projects to change this for every project.".into());
            cx.notify();
            return false;
        }
        // The chat saves some settings too (modes, theme, model): keep what it
        // saved since this view loaded, and change only what was edited here.
        let (base, ours) = (&self.saved_settings, &self.settings);
        let saved = self.engine.update_settings(|current| {
            *current = perihelion_engine::merge_settings(base, ours, current);
        });
        let asked = self.settings.clone();
        let saved = match saved {
            Ok(settings) => {
                self.settings = settings.clone();
                self.saved_settings = settings;
                // A locked value stayed as it was.
                self.notice = self
                    .engine
                    .managed_policy()
                    .filter(|_| self.engine.policy_locks_change(&self.settings, &asked))
                    .map(|p| format!("{} manages that setting.", p.organization()).into());
                cx.emit(SettingsEvent::SettingsChanged(Box::new(
                    self.settings.clone(),
                )));
                true
            }
            Err(error) => {
                self.status = None;
                self.notice = Some(format!("Couldn't save settings: {error}").into());
                false
            }
        };
        cx.notify();
        saved
    }

    /// Edits the settings, then persists them.
    fn set(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut AppSettings)) {
        if let Some(project) = self.scoped().cloned() {
            return self.set_for_project(&project, cx, change);
        }
        change(&mut self.settings);
        self.save_settings(cx);
    }

    // ----- Controls ----------------------------------------------------------

    /// A drop-down with the value in use. `apply` runs on a pick.
    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        options: &[(&'static str, T)],
        current: T,
        apply: fn(&mut Self, T, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = options
            .iter()
            .map(|&(name, value)| (name.into(), value))
            .collect();
        self.pick(id, label, options, current, apply, cx)
    }

    /// The drop-down behind [`Self::segmented`] and [`Self::choice`].
    fn pick<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        options: Vec<(SharedString, T)>,
        current: T,
        apply: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = options
            .iter()
            .find(|(_, value)| *value == current)
            .map(|(name, _)| name.clone())
            .unwrap_or_default();
        let muted = cx.theme().muted_foreground;
        let view = cx.weak_entity();
        let writes = managed::drop_down_writes(id);
        debug_assert!(writes.is_some(), "say what {id} writes in managed.rs");
        let locked = self.locked_by(writes.unwrap_or_default());
        let button = Button::new(id)
            .outline()
            .small()
            .h(px(32.))
            .min_w(px(160.))
            .accessibility_label(format!("{label}: {shown}"))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(div().text_sm().child(shown))
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(px(14.))
                            .text_color(muted),
                    ),
            );
        // A disabled button still opens a menu, so it gets none.
        if self.read_only(label) && locked.is_none() {
            return button.disabled(true).into_any_element();
        }
        if locked.is_some() {
            return managed_note(locked, button.disabled(true));
        }
        button
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                options.iter().fold(
                    menu.scrollable(true).min_w(px(160.)).max_h(px(320.)),
                    |menu, (name, value)| {
                        let (view, value) = (view.clone(), value.clone());
                        menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(value == current)
                                .on_click(move |_, window, cx| {
                                    let value = value.clone();
                                    let _ =
                                        view.update(cx, |this, cx| apply(this, value, window, cx));
                                }),
                        )
                    },
                )
            })
            .into_any_element()
    }

    fn toggle(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        apply: fn(&mut AppSettings, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let managed = self.managed_by(on, apply);
        let switch = Switch::new(id)
            .accessibility_label(label)
            .checked(on)
            .disabled(managed.is_some() || self.read_only(label))
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.set(cx, |s| apply(s, checked));
            }));
        managed_note(managed, switch)
    }

    /// A status saying something was started. Whoever starts it also ends it:
    /// with the next status, or with [`Self::end_status`].
    fn start_status(&mut self, said: &'static str) {
        self.busy = Some(said.into());
        self.status = self.busy.clone();
    }

    /// Ends the status `own` started, and no other.
    fn end_status(&mut self, own: &str) {
        if self.status.as_deref() == Some(own) {
            self.status = None;
        }
    }

    /// What went wrong and what happened, which the window shows as toasts.
    pub(crate) fn toast_lines(&mut self) -> [&mut Option<SharedString>; 2] {
        [&mut self.notice, &mut self.status]
    }

    fn search_results(&self, cx: &App) -> Vec<Found> {
        Group::search(&read_text(&self.search, cx))
    }

    /// Up and Down move through the results while the search box has the keyboard.
    fn move_pick(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.search_results(cx).len();
        if count == 0 {
            cx.propagate();
            return;
        }
        self.picked = if down {
            (self.picked + 1) % count
        } else {
            (self.picked + count - 1) % count
        };
        self.nav_scroll.scroll_to_item(self.picked);
        cx.notify();
    }

    fn render_results(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let results = self.search_results(cx);
        if results.is_empty() {
            return div()
                .px_2()
                .py_6()
                .text_center()
                .text_xs()
                .text_color(look.sidebar_muted)
                .child("No settings found")
                .into_any_element();
        }
        v_flex()
            .id("settings-results")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.nav_scroll)
            .children(results.into_iter().enumerate().map(|(ix, found)| {
                let tab = found.group.tab();
                Button::new(("settings-result", ix))
                    .ghost()
                    .flex_none()
                    .w_full()
                    .h(px(44.))
                    .px_2()
                    .accessibility_label(format!("{}, {}", found.title, tab.label()))
                    .when(ix == self.picked, |b| b.bg(look.row))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_found(found, window, cx)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(tab.icon()).small().text_color(look.sidebar_muted))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_medium()
                                            .text_color(look.sidebar_fg)
                                            .truncate()
                                            .child(found.title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(look.sidebar_muted)
                                            .truncate()
                                            .child(tab.label()),
                                    ),
                            ),
                    )
            }))
            .into_any_element()
    }

    /// The list of pages, or what the search found.
    fn render_nav(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let searching = !read_text(&self.search, cx).is_empty();
        let search = h_flex()
            .flex_none()
            .h(px(32.))
            .pr_1()
            .items_center()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .cleanable(true)
                        .text_color(look.sidebar_fg)
                        .aria_label("Search settings")
                        .prefix(
                            Icon::new(IconName::Search)
                                .small()
                                .text_color(look.sidebar_muted),
                        ),
                ),
            )
            .when(!searching, |row| {
                row.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(look.border)
                        .text_xs()
                        .text_color(look.sidebar_muted)
                        .child("/"),
                )
            });
        let list = if searching {
            self.render_results(look, cx)
        } else {
            v_flex()
                .id("settings-pages")
                .size_full()
                .overflow_y_scroll()
                .gap_4()
                .children(SettingsTab::GROUPS.iter().map(|&(heading, tabs)| {
                    let tabs: Vec<_> = tabs
                        .iter()
                        .map(|&tab| self.render_nav_item(tab, look, cx))
                        .collect();
                    v_flex()
                        .flex_none()
                        .gap_1()
                        .when_some(heading, |group, heading| {
                            group.child(
                                div()
                                    .px_2()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(look.sidebar_muted)
                                    .child(heading),
                            )
                        })
                        .child(v_flex().children(tabs))
                }))
                .into_any_element()
        };
        v_flex()
            .flex_none()
            .w(theme::layout::settings_rail_w())
            .h_full()
            .p_2()
            .gap_2()
            // Inside the card's border; a fill is not clipped to its corners.
            .rounded_l(px(15.))
            .bg(look.sidebar)
            .border_r_1()
            .border_color(look.border)
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_pick(true, cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_pick(false, cx)))
            .child(search)
            .child(div().flex_1().min_h_0().child(list))
            .into_any_element()
    }

    fn render_nav_item(&self, tab: SettingsTab, look: &Look, cx: &mut Context<Self>) -> Button {
        let selected = self.tab == tab;
        let color = if selected {
            look.sidebar_fg
        } else {
            look.sidebar_muted
        };
        Button::new(SharedString::from(format!("tab-{}", tab.label())))
            .ghost()
            .accessibility_label(tab.label())
            .toggled(selected)
            .when(selected, |b| b.bg(look.row))
            .w_full()
            .h(px(32.))
            .px_2()
            .on_click(cx.listener(move |this, _, window, cx| this.select_tab(tab, window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .text_color(color)
                    .child(Icon::new(tab.icon()).small())
                    .child(div().text_sm().font_medium().truncate().child(tab.label())),
            )
    }

    /// Where you are, and the way out.
    fn render_header(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .h(px(48.))
            .pl_5()
            .pr_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(look.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .text_sm()
                    .child(div().text_color(look.muted).child("Settings"))
                    .child(div().text_color(look.faint).child("/"))
                    .child(div().font_medium().truncate().child(self.tab.label())),
            )
            .when(
                matches!(self.tab, SettingsTab::General | SettingsTab::SnapShots),
                |header| {
                    header.child(
                        Button::new("settings-restore")
                            .ghost()
                            .small()
                            .icon(IconName::Undo2)
                            .label("Restore defaults")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.confirm_restore(window, cx)),
                            ),
                    )
                },
            )
            .child(
                Button::new("settings-close")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .accessibility_label("Close settings")
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
            )
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.move_panel_preview(window, cx);
        if std::mem::take(&mut self.refused_write) {
            self.writing.show(&self.saved_settings, window, cx);
        }
        self.clear_saved_tracker_form(window, cx);
        if let Some(size) = self.settings.browser_viewport.size() {
            self.browser_size.sync(size, window, cx);
        }
        if self.sign_in_only {
            return v_flex()
                .w_full()
                .gap_3()
                .child(self.render_agents_section(cx))
                .child(self.render_auth_terminal_section(cx))
                .into_any_element();
        }
        if self.tab == SettingsTab::Providers {
            self.sync_provider_page(window, cx);
            self.sync_accent_pickers(window, cx);
        }
        self.sync_snooze_editor(window, cx);
        self.sync_scope(window, cx);
        self.sync_actions(cx);
        self.scope.marks = self.row_marks(cx);
        let look = self.look(cx);
        // A picked project's page shows the values its chats get.
        let shared = self
            .scoped_settings()
            .map(|own| std::mem::replace(&mut self.settings, own));
        let page = self.render_page(self.tab, cx);
        if let Some(shared) = shared {
            self.settings = shared;
        }
        let body = self
            .scoped_page(page, &look, cx)
            .into_iter()
            .map(|(_, body)| body);
        h_flex()
            .id("settings")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .items_start()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.modifiers.modified() || event.is_held {
                    return;
                }
                match key.key.as_str() {
                    "escape" => cx.emit(SettingsEvent::Close),
                    // A text field keeps its slashes.
                    "/" if !window
                        .context_stack()
                        .iter()
                        .any(|context| context.contains("Input")) =>
                    {
                        this.focus_search(window, cx);
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(self.render_nav(&look, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.render_header(&look, cx))
                    .child(
                        div()
                            .id(SharedString::from(format!("settings-{}", self.tab.label())))
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                v_flex()
                                    .w_full()
                                    .max_w(theme::layout::page_max_w())
                                    .mx_auto()
                                    .px_6()
                                    .pt_6()
                                    .pb_12()
                                    .gap_6()
                                    .children(self.scope_sentence(&look, cx))
                                    .children(self.policy_banner(&look))
                                    .children(body),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod changed_settings_ui_tests {
    use super::*;
    use gpui_kit::{base::Root, component::WindowExt as _, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn settings_that_cannot_be_read_are_not_saved_over(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        cx.open_window(gpui_kit::size(px(900.), px(740.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        engine
            .store()
            .set_setting("app_settings", "{broken")
            .unwrap();
        view.unwrap().update(cx, |view, cx| {
            assert!(!view.try_save_settings(cx));
            let notice = view.notice.clone().unwrap();
            assert!(notice.contains("Couldn't save settings"), "{notice}");
        });
        let stored = engine.store().get_setting("app_settings").unwrap();
        assert_eq!(stored.as_deref(), Some("{broken"));
    }

    /// A Settings window over `settings`, drawn once.
    fn open(
        settings: &AppSettings,
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Engine,
        Entity<SettingsView>,
        gpui_kit::AnyWindowHandle,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine.save_settings(settings).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1200.), px(740.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        cx.run_until_parked();
        (data, engine, view.unwrap(), handle.into())
    }

    fn frame(
        window: gpui_kit::AnyWindowHandle,
        cx: &mut gpui_kit::TestAppContext,
        act: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            act(window, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn search_opens_a_setting_by_keyboard_and_edits_nothing(cx: &mut gpui_kit::TestAppContext) {
        let settings = AppSettings {
            always_reduce_motion: true,
            ..AppSettings::default()
        };
        let (_data, engine, view, window) = open(&settings, cx);
        frame(window, cx, |w, app| {
            view.update(app, |view, cx| view.focus_surface(w, cx));
            w.press("/", app);
            assert_eq!(view.read(app).search.read(app).value().as_ref(), "");
            w.input("reduced mot", app);
        });
        frame(window, cx, |w, app| {
            assert!(!view.read(app).search_results(app).is_empty());
            // A slash typed into a field stays there.
            w.input("/", app);
        });
        frame(window, cx, |w, app| {
            assert_eq!(
                view.read(app).search.read(app).value().as_ref(),
                "reduced mot/"
            );
            w.press("backspace", app);
        });
        frame(window, cx, |w, app| w.press("enter", app));
        frame(window, cx, |_, app| {
            let view = view.read(app);
            assert!(view.tab == SettingsTab::Appearance);
            assert_eq!(view.target.as_ref().unwrap().title, "Reduced motion");
            assert_eq!(view.search.read(app).value().as_ref(), "");
        });
        frame(window, cx, |_, app| {
            assert!(view.read(app).target.as_ref().unwrap().reached.get());
            assert_eq!(engine.settings().unwrap(), settings);
        });
    }

    #[gpui_kit::test]
    fn restore_defaults_asks_first_and_leaves_agents_alone(cx: &mut gpui_kit::TestAppContext) {
        let settings = AppSettings {
            always_reduce_motion: true,
            message_width: perihelion_engine::ChatWidth::Wide,
            permission_rules: "private rule".into(),
            ..AppSettings::default()
        };
        let (_data, engine, _, window) = open(&settings, cx);
        frame(window, cx, |w, app| w.click("settings-restore", app));
        frame(window, cx, |w, app| {
            assert!(w.has_active_dialog(app));
            assert_eq!(engine.settings().unwrap(), settings);
            w.press("enter", app);
        });
        frame(window, cx, |_, _| {});
        let saved = engine.settings().unwrap();
        assert!(!saved.always_reduce_motion);
        assert_eq!(saved.message_width, AppSettings::default().message_width);
        assert_eq!(saved.permission_rules, settings.permission_rules);
    }

    #[gpui_kit::test]
    fn every_page_draws_and_names_what_the_search_finds(cx: &mut gpui_kit::TestAppContext) {
        let settings = AppSettings {
            separate_fonts: true,
            browser_search_engine: perihelion_engine::BrowserSearchEngine::Custom,
            // Shows the advanced background rows.
            auto_fetch_secs: Some(0),
            ..AppSettings::default()
        };
        let (_data, _, view, window) = open(&settings, cx);
        for (_, tabs) in SettingsTab::GROUPS {
            for tab in tabs.iter() {
                frame(window, cx, |w, app| {
                    view.update(app, |view, cx| view.select_tab(*tab, w, cx));
                    ROWS.take();
                    w.render_frame(app);
                    for row in ROWS.take() {
                        assert!(
                            Group::search(row).iter().any(|f| f.group.tab() == *tab),
                            "the search does not find {row} on {tab:?}"
                        );
                    }
                    assert!(
                        w.try_find(SharedString::from(format!("tab-{}", tab.label())))
                            .is_some()
                    );
                });
            }
        }
    }
}

/// Picks `label` in the open drop-down menu.
#[cfg(test)]
pub(crate) fn choose_menu_item(window: &mut Window, label: &str, app: &mut App) {
    use gpui_kit::test::TestWindowExt as _;
    let origin = window.find("popup-menu").bounds().origin;
    let item = window.within("popup-menu").find_by_label(label);
    assert!(item.visible());
    let center = item.bounds().center();
    window.click_at(
        "popup-menu",
        gpui_kit::point(center.x - origin.x, center.y - origin.y),
        app,
    );
}

fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "custom-acp".to_owned()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_format_in_kb_and_mb() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn slugify_collapses_symbols() {
        assert_eq!(slugify("My  Agent!"), "my-agent");
        assert_eq!(slugify("!!!"), "custom-acp");
    }
}
