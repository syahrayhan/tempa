//! Application settings surface (`Cmd+,` / `Ctrl+,`): a navigation rail and a
//! scrollable pane with eight tabs.
//! - **Providers**: ACP agents, Tempa's own provider accounts, agents from the
//!   ACP Registry, per-provider binary overrides, custom providers.
//! - **Appearance**: colour mode, theme presets, typography, chat width, diff layout.
//! - **Behavior**: send shortcut, streaming, default modes, composer toggles.
//! - **Threads & Projects**: isolation, confirmations, sidebar, title prompt.
//! - **Git & PR**: auto-fetch, PR links, CLI availability.
//! - **Notifications & Power**: desktop notifications, sound, power profile.
//! - **Integrations**: MCP servers, workflows, issue trackers.
//! - **Storage & About**: disk use, worktree pruning, diagnostics.

mod providers;
mod registry;
mod tabs;

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputState, TextareaState},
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

use crate::terminal_view::TerminalView;
use crate::theme;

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
    /// The command shown in the terminal header.
    title: SharedString,
    view: Entity<TerminalView>,
    /// Re-probes the provider when the CLI exits. Dropping it unsubscribes.
    _exited: Option<Subscription>,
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
    auth_terminal: Option<AuthTerminal>,
    /// Latest status probe per built-in provider id. A new probe keeps the
    /// previous result (and its CLI path) until it finishes.
    auth: HashMap<String, AuthProbe>,
    /// Probe in flight (or finished) per provider id; replacing one cancels it.
    auth_tasks: HashMap<String, Task<()>>,
    /// Auth key (see `providers::auth_key`) whose sign-out awaits confirmation.
    confirm_signout: Option<String>,
    /// Tempa's own accounts per managed provider id.
    accounts: HashMap<String, Vec<ProviderAccount>>,
    /// Name for the next account added to a managed provider.
    new_account_label: Entity<InputState>,
    /// Auth key of the account whose removal awaits confirmation.
    confirm_remove: Option<String>,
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
    /// Sign-out or account removal in flight (or finished) per auth key.
    signout_tasks: HashMap<String, Task<()>>,
    /// Error text, shown in the error colour.
    notice: Option<SharedString>,
    /// Neutral confirmation text.
    status: Option<SharedString>,
    /// Shows only the provider sign-in (agents, accounts and the auth
    /// terminal), for the onboarding's sign-in step.
    sign_in_only: bool,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(
        engine: Engine,
        current_project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = engine.settings().unwrap_or_default();
        let projects = engine.projects().unwrap_or_default();
        let custom_providers = engine.custom_providers().unwrap_or_default();
        let new_label = new_input(window, cx, "Display name (e.g. My Agent)", "");
        let new_program = new_input(window, cx, "Binary or path (e.g. my-acp)", "");
        let new_args = new_input(window, cx, "Args (e.g. --acp)", "");
        let new_model = new_input(window, cx, "Default model (default)", "");
        let new_account_label = new_input(window, cx, "Account name (optional, e.g. Work)", "");
        let override_path = new_input(window, cx, "Binary path (blank = default)", "");
        let override_args = new_input(window, cx, "Extra args (e.g. --verbose)", "");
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
            auth: HashMap::new(),
            auth_tasks: HashMap::new(),
            confirm_signout: None,
            accounts: HashMap::new(),
            new_account_label,
            confirm_remove: None,
            registry: registry::RegistryState::default(),
            registry_search,
            _registry_search_changed: registry_search_changed,
            color_background,
            color_sidebar,
            color_surface,
            color_accent,
            color_text,
            title_instructions,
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
            signout_tasks: HashMap::new(),
            notice: None,
            status: None,
            sign_in_only: false,
        };
        view.refresh_agents();
        view.probe_all_auth(cx);
        view.open_registry(cx);
        view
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
        self.agents = self.engine.agents();
        self.accounts = tempa_engine::MANAGED_PROVIDERS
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

    fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.status = None;
        match tab {
            SettingsTab::Providers | SettingsTab::Git | SettingsTab::Storage => {
                self.refresh_agents();
            }
            _ => {}
        }
        if tab == SettingsTab::Providers {
            self.probe_all_auth(cx);
            self.open_registry(cx);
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
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        if self.sign_in_only {
            let muted = cx.theme().muted_foreground;
            return v_flex()
                .w_full()
                .gap_3()
                .when_some(self.notice.clone(), |this, notice| {
                    this.child(div().text_xs().text_color(palette.removed).child(notice))
                })
                .when_some(self.status.clone(), |this, status| {
                    this.child(div().text_xs().text_color(muted).child(status))
                })
                .child(self.render_agents_section(cx))
                .child(self.render_auth_terminal_section(cx))
                .into_any_element();
        }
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

        h_flex()
            .size_full()
            .min_h_0()
            .child(rail)
            .child(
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
                                this.child(
                                    div().text_xs().text_color(palette.removed).child(notice),
                                )
                            })
                            .when_some(self.status.clone(), |this, status| {
                                this.child(div().text_xs().text_color(muted).child(status))
                            })
                            .child(body),
                    ),
            )
            .into_any_element()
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
