//! Application settings surface (`Cmd+,` / `Ctrl+,`): a navigation rail and a
//! scrollable pane.
//! - **General**: composer, agent defaults, notifications, power & quit.
//! - **Appearance**: colour mode, theme presets, typography, layout, custom colours.
//! - **Providers**: ACP agents, accounts, registry, binary overrides, custom providers.
//! - **Workspace**: threads, worktrees, sidebar, Git & PR, title prompt, permission rules.
//! - **Integrations**: MCP servers, workflows, issue trackers.
//! - **About**: app info, storage stats, maintenance, diagnostics.

mod browser;
mod diagnostics;
mod keyboard;
mod navigation;
mod portable;
mod provider_updates;
mod provider_usage;
pub(crate) use provider_usage::VerifiedCodex;
mod providers;
mod registry;
mod tabs;

use crate::motion::Button;
use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState, TextareaState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use tempa_acp::AgentLaunch;
use tempa_acp::AuthStatus;
use tempa_core::{Project, ProjectId};
use tempa_engine::{
    AgentChoice, AppSettings, CustomProviderConfig, Engine, ProviderAccount, StorageStats,
};

use navigation::Group;
type Sections = Vec<(Group, AnyElement)>;

use crate::terminal_view::TerminalView;
use crate::theme;

/// Events emitted by [`SettingsView`].
#[derive(Clone, Debug)]
pub enum SettingsEvent {
    Close,
    SettingsChanged(Box<AppSettings>),
    /// Refresh appearance without resetting a running chat's session controls.
    PortableAppearanceChanged(Box<AppSettings>),
    /// A shortcut edit should not reset the active chat’s permission or send mode.
    KeybindingsChanged(crate::keybindings::Overrides),
    ProvidersChanged,
    /// A scoped sign-in probe changed which profiles the composer can offer.
    AccountStatusChanged,
    /// Re-open the first-run setup wizard.
    OpenOnboarding,
    /// Start a thread for the workflow with this id.
    RunWorkflow(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Appearance,
    Providers,
    Browser,
    Keybindings,
    Workspace,
    Integrations,
    About,
}

impl SettingsTab {
    const ALL: [SettingsTab; 8] = [
        Self::General,
        Self::Appearance,
        Self::Providers,
        Self::Workspace,
        Self::Browser,
        Self::Keybindings,
        Self::Integrations,
        Self::About,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Providers => "Providers",
            Self::Workspace => "Workspace",
            Self::Browser => "Browser",
            Self::Keybindings => "Keybindings",
            Self::Integrations => "Integrations",
            Self::About => "About",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::General => "Composer, agent defaults, and notifications. Changes save as you go.",
            Self::Appearance => {
                "Preview themes and sizing immediately. Use Apply to save custom colors."
            }
            Self::Providers => {
                "Connect an agent, manage accounts, or find a provider in the ACP Registry."
            }
            Self::Workspace => {
                "Set defaults for new threads. Title instructions and permission rules have their own Save buttons."
            }
            Self::Browser => "Set up the browser pane beside the chat. Changes save as you go.",
            Self::Keybindings => "Edit workspace shortcuts and see which combinations are in use.",
            Self::Integrations => {
                "Add tools and workflows, or link the issue trackers used by your team."
            }
            Self::About => "View your version, copy diagnostics, or manage local storage.",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings,
            Self::Appearance => IconName::Palette,
            Self::Providers => IconName::Bot,
            Self::Workspace => IconName::GitBranch,
            Self::Browser => IconName::Globe,
            Self::Keybindings => IconName::SquareTerminal,
            Self::Integrations => IconName::Plug,
            Self::About => IconName::Info,
        }
    }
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
    accent: Hsla,
    active: Hsla,
    radius: Pixels,
    mono: SharedString,
    added: Hsla,
    faint: Hsla,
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
            accent: palette.accent,
            active: theme.list_active,
            radius: theme.radius_lg,
            mono: theme.mono_font_family.clone(),
            added: palette.added,
            faint: palette.text_faint,
        }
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
        .gap_2()
        .child(
            h_flex()
                .px_0p5()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .font_medium()
                        .text_color(look.muted)
                        .child(title),
                )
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

/// A settings row: title and optional description on the left, control on the right.
fn setting_row(
    look: &Look,
    title: &'static str,
    desc: Option<SharedString>,
    control: impl IntoElement,
) -> AnyElement {
    let muted = look.muted;
    h_flex()
        .px_4()
        .py_3()
        .flex_wrap()
        .gap_x_4()
        .gap_y_2()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w(px(140.))
                .gap_0p5()
                .child(div().text_sm().child(title))
                .when_some(desc, |this, desc| {
                    this.child(div().text_xs().text_color(muted).child(desc))
                }),
        )
        .child(control)
        .into_any_element()
}

fn read_text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_string()
}

fn clear_input(input: &Entity<InputState>, window: &mut Window, cx: &mut Context<SettingsView>) {
    input.update(cx, |state, cx| state.set_value("", window, cx));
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
fn format_bytes(bytes: u64) -> String {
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

/// `#RRGGBB` text for a valid hex field: blank stays blank, invalid is `None`.
fn normalize_hex(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return Some(String::new());
    }
    theme::parse_hex_color(text)?;
    Some(format!(
        "#{}",
        text.strip_prefix('#').unwrap_or(text).to_ascii_uppercase()
    ))
}

/// `KEY=VALUE` pairs from comma- or whitespace-separated text. Tokens without
/// `=` or with an empty key are dropped; only the first `=` splits, so values
/// may contain `=`.
fn parse_env_pairs(raw: &str) -> Vec<(String, String)> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|token| {
            let (key, value) = token.split_once('=')?;
            let key = key.trim();
            (!key.is_empty()).then(|| (key.to_owned(), value.trim().to_owned()))
        })
        .collect()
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
    _profile_use: Option<tempa_engine::ProviderProfileUse>,
}

/// Settings view rendered inside the main workspace area.
pub struct SettingsView {
    engine: Engine,
    tab: SettingsTab,
    search: Entity<InputState>,
    changed_settings_only: bool,
    _search_changed: Subscription,
    keyboard: keyboard::KeyboardEditor,
    focused_group: Option<Group>,
    portable: portable::PortablePanel,
    settings: AppSettings,
    /// The settings as last loaded or saved here, to tell which fields this
    /// view changed from those another part of the app saved meanwhile.
    saved_settings: AppSettings,
    custom_providers: Vec<CustomProviderConfig>,
    agents: Vec<AgentChoice>,
    clis: Vec<(&'static str, bool)>,
    // Providers
    usage: provider_usage::UsageAuthRevision,
    release_checks: provider_updates::ReleaseChecks,
    new_label: Entity<InputState>,
    new_program: Entity<InputState>,
    new_args: Entity<InputState>,
    new_model: Entity<InputState>,
    override_provider: Option<String>,
    override_path: Entity<InputState>,
    override_args: Entity<InputState>,
    auth_terminal: Option<AuthTerminal>,
    /// Native input for pasting OAuth verification codes or callback URLs into the sign-in CLI.
    auth_code_input: Entity<InputState>,
    _auth_code_enter: Subscription,
    /// Whether the raw terminal output is expanded inside the sign-in card (hidden by default).
    show_auth_terminal: bool,
    /// Latest status probe per built-in provider id. A new probe keeps the
    /// previous result (and its CLI path) until it finishes.
    auth: HashMap<String, AuthProbe>,
    /// Probe in flight per auth key; removed when the probe finishes.
    auth_tasks: HashMap<String, Task<()>>,
    /// Auth keys currently being probed.
    probing: HashSet<String>,
    /// Auth key (see `providers::auth_key`) whose sign-out awaits confirmation.
    confirm_signout: Option<String>,
    /// Tempa's own accounts per managed provider id.
    accounts: HashMap<String, Vec<ProviderAccount>>,
    /// Auth key of the account whose removal awaits confirmation.
    confirm_remove: Option<String>,
    /// Target of the active CLI auth terminal, if any.
    auth_terminal_target: Option<providers::AuthTarget>,
    /// The ACP Registry: what was read, what is being added, sign-ins.
    registry: registry::RegistryState,
    registry_search: Entity<InputState>,
    _registry_search_changed: Subscription,
    // Appearance
    color_background: Entity<InputState>,
    color_sidebar: Entity<InputState>,
    color_surface: Entity<InputState>,
    color_accent: Entity<InputState>,
    color_text: Entity<InputState>,
    // Threads
    title_instructions: Entity<InputState>,
    /// "Terminal shell", saved as it is typed.
    terminal_shell: Entity<InputState>,
    _terminal_shell_changed: Subscription,
    /// "Custom search URL", saved as it is typed.
    browser_search_url: Entity<InputState>,
    _browser_search_url_changed: Subscription,
    /// Width and height of a sized default browser viewport.
    browser_size: crate::browser_view::size_fields::SizeFields,
    permission_rules: Entity<TextareaState>,
    // Integrations
    mcp_name: Entity<InputState>,
    mcp_command: Entity<InputState>,
    mcp_args: Entity<InputState>,
    new_mcp_env: Entity<InputState>,
    wf_name: Entity<InputState>,
    wf_trigger: Entity<InputState>,
    wf_schedule: Entity<InputState>,
    wf_prompt: Entity<InputState>,
    /// Project open when settings were opened; a new scheduled workflow
    /// starts its threads there.
    current_project: Option<ProjectId>,
    /// Known projects, to name the project of each scheduled workflow.
    projects: Vec<Project>,
    linear: Entity<InputState>,
    jira: Entity<InputState>,
    // Storage
    stats: Option<StorageStats>,
    stats_error: Option<SharedString>,
    pruning: bool,
    _stats_task: Task<()>,
    _prune_task: Task<()>,
    diagnostics: diagnostics::DiagnosticsPanel,
    /// Sign-out or account removal in flight per auth key.
    signout_tasks: HashMap<String, Task<()>>,
    /// Auth keys currently signing out or being removed.
    signing_out: HashSet<String>,
    /// Error text, shown in the error colour.
    notice: Option<SharedString>,
    /// Neutral confirmation text.
    status: Option<SharedString>,
    /// Shows only the provider sign-in (agents, accounts and the auth
    /// terminal), for the onboarding's sign-in step.
    sign_in_only: bool,
    // Progressive disclosure toggles (collapsed by default to keep settings calm).
    show_custom_colors: bool,
    show_title_instructions: bool,
    show_permission_rules: bool,
    show_registry: bool,
    show_quick_auth: bool,
    show_overrides: bool,
    show_add_custom_provider: bool,
    show_add_mcp: bool,
    show_add_workflow: bool,
    show_unavailable_agents: bool,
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
        let settings = engine.settings().unwrap_or_default();
        let search = new_input(window, cx, "Find a setting…", "");
        let search_changed = cx.subscribe_in(
            &search,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    if let Some((group, _)) = this.search_results(cx).first() {
                        this.open_group(*group, window, cx);
                    }
                }
                _ => {}
            },
        );
        let projects = engine.projects().unwrap_or_default();
        let custom_providers = engine.custom_providers().unwrap_or_default();
        let new_label = new_input(window, cx, "Display name (e.g. My Agent)", "");
        let new_program = new_input(window, cx, "Binary or path (e.g. my-acp)", "");
        let new_args = new_input(window, cx, "Args (e.g. --acp)", "");
        let new_model = new_input(window, cx, "Default model (default)", "");
        let override_path = new_input(window, cx, "Binary path (blank = default)", "");
        let override_args = new_input(window, cx, "Extra args (e.g. --verbose)", "");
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
            |_, _, event: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    cx.notify();
                }
            },
        );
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
        let title_instructions = new_input(
            window,
            cx,
            "e.g. Keep titles under 6 words",
            &settings.custom_title_instructions,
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
        let colors = settings.custom_theme_colors.clone();
        let color_background = new_input(window, cx, "#121418", &colors.background);
        let color_sidebar = new_input(window, cx, "#0D0F12", &colors.sidebar);
        let color_surface = new_input(window, cx, "#181B22", &colors.surface);
        let color_accent = new_input(window, cx, "#F0883E", &colors.accent);
        let color_text = new_input(window, cx, "#F3F5F8", &colors.foreground);
        let mcp_name = new_input(window, cx, "Name", "");
        let mcp_command = new_input(window, cx, "Command (e.g. npx)", "");
        let mcp_args = new_input(window, cx, "Args", "");
        let new_mcp_env = new_input(window, cx, "Env (optional, KEY=VALUE, ...)", "");
        let wf_name = new_input(window, cx, "Name", "");
        let wf_trigger = new_input(
            window,
            cx,
            "Trigger (e.g. /review; words after it fill $ARGUMENTS)",
            "",
        );
        let wf_schedule = new_input(
            window,
            cx,
            "Schedule (optional: every 30m, daily 09:00, weekdays 09:00)",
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

        Self {
            engine,
            tab: SettingsTab::General,
            search,
            changed_settings_only: false,
            _search_changed: search_changed,
            keyboard: keyboard::KeyboardEditor::new(window, cx),
            focused_group: None,
            portable: portable::PortablePanel::new(window, cx),
            saved_settings: settings.clone(),
            settings,
            custom_providers,
            agents: Vec::new(),
            clis: Vec::new(),
            new_label,
            new_program,
            new_args,
            new_model,
            override_provider: None,
            override_path,
            override_args,
            auth_terminal: None,
            auth_code_input,
            _auth_code_enter: auth_code_enter,
            show_auth_terminal: false,
            usage: provider_usage::UsageAuthRevision::default(),
            release_checks: Default::default(),
            auth: HashMap::new(),
            auth_tasks: HashMap::new(),
            probing: HashSet::new(),
            confirm_signout: None,
            accounts: HashMap::new(),
            confirm_remove: None,
            auth_terminal_target: None,
            registry: registry::RegistryState::default(),
            registry_search,
            _registry_search_changed: registry_search_changed,
            color_background,
            color_sidebar,
            color_surface,
            color_accent,
            color_text,
            title_instructions,
            terminal_shell,
            _terminal_shell_changed: terminal_shell_changed,
            browser_search_url,
            _browser_search_url_changed: browser_search_url_changed,
            browser_size: crate::browser_view::size_fields::SizeFields::new(
                window,
                cx,
                |this: &mut Self, viewport, cx| {
                    this.set(cx, |s| s.browser_viewport = viewport);
                },
            ),
            permission_rules,
            mcp_name,
            mcp_command,
            mcp_args,
            new_mcp_env,
            wf_name,
            wf_trigger,
            wf_schedule,
            wf_prompt,
            current_project,
            projects,
            linear,
            jira,
            stats: None,
            stats_error: None,
            pruning: false,
            _stats_task: Task::ready(()),
            _prune_task: Task::ready(()),
            diagnostics: diagnostics::DiagnosticsPanel::default(),
            signout_tasks: HashMap::new(),
            signing_out: HashSet::new(),
            notice: None,
            status: None,
            sign_in_only: false,
            show_custom_colors: false,
            show_title_instructions: false,
            show_permission_rules: false,
            show_registry: false,
            show_quick_auth: false,
            show_overrides: false,
            show_add_custom_provider: false,
            show_add_mcp: false,
            show_add_workflow: false,
            show_unavailable_agents: false,
        }
    }

    /// The provider sign-in alone: the same agents, Tempa accounts and
    /// sign-in terminal as Settings → Providers, without the rest of Settings.
    pub fn sign_in_panel(engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            sign_in_only: true,
            ..Self::new(engine, None, window, cx)
        }
    }

    fn refresh_agents(&mut self) {
        self.usage.close();
        self.agents = self.engine.agents();
        self.accounts = tempa_engine::MULTI_ACCOUNT_PROVIDERS
            .iter()
            .map(|&id| {
                let list = self.engine.provider_accounts(id).unwrap_or_else(|e| {
                    log::warn!("reading {id} accounts failed: {e}");
                    Vec::new()
                });
                (id.to_owned(), list)
            })
            .collect();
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
                (tool, tempa_acp::is_available(&launch))
            })
            .collect();
    }

    fn open_group(&mut self, group: Group, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(group.tab(), window, cx);
        self.focused_group = Some(group);
        match group {
            Group::Colors => self.show_custom_colors = true,
            Group::Titles => self.show_title_instructions = true,
            Group::Rules => self.show_permission_rules = true,
            Group::Registry => self.show_registry = true,
            Group::Overrides => self.show_overrides = true,
            Group::Login => self.show_quick_auth = true,
            _ => {}
        }
        cx.notify();
    }

    fn select_tab(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search.read(cx).value().is_empty() {
            clear_input(&self.search.clone(), window, cx);
        }
        self.focused_group = None;
        self.changed_settings_only = false;
        self.usage.close();
        self.keyboard.pending = None;
        self.tab = tab;
        self.status = None;
        self.confirm_signout = None;
        self.confirm_remove = None;
        match tab {
            SettingsTab::Providers | SettingsTab::Workspace | SettingsTab::About => {
                self.refresh_agents();
            }
            _ => {}
        }
        if tab == SettingsTab::Providers {
            self.probe_all_auth(cx);
            self.open_registry(cx);
        }
        if tab == SettingsTab::About {
            self.refresh_stats(cx);
            self.diagnostic_request(tempa_engine::diagnostics::DiagnosticControl::Preview, cx);
        }
        cx.notify();
    }

    /// Persists `self.settings` and tells the workspace.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        self.try_save_settings(cx);
    }

    fn try_save_settings(&mut self, cx: &mut Context<Self>) -> bool {
        // The chat saves some settings too (modes, theme, model): keep what it
        // saved since this view loaded, and change only what was edited here.
        match self.engine.settings() {
            Ok(current) => {
                self.settings =
                    tempa_engine::merge_settings(&self.saved_settings, &self.settings, &current);
            }
            // Saving now would put defaults over everything that could not be read.
            Err(error) => {
                self.status = None;
                self.notice = Some(format!("Couldn't save settings: {error}").into());
                cx.notify();
                return false;
            }
        }
        let saved = match self.engine.save_settings(&self.settings) {
            Ok(()) => {
                self.saved_settings = self.settings.clone();
                self.notice = None;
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
        change(&mut self.settings);
        self.save_settings(cx);
    }

    // ----- Controls ----------------------------------------------------------

    /// A calm pill-track segmented control. `apply` runs on click.
    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: &[(&'static str, T)],
        current: T,
        apply: fn(&mut Self, T, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let look = Look::new(cx);
        h_flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(7.))
            .bg(look.bg)
            .border_1()
            .border_color(look.border)
            .flex_wrap()
            .children(options.iter().enumerate().map(|(ix, &(label, value))| {
                let selected = value == current;
                Button::new(SharedString::from(format!("{id}-{ix}")))
                    .small()
                    .ghost()
                    .label(label)
                    .toggled(selected)
                    .when(selected, |b| b.bg(look.active).text_color(look.fg))
                    .on_click(
                        cx.listener(move |this, _, window, cx| apply(this, value, window, cx)),
                    )
            }))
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
        Switch::new(id)
            .accessibility_label(label)
            .checked(on)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.set(cx, |s| apply(s, checked));
            }))
            .into_any_element()
    }

    fn render_banner(
        &self,
        id: &'static str,
        text: SharedString,
        is_error: bool,
        on_dismiss: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let theme = cx.theme();
        let (text_color, border_color, bg) = if is_error {
            (
                palette.removed,
                palette.removed.opacity(0.4),
                palette.removed.opacity(0.08),
            )
        } else {
            (theme.muted_foreground, theme.border, palette.surface)
        };
        h_flex()
            .px_4()
            .py_2()
            .gap_2p5()
            .items_center()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(border_color)
            .bg(bg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(text_color)
                    .child(text),
            )
            .child(
                Button::new(id)
                    .ghost()
                    .small()
                    .label("×")
                    .accessibility_label("Dismiss")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        on_dismiss(this);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_banners(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut banners = Vec::new();
        if let Some(notice) = self.notice.clone() {
            banners.push(self.render_banner(
                "banner-notice-dismiss",
                notice,
                true,
                |this| this.notice = None,
                cx,
            ));
        }
        if let Some(status) = self.status.clone() {
            banners.push(self.render_banner(
                "banner-status-dismiss",
                status,
                false,
                |this| this.status = None,
                cx,
            ));
        }
        banners
    }
    fn search_results(&self, cx: &App) -> Vec<(Group, Vec<&'static str>)> {
        Group::search_results(
            &read_text(&self.search, cx),
            self.changed_settings_only,
            &self.settings,
        )
    }

    fn render_matches(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let results = self.search_results(cx);
        let changed = self.changed_settings_only;
        if results.is_empty() {
            return v_flex()
                .gap_2()
                .child(div().font_medium().child("No matching settings"))
                .child(
                    div()
                        .text_sm()
                        .text_color(look.muted)
                        .child(if changed {
                            "No changed interface preferences match. Accounts and other sensitive settings are excluded."
                        } else {
                            "Try a feature name like “notifications”, “worktree”, or “MCP”."
                        }),
                )
                .child(
                    h_flex().child(
                        Button::new("settings-clear-search")
                            .outline()
                            .small()
                            .label(if changed { "Show all settings" } else { "Clear search" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.changed_settings_only = false;
                                clear_input(&this.search.clone(), window, cx);
                                cx.notify();
                            })),
                    ),
                )
                .into_any_element();
        }
        let mut groups = v_flex().gap_5();
        for tab in SettingsTab::ALL {
            let rows: Vec<_> = results
                .iter()
                .filter(|(group, _)| group.tab() == tab)
                .map(|(group, labels)| {
                    let group = *group;
                    Button::new(SharedString::from(format!("find-{}", group.title())))
                        .ghost()
                        .w_full()
                        .h_auto()
                        .p_3()
                        .accessibility_label(group.title())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_group(group, window, cx)
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(tab.icon()).small().text_color(look.muted))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(div().text_sm().child(group.title()))
                                        .when(!labels.is_empty(), |section| {
                                            section.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(look.muted)
                                                    .child(labels.join(" · ")),
                                            )
                                        }),
                                )
                                .child(
                                    Icon::new(IconName::ChevronRight)
                                        .xsmall()
                                        .text_color(look.muted),
                                ),
                        )
                        .into_any_element()
                })
                .collect();
            if !rows.is_empty() {
                groups = groups.child(section_with_action(
                    look,
                    tab.label(),
                    None,
                    card(look, rows),
                ));
            }
        }
        groups.into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let banners = self.render_banners(cx);
        if let Some(size) = self.settings.browser_viewport.size() {
            self.browser_size.sync(size, window, cx);
        }
        if self.sign_in_only {
            return v_flex()
                .w_full()
                .gap_3()
                .children(banners)
                .child(self.render_agents_section(cx))
                .child(self.render_auth_terminal_section(cx))
                .into_any_element();
        }
        let look = Look::new(cx);
        let query = read_text(&self.search, cx);
        let searching = !query.is_empty() || self.changed_settings_only;
        let body = if searching {
            self.render_matches(&look, cx)
        } else {
            let sections = match self.tab {
                SettingsTab::General => self.render_general_tab(cx),
                SettingsTab::Appearance => self.render_appearance_tab(cx),
                SettingsTab::Providers => self.render_providers_tab(cx),
                SettingsTab::Workspace => self.render_workspace_tab(cx),
                SettingsTab::Browser => self.render_browser_tab(cx),
                SettingsTab::Keybindings => self.render_keybindings_tab(cx),
                SettingsTab::Integrations => self.render_integrations_tab(cx),
                SettingsTab::About => self.render_about_tab(cx),
            };
            v_flex()
                .gap_5()
                .children(
                    sections
                        .into_iter()
                        .filter(|(group, _)| {
                            self.focused_group.is_none_or(|focused| focused == *group)
                        })
                        .map(|(_, body)| body),
                )
                .into_any_element()
        };
        // With the project's sidebar still open, a second fixed-width rail leaves
        // little room for a form at the application's 820px minimum width.
        let compact = window.viewport_size().width < px(1024.);
        let search = Input::new(&self.search)
            .small()
            .cleanable(true)
            .aria_label("Find a setting")
            .prefix(Icon::new(IconName::Search).xsmall());
        let mut heading = h_flex()
            .gap_1p5()
            .items_center()
            .child(
                Button::new("settings-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to chat")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
            )
            .child(div().text_sm().font_semibold().child("Settings"));
        let mut rail = v_flex()
            .flex_none()
            .bg(look.sidebar)
            .gap_1p5()
            .border_color(look.border);
        if compact {
            heading = heading.child(div().flex_1().min_w_0().pl_2().child(search));
            rail = rail.w_full().p_2().border_b_1().child(heading);
        } else {
            rail = rail
                .w(theme::layout::settings_rail_w())
                .h_full()
                .p_3()
                .border_r_1()
                .child(heading.pb_3().px_1())
                .child(search);
        }
        let rail = rail.child(
            h_flex()
                .items_center()
                .gap_2()
                .px_1()
                .child(
                    Switch::new("settings-changed-only")
                        .accessibility_label("Changed from defaults")
                        .checked(self.changed_settings_only)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.changed_settings_only = *checked;
                            cx.notify();
                        })),
                )
                .child(div().text_xs().child("Changed from defaults")),
        );
        let nav = if compact {
            h_flex().flex_wrap().gap_1()
        } else {
            v_flex().flex_1().pt_2().gap_1()
        };
        let rail = rail
            .child(nav.children(SettingsTab::ALL.iter().map(|&tab| {
                let selected = !searching && self.tab == tab;
                Button::new(SharedString::from(format!("tab-{}", tab.label())))
                    .ghost()
                    .accessibility_label(tab.label())
                    .toggled(selected)
                    .when(selected, |b| b.bg(look.active))
                    .when(compact, |b| b.small().label(tab.label()))
                    .when(!compact, |b| {
                        b.w_full().h_auto().px_3().py_2().child(
                            h_flex()
                                .w_full()
                                .gap_2p5()
                                .items_center()
                                .child(Icon::new(tab.icon()).small().text_color(if selected {
                                    look.accent
                                } else {
                                    look.muted
                                }))
                                .child(div().text_sm().child(tab.label())),
                        )
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select_tab(tab, window, cx)),
                    )
            })))
            .when(!compact, |col| {
                col.child(
                    div()
                        .px_2p5()
                        .pt_2()
                        .text_xs()
                        .text_color(look.faint)
                        .child(format!("Tempa v{}", env!("CARGO_PKG_VERSION"))),
                )
            });
        let shell = if compact { v_flex() } else { h_flex() };
        shell
            .size_full()
            .min_h_0()
            .child(rail)
            .child(
                v_flex().flex_1().min_w_0().min_h_0().when(compact, |d| d.w_full()).when(!compact, |d| d.h_full())
                // Notices stay visible even when an invalid form is far down the page.
                .when(!banners.is_empty(), |col| col.child(v_flex().gap_1().px_4().pt_2().children(banners)))
                .child(div()
                    .id(SharedString::from(format!("settings-scroll-{}",
                        if searching { "search" } else { self.focused_group.map_or(self.tab.label(), Group::title) })))
                    .flex_1().min_h_0().w_full().overflow_y_scroll()
                    .child(v_flex().w_full().max_w(theme::layout::page_max_w()).mx_auto().px_6().py_6().gap_5()
                        .child(v_flex().gap_1()
                            .when(!searching && self.focused_group.is_some(), |header| {
                                let tab = self.tab;
                                header.child(h_flex().child(Button::new("settings-all-sections").ghost().small()
                                    .icon(IconName::ArrowLeft).label(format!("All {} settings", tab.label()))
                                    .on_click(cx.listener(move |this, _, window, cx| this.select_tab(tab, window, cx)))))
                            })
                            .child(div().text_lg().font_semibold().child(if searching { "Search settings" } else { self.tab.label() }))
                            .child(div().text_xs().text_color(look.muted).child(if searching {
                                if self.changed_settings_only {
                                    "Interface preferences only. Choose a section to review."
                                } else {
                                    "Choose a section below. Enter opens the first match."
                                }
                            } else { self.tab.subtitle() })))
                        .child(body))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod changed_settings_ui_tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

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

    #[gpui_kit::test]
    fn changed_filter_opens_the_relevant_section_without_mutating_settings(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let settings = AppSettings {
            always_reduce_motion: true,
            permission_rules: "private rule".into(),
            ..AppSettings::default()
        };
        engine.save_settings(&settings).unwrap();
        cx.update(gpui_kit::init);
        let handle = cx.open_window(gpui_kit::size(px(900.), px(740.)), |window, app| {
            let view = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            Root::new(view, window, app)
        });
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            window.click("settings-changed-only", app);
            window.render_frame(app);
            window.click("find-Accessibility", app);
            window.render_frame(app);
            // The result leads to the real control; navigation did not edit it.
            assert_eq!(engine.settings().unwrap(), settings);
            window.click("motion-mode-0", app);
            assert!(!engine.settings().unwrap().always_reduce_motion);
            assert_eq!(
                engine.settings().unwrap().permission_rules,
                settings.permission_rules
            );
        })
        .unwrap();
    }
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
    fn hex_fields_normalize_or_reject() {
        assert_eq!(normalize_hex(""), Some(String::new()));
        assert_eq!(normalize_hex(" f0883e "), Some("#F0883E".to_owned()));
        assert_eq!(normalize_hex("#0d0f12"), Some("#0D0F12".to_owned()));
        assert_eq!(normalize_hex("#xyz"), None);
    }

    #[test]
    fn slugify_collapses_symbols() {
        assert_eq!(slugify("My  Agent!"), "my-agent");
        assert_eq!(slugify("!!!"), "custom-acp");
    }

    #[test]
    fn parse_env_pairs_handles_commas_and_spaces() {
        assert_eq!(
            parse_env_pairs("A=1, B=two  C=x=y,,"),
            vec![
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), "two".to_owned()),
                ("C".to_owned(), "x=y".to_owned()),
            ]
        );
        assert_eq!(
            parse_env_pairs("NOEQUALS =v EMPTY="),
            vec![("EMPTY".to_owned(), String::new())]
        );
        assert!(parse_env_pairs("   ").is_empty());
    }
}
