//! Application settings surface (`Cmd+,` / `Ctrl+,`): a navigation rail and a
//! scrollable pane with eight tabs.
//! - **Providers**: ACP agents, per-provider binary overrides, custom providers.
//! - **Appearance**: colour mode, theme presets, typography, chat width, diff layout.
//! - **Behavior**: send shortcut, streaming, default modes, composer toggles.
//! - **Threads & Projects**: isolation, confirmations, sidebar, title prompt.
//! - **Git & PR**: auto-fetch, PR links, CLI availability.
//! - **Notifications & Power**: desktop notifications, sound, power profile.
//! - **Integrations**: MCP servers, workflows, issue trackers.
//! - **Storage & About**: disk use, worktree pruning, diagnostics.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, img,
    prelude::FluentBuilder as _, px,
};
use tempa_acp::AgentLaunch;
use tempa_engine::{
    AgentChoice, AppSettings, CustomProviderConfig, CustomThemeColors, DiffLayout, Engine,
    InteractionMode, McpServerConfig, PowerProfile, ProjectOrder, ProviderOverride, QuitShortcut,
    RuntimeMode, SendShortcut, SidebarDensity, StorageStats, StreamingMode, WorkflowConfig,
};

use crate::terminal_view::TerminalView;
use crate::theme::{self, ThemePreset};

/// Events emitted by [`SettingsView`].
#[derive(Clone, Debug)]
pub enum SettingsEvent {
    Close,
    SettingsChanged(Box<AppSettings>),
    ProvidersChanged,
    /// Re-open the first-run setup wizard.
    OpenOnboarding,
    /// Start a thread for the workflow with this id.
    RunWorkflow(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Providers,
    Appearance,
    Behavior,
    Threads,
    Git,
    Notifications,
    Integrations,
    Storage,
}

impl SettingsTab {
    const ALL: [SettingsTab; 8] = [
        Self::Providers,
        Self::Appearance,
        Self::Behavior,
        Self::Threads,
        Self::Git,
        Self::Notifications,
        Self::Integrations,
        Self::Storage,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Providers => "Providers",
            Self::Appearance => "Appearance",
            Self::Behavior => "Behavior",
            Self::Threads => "Threads & Projects",
            Self::Git => "Git & PR",
            Self::Notifications => "Notifications & Power",
            Self::Integrations => "Integrations",
            Self::Storage => "Storage & About",
        }
    }
}

const UI_FONT_SIZES: [(&str, u16); 6] = [
    ("11", 11),
    ("12", 12),
    ("13", 13),
    ("14", 14),
    ("15", 15),
    ("16", 16),
];
const MONO_FONT_SIZES: [(&str, u16); 6] = [
    ("10", 10),
    ("11", 11),
    ("12", 12),
    ("13", 13),
    ("14", 14),
    ("15", 15),
];
const CHAT_WIDTHS: [(&str, u16); 4] = [("640", 640), ("760", 760), ("920", 920), ("1200", 1200)];
const CLI_TOOLS: [&str; 3] = ["git", "gh", "glab"];

/// Colours and metrics shared by every card.
struct Look {
    border: Hsla,
    surface: Hsla,
    muted: Hsla,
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
            border: theme.border,
            surface: palette.surface,
            muted: theme.muted_foreground,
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

/// A titled group: heading above its body.
fn section(title: &'static str, body: AnyElement) -> AnyElement {
    v_flex()
        .gap_2()
        .child(div().text_sm().font_medium().child(title))
        .child(body)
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
        .px_3()
        .py_2()
        .gap_3()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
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

/// Auth shortcuts shown as a quick row: `(button label, command line)`.
const QUICK_AUTH: [(&str, &str); 2] = [
    ("gh auth login", "gh auth login"),
    ("glab auth login", "glab auth login"),
];

/// The shell command that signs in to the provider with preset id `id`.
/// Custom and unlisted providers run their own binary.
fn auth_command(id: &str, program: &str) -> String {
    match id {
        "agy" => "agy",
        "claude-code" => "claude",
        "opencode" => "opencode",
        "gemini" => "gemini",
        "codex" => "codex login",
        _ => program,
    }
    .to_owned()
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

/// Settings view rendered inside the main workspace area.
pub struct SettingsView {
    engine: Engine,
    tab: SettingsTab,
    settings: AppSettings,
    custom_providers: Vec<CustomProviderConfig>,
    agents: Vec<AgentChoice>,
    clis: Vec<(&'static str, bool)>,
    // Providers
    new_label: Entity<InputState>,
    new_program: Entity<InputState>,
    new_args: Entity<InputState>,
    new_model: Entity<InputState>,
    override_provider: Option<String>,
    override_path: Entity<InputState>,
    override_args: Entity<InputState>,
    /// Open sign-in terminal: the command shown in its header and the view.
    auth_terminal: Option<(SharedString, Entity<TerminalView>)>,
    // Appearance
    color_background: Entity<InputState>,
    color_sidebar: Entity<InputState>,
    color_surface: Entity<InputState>,
    color_accent: Entity<InputState>,
    color_text: Entity<InputState>,
    // Threads
    title_instructions: Entity<InputState>,
    // Integrations
    mcp_name: Entity<InputState>,
    mcp_command: Entity<InputState>,
    mcp_args: Entity<InputState>,
    wf_name: Entity<InputState>,
    wf_trigger: Entity<InputState>,
    wf_prompt: Entity<InputState>,
    linear: Entity<InputState>,
    jira: Entity<InputState>,
    // Storage
    stats: Option<StorageStats>,
    stats_error: Option<SharedString>,
    pruning: bool,
    _stats_task: Task<()>,
    _prune_task: Task<()>,
    /// Error text, shown in the error colour.
    notice: Option<SharedString>,
    /// Neutral confirmation text.
    status: Option<SharedString>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = engine.settings().unwrap_or_default();
        let custom_providers = engine.custom_providers().unwrap_or_default();
        let new_label = new_input(window, cx, "Display name (e.g. My Agent)", "");
        let new_program = new_input(window, cx, "Binary or path (e.g. my-acp)", "");
        let new_args = new_input(window, cx, "Args (e.g. --acp)", "");
        let new_model = new_input(window, cx, "Default model (default)", "");
        let override_path = new_input(window, cx, "Binary path (blank = default)", "");
        let override_args = new_input(window, cx, "Extra args (e.g. --verbose)", "");
        let title_instructions = new_input(
            window,
            cx,
            "e.g. Keep titles under 6 words",
            &settings.custom_title_instructions,
        );
        let colors = settings.custom_theme_colors.clone();
        let color_background = new_input(window, cx, "#121418", &colors.background);
        let color_sidebar = new_input(window, cx, "#0D0F12", &colors.sidebar);
        let color_surface = new_input(window, cx, "#181B22", &colors.surface);
        let color_accent = new_input(window, cx, "#F0883E", &colors.accent);
        let color_text = new_input(window, cx, "#F3F5F8", &colors.foreground);
        let mcp_name = new_input(window, cx, "Name", "");
        let mcp_command = new_input(window, cx, "Command (e.g. npx)", "");
        let mcp_args = new_input(window, cx, "Args", "");
        let wf_name = new_input(window, cx, "Name", "");
        let wf_trigger = new_input(window, cx, "Trigger (e.g. /review)", "");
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

        let mut view = Self {
            engine,
            tab: SettingsTab::Providers,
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
            color_background,
            color_sidebar,
            color_surface,
            color_accent,
            color_text,
            title_instructions,
            mcp_name,
            mcp_command,
            mcp_args,
            wf_name,
            wf_trigger,
            wf_prompt,
            linear,
            jira,
            stats: None,
            stats_error: None,
            pruning: false,
            _stats_task: Task::ready(()),
            _prune_task: Task::ready(()),
            notice: None,
            status: None,
        };
        view.refresh_agents();
        view
    }

    fn refresh_agents(&mut self) {
        self.agents = self.engine.agents();
        self.clis = CLI_TOOLS
            .iter()
            .map(|&tool| {
                let launch = AgentLaunch {
                    name: tool.to_owned(),
                    program: tool.to_owned(),
                    args: Vec::new(),
                    env: Vec::new(),
                };
                (tool, tempa_acp::is_available(&launch))
            })
            .collect();
    }

    fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.status = None;
        match tab {
            SettingsTab::Providers | SettingsTab::Git | SettingsTab::Storage => {
                self.refresh_agents();
            }
            _ => {}
        }
        if tab == SettingsTab::Storage {
            self.refresh_stats(cx);
        }
        cx.notify();
    }

    /// Persists `self.settings` and tells the workspace.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        match self.engine.save_settings(&self.settings) {
            Ok(()) => {
                self.notice = None;
                cx.emit(SettingsEvent::SettingsChanged(Box::new(
                    self.settings.clone(),
                )));
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save settings: {error}").into());
            }
        }
        cx.notify();
    }

    /// Edits the settings, then persists them.
    fn set(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut AppSettings)) {
        change(&mut self.settings);
        self.save_settings(cx);
    }

    // ----- Providers ---------------------------------------------------------

    fn add_custom_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = read_text(&self.new_label, cx);
        let program = read_text(&self.new_program, cx);
        if label.is_empty() || program.is_empty() {
            self.notice = Some("Enter both a provider name and a binary command.".into());
            cx.notify();
            return;
        }
        let args: Vec<String> = read_text(&self.new_args, cx)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let model = read_text(&self.new_model, cx);
        let default_model = if model.is_empty() {
            "default".to_owned()
        } else {
            model
        };
        let id = format!("custom-{}", slugify(&label));
        let provider = CustomProviderConfig {
            id,
            label,
            program,
            args,
            env: Vec::new(),
            default_model,
            enabled: true,
        };
        match self.engine.upsert_custom_provider(provider) {
            Ok(()) => {
                self.custom_providers = self.engine.custom_providers().unwrap_or_default();
                self.refresh_agents();
                for input in [
                    self.new_label.clone(),
                    self.new_program.clone(),
                    self.new_args.clone(),
                    self.new_model.clone(),
                ] {
                    clear_input(&input, window, cx);
                }
                self.notice = None;
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save provider: {error}").into());
            }
        }
        cx.notify();
    }

    fn remove_custom_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.engine.remove_custom_provider(id) {
            Ok(()) => {
                self.custom_providers = self.engine.custom_providers().unwrap_or_default();
                self.refresh_agents();
                self.notice = None;
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't remove provider: {error}").into());
            }
        }
        cx.notify();
    }

    /// Picks the provider to override and loads its saved override into the form.
    fn select_override_provider(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self
            .settings
            .provider_overrides
            .iter()
            .find(|o| o.provider_id == id)
            .cloned();
        let path = existing
            .as_ref()
            .and_then(|o| o.binary_path.clone())
            .unwrap_or_default();
        let args = existing.map(|o| o.extra_args.join(" ")).unwrap_or_default();
        self.override_provider = Some(id.to_owned());
        self.override_path
            .update(cx, |s, cx| s.set_value(path, window, cx));
        self.override_args
            .update(cx, |s, cx| s.set_value(args, window, cx));
        cx.notify();
    }

    /// Saves the override form for the selected provider; `reset` removes it.
    fn save_override(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.override_provider.clone() else {
            self.notice = Some("Select a provider first.".into());
            cx.notify();
            return;
        };
        let path = read_text(&self.override_path, cx);
        let extra_args: Vec<String> = read_text(&self.override_args, cx)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.settings
            .provider_overrides
            .retain(|o| o.provider_id != id);
        if reset {
            clear_input(&self.override_path.clone(), window, cx);
            clear_input(&self.override_args.clone(), window, cx);
        } else if !path.is_empty() || !extra_args.is_empty() {
            self.settings.provider_overrides.push(ProviderOverride {
                provider_id: id,
                binary_path: (!path.is_empty()).then_some(path),
                extra_args,
            });
        }
        self.save_settings(cx);
        self.refresh_agents();
        cx.emit(SettingsEvent::ProvidersChanged);
    }

    /// Opens (or replaces) the inline terminal and types `command` into it.
    fn open_auth_terminal(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.engine.data_dir().to_path_buf());
        let view = cx.new(|cx| TerminalView::new(cwd, window, cx));
        view.update(cx, |terminal, _| {
            terminal.send_text(&format!("{command}\n"))
        });
        window.focus(&view.read(cx).focus_handle(), cx);
        self.auth_terminal = Some((command.into(), view));
        cx.notify();
    }

    // ----- Appearance --------------------------------------------------------

    /// Validates the five hex fields, then applies and saves them. `reset`
    /// clears every override instead.
    fn apply_colors(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = [
            ("Background", self.color_background.clone()),
            ("Sidebar", self.color_sidebar.clone()),
            ("Surface", self.color_surface.clone()),
            ("Accent", self.color_accent.clone()),
            ("Text", self.color_text.clone()),
        ];
        let mut values = Vec::with_capacity(inputs.len());
        for (name, input) in &inputs {
            let value = if reset {
                Some(String::new())
            } else {
                normalize_hex(&read_text(input, cx))
            };
            let Some(value) = value else {
                self.notice = Some(format!("{name}: enter a hex colour like #121418.").into());
                cx.notify();
                return;
            };
            values.push(value);
        }
        for ((_, input), value) in inputs.iter().zip(&values) {
            input.update(cx, |state, cx| state.set_value(value.clone(), window, cx));
        }
        let mut values = values.into_iter();
        let mut next = || values.next().unwrap_or_default();
        self.settings.custom_theme_colors = CustomThemeColors {
            background: next(),
            sidebar: next(),
            surface: next(),
            accent: next(),
            foreground: next(),
        };
        let preset = ThemePreset::from_id(&self.settings.theme_preset);
        let mode = if cx.theme().is_dark() {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme::apply_preset(preset, mode, Some(window), cx);
        theme::apply_custom_colors(&self.settings.custom_theme_colors, cx);
        self.status = Some(if reset {
            "Custom colours reset.".into()
        } else {
            "Custom colours applied.".into()
        });
        self.save_settings(cx);
    }

    // ----- Integrations ------------------------------------------------------

    fn add_mcp_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = read_text(&self.mcp_name, cx);
        let command = read_text(&self.mcp_command, cx);
        if name.is_empty() || command.is_empty() {
            self.notice = Some("Enter both a server name and a command.".into());
            cx.notify();
            return;
        }
        let args = read_text(&self.mcp_args, cx)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let id = format!("mcp-{}", slugify(&name));
        self.settings.mcp_servers.retain(|m| m.id != id);
        self.settings.mcp_servers.push(McpServerConfig {
            id,
            name,
            command,
            args,
            enabled: true,
        });
        for input in [
            self.mcp_name.clone(),
            self.mcp_command.clone(),
            self.mcp_args.clone(),
        ] {
            clear_input(&input, window, cx);
        }
        self.save_settings(cx);
    }

    fn add_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = read_text(&self.wf_name, cx);
        let trigger = read_text(&self.wf_trigger, cx);
        let prompt = read_text(&self.wf_prompt, cx);
        if name.is_empty() || trigger.is_empty() || prompt.is_empty() {
            self.notice = Some("Enter a workflow name, trigger and prompt.".into());
            cx.notify();
            return;
        }
        let id = format!("wf-{}", slugify(&name));
        self.settings.workflows.retain(|w| w.id != id);
        self.settings.workflows.push(WorkflowConfig {
            id,
            name,
            trigger,
            prompt,
            enabled: true,
        });
        for input in [
            self.wf_name.clone(),
            self.wf_trigger.clone(),
            self.wf_prompt.clone(),
        ] {
            clear_input(&input, window, cx);
        }
        self.save_settings(cx);
    }

    // ----- Storage -----------------------------------------------------------

    fn refresh_stats(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self._stats_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.storage_stats() })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(stats) => {
                        this.stats = Some(stats);
                        this.stats_error = None;
                    }
                    Err(error) => {
                        this.stats_error = Some(format!("Couldn't read storage: {error}").into());
                    }
                }
                cx.notify();
            });
        });
    }

    fn prune_worktrees(&mut self, cx: &mut Context<Self>) {
        if self.pruning {
            return;
        }
        self.pruning = true;
        self.status = Some("Pruning unused worktrees…".into());
        let engine = self.engine.clone();
        self._prune_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.prune_unused_worktrees() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pruning = false;
                match result {
                    Ok(0) => this.status = Some("No unused worktrees to remove.".into()),
                    Ok(n) => {
                        this.status = Some(format!("Removed {n} unused worktree(s).").into());
                    }
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(format!("Couldn't prune worktrees: {error}").into());
                    }
                }
                this.refresh_stats(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn diagnostics_text(&self) -> String {
        let installed: Vec<&str> = self
            .agents
            .iter()
            .filter(|a| a.available && !a.offline)
            .map(|a| a.label.as_str())
            .collect();
        let storage = match &self.stats {
            Some(s) => format!(
                "tempa.db {}, {} worktree(s) {}",
                format_bytes(s.db_bytes),
                s.worktree_count,
                format_bytes(s.worktrees_bytes)
            ),
            None => "unavailable".to_owned(),
        };
        format!(
            "Tempa {}\nOS: {} ({})\nInstalled agents: {}\nStorage: {}\nData dir: {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            if installed.is_empty() {
                "none".to_owned()
            } else {
                installed.join(", ")
            },
            storage,
            self.engine.data_dir().display(),
        )
    }

    // ----- Controls ----------------------------------------------------------

    /// A row of exclusive choices. `apply` runs on click.
    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: &[(&'static str, T)],
        current: T,
        apply: fn(&mut Self, T, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_1()
            .flex_wrap()
            .children(options.iter().enumerate().map(|(ix, &(label, value))| {
                let selected = value == current;
                Button::new(SharedString::from(format!("{id}-{ix}")))
                    .small()
                    .label(label)
                    .when(selected, |b| b.primary())
                    .when(!selected, |b| b.outline())
                    .on_click(
                        cx.listener(move |this, _, window, cx| apply(this, value, window, cx)),
                    )
            }))
            .into_any_element()
    }

    fn toggle(
        &self,
        id: &'static str,
        on: bool,
        apply: fn(&mut AppSettings, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Switch::new(id)
            .checked(on)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.set(cx, |s| apply(s, checked));
            }))
            .into_any_element()
    }

    // ----- Tabs --------------------------------------------------------------

    fn render_providers_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let mono = look.mono.clone();
        let muted = look.muted;

        let agent_rows = self
            .agents
            .iter()
            .map(|agent| {
                let cmd = if agent.launch.args.is_empty() {
                    agent.launch.program.clone()
                } else {
                    format!("{} {}", agent.launch.program, agent.launch.args.join(" "))
                };
                let (badge, color) = if agent.offline {
                    ("Offline demo", look.muted)
                } else if agent.available {
                    ("Installed", look.added)
                } else {
                    ("Not found", look.faint)
                };
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().font_medium().child(agent.label.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .truncate()
                                    .child(cmd),
                            ),
                    )
                    .child(div().text_xs().text_color(color).child(badge))
                    .when(!agent.offline, |row| {
                        let command = auth_command(&agent.id, &agent.launch.program);
                        row.child(
                            Button::new(SharedString::from(format!("auth-{}", agent.id)))
                                .outline()
                                .small()
                                .label("Sign in / Auth")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_auth_terminal(command.clone(), window, cx)
                                })),
                        )
                    })
                    .items_center()
                    .into_any_element()
            })
            .collect();

        let quick_auth = h_flex()
            .gap_2()
            .items_center()
            .child(div().text_xs().text_color(muted).child("Quick sign-in:"))
            .children(QUICK_AUTH.iter().map(|&(label, command)| {
                Button::new(SharedString::from(format!("quick-{label}")))
                    .outline()
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_auth_terminal(command.to_owned(), window, cx)
                    }))
            }));
        let auth_panel = self.auth_terminal.as_ref().map(|(command, terminal)| {
            v_flex()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(look.surface)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(mono.clone())
                                .child(format!("$ {command}")),
                        )
                        .child(
                            Button::new("auth-terminal-close")
                                .ghost()
                                .small()
                                .label("×")
                                .accessibility_label("Close terminal")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.auth_terminal = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().h(px(220.)).w_full().child(terminal.clone()))
        });

        // Built-in providers are the non-offline agents that are not custom.
        let builtin: Vec<&AgentChoice> = self
            .agents
            .iter()
            .filter(|a| !a.offline && !self.custom_providers.iter().any(|c| c.id == a.id))
            .collect();

        let override_form = v_flex()
            .p_3()
            .gap_2()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Pick a provider, then set the binary to run and any extra arguments."),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(builtin.iter().map(|agent| {
                        let id = agent.id.clone();
                        let selected = self.override_provider.as_deref() == Some(id.as_str());
                        let has_override = self
                            .settings
                            .provider_overrides
                            .iter()
                            .any(|o| o.provider_id == id);
                        let label = if has_override {
                            format!("{} •", agent.label)
                        } else {
                            agent.label.clone()
                        };
                        Button::new(SharedString::from(format!("ovr-{id}")))
                            .small()
                            .label(label)
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.outline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_override_provider(&id, window, cx)
                            }))
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.override_path)))
                    .child(div().flex_1().child(Input::new(&self.override_args))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("override-save")
                            .primary()
                            .small()
                            .label("Save override")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_override(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("override-reset")
                            .outline()
                            .small()
                            .label("Reset")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_override(true, window, cx)
                            })),
                    ),
            );

        let custom_rows: Vec<AnyElement> = self
            .custom_providers
            .iter()
            .map(|provider| {
                let id = provider.id.clone();
                let cmd = format!("{} {}", provider.program, provider.args.join(" "));
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(provider.label.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .truncate()
                                    .child(cmd),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("rm-custom-{id}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_custom_provider(&id, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .font_medium()
                                    .child("Available Agents (ACP)"),
                            )
                            .child(
                                Button::new("providers-refresh")
                                    .outline()
                                    .small()
                                    .label("Refresh")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_agents();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(card(&look, agent_rows)),
            )
            .child(section(
                "Interactive Auth Terminal",
                v_flex()
                    .gap_2()
                    .child(quick_auth)
                    .children(auth_panel)
                    .into_any_element(),
            ))
            .child(section(
                "Binary Path Override",
                override_form.into_any_element(),
            ))
            .when(!custom_rows.is_empty(), |this| {
                this.child(section("Custom ACP Providers", card(&look, custom_rows)))
            })
            .child(section(
                "Add Custom ACP Provider",
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(look.radius)
                    .border_1()
                    .border_color(look.border)
                    .bg(look.surface)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.new_label)))
                            .child(div().flex_1().child(Input::new(&self.new_program))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.new_args)))
                            .child(div().w(px(180.)).child(Input::new(&self.new_model)))
                            .child(
                                Button::new("add-custom-provider")
                                    .primary()
                                    .label("Add")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_custom_provider(window, cx)
                                    })),
                            ),
                    )
                    .into_any_element(),
            ))
            .into_any_element()
    }

    fn render_appearance_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let active_preset = ThemePreset::from_id(&self.settings.theme_preset);
        let dark = cx.theme().is_dark();
        let border = look.border;

        let mode_buttons = h_flex()
            .gap_2()
            .child(
                Button::new("mode-light")
                    .small()
                    .icon(IconName::Sun)
                    .label("Light")
                    .when(!dark, |b| b.primary())
                    .when(dark, |b| b.outline())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.settings.dark_mode = false;
                        let preset = ThemePreset::from_id(&this.settings.theme_preset);
                        theme::apply_preset(preset, ThemeMode::Light, Some(window), cx);
                        this.save_settings(cx);
                    })),
            )
            .child(
                Button::new("mode-dark")
                    .small()
                    .icon(IconName::Moon)
                    .label("Dark")
                    .when(dark, |b| b.primary())
                    .when(!dark, |b| b.outline())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.settings.dark_mode = true;
                        let preset = ThemePreset::from_id(&this.settings.theme_preset);
                        theme::apply_preset(preset, ThemeMode::Dark, Some(window), cx);
                        this.save_settings(cx);
                    })),
            );

        let preset_rows = ThemePreset::all()
            .iter()
            .map(|&preset| {
                let selected = preset == active_preset;
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .child(div().flex_1().text_sm().child(preset.label()))
                    .child(
                        Button::new(SharedString::from(format!("preset-{}", preset.id())))
                            .small()
                            .label(if selected { "Active" } else { "Apply" })
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.outline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.settings.theme_preset = preset.id().to_owned();
                                let mode = preset.default_mode();
                                this.settings.dark_mode = mode.is_dark();
                                theme::apply_preset(preset, mode, Some(window), cx);
                                this.save_settings(cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let _ = border;

        let ui_size = self.segmented(
            "ui-font",
            &UI_FONT_SIZES,
            self.settings.font_size,
            |this, size, _, cx| {
                this.settings.font_size = size;
                theme::apply_typography(size, this.settings.mono_font_size, cx);
                this.save_settings(cx);
            },
            cx,
        );
        let mono_size = self.segmented(
            "mono-font",
            &MONO_FONT_SIZES,
            self.settings.mono_font_size,
            |this, size, _, cx| {
                this.settings.mono_font_size = size;
                theme::apply_typography(this.settings.font_size, size, cx);
                this.save_settings(cx);
            },
            cx,
        );
        let chat_width = self.segmented(
            "chat-width",
            &CHAT_WIDTHS,
            self.settings.chat_width,
            |this, w, _, cx| this.set(cx, |s| s.chat_width = w),
            cx,
        );
        let diff = self.segmented(
            "diff-layout",
            &[
                ("Unified", DiffLayout::Unified),
                ("Split", DiffLayout::Split),
            ],
            self.settings.default_diff_layout,
            |this, v, _, cx| this.set(cx, |s| s.default_diff_layout = v),
            cx,
        );

        let color_field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_xs().text_color(look.muted).child(label))
                .child(Input::new(input).small())
        };
        let custom_colors = v_flex()
            .p_3()
            .gap_2()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Hex overrides on top of the active preset. Leave a field blank to keep the preset colour."),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(color_field("Background", &self.color_background))
                    .child(color_field("Sidebar", &self.color_sidebar))
                    .child(color_field("Surface", &self.color_surface)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(color_field("Accent", &self.color_accent))
                    .child(color_field("Text", &self.color_text))
                    .child(div().flex_1()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("colors-apply")
                            .primary()
                            .small()
                            .label("Apply colors")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_colors(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("colors-reset")
                            .outline()
                            .small()
                            .label("Reset colors")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_colors(true, window, cx)
                            })),
                    ),
            )
            .into_any_element();

        v_flex()
            .gap_4()
            .child(section("Color Mode", mode_buttons.into_any_element()))
            .child(section("Zed Theme Presets", card(&look, preset_rows)))
            .child(section("Custom Colors (Hex Override)", custom_colors))
            .child(section(
                "Typography & Layout",
                card(
                    &look,
                    vec![
                        setting_row(&look, "Interface font size", None, ui_size),
                        setting_row(&look, "Mono font size", None, mono_size),
                        setting_row(&look, "Chat column width", None, chat_width),
                        setting_row(&look, "Default diff layout", None, diff),
                    ],
                ),
            ))
            .into_any_element()
    }

    fn render_behavior_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let s = &self.settings;

        let send = self.segmented(
            "send",
            &[
                ("Enter", SendShortcut::Enter),
                ("Cmd+Enter", SendShortcut::CmdEnter),
            ],
            s.send_shortcut,
            |this, v, _, cx| this.set(cx, |s| s.send_shortcut = v),
            cx,
        );
        let streaming = self.segmented(
            "stream",
            &[
                ("Live", StreamingMode::Live),
                ("Paragraphs", StreamingMode::Paragraphs),
                ("On finish", StreamingMode::OnFinish),
            ],
            s.streaming_mode,
            |this, v, _, cx| this.set(cx, |s| s.streaming_mode = v),
            cx,
        );
        let runtime_options: Vec<(&'static str, RuntimeMode)> =
            RuntimeMode::ALL.iter().map(|&m| (m.label(), m)).collect();
        let runtime = self.segmented(
            "runtime",
            &runtime_options,
            s.runtime_mode,
            |this, v, _, cx| this.set(cx, |s| s.runtime_mode = v),
            cx,
        );
        let interaction_options: Vec<(&'static str, InteractionMode)> = InteractionMode::ALL
            .iter()
            .map(|&m| (m.label(), m))
            .collect();
        let interaction = self.segmented(
            "interaction",
            &interaction_options,
            s.interaction_mode,
            |this, v, _, cx| this.set(cx, |s| s.interaction_mode = v),
            cx,
        );
        let slash = self.toggle(
            "slash-menu",
            s.show_slash_menu,
            |s, v| s.show_slash_menu = v,
            cx,
        );
        let queue = self.toggle(
            "queue",
            s.queue_follow_ups,
            |s, v| s.queue_follow_ups = v,
            cx,
        );
        let quit = self.segmented(
            "quit",
            &[
                ("Direct", QuitShortcut::Direct),
                ("Double press", QuitShortcut::DoublePress),
            ],
            s.quit_shortcut,
            |this, v, _, cx| this.set(cx, |s| s.quit_shortcut = v),
            cx,
        );

        card(
            &look,
            vec![
                setting_row(&look, "Send shortcut", None, send),
                setting_row(&look, "Response streaming", None, streaming),
                setting_row(
                    &look,
                    "Default runtime mode",
                    Some(s.runtime_mode.description().into()),
                    runtime,
                ),
                setting_row(&look, "Default interaction mode", None, interaction),
                setting_row(
                    &look,
                    "Show / slash menu",
                    Some("Open the command menu when typing / in the composer".into()),
                    slash,
                ),
                setting_row(
                    &look,
                    "Queue follow-ups",
                    Some("Hold messages sent while the agent is busy".into()),
                    queue,
                ),
                setting_row(&look, "Quit shortcut", None, quit),
            ],
        )
    }

    fn render_threads_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let s = &self.settings;

        let isolation = self.segmented(
            "isolation",
            &[("Git Worktree", true), ("Project Root", false)],
            s.default_worktree,
            |this, v, _, cx| this.set(cx, |s| s.default_worktree = v),
            cx,
        );
        let from_remote = self.toggle(
            "from-remote",
            s.start_worktree_from_remote,
            |s, v| s.start_worktree_from_remote = v,
            cx,
        );
        let confirm_archive = self.toggle(
            "confirm-archive",
            s.confirm_archive,
            |s, v| s.confirm_archive = v,
            cx,
        );
        let confirm_delete = self.toggle(
            "confirm-delete",
            s.confirm_delete,
            |s, v| s.confirm_delete = v,
            cx,
        );
        let density = self.segmented(
            "density",
            &[
                ("Comfortable", SidebarDensity::Comfortable),
                ("Compact", SidebarDensity::Compact),
            ],
            s.sidebar_density,
            |this, v, _, cx| this.set(cx, |s| s.sidebar_density = v),
            cx,
        );
        let order = self.segmented(
            "order",
            &[
                ("Oldest", ProjectOrder::Oldest),
                ("Name", ProjectOrder::Name),
                ("Recent", ProjectOrder::Recent),
            ],
            s.project_order,
            |this, v, _, cx| this.set(cx, |s| s.project_order = v),
            cx,
        );

        v_flex()
            .gap_4()
            .child(card(
                &look,
                vec![
                    setting_row(&look, "New thread isolation", None, isolation),
                    setting_row(
                        &look,
                        "Start worktrees from remote",
                        Some("Branch new worktrees from the remote default branch".into()),
                        from_remote,
                    ),
                    setting_row(&look, "Confirm before archiving", None, confirm_archive),
                    setting_row(&look, "Confirm before deleting", None, confirm_delete),
                    setting_row(&look, "Sidebar density", None, density),
                    setting_row(&look, "Project order", None, order),
                ],
            ))
            .child(section(
                "Custom Thread Title Instructions",
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(look.radius)
                    .border_1()
                    .border_color(look.border)
                    .bg(look.surface)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.title_instructions)))
                            .child(
                                Button::new("save-title-instructions")
                                    .primary()
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let text = read_text(&this.title_instructions, cx);
                                        this.set(cx, |s| s.custom_title_instructions = text);
                                    })),
                            ),
                    )
                    .into_any_element(),
            ))
            .into_any_element()
    }

    fn render_git_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let s = &self.settings;

        let fetch = self.segmented(
            "fetch",
            &[("Off", 0u32), ("60s", 60), ("300s", 300)],
            s.auto_fetch_secs,
            |this, v, _, cx| this.set(cx, |s| s.auto_fetch_secs = v),
            cx,
        );
        let open_pr = self.toggle(
            "open-pr",
            s.open_pr_in_browser,
            |s, v| s.open_pr_in_browser = v,
            cx,
        );
        let cli_badges = h_flex()
            .gap_3()
            .children(self.clis.iter().map(|&(tool, available)| {
                let color = if available { look.added } else { look.faint };
                h_flex()
                    .gap_1()
                    .child(div().text_xs().font_family(look.mono.clone()).child(tool))
                    .child(div().text_xs().text_color(color).child(if available {
                        "Installed"
                    } else {
                        "Not found"
                    }))
            }));

        card(
            &look,
            vec![
                setting_row(
                    &look,
                    "Auto-fetch interval",
                    Some("Run git fetch in the background".into()),
                    fetch,
                ),
                setting_row(
                    &look,
                    "Open PRs in browser",
                    Some("Open a pull request after creating it".into()),
                    open_pr,
                ),
                setting_row(
                    &look,
                    "CLI tools",
                    Some("git for repositories; gh and glab for pull and merge requests".into()),
                    cli_badges,
                ),
            ],
        )
    }

    fn render_notifications_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let s = &self.settings;

        let desktop = h_flex()
            .gap_2()
            .child(
                Button::new("notify-test")
                    .outline()
                    .small()
                    .label("Send test notification")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.settings.desktop_notifications {
                            this.engine
                                .notify_desktop("Tempa", "Notifications are working.");
                            this.status = Some("Test notification sent.".into());
                        } else {
                            this.status = Some("Turn on desktop notifications first.".into());
                        }
                        cx.notify();
                    })),
            )
            .child(self.toggle(
                "notify-desktop",
                s.desktop_notifications,
                |s, v| s.desktop_notifications = v,
                cx,
            ));
        let sound = self.toggle(
            "notify-sound",
            s.notification_sound,
            |s, v| s.notification_sound = v,
            cx,
        );
        let power = self.segmented(
            "power",
            &[
                ("Balanced", PowerProfile::Balanced),
                ("Performance", PowerProfile::Performance),
                ("Battery saver", PowerProfile::BatterySaver),
            ],
            s.power_profile,
            |this, v, _, cx| this.set(cx, |s| s.power_profile = v),
            cx,
        );

        card(
            &look,
            vec![
                setting_row(
                    &look,
                    "Desktop notifications",
                    Some("Notify when a turn finishes or needs approval".into()),
                    desktop,
                ),
                setting_row(&look, "Notification sound", None, sound),
                setting_row(&look, "Power profile", None, power),
            ],
        )
    }

    fn render_integrations_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let muted = look.muted;

        let mcp_rows: Vec<AnyElement> = self
            .settings
            .mcp_servers
            .iter()
            .map(|server| {
                let id = server.id.clone();
                let toggle_id = id.clone();
                let cmd = if server.args.is_empty() {
                    server.command.clone()
                } else {
                    format!("{} {}", server.command, server.args.join(" "))
                };
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(server.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(look.mono.clone())
                                    .text_color(muted)
                                    .truncate()
                                    .child(cmd),
                            ),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("mcp-on-{id}")))
                            .checked(server.enabled)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                let on = *checked;
                                this.set(cx, |s| {
                                    if let Some(m) =
                                        s.mcp_servers.iter_mut().find(|m| m.id == toggle_id)
                                    {
                                        m.enabled = on;
                                    }
                                });
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("mcp-rm-{id}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set(cx, |s| s.mcp_servers.retain(|m| m.id != id));
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        let workflow_rows: Vec<AnyElement> = self
            .settings
            .workflows
            .iter()
            .map(|workflow| {
                let id = workflow.id.clone();
                let toggle_id = id.clone();
                let run_id = id.clone();
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(workflow.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(look.mono.clone())
                                    .text_color(muted)
                                    .truncate()
                                    .child(format!("{}  {}", workflow.trigger, workflow.prompt)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("wf-run-{id}")))
                            .outline()
                            .small()
                            .icon(IconName::ArrowRight)
                            .label("Run")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SettingsEvent::RunWorkflow(run_id.clone()));
                            })),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("wf-on-{id}")))
                            .checked(workflow.enabled)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                let on = *checked;
                                this.set(cx, |s| {
                                    if let Some(w) =
                                        s.workflows.iter_mut().find(|w| w.id == toggle_id)
                                    {
                                        w.enabled = on;
                                    }
                                });
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("wf-rm-{id}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set(cx, |s| s.workflows.retain(|w| w.id != id));
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        let form = |children: Vec<AnyElement>| {
            v_flex()
                .p_3()
                .gap_2()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .children(children)
                .into_any_element()
        };

        v_flex()
            .gap_4()
            .child(section(
                "MCP Servers",
                v_flex()
                    .gap_2()
                    .when(!mcp_rows.is_empty(), |this| {
                        this.child(card(&look, mcp_rows))
                    })
                    .child(form(vec![
                        h_flex()
                            .gap_2()
                            .child(div().w(px(160.)).child(Input::new(&self.mcp_name)))
                            .child(div().flex_1().child(Input::new(&self.mcp_command)))
                            .into_any_element(),
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.mcp_args)))
                            .child(
                                Button::new("mcp-add")
                                    .primary()
                                    .label("Add MCP server")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_mcp_server(window, cx)
                                    })),
                            )
                            .into_any_element(),
                    ]))
                    .into_any_element(),
            ))
            .child(section(
                "Workflows",
                v_flex()
                    .gap_2()
                    .when(!workflow_rows.is_empty(), |this| {
                        this.child(card(&look, workflow_rows))
                    })
                    .child(form(vec![
                        h_flex()
                            .gap_2()
                            .child(div().w(px(160.)).child(Input::new(&self.wf_name)))
                            .child(div().flex_1().child(Input::new(&self.wf_trigger)))
                            .into_any_element(),
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.wf_prompt)))
                            .child(
                                Button::new("wf-add")
                                    .primary()
                                    .label("Add workflow")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_workflow(window, cx)
                                    })),
                            )
                            .into_any_element(),
                    ]))
                    .into_any_element(),
            ))
            .child(section(
                "Issue Trackers",
                form(vec![
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.linear)))
                        .child(div().flex_1().child(Input::new(&self.jira)))
                        .into_any_element(),
                    h_flex()
                        .child(
                            Button::new("trackers-save")
                                .primary()
                                .label("Save")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let linear = read_text(&this.linear, cx);
                                    let jira = read_text(&this.jira, cx);
                                    this.set(cx, |s| {
                                        s.linear_workspace = linear;
                                        s.jira_site = jira;
                                    });
                                })),
                        )
                        .into_any_element(),
                ]),
            ))
            .into_any_element()
    }

    fn render_storage_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let muted = look.muted;

        let about = h_flex()
            .p_3()
            .gap_3()
            .items_center()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(img(theme::logo_image()).size(px(56.)).rounded(px(12.)))
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().text_lg().font_semibold().child("Tempa"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Native Rust + Zed GPUI AI Coding Workspace"),
                    ),
            )
            .into_any_element();

        let stat_row = |label: &'static str, value: String| {
            setting_row(
                &look,
                label,
                None,
                div()
                    .text_xs()
                    .font_family(look.mono.clone())
                    .text_color(muted)
                    .child(value),
            )
        };
        let stat_rows = match &self.stats {
            Some(stats) => vec![
                stat_row("tempa.db", format_bytes(stats.db_bytes)),
                stat_row("Worktrees", stats.worktree_count.to_string()),
                stat_row("Worktree size", format_bytes(stats.worktrees_bytes)),
                stat_row("Data directory", stats.data_dir.display().to_string()),
            ],
            None => vec![stat_row(
                "Storage",
                self.stats_error
                    .as_ref()
                    .map_or_else(|| "Loading…".to_owned(), |e| e.to_string()),
            )],
        };

        let actions = h_flex()
            .gap_2()
            .child(
                Button::new("prune-worktrees")
                    .outline()
                    .small()
                    .label(if self.pruning {
                        "Pruning…"
                    } else {
                        "Prune unused worktrees"
                    })
                    .disabled(self.pruning)
                    .on_click(cx.listener(|this, _, _, cx| this.prune_worktrees(cx))),
            )
            .child(
                Button::new("setup-wizard")
                    .outline()
                    .small()
                    .icon(IconName::Rocket)
                    .label("Setup Wizard")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this.engine.reset_onboarding();
                        cx.emit(SettingsEvent::OpenOnboarding);
                    })),
            )
            .child(
                Button::new("copy-diagnostics")
                    .outline()
                    .small()
                    .icon(IconName::Copy)
                    .label("Copy diagnostics")
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.diagnostics_text()));
                        this.status = Some("Diagnostics copied.".into());
                        cx.notify();
                    })),
            );

        v_flex()
            .gap_4()
            .child(about)
            .child(section("Storage", card(&look, stat_rows)))
            .child(actions)
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let body = match self.tab {
            SettingsTab::Providers => self.render_providers_tab(cx),
            SettingsTab::Appearance => self.render_appearance_tab(cx),
            SettingsTab::Behavior => self.render_behavior_tab(cx),
            SettingsTab::Threads => self.render_threads_tab(cx),
            SettingsTab::Git => self.render_git_tab(cx),
            SettingsTab::Notifications => self.render_notifications_tab(cx),
            SettingsTab::Integrations => self.render_integrations_tab(cx),
            SettingsTab::Storage => self.render_storage_tab(cx),
        };
        let muted = cx.theme().muted_foreground;

        let rail = v_flex()
            .w(px(180.))
            .h_full()
            .flex_none()
            .p_2()
            .gap_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_1()
                    .pb_2()
                    .items_center()
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .accessibility_label("Back to chat")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                    )
                    .child(div().text_sm().font_medium().child("Settings")),
            )
            .children(SettingsTab::ALL.iter().map(|&tab| {
                let selected = self.tab == tab;
                Button::new(SharedString::from(format!("tab-{}", tab.label())))
                    .small()
                    .w_full()
                    .label(tab.label())
                    .when(selected, |b| b.primary())
                    .when(!selected, |b| b.ghost())
                    .on_click(cx.listener(move |this, _, _, cx| this.select_tab(tab, cx)))
            }));

        h_flex().size_full().min_h_0().child(rail).child(
            div()
                .id("settings-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(760.))
                        .mx_auto()
                        .px_5()
                        .py_4()
                        .gap_3()
                        .child(div().text_lg().font_semibold().child(self.tab.label()))
                        .when_some(self.notice.clone(), |this, notice| {
                            this.child(div().text_xs().text_color(palette.removed).child(notice))
                        })
                        .when_some(self.status.clone(), |this, status| {
                            this.child(div().text_xs().text_color(muted).child(status))
                        })
                        .child(body),
                ),
        )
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
    fn auth_commands_map_providers() {
        assert_eq!(auth_command("claude-code", "npx"), "claude");
        assert_eq!(auth_command("agy", "agy"), "agy");
        assert_eq!(auth_command("custom-foo", "/bin/foo"), "/bin/foo");
    }

    #[test]
    fn slugify_collapses_symbols() {
        assert_eq!(slugify("My  Agent!"), "my-agent");
        assert_eq!(slugify("!!!"), "custom-acp");
    }
}
