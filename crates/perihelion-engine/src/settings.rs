//! Persistent application settings, runtime/interaction modes and custom ACP
//! provider configurations stored in the SQLite `kv` table.

use crate::snooze::{SnoozeMark, SnoozePresetSetting};
use perihelion_acp::AgentLaunch;
use perihelion_core::ProjectId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::engine::Engine;
use crate::error::Result;
use crate::schedule::WorkflowSchedule;

const SETTINGS_KEY: &str = "app_settings";
const CUSTOM_PROVIDERS_KEY: &str = "custom_providers";
const SETTINGS_BACKUP_KEY: &str = "app_settings_corrupt_backup";
const PROVIDERS_BACKUP_KEY: &str = "custom_providers_corrupt_backup";

/// How tool permission requests from an agent are handled.
/// Declared from the strictest to the loosest, which is how modes compare.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    /// Prompt the user for every permission request.
    #[default]
    ApprovalRequired,
    /// Automatically approve file edits; prompt for shell/other operations.
    AutoAcceptEdits,
    /// Automatically approve standard agent tool calls.
    Auto,
    /// Automatically approve all permission requests without prompting.
    FullAccess,
}

impl RuntimeMode {
    pub const ALL: &'static [RuntimeMode] = &[
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ];

    pub fn id(self) -> &'static str {
        match self {
            RuntimeMode::ApprovalRequired => "approval-required",
            RuntimeMode::AutoAcceptEdits => "auto-accept-edits",
            RuntimeMode::Auto => "auto",
            RuntimeMode::FullAccess => "full-access",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RuntimeMode::ApprovalRequired => "Supervised",
            RuntimeMode::AutoAcceptEdits => "Auto-accept edits",
            RuntimeMode::Auto => "Auto",
            RuntimeMode::FullAccess => "Full access",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            RuntimeMode::ApprovalRequired => "Ask before commands and file changes.",
            RuntimeMode::AutoAcceptEdits => "Auto-approve edits, ask before other actions.",
            RuntimeMode::Auto => "Supported providers approve routine actions; others still ask.",
            RuntimeMode::FullAccess => "Allow commands and edits without prompts.",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "auto-accept-edits" => RuntimeMode::AutoAcceptEdits,
            "auto" => RuntimeMode::Auto,
            "full-access" => RuntimeMode::FullAccess,
            _ => RuntimeMode::ApprovalRequired,
        }
    }
}

/// Conversation interaction mode (Default vs Plan modes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InteractionMode {
    #[default]
    Default,
    Plan,
}

impl InteractionMode {
    pub const ALL: &'static [InteractionMode] = &[InteractionMode::Default, InteractionMode::Plan];

    pub fn id(self) -> &'static str {
        match self {
            InteractionMode::Default => "default",
            InteractionMode::Plan => "plan",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            InteractionMode::Default => "Default",
            InteractionMode::Plan => "Plan",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "plan" => InteractionMode::Plan,
            _ => InteractionMode::Default,
        }
    }
}

/// Declares a settings enum with a stable kebab-case id, a menu label and
/// `ALL`/`id`/`label`/`from_id`. Unknown ids map to the default variant.
macro_rules! settings_enum {
    ($(#[$meta:meta])* $name:ident { $( $(#[$vm:meta])* $variant:ident => ($id:literal, $label:literal), )+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name {
            $( $(#[$vm])* $variant, )+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$( $name::$variant ),+];

            pub fn id(self) -> &'static str {
                match self { $( $name::$variant => $id, )+ }
            }

            pub fn label(self) -> &'static str {
                match self { $( $name::$variant => $label, )+ }
            }

            pub fn from_id(id: &str) -> Self {
                match id { $( $id => $name::$variant, )+ _ => Self::default() }
            }
        }
    };
}

settings_enum! {
    /// "Time format": how a time of day is written; see [`crate::format_time`].
    TimeFormat {
        #[default]
        System => ("system", "System default"),
        Hour12 => ("12-hour", "12-hour"),
        Hour24 => ("24-hour", "24-hour"),
    }
}

settings_enum! {
    /// "Chat width": how wide messages and the composer may grow.
    ChatWidth {
        #[default]
        Comfortable => ("comfortable", "Comfortable (default)"),
        Wide => ("wide", "Wide"),
        Full => ("full", "Full"),
    }
}

impl ChatWidth {
    /// The widest the column grows, in root ems; `None` for no limit.
    pub fn rems(self) -> Option<f32> {
        match self {
            Self::Comfortable => Some(46.),
            Self::Wide => Some(72.),
            Self::Full => None,
        }
    }

    /// The choice nearest a width in pixels, as older versions saved it.
    pub fn nearest(px: u16) -> Self {
        // Halfway between 46 and 72 rem at the default text size.
        if px > 944 {
            Self::Wide
        } else {
            Self::Comfortable
        }
    }
}

settings_enum! {
    /// "HTML preview width": how wide a page in a reply may grow.
    HtmlPreviewWidth {
        #[default]
        Chat => ("chat", "Match chat (default)"),
        Wide => ("wide", "Wide"),
        Full => ("full", "Full"),
    }
}

settings_enum! {
    /// Which key combination sends the composer message.
    SendShortcut {
        #[default]
        Enter => ("enter", "Enter"),
        CmdEnter => ("cmd-enter", "Cmd+Enter"),
    }
}

settings_enum! {
    /// How streamed assistant text is revealed.
    StreamingMode {
        #[default]
        Live => ("live", "Live"),
        Paragraphs => ("paragraphs", "By paragraph"),
        OnFinish => ("on-finish", "When finished"),
    }
}

settings_enum! {
    /// Default layout of the diff viewer.
    DiffLayout {
        #[default]
        Unified => ("unified", "Unified"),
        Split => ("split", "Split"),
    }
}

settings_enum! {
    /// What the diff panel compares in a chat that has not picked anything else.
    DiffViewScope {
        #[default]
        Branch => ("branch", "Changes"),
        Uncommitted => ("uncommitted", "Uncommitted"),
        LatestTurn => ("latest-turn", "Latest turn"),
    }
}

/// How the diff panel was left, for the next chat that opens it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffView {
    pub scope: DiffViewScope,
    /// The file tree shows beside the diff.
    pub file_tree: bool,
    /// Test files are left out.
    pub hide_tests: bool,
}

/// How the file surface was left, for the next file that opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileViewSettings {
    /// The file tree shows beside an open file.
    pub explorer_open: bool,
    pub explorer_width: u32,
    pub render_markdown: bool,
    pub render_html: bool,
    pub render_table: bool,
    pub render_mermaid: bool,
}

impl Default for FileViewSettings {
    fn default() -> Self {
        Self {
            explorer_open: true,
            explorer_width: 256,
            render_markdown: false,
            render_html: true,
            render_table: true,
            render_mermaid: true,
        }
    }
}

settings_enum! {
    /// Colours of added and removed lines.
    DiffColors {
        #[default]
        RedGreen => ("red-green", "Red & green"),
        BlueOrange => ("blue-orange", "Blue & orange"),
    }
}

settings_enum! {
    /// Sort order of projects in the sidebar.
    ProjectOrder {
        #[default]
        Oldest => ("oldest", "Oldest first"),
        Name => ("name", "Name"),
        Recent => ("recent", "Recently used"),
    }
}

settings_enum! {
    /// Trade-off between speed and energy use.
    PowerProfile {
        #[default]
        Balanced => ("balanced", "Balanced"),
        Performance => ("performance", "Performance"),
        BatterySaver => ("battery-saver", "Battery saver"),
    }
}

settings_enum! {
    /// Where links clicked in chat and terminals open.
    BrowserLinkTarget {
        #[default]
        System => ("system", "Your default browser"),
        App => ("app", "Perihelion"),
    }
}

settings_enum! {
    /// What the address bar searches with when the input is not an address.
    BrowserSearchEngine {
        #[default]
        DuckDuckGo => ("duckduckgo", "DuckDuckGo"),
        Google => ("google", "Google"),
        Bing => ("bing", "Bing"),
        Brave => ("brave", "Brave Search"),
        Kagi => ("kagi", "Kagi"),
        Ecosia => ("ecosia", "Ecosia"),
        Custom => ("custom", "Custom"),
    }
}

settings_enum! {
    /// The color scheme the browser pane tells pages to prefer.
    BrowserAppearance {
        #[default]
        System => ("system", "System"),
        Light => ("light", "Light"),
        Dark => ("dark", "Dark"),
    }
}

settings_enum! {
    /// "Quit shortcut": what the quit keys ask for. The menu always quits at once.
    QuitShortcut {
        Direct => ("direct", "Direct"),
        #[default]
        Hold => ("hold", "Hold"),
        DoublePress => ("double-press", "Double press"),
    }
}

/// A user-configured MCP server: a command (`url` empty) or a remote one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<crate::EnvVar>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    /// The URL speaks the older SSE transport instead of streamable HTTP.
    #[serde(default)]
    pub sse: bool,
    #[serde(default)]
    pub headers: Vec<crate::EnvVar>,
    /// A command server starts with every session, not at its first use.
    #[serde(default)]
    pub eager: bool,
    /// The user's own client for a server's OAuth sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOauthClient>,
    /// The id of the one project that gets this server; `None` for every project.
    pub project: Option<String>,
}

/// A client the user registered with a server themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpOauthClient {
    pub client_id: String,
    /// At most one row, `client_secret`, kept as other secrets are.
    pub client_secret: Vec<crate::EnvVar>,
    /// Where it may sign in, if not the server's own.
    pub issuer: String,
    pub token_endpoint: String,
}

/// A user-defined workflow: a named prompt fired by a trigger (for example a
/// slash command) or on a schedule while the app is open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowConfig {
    pub id: String,
    pub name: String,
    /// Slash command that names the workflow; may be empty for a workflow
    /// that only runs on its schedule.
    #[serde(default)]
    pub trigger: String,
    pub prompt: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// When set, the workflow also runs on this schedule while Perihelion is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<WorkflowSchedule>,
    /// Project a scheduled run starts its thread in. `None` uses the project
    /// open at the time of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

/// Where a workflow's prompt puts the words typed after its trigger. A prompt
/// without it gets them appended on a new paragraph.
pub const WORKFLOW_ARGS: &str = "$ARGUMENTS";

/// `trigger` as the composer matches it: one word, lower case, starting with
/// `/`. Blank stays blank.
pub fn normalize_trigger(trigger: &str) -> String {
    let word = trigger.split_whitespace().next().unwrap_or("");
    let word = word.trim_start_matches('/').to_lowercase();
    if word.is_empty() {
        String::new()
    } else {
        format!("/{word}")
    }
}

impl WorkflowConfig {
    /// The slash command that runs this workflow from the composer, when it
    /// is enabled and has one.
    pub fn slash(&self) -> Option<String> {
        let trigger = normalize_trigger(&self.trigger);
        (self.enabled && !trigger.is_empty()).then_some(trigger)
    }

    /// The prompt with `args` filled in where [`WORKFLOW_ARGS`] stands, or
    /// added after it.
    pub fn expand(&self, args: &str) -> String {
        let args = args.trim();
        if self.prompt.contains(WORKFLOW_ARGS) {
            return self.prompt.replace(WORKFLOW_ARGS, args).trim().to_string();
        }
        if args.is_empty() {
            self.prompt.clone()
        } else {
            format!("{}\n\n{args}", self.prompt.trim_end())
        }
    }
}

/// The enabled workflow whose trigger `text` starts with, and the words after
/// it. The trigger has to be a whole word.
pub fn match_workflow<'a>(
    workflows: &'a [WorkflowConfig],
    text: &str,
) -> Option<(&'a WorkflowConfig, String)> {
    let text = text.trim();
    let (name, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let name = name.to_lowercase();
    if !name.starts_with('/') {
        return None;
    }
    workflows
        .iter()
        .find(|workflow| workflow.slash().as_deref() == Some(name.as_str()))
        .map(|workflow| (workflow, args.trim().to_string()))
}

/// The enabled workflows whose trigger `text` could still become: one word
/// starting with `/`.
pub fn workflows_matching<'a>(
    workflows: &'a [WorkflowConfig],
    text: &str,
) -> Vec<&'a WorkflowConfig> {
    let typed = text.trim().to_lowercase();
    if !typed.starts_with('/') || typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    workflows
        .iter()
        .filter(|workflow| {
            workflow
                .slash()
                .is_some_and(|slash| slash.starts_with(&typed))
        })
        .collect()
}

/// What only one instance has, by provider scope.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceSettings {
    /// Switched off: not offered, probed or updated. What it has stays.
    pub off: bool,
    /// The user's name for it; `None` is the default one.
    pub name: Option<String>,
    /// Model ids the picker leaves out.
    pub hidden_models: Vec<String>,
    /// Model ids in the user's order; others follow as the agent lists them.
    pub model_order: Vec<String>,
    /// The user's names for the models they added, by id.
    pub model_names: BTreeMap<String, String>,
    /// Its sign-in and limits are not read, though its agent's may be.
    pub usage_off: bool,
}

/// Overrides the launch of a built-in provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOverride {
    pub provider_id: String,
    /// Replaces the preset's program when set and not blank.
    pub binary_path: Option<String>,
    /// Appended after the preset's own arguments.
    #[serde(default)]
    pub extra_args: Vec<String>,
}

/// User-defined ACP provider configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomProviderConfig {
    pub id: String,
    pub label: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default = "default_model_name")]
    pub default_model: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Set when the provider was added from the ACP Registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<crate::registry::RegistryInstall>,
}

fn default_model_name() -> String {
    "default".to_owned()
}

/// A value of the wrong shape is its default, not the end of all settings.
pub(crate) fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// An item of the wrong shape is dropped alone, and the rest of the list stays.
fn good_items<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let items: Vec<serde_json::Value> = or_default(deserializer)?;
    Ok(items
        .into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect())
}

/// [`good_items`] for a list that may not be there at all: one that is, damaged
/// or not, stays a list of its own and gives way to no other.
pub(crate) fn own_items<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => None,
        serde_json::Value::Array(items) => Some(
            (items.into_iter())
                .filter_map(|item| serde_json::from_value(item).ok())
                .collect(),
        ),
        _ => Some(Vec::new()),
    })
}

/// An entry that is no text is dropped alone, and the rest of the map stays.
fn text_entries<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let map: BTreeMap<String, serde_json::Value> = or_default(deserializer)?;
    Ok(map
        .into_iter()
        .filter_map(|(key, value)| Some((key, value.as_str()?.to_owned())))
        .collect())
}

fn default_true() -> bool {
    true
}

impl CustomProviderConfig {
    pub fn to_launch(&self) -> AgentLaunch {
        AgentLaunch {
            name: self.label.clone(),
            program: self.program.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            env_remove: Vec::new(),
        }
    }
}

/// Hex overrides from older versions, kept only so they can be moved into a
/// custom theme.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomThemeColors {
    pub background: String,
    pub sidebar: String,
    pub surface: String,
    pub accent: String,
    pub foreground: String,
}

/// Settings holding this text fail to save, to test what a failed save leaves.
#[cfg(test)]
pub(crate) const FAIL_SETTINGS_WRITE: &str = "fail-this-settings-write";

/// Settings to save when `ours` was edited from `base` while something else
/// may have saved `current` meanwhile: each field changed in `ours` wins, and
/// every other field keeps its value in `current`, so two places that save
/// settings don't undo each other's changes.
pub fn merge_settings(
    base: &AppSettings,
    ours: &AppSettings,
    current: &AppSettings,
) -> AppSettings {
    let (Ok(serde_json::Value::Object(base_map)), Ok(serde_json::Value::Object(our_map))) =
        (serde_json::to_value(base), serde_json::to_value(ours))
    else {
        return ours.clone();
    };
    let Ok(serde_json::Value::Object(mut merged)) = serde_json::to_value(current) else {
        return ours.clone();
    };
    for (key, value) in our_map {
        // Only the engine's own methods write these, together with their
        // secrets: a whole copy would bring back what was removed meanwhile.
        if key == "mcp_servers"
            || key == "provider_env"
            || key == "text_generators"
            || key == "github_tokens"
            || key == "secret_provider"
            || key == "otlp"
            || key == "github_logins"
            || key == "bitbucket"
        {
            continue;
        }
        if base_map.get(&key) != Some(&value) {
            merged.insert(key, value);
        }
    }
    // The dictation services are the engine's too; the rest of `voice` is not.
    if let Some(services) = serde_json::to_value(&current.voice.services).ok()
        && let Some(voice) = merged.get_mut("voice")
    {
        voice["services"] = services;
    }
    serde_json::from_value(serde_json::Value::Object(merged)).unwrap_or_else(|_| current.clone())
}

impl AppSettings {
    /// The search URL for the chosen engine, `%s` standing for the query. An
    /// unusable custom URL falls back to DuckDuckGo.
    pub fn search_url_template(&self) -> &str {
        const DUCKDUCKGO: &str = "https://duckduckgo.com/?q=%s";
        match self.browser_search_engine {
            BrowserSearchEngine::DuckDuckGo => DUCKDUCKGO,
            BrowserSearchEngine::Google => "https://www.google.com/search?q=%s",
            BrowserSearchEngine::Bing => "https://www.bing.com/search?q=%s",
            BrowserSearchEngine::Brave => "https://search.brave.com/search?q=%s",
            BrowserSearchEngine::Kagi => "https://kagi.com/search?q=%s",
            BrowserSearchEngine::Ecosia => "https://www.ecosia.org/search?q=%s",
            BrowserSearchEngine::Custom => {
                let custom = self.browser_search_url.trim();
                if crate::browser::is_search_template(custom) {
                    custom
                } else {
                    DUCKDUCKGO
                }
            }
        }
    }

    /// The chosen terminal shell, when it names an installed executable. A
    /// relative path is refused: the terminal would run it from its own folder.
    pub fn terminal_shell_program(&self) -> Option<PathBuf> {
        installed_shell(&self.terminal_shell)
    }

    /// The shell of a new terminal whose project names none: "Terminal shell",
    /// else `environment` (`PERIHELION_TERMINAL_SHELL`), else the login shell.
    pub fn new_terminal_shell(&self, environment: Option<&str>) -> Option<PathBuf> {
        self.terminal_shell_program()
            .or_else(|| installed_shell(environment?))
    }
}

fn installed_shell(name: &str) -> Option<PathBuf> {
    let name = name.trim();
    (!name.is_empty())
        .then(|| perihelion_acp::resolve_program_nowait(name))
        .flatten()
        .filter(|path| path.is_absolute())
}

/// Which releases of Perihelion to be told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateTrack {
    Stable,
    Nightly,
}

/// Application-wide user preferences persisted in SQLite `kv`. Every field
/// falls back to its default, so older saved JSON still loads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    // Appearance
    /// The theme for both appearances: a preset id or `custom:<id>`.
    pub theme_preset: String,
    /// A theme for the light appearance only, over `theme_preset`.
    pub theme_light: Option<String>,
    /// A theme for the dark appearance only, over `theme_preset`.
    pub theme_dark: Option<String>,
    pub dark_mode: bool,
    /// Keep `dark_mode` matching the system's light or dark mode.
    pub follow_system_appearance: bool,
    /// Font families; blank keeps the platform's.
    pub ui_font: String,
    pub prompt_font: String,
    pub code_font: String,
    pub terminal_font: String,
    /// Prompt and terminal take their own families rather than the interface
    /// and code ones.
    pub separate_fonts: bool,
    /// Wrap long lines in code blocks, diffs and file previews.
    pub word_wrap: bool,
    /// Typeset LaTeX in replies and Markdown previews.
    pub render_math: bool,
    /// Dictation and reading replies aloud.
    pub voice: crate::voice::VoiceSettings,
    /// Pictures of other windows, taken by a shortcut. Off by default.
    pub snap_shot: crate::snapshots::SnapShotSettings,
    /// File name, in the data folder, of the image behind the conversation.
    pub background_image: Option<String>,
    pub font_size: u16,
    pub mono_font_size: u16,
    /// True forces reduced motion in Perihelion only. False follows platform preferences.
    pub always_reduce_motion: bool,
    /// How long panels take to open and close, in milliseconds. 0: at once.
    pub panel_animation_ms: u16,
    /// Contrast of text and lines, in percent (50 to 200), as T3 Code has it.
    pub appearance_contrast: u16,
    /// The composer's text size in pixels, used with "Separate fonts" on.
    pub prompt_font_size: u16,
    /// The terminal's text size in pixels, used with "Separate fonts" on.
    pub terminal_font_size: u16,
    #[serde(deserialize_with = "or_default")]
    pub time_format: TimeFormat,
    #[serde(deserialize_with = "or_default")]
    pub message_width: ChatWidth,
    #[serde(deserialize_with = "or_default")]
    pub html_preview_width: HtmlPreviewWidth,
    /// One right panel width for every chat.
    pub shared_panel_width: bool,
    /// Limits read "used" and fill up, instead of "left" and drain.
    pub show_usage_consumed: bool,
    /// Keep the workspace and branch line under the composer of a started thread.
    pub composer_context: bool,
    /// The effort in the composer as bars rather than its name.
    pub effort_bars: bool,
    pub default_diff_layout: DiffLayout,
    pub diff_view: DiffView,
    pub file_view: FileViewSettings,
    pub diff_colors: DiffColors,
    /// Leave whitespace-only edits out of the diff pane until its toggle says otherwise.
    pub diff_ignore_whitespace: bool,
    /// Files in the diff pane start collapsed to their headers.
    pub diff_files_collapsed: bool,
    /// Show the commit and push row under the diff pane.
    pub show_git_actions: bool,
    /// Open the changes panel when a turn finishes with changes.
    pub open_changes_proactively: bool,
    pub custom_theme_colors: CustomThemeColors,
    // Behavior
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub send_shortcut: SendShortcut,
    pub streaming_mode: StreamingMode,
    /// "Tool calls in chat".
    pub tool_calls: crate::ToolCallVisibility,
    pub screen_reader_announcements: crate::ScreenReaderAnnouncements,
    /// Start the window title with the open chat's status.
    pub screen_reader_window_title: bool,
    /// Open a chat with its last message at the top, not at its end.
    pub open_threads_at_last_message: bool,
    pub quit_shortcut: QuitShortcut,
    /// Executable name or full path of the shell for new terminals, without
    /// arguments. Blank, or not found, uses the login shell. A project's own
    /// shell choice wins.
    pub terminal_shell: String,
    // Devices
    /// "Use devices": Perihelion may install and run the device hub.
    pub use_devices: bool,
    /// "Agents can use devices".
    pub agent_device_access: bool,
    /// The first-time setup was finished.
    pub devices_set_up: bool,
    // Browser
    /// Page zoom in percent the browser pane starts with.
    pub browser_zoom: u16,
    pub browser_appearance: BrowserAppearance,
    pub browser_link_target: BrowserLinkTarget,
    pub browser_search_engine: BrowserSearchEngine,
    /// The template for [`BrowserSearchEngine::Custom`], `%s` standing for
    /// the query. Kept when another engine is chosen.
    pub browser_search_url: String,
    pub browser_viewport: crate::browser::BrowserViewport,
    /// Profiles the user added beside Default and Incognito.
    pub browser_profiles: Vec<crate::BrowserProfile>,
    /// The profile new pages open in.
    pub browser_default_profile: String,
    /// Most frames a second a browser recording takes: 30 or 60.
    pub browser_recording_frame_rate: u16,
    /// Draw pressed keys into new recordings.
    pub browser_recording_show_keys: bool,
    /// Draw mouse presses into new recordings.
    pub browser_recording_show_mouse: bool,
    /// Whether agents may drive Perihelion's browser; a project can override it.
    pub agent_browser_access: bool,
    /// Float a browser an agent opens, and the panel's browser as it closes.
    pub browser_auto_float: bool,
    /// Desktop action ID → portable chord. A null value unassigns; absent uses the default.
    pub keybindings: BTreeMap<String, Option<String>>,
    pub show_slash_menu: bool,
    /// "Open file links in": the side panel, else a dialog over the chat.
    pub open_file_links_in_panel: bool,
    /// "Open subagents and side chats in": the main view, else the side panel.
    pub open_side_threads_in_main: bool,
    /// Thread groups (beta) are offered and listed in the sidebar.
    pub thread_groups_enabled: bool,
    /// A group and its chats are tinted with the group's color.
    pub thread_group_tint: bool,
    /// Which group headings were opened or closed, by list and group. One not
    /// named is as its list starts it.
    pub thread_group_open: BTreeMap<String, bool>,
    /// Offer skills in the `/` menu too; `$` always does.
    pub show_skills_in_slash_menu: bool,
    /// Scale attached pictures to at most 2000px on the longest edge.
    pub resize_image_attachments: bool,
    /// "Follow-up behavior": a message sent while the agent works waits for
    /// the turn ("Queue"), else it stops the turn and goes now ("Steer").
    pub queue_follow_ups: bool,
    /// Ask an agent that can predict the next message to do so after a turn.
    pub suggest_next_prompt: bool,
    /// Carry lists, quotes and code blocks over new lines, and style Markdown.
    pub rich_text_composer: bool,
    /// Keep unsent editor text and a reply quote on this device across restarts.
    pub recover_composer_drafts: bool,
    /// Run `scripts.check` from `perihelion.json` after a turn that changed files.
    pub check_after_turn: bool,
    /// Send "continue" by itself once a usage or rate limit that stopped a
    /// turn has reset (while Perihelion is open).
    pub resume_after_limit: bool,
    /// Snooze a chat that stopped on a limit until the limit resets.
    pub snooze_until_limit_reset: bool,
    /// Continue, at launch, the turns that were cut off because Perihelion closed
    /// mid-run. Off: the chat offers a Continue button instead.
    pub continue_interrupted_turns: bool,
    // Models
    pub default_provider_id: Option<String>,
    pub default_model_id: Option<String>,
    /// What a new chat starts on while the default model's provider is out
    /// of usage.
    pub fallback_model: Option<crate::TaskAgent>,
    pub favorite_models: Vec<String>,
    // Thread details card
    /// Whether the card shows beside the chat when there is room.
    pub show_details: bool,
    /// Ids of the card's items the user hid.
    pub hidden_details: Vec<String>,
    /// The editor "Open in editor" starts, by its label.
    pub preferred_editor: Option<String>,
    // Threads & projects
    /// Where new threads start; `None` leaves it to `perihelion.json`, then a
    /// worktree.
    #[serde(rename = "new_thread_worktree")]
    pub default_worktree: Option<bool>,
    /// How new worktrees fill submodules; `None` leaves it to `perihelion.json`.
    #[serde(deserialize_with = "or_default")]
    pub worktree_submodules: Option<crate::Submodules>,
    /// Folder for new worktrees; blank keeps the one in Perihelion's data.
    pub worktrees_dir: String,
    /// Clone a new worktree's unchanged files copy-on-write (macOS).
    pub fast_worktree_checkout: bool,
    /// The warning at the top of Settings, Labs was dismissed.
    pub labs_warning_accepted: bool,
    /// Threads in project folders take a second line.
    pub two_line_folder_rows: bool,
    /// E-mail addresses, IP addresses and API keys are painted over on screen.
    pub broadcast_mode: bool,
    /// Remove what old tool calls carried once the database passes 1 GiB.
    pub delete_old_tool_calls: bool,
    /// When idle Claude chats are compacted, and what single accounts do
    /// instead, keyed by provider scope.
    pub idle_compaction: crate::IdleCompaction,
    pub account_idle_compaction: BTreeMap<String, crate::IdleCompaction>,
    pub confirm_archive: bool,
    /// "Unpin confirmation".
    pub confirm_unpin: bool,
    pub confirm_delete: bool,
    /// Ask before a terminal tab closes and ends what runs in it.
    pub confirm_terminal_close: bool,
    pub custom_title_instructions: String,
    /// The accent colour of each account, `#rrggbb` by `provider@account`.
    #[serde(deserialize_with = "text_entries")]
    pub account_colors: BTreeMap<String, String>,
    /// Optional sidebar links the user turned off: `pullRequests`, `usage`.
    #[serde(deserialize_with = "or_default")]
    pub hidden_navigation: Vec<String>,
    /// Who writes titles, branch names, commits and pull requests, and how.
    pub text_generation: crate::TextGenerationSettings,
    /// "Review guides": pull requests get a Guide tab, written by an agent.
    pub review_guides: bool,
    /// The Claude or Codex choice that writes them; `None` follows the source control writer
    /// model. Only [`crate::TextModel::Agent`] is ever used.
    pub review_guide_model: Option<crate::TextModel>,
    /// What to dwell on or skip, added to the guide's prompt.
    pub review_guide_instructions: String,
    /// Model APIs added for that; see [`Engine::add_text_generator`].
    pub text_generators: Vec<crate::TextGenerator>,
    /// What the sidebar's rows show; read it with [`crate::RowLayout::resolve`].
    #[serde(deserialize_with = "or_default")]
    pub sidebar_row_layout: crate::StoredRowLayout,
    pub project_order: ProjectOrder,
    pub pinned_threads: Vec<String>,
    pub snoozed_threads: Vec<String>,
    /// Where each dragged chat sorts in Active and Settled; see
    /// [`crate::order_key`]. Others sort by their last change.
    pub thread_keys: BTreeMap<String, i64>,
    /// When each snoozed chat wakes.
    pub snooze_marks: BTreeMap<String, SnoozeMark>,
    /// The timed choices of the snooze menu.
    #[serde(deserialize_with = "crate::snooze::stored_snooze_presets")]
    pub snooze_presets: Vec<SnoozePresetSetting>,
    /// The last time each chat was settled or un-settled by hand; see
    /// [`is_settled`].
    pub settle_marks: BTreeMap<String, SettleMark>,
    /// Chats that never settle by themselves.
    pub keep_active: Vec<String>,
    /// The merged or closed pull request that last settled each chat, so one
    /// brought back stays back.
    pub settled_prs: BTreeMap<String, u64>,
    /// Days without activity after which a chat settles by itself; 0 disables.
    pub auto_settle_days: u32,
    /// Settle a chat when its pull request merges; a closed one always does.
    pub auto_settle_merged: bool,
    /// Quiet days do not settle a chat with a pull request.
    pub settle_keep_pr: bool,
    /// Where "Add project" clones to; empty means the home folder.
    pub add_project_base: String,
    /// Clones go to `<host>/<owner>/<repo>` under it, like ghq.
    pub clone_into_host_folders: bool,
    /// Keep a clean default branch current after a fetch; a project may say
    /// otherwise.
    pub auto_pull: bool,
    /// "merge", "squash" or "rebase" for new pull requests; empty reuses the
    /// last one picked.
    pub merge_method: String,
    /// Collect running chats in a "Working" section of the sidebar.
    pub working_section: bool,
    /// List chats under collapsible project folders instead of one flat list.
    pub project_folders: bool,
    // Git & PR
    pub start_worktree_from_remote: bool,
    /// Seconds between automatic `git fetch` runs; 0 disables, `None` is the
    /// power profile's.
    pub auto_fetch_secs: Option<u32>,
    pub open_pr_in_browser: bool,
    /// Saved views of the pull request list's filter and sort.
    #[serde(deserialize_with = "good_items")]
    pub pull_request_views: Vec<crate::pr_views::SavedPrView>,
    /// What the "Pull requests" page was last narrowed to and ordered by.
    #[serde(deserialize_with = "or_default")]
    pub pull_request_filter: crate::pr_views::PrListFilter,
    /// The same for the "Issues" page, and its saved views.
    #[serde(deserialize_with = "or_default")]
    pub issue_filter: crate::pr_views::IssueListFilter,
    #[serde(deserialize_with = "good_items")]
    pub issue_views: Vec<crate::pr_views::SavedIssueView>,
    /// Leave agent co-author and "generated by" lines out of merge and squash messages.
    pub remove_agent_credits_on_merge: bool,
    /// A clicked pull request, issue or commit link opens in Perihelion, not on its host.
    pub pull_request_links_open_in_app: bool,
    /// Beta: a chat can be followed in a window of its own.
    pub thread_popout_windows: bool,
    /// Archive a worktree chat, and remove its clean worktree, once its pull
    /// request has merged.
    pub archive_merged_chats: bool,
    /// Allow and deny rules for agent permission requests, one per line; see
    /// [`crate::parse_permission_rules`].
    pub permission_rules: String,
    // Notifications & power
    /// "Thread notifications": system notifications, and/or a sound.
    pub desktop_notifications: bool,
    pub notify_on_completed: bool,
    pub notify_on_approval: bool,
    pub notify_on_failed: bool,
    pub notification_sound: bool,
    /// Chosen in an older version: no sound either while Perihelion is in front.
    /// Settings shows it only to turn it off.
    pub notify_only_in_background: bool,
    /// "In-app notifications": a toast about another chat while the app has focus.
    pub in_app_notifications: bool,
    pub power_profile: PowerProfile,
    /// Advanced background choices; `None` is the power profile's. See
    /// [`crate::Background`].
    pub provider_health_secs: Option<u32>,
    pub pause_when_locked: Option<bool>,
    pub pause_when_low_power: Option<bool>,
    pub pause_when_on_battery: Option<bool>,
    /// Hold the system's sleep inhibitor while agents work.
    pub keep_awake: bool,
    // Integrations
    /// Ask which agent CLIs have a newer release. Never installs by itself.
    pub check_provider_releases: bool,
    /// Install those releases too, when no agent is at work.
    pub auto_update_providers: bool,
    /// Ask GitHub whether a newer Perihelion was published.
    pub check_app_updates: bool,
    /// The releases to follow; `None` follows the running build.
    pub update_track: Option<UpdateTrack>,
    /// Rules that free disk space; all off unless turned on.
    pub cleanup: crate::CleanupRules,
    pub provider_overrides: Vec<ProviderOverride>,
    /// Environment variables per provider id; see [`Engine::set_provider_env`].
    pub provider_env: BTreeMap<String, Vec<crate::EnvVar>>,
    /// One row per GitHub host with a saved token; see [`Engine::set_github_token`].
    pub github_tokens: Vec<crate::EnvVar>,
    /// The 1Password account `op://` references are read from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_provider: Option<crate::SecretProvider>,
    /// The managed policy keeps provider launch settings out; never saved.
    #[serde(skip)]
    pub managed_launch: bool,
    /// Where the local diagnostics are also sent; see [`Engine::set_otlp_export`].
    pub otlp: crate::diagnostics::OtlpExport,
    /// The `gh` logins chosen per host; see [`Engine::set_github_login`].
    pub github_logins: BTreeMap<String, perihelion_git::HostLogins>,
    /// What Settings hold for Bitbucket, the tokens in the secret store; see
    /// [`Engine::set_sign_in`].
    pub bitbucket: Vec<crate::EnvVar>,
    /// Source hosts switched off in Settings; see [`Engine::apply_source_hosts`].
    pub source_hosts_off: Vec<perihelion_git::PrHost>,
    /// Per provider scope; see [`Engine::set_instance`].
    pub instances: BTreeMap<String, InstanceSettings>,
    /// Model ids the user added per provider id.
    pub custom_models: BTreeMap<String, Vec<String>>,
    /// Tokens at which Claude compacts a conversation by itself; `None` keeps
    /// the agent's default.
    pub claude_auto_compact_window: Option<u32>,
    /// Skill names left out of the pickers.
    pub hidden_skills: Vec<String>,
    /// Skills switched off for Claude, Codex and OpenCode, by their exact name.
    pub disabled_skills: Vec<String>,
    /// The actions of every project that has no list of its own.
    #[serde(deserialize_with = "good_items")]
    pub project_actions: Vec<crate::ProjectAction>,
    pub mcp_servers: Vec<McpServerConfig>,
    /// MCP servers whose sign-in notice the user closed.
    pub dismissed_mcp_sign_ins: Vec<String>,
    /// Hand agents Perihelion's own MCP server, which searches and reads earlier
    /// Perihelion chats in every project. Off unless the user turns it on, since
    /// an agent in one project could then read chats from another.
    pub share_chats_with_agents: bool,
    /// Let agents start Perihelion chats in their own project, message them and
    /// wait for their replies through Perihelion's MCP server. Off unless the user
    /// turns it on, since each such message starts an agent turn.
    pub agents_manage_chats: bool,
    pub workflows: Vec<WorkflowConfig>,
    pub linear_workspace: String,
    pub jira_site: String,
    // Onboarding
    pub onboarding_completed: bool,
    /// Which histories the Usage page may read, and how it prices them.
    pub usage: crate::usage::UsageSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme_preset: "perihelion".to_owned(),
            theme_light: None,
            theme_dark: None,
            dark_mode: true,
            follow_system_appearance: true,
            ui_font: String::new(),
            prompt_font: String::new(),
            code_font: String::new(),
            terminal_font: String::new(),
            separate_fonts: false,
            word_wrap: true,
            render_math: false,
            voice: Default::default(),
            snap_shot: Default::default(),
            background_image: None,
            font_size: 16,
            mono_font_size: 13,
            always_reduce_motion: false,
            panel_animation_ms: 0,
            appearance_contrast: 100,
            prompt_font_size: 14,
            terminal_font_size: 12,
            time_format: TimeFormat::default(),
            message_width: ChatWidth::Comfortable,
            html_preview_width: HtmlPreviewWidth::Chat,
            shared_panel_width: false,
            show_usage_consumed: false,
            composer_context: false,
            effort_bars: false,
            default_diff_layout: DiffLayout::default(),
            diff_view: DiffView::default(),
            file_view: FileViewSettings::default(),
            diff_colors: DiffColors::default(),
            diff_ignore_whitespace: true,
            diff_files_collapsed: true,
            show_git_actions: false,
            open_changes_proactively: false,
            custom_theme_colors: CustomThemeColors::default(),
            runtime_mode: RuntimeMode::default(),
            interaction_mode: InteractionMode::default(),
            send_shortcut: SendShortcut::default(),
            streaming_mode: StreamingMode::default(),
            tool_calls: Default::default(),
            screen_reader_announcements: Default::default(),
            screen_reader_window_title: false,
            open_threads_at_last_message: false,
            quit_shortcut: QuitShortcut::default(),
            terminal_shell: String::new(),
            use_devices: false,
            agent_device_access: false,
            devices_set_up: false,
            browser_zoom: 100,
            browser_appearance: BrowserAppearance::default(),
            browser_link_target: BrowserLinkTarget::default(),
            browser_search_engine: BrowserSearchEngine::default(),
            browser_search_url: String::new(),
            browser_viewport: Default::default(),
            browser_profiles: Vec::new(),
            browser_default_profile: crate::DEFAULT_PROFILE.into(),
            browser_recording_frame_rate: 30,
            browser_recording_show_keys: false,
            browser_recording_show_mouse: false,
            agent_browser_access: true,
            browser_auto_float: true,
            keybindings: BTreeMap::new(),
            show_slash_menu: true,
            open_file_links_in_panel: false,
            open_side_threads_in_main: false,
            thread_groups_enabled: false,
            thread_group_tint: false,
            thread_group_open: BTreeMap::new(),
            show_skills_in_slash_menu: true,
            resize_image_attachments: true,
            queue_follow_ups: false,
            suggest_next_prompt: true,
            rich_text_composer: true,
            recover_composer_drafts: false,
            check_after_turn: true,
            resume_after_limit: true,
            snooze_until_limit_reset: false,
            continue_interrupted_turns: false,
            default_provider_id: None,
            default_model_id: None,
            fallback_model: None,
            favorite_models: Vec::new(),
            show_details: true,
            hidden_details: Vec::new(),
            preferred_editor: None,
            default_worktree: None,
            worktree_submodules: None,
            worktrees_dir: String::new(),
            fast_worktree_checkout: false,
            labs_warning_accepted: false,
            two_line_folder_rows: false,
            broadcast_mode: false,
            delete_old_tool_calls: false,
            idle_compaction: Default::default(),
            account_idle_compaction: BTreeMap::new(),
            confirm_archive: false,
            confirm_unpin: false,
            confirm_delete: true,
            confirm_terminal_close: true,
            custom_title_instructions: String::new(),
            review_guides: false,
            review_guide_model: None,
            review_guide_instructions: String::new(),
            account_colors: BTreeMap::new(),
            hidden_navigation: Vec::new(),
            text_generation: Default::default(),
            text_generators: Vec::new(),
            sidebar_row_layout: Default::default(),
            project_order: ProjectOrder::default(),
            pinned_threads: Vec::new(),
            snoozed_threads: Vec::new(),
            thread_keys: BTreeMap::new(),
            snooze_marks: BTreeMap::new(),
            snooze_presets: crate::snooze::default_snooze_presets(),
            settle_marks: BTreeMap::new(),
            keep_active: Vec::new(),
            settled_prs: BTreeMap::new(),
            auto_settle_days: 7,
            auto_settle_merged: true,
            settle_keep_pr: false,
            add_project_base: String::new(),
            clone_into_host_folders: false,
            auto_pull: false,
            merge_method: String::new(),
            working_section: true,
            project_folders: false,
            start_worktree_from_remote: true,
            auto_fetch_secs: None,
            open_pr_in_browser: true,
            pull_request_views: Vec::new(),
            pull_request_filter: Default::default(),
            issue_filter: Default::default(),
            issue_views: Vec::new(),
            remove_agent_credits_on_merge: false,
            pull_request_links_open_in_app: true,
            thread_popout_windows: false,
            archive_merged_chats: false,
            permission_rules: String::new(),
            desktop_notifications: false,
            notify_on_completed: true,
            notify_on_approval: true,
            notify_on_failed: true,
            notification_sound: false,
            notify_only_in_background: false,
            in_app_notifications: false,
            power_profile: PowerProfile::default(),
            check_provider_releases: true,
            auto_update_providers: false,
            check_app_updates: true,
            update_track: None,
            provider_health_secs: None,
            pause_when_locked: None,
            pause_when_low_power: None,
            pause_when_on_battery: None,
            keep_awake: true,
            cleanup: Default::default(),
            provider_overrides: Vec::new(),
            provider_env: BTreeMap::new(),
            github_tokens: Vec::new(),
            secret_provider: None,
            managed_launch: false,
            otlp: Default::default(),
            github_logins: BTreeMap::new(),
            bitbucket: Vec::new(),
            source_hosts_off: Vec::new(),
            instances: BTreeMap::new(),
            custom_models: BTreeMap::new(),
            claude_auto_compact_window: None,
            hidden_skills: Vec::new(),
            disabled_skills: Vec::new(),
            project_actions: Vec::new(),
            mcp_servers: Vec::new(),
            dismissed_mcp_sign_ins: Vec::new(),
            share_chats_with_agents: false,
            agents_manage_chats: false,
            workflows: Vec::new(),
            linear_workspace: String::new(),
            jira_site: String::new(),
            onboarding_completed: false,
            usage: Default::default(),
        }
    }
}

/// A chat the user settled (`true`) or brought back (`false`), and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettleMark {
    pub settled: bool,
    pub at: i64,
}

/// Whether `thread` belongs in the sidebar's Settled section: settled by hand
/// with nothing new since, or quiet for `auto_days`. A chat that is working or
/// waits on the user is never settled.
pub fn is_settled(
    thread: &perihelion_core::Thread,
    mark: Option<SettleMark>,
    auto_days: u32,
    now: i64,
) -> bool {
    use perihelion_core::ThreadStatus;
    if matches!(
        thread.status,
        ThreadStatus::Running | ThreadStatus::NeedsApproval
    ) {
        return false;
    }
    let mark = mark.filter(|mark| mark.at >= thread.updated_at);
    if mark.is_some_and(|mark| mark.settled) {
        return true;
    }
    let quiet_since = mark.map_or(thread.updated_at, |mark| mark.at);
    auto_days > 0 && now - quiet_since > i64::from(auto_days) * 86_400_000
}

/// The id a theme has now, for one saved when the app was called Tempa.
pub fn current_theme_id(id: &str) -> &str {
    match id {
        "tempa" => "perihelion",
        "tempa-neutral" => "perihelion-neutral",
        id => id,
    }
}

impl AppSettings {
    /// Moves settings saved for the old default look to the new one. The old
    /// default theme has a new id now, so this happens once per install.
    fn adopt_redesign(mut self) -> Self {
        for id in [&mut self.theme_light, &mut self.theme_dark]
            .into_iter()
            .flatten()
            .chain([&mut self.theme_preset])
        {
            *id = current_theme_id(id).to_owned();
        }
        if self.theme_preset == "tempa-forge" {
            let new = Self::default();
            self.theme_preset = new.theme_preset;
            // The old theme was dark only, so a saved light choice never showed.
            self.dark_mode = true;
            // Sizes the user chose stay; only the old defaults move.
            if self.font_size == 13 {
                self.font_size = new.font_size;
            }
            if self.mono_font_size == 12 {
                self.mono_font_size = new.mono_font_size;
            }
        }
        self
    }
}

impl Engine {
    /// Reads the saved application settings, falling back to defaults when
    /// absent or unreadable.
    pub fn settings(&self) -> Result<AppSettings> {
        Ok(self.apply_policy(self.stored_settings()?))
    }

    /// The settings as saved, without the managed policy over them.
    fn stored_settings(&self) -> Result<AppSettings> {
        let raw = self.inner.store.get_setting(SETTINGS_KEY)?;
        let Some(raw) = raw else {
            return Ok(AppSettings::default());
        };
        match serde_json::from_str::<AppSettings>(&raw) {
            Ok(mut settings) => {
                // New installs follow the system; settings saved before it
                // could be followed keep the mode they chose.
                if !raw.contains("\"follow_system_appearance\"") {
                    settings.follow_system_appearance = false;
                }
                // New installs steer; settings saved before the choice existed
                // queued.
                if !raw.contains("\"queue_follow_ups\"") {
                    settings.queue_follow_ups = true;
                }
                // Saved before there was a choice: the keys quit at once.
                if !raw.contains("\"quit_shortcut\"") {
                    settings.quit_shortcut = QuitShortcut::Direct;
                }
                // Saved before "In-app notifications": system notifications
                // were on unless turned off, and off meant no sound either.
                if !raw.contains("\"in_app_notifications\"") {
                    if !raw.contains("\"desktop_notifications\"") {
                        settings.desktop_notifications = true;
                    }
                    if !raw.contains("\"notification_sound\"") {
                        settings.notification_sound = true;
                    }
                    settings.notification_sound &= settings.desktop_notifications;
                }
                // Saved before these sizes: separate fonts kept the code size in
                // the terminal and the composer's size from the interface.
                if settings.separate_fonts && !raw.contains("\"terminal_font_size\"") {
                    settings.terminal_font_size = settings.mono_font_size;
                    settings.prompt_font_size = (settings.font_size * 7 + 4) / 8;
                }
                // The chat width was a number of pixels.
                if !raw.contains("\"message_width\"")
                    && let Some(px) = serde_json::from_str::<serde_json::Value>(&raw)
                        .ok()
                        .and_then(|saved| saved.get("chat_width")?.as_u64())
                {
                    settings.message_width = ChatWidth::nearest(px.try_into().unwrap_or(u16::MAX));
                }
                // Saved before the choice could be left open: only "local"
                // was one the user made.
                if raw.contains("\"default_worktree\":false") && settings.default_worktree.is_none()
                {
                    settings.default_worktree = Some(false);
                }
                Ok(settings.adopt_redesign())
            }
            Err(e) => Err(self.back_up_corrupt(SETTINGS_BACKUP_KEY, &raw, "settings", &e)),
        }
    }

    /// Keeps unreadable JSON under `backup_key` so it is never lost, and
    /// returns the error to hand to the caller.
    fn back_up_corrupt(
        &self,
        backup_key: &str,
        raw: &str,
        what: &str,
        error: &serde_json::Error,
    ) -> crate::error::Error {
        if let Err(e) = self.inner.store.set_setting(backup_key, raw) {
            log::warn!("backing up corrupt {what} failed: {e}");
        }
        crate::error::Error::Invalid(format!(
            "stored {what} are unreadable ({error}); raw copy kept under `{backup_key}`"
        ))
    }

    /// Persists application settings.
    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let _write = self.settings_write();
        self.write_settings(settings)
    }

    pub(crate) fn settings_write(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .settings_writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn write_settings(&self, settings: &AppSettings) -> Result<()> {
        let kept;
        let settings = if self.managed_policy().is_some() {
            kept = self.keep_under_policy(settings, &self.stored_settings().unwrap_or_default())?;
            &kept
        } else {
            settings
        };
        let json = serde_json::to_string(settings)
            .map_err(|e| crate::error::Error::Invalid(format!("serializing settings: {e}")))?;
        #[cfg(test)]
        if json.contains(FAIL_SETTINGS_WRITE) {
            return Err(crate::error::Error::Invalid("the write failed".into()));
        }
        if self.apply_policy(settings.clone()).recover_composer_drafts {
            self.inner.store.set_setting(SETTINGS_KEY, &json)?;
        } else {
            self.inner
                .store
                .save_settings_without_composer_drafts(&json)?;
            self.sweep_kept_files();
        }
        Ok(())
    }

    /// Lists user-configured custom ACP providers.
    pub fn custom_providers(&self) -> Result<Vec<CustomProviderConfig>> {
        let raw = self.inner.store.get_setting(CUSTOM_PROVIDERS_KEY)?;
        let Some(raw) = raw else {
            return Ok(Vec::new());
        };
        match serde_json::from_str(&raw) {
            Ok(list) => Ok(list),
            Err(e) => Err(self.back_up_corrupt(PROVIDERS_BACKUP_KEY, &raw, "custom providers", &e)),
        }
    }

    /// Replaces the saved list of custom ACP providers.
    fn write_custom_providers(&self, providers: &[CustomProviderConfig]) -> Result<()> {
        let json = serde_json::to_string(providers)
            .map_err(|e| crate::error::Error::Invalid(format!("serializing providers: {e}")))?;
        self.inner.store.set_setting(CUSTOM_PROVIDERS_KEY, &json)?;
        Ok(())
    }

    /// Re-reads the custom providers, applies `change` and saves them, under
    /// the settings lock.
    fn update_custom_providers<T>(
        &self,
        change: impl FnOnce(&mut Vec<CustomProviderConfig>) -> T,
    ) -> Result<T> {
        let _write = self.settings_write();
        let mut list = self.custom_providers()?;
        let out = change(&mut list);
        self.write_custom_providers(&list)?;
        Ok(out)
    }

    /// Adds `provider` under an id no other has, and returns that id.
    pub fn add_custom_provider(&self, mut provider: CustomProviderConfig) -> Result<String> {
        let _secrets = self.secrets_write();
        // An id with something left under it stays taken, so no new agent gets
        // that.
        let settings = self.settings()?;
        let env = settings.provider_env.into_keys();
        let used: Vec<String> = env.chain(settings.custom_models.into_keys()).collect();
        self.update_custom_providers(|list| {
            let taken: Vec<&str> = list
                .iter()
                .map(|p| p.id.as_str())
                .chain(used.iter().map(String::as_str))
                .collect();
            provider.id = crate::mcp_config::new_id(&taken, "custom", "acp", &provider.label);
            let id = provider.id.clone();
            list.push(provider);
            id
        })
    }

    /// Adds or replaces a custom ACP provider by `id`. When that changes what
    /// runs, the saved secrets are deleted and must be entered again: they were
    /// given to the old program.
    pub fn upsert_custom_provider(&self, provider: CustomProviderConfig) -> Result<()> {
        // Held to the end, so no start pairs the old secrets with the new program.
        let _secrets = self.secrets_write();
        let moved = self.custom_providers()?.iter().any(|existing| {
            // A new version of the same registry agent comes from the same place.
            let same_agent = matches!(
                (&existing.registry, &provider.registry),
                (Some(a), Some(b)) if a.agent_id == b.agent_id
            );
            existing.id == provider.id
                && !same_agent
                && (&existing.program, &existing.args) != (&provider.program, &provider.args)
        });
        // Cleared first: if that fails the old program stays.
        if moved {
            self.forget_provider_secrets(&provider.id)?;
        }
        // A new agent starts with nothing: ids from the registry are fixed, so
        // something may be left under this one.
        if !self.custom_providers()?.iter().any(|p| p.id == provider.id) {
            drop(self.forget_provider_instance(&provider.id)?);
        }
        self.update_custom_providers(|list| match list.iter_mut().find(|p| p.id == provider.id) {
            Some(existing) => *existing = provider,
            None => list.push(provider),
        })
    }

    /// Removes a custom ACP provider by `id`.
    pub fn remove_custom_provider(&self, id: &str) -> Result<()> {
        let _secrets = self.secrets_write();
        // Cleared first: if that fails the agent stays listed, to remove again.
        // The lock it returns is held until the agent is off the list.
        let _write = self.forget_provider_instance(id)?;
        let mut list = self.custom_providers()?;
        list.retain(|p| p.id != id);
        self.write_custom_providers(&list)
    }

    /// Saves the binary path and extra arguments of an instance. For a provider,
    /// neither removes its override; an account keeps the empty one, which is
    /// its own. Those of others stay as they are.
    pub fn set_provider_override(
        &self,
        provider: &str,
        binary_path: Option<String>,
        extra_args: Vec<String>,
    ) -> Result<AppSettings> {
        self.update_provider_settings(provider, |s| {
            s.provider_overrides.retain(|o| o.provider_id != provider);
            let own = provider != crate::scope_provider(provider);
            if own || binary_path.is_some() || !extra_args.is_empty() {
                s.provider_overrides.push(ProviderOverride {
                    provider_id: provider.to_owned(),
                    binary_path,
                    extra_args,
                });
            }
        })
    }

    /// Changes what only the instance `scope` has.
    pub fn set_instance(
        &self,
        scope: &str,
        change: impl FnOnce(&mut InstanceSettings),
    ) -> Result<AppSettings> {
        self.update_provider_settings(scope, |s| s.change_instance(scope, change))
    }

    /// Names the instance `scope`; a blank name brings back the default one.
    pub fn set_instance_name(&self, scope: &str, name: &str) -> Result<AppSettings> {
        let name = Some(name.trim()).filter(|n| !n.is_empty());
        self.set_instance(scope, |instance| instance.name = name.map(str::to_owned))
    }

    /// Lets Perihelion read the sign-in and limits of the instance `scope`, or
    /// stops it. The agent's own access follows: on for the first instance
    /// allowed, off when none is left.
    pub fn set_instance_usage_access(&self, scope: &str, on: bool) -> Result<AppSettings> {
        let id = crate::scope_provider(scope);
        let Some(provider) = crate::UsageProvider::from_id(id) else {
            return self.settings();
        };
        let accounts = self.provider_accounts(id)?;
        let others: Vec<String> = crate::instances(id, &accounts)
            .map(|account| perihelion_core::provider_scope(id, account.map(|a| a.id.as_str())))
            .filter(|other| other != scope)
            .collect();
        self.update_settings(|s| {
            if on {
                // Allowing one instance does not allow the rest.
                if !s.usage.allowed(provider) {
                    for other in &others {
                        s.change_instance(other, |i| i.usage_off = true);
                    }
                }
                s.change_instance(scope, |i| i.usage_off = false);
                s.usage.access.insert(id.to_owned(), true);
            } else if others.iter().any(|other| s.reads_usage(other)) {
                s.change_instance(scope, |i| i.usage_off = true);
            } else {
                s.usage.access.insert(id.to_owned(), false);
            }
        })
    }

    /// The "Usage access" switch of a whole agent. On reads every instance of
    /// it again, the ones no row is listed for included.
    pub fn set_agent_usage_access(
        &self,
        provider: crate::UsageProvider,
        on: bool,
    ) -> Result<AppSettings> {
        let id = provider.id();
        self.update_settings(|s| {
            s.usage.access.insert(id.to_owned(), on);
            if on {
                for (scope, instance) in &mut s.instances {
                    if crate::scope_provider(scope) == id {
                        instance.usage_off = false;
                    }
                }
                s.instances
                    .retain(|_, instance| *instance != InstanceSettings::default());
            }
        })
    }

    /// Switches the instance `scope` on or off.
    pub fn set_instance_enabled(&self, scope: &str, on: bool) -> Result<AppSettings> {
        let saved = self.set_instance(scope, |instance| instance.off = !on)?;
        // An added agent can also be off in its own entry.
        if on {
            self.update_custom_providers(|list| {
                for provider in list.iter_mut().filter(|p| p.id == scope) {
                    provider.enabled = true;
                }
            })?;
        }
        Ok(saved)
    }

    /// Adds `model_key` to the favorite models, or removes it when present.
    pub fn toggle_favorite_model(&self, model_key: &str) -> Result<AppSettings> {
        self.update_settings(|s| toggle(&mut s.favorite_models, model_key))
    }

    /// Pins `thread_id`, or unpins it when already pinned.
    pub fn toggle_pin_thread(&self, thread_id: &str) -> Result<AppSettings> {
        self.update_settings(|s| toggle(&mut s.pinned_threads, thread_id))
    }

    /// Settles each chat, or brings it back to the active list.
    pub fn settle_threads(&self, thread_ids: &[&str], settled: bool) -> Result<AppSettings> {
        let mark = SettleMark {
            settled,
            at: perihelion_core::now_ms(),
        };
        self.update_settings(|s| {
            for id in thread_ids {
                s.settle_marks.insert((*id).to_owned(), mark);
                if settled {
                    s.pinned_threads.retain(|pinned| pinned != id);
                    s.snoozed_threads.retain(|snoozed| snoozed != id);
                    s.snooze_marks.remove(*id);
                    // It loses the place it was dragged to.
                    s.thread_keys.remove(*id);
                }
            }
        })
    }

    /// Marks first-run onboarding as done.
    pub fn complete_onboarding(&self) -> Result<AppSettings> {
        self.update_settings(|s| s.onboarding_completed = true)
    }

    /// Clears the onboarding flag so the wizard shows again.
    pub fn reset_onboarding(&self) -> Result<AppSettings> {
        self.update_settings(|s| s.onboarding_completed = false)
    }

    /// What to hand back after writing `settings`: under a managed policy,
    /// what reads back.
    fn saved(&self, settings: AppSettings) -> Result<AppSettings> {
        match self.managed_policy() {
            Some(_) => self.settings(),
            None => Ok(settings),
        }
    }

    /// Re-reads the settings, applies `change` and saves them, under one lock
    /// so no other change is lost. Do slow work before calling, not in `change`.
    pub fn update_settings(&self, change: impl FnOnce(&mut AppSettings)) -> Result<AppSettings> {
        let _write = self.settings_write();
        let mut settings = self.settings()?;
        change(&mut settings);
        self.write_settings(&settings)?;
        self.saved(settings)
    }

    /// [`Engine::update_settings`] for what is kept per instance: refused, under
    /// the same lock, when no agent or account has that scope.
    pub(crate) fn update_provider_settings(
        &self,
        provider: &str,
        change: impl FnOnce(&mut AppSettings),
    ) -> Result<AppSettings> {
        let _write = self.settings_write();
        self.check_instance(provider)?;
        let mut settings = self.settings()?;
        change(&mut settings);
        self.write_settings(&settings)?;
        self.saved(settings)
    }

    /// [`Engine::check_provider`] for an instance: its account must exist too.
    pub(crate) fn check_instance(&self, instance: &str) -> Result<()> {
        let Some((provider, account)) = instance.split_once('@') else {
            return self.check_provider(instance);
        };
        if self
            .provider_accounts(provider)?
            .iter()
            .any(|a| a.id == account)
        {
            return Ok(());
        }
        Err(crate::error::Error::Invalid(
            "This account was removed, so nothing was saved for it.".into(),
        ))
    }

    /// Fails for an agent that is neither built in nor added, so nothing is
    /// saved for one that was removed.
    pub(crate) fn check_provider(&self, provider: &str) -> Result<()> {
        if perihelion_acp::presets().iter().any(|p| p.id == provider)
            || self.custom_providers()?.iter().any(|p| p.id == provider)
        {
            return Ok(());
        }
        Err(crate::error::Error::Invalid(
            "This provider was removed, so nothing was saved for it.".into(),
        ))
    }

    /// Shows a desktop notification when `desktop_notifications` is on: through
    /// `osascript` on macOS, `notify-send` on Linux and the BSDs, and a
    /// PowerShell toast on Windows. Title and body always travel as argv or
    /// environment values, never as script text.
    pub fn notify_desktop(&self, title: &str, body: &str) {
        let Ok(settings) = self.settings() else {
            return;
        };
        if !settings.desktop_notifications {
            return;
        }
        let Some(mut command) = notification_command(
            Platform::current(),
            title,
            body,
            settings.notification_sound,
        ) else {
            return;
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match child {
            // Reap the child off-thread so it does not linger as a zombie.
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => log::warn!("desktop notification failed: {error}"),
        }
    }
}

/// Where a desktop notification is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    MacOs,
    Windows,
    FreeDesktop,
    Other,
}

impl Platform {
    pub(crate) fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else if cfg!(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )) {
            Self::FreeDesktop
        } else {
            Self::Other
        }
    }
}

/// The environment variables that carry a Windows toast's text into PowerShell.
const TOAST_TITLE_ENV: &str = "PERIHELION_TOAST_TITLE";
const TOAST_BODY_ENV: &str = "PERIHELION_TOAST_BODY";

/// Builds a WinRT toast from the two environment variables, escaping both
/// for XML. It shows under PowerShell's own app id, which Windows lets any
/// unpackaged process use. `{audio}` is filled in by [`notification_command`].
const TOAST_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType = WindowsRuntime] > $null
$title = [System.Security.SecurityElement]::Escape($env:PERIHELION_TOAST_TITLE)
$body = [System.Security.SecurityElement]::Escape($env:PERIHELION_TOAST_BODY)
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$title</text><text>$body</text></binding></visual>{audio}</toast>")
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($xml))"#;

/// The command that shows one notification on `platform`, or `None` where
/// Perihelion has no way to show one.
pub(crate) fn notification_command(
    platform: Platform,
    title: &str,
    body: &str,
    sound: bool,
) -> Option<std::process::Command> {
    match platform {
        Platform::MacOs => {
            let script = if sound {
                "display notification (item 2 of argv) with title (item 1 of argv) sound name \"Glass\""
            } else {
                "display notification (item 2 of argv) with title (item 1 of argv)"
            };
            let mut command = std::process::Command::new("osascript");
            command.args([
                "-e",
                "on run argv",
                "-e",
                script,
                "-e",
                "end run",
                "--",
                title,
                body,
            ]);
            Some(command)
        }
        Platform::FreeDesktop => {
            let mut command = std::process::Command::new("notify-send");
            command.args(["--app-name=Perihelion", "--icon=dialog-information"]);
            if sound {
                // Servers that play sounds honour the standard sound name.
                command.arg("--hint=string:sound-name:message-new-instant");
            }
            command.args(["--", title, body]);
            Some(command)
        }
        Platform::Windows => {
            let audio = if sound {
                "<audio src='ms-winsoundevent:Notification.Default'/>"
            } else {
                "<audio silent='true'/>"
            };
            let mut command = std::process::Command::new("powershell.exe");
            command
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    &TOAST_SCRIPT.replace("{audio}", audio),
                ])
                .env(TOAST_TITLE_ENV, title)
                .env(TOAST_BODY_ENV, body);
            Some(command)
        }
        Platform::Other => None,
    }
}

fn toggle(list: &mut Vec<String>, value: &str) {
    match list.iter().position(|v| v == value) {
        Some(i) => {
            list.remove(i);
        }
        None => list.push(value.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_row_layout_leaves_the_other_settings() {
        for layout in [r#""x""#, r#"{"top":null}"#, r#"{"keep":true}"#, "7"] {
            let raw = format!(r#"{{"sidebar_row_layout":{layout},"font_size":17}}"#);
            let settings: AppSettings = serde_json::from_str(&raw).unwrap();
            assert!(settings.sidebar_row_layout.is_empty(), "{layout}");
            assert_eq!(settings.font_size, 17);
        }
    }

    #[test]
    fn merging_keeps_changes_saved_elsewhere() {
        let base = AppSettings::default();
        let mut ours = base.clone();
        ours.font_size = base.font_size + 2;
        let mut current = base.clone();
        current.interaction_mode = InteractionMode::Plan;
        current.default_model_id = Some("sonnet".into());
        let merged = merge_settings(&base, &ours, &current);
        assert_eq!(merged.font_size, ours.font_size);
        assert_eq!(merged.interaction_mode, InteractionMode::Plan);
        assert_eq!(merged.default_model_id.as_deref(), Some("sonnet"));

        // Our own change to a field wins over the other one.
        current.font_size = base.font_size + 5;
        assert_eq!(
            merge_settings(&base, &ours, &current).font_size,
            ours.font_size
        );
        // Nothing changed here: the saved settings come back as they are.
        assert_eq!(merge_settings(&base, &base, &current), current);
    }

    fn args(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn env(command: &std::process::Command, key: &str) -> Option<String> {
        command
            .get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn notifications_pass_text_as_data_on_every_platform() {
        let title = "Fix \"login\" & <ship>";
        let body = "it's done; $(rm -rf /)";

        let mac = notification_command(Platform::MacOs, title, body, true).unwrap();
        assert_eq!(mac.get_program(), "osascript");
        let mac_args = args(&mac);
        assert_eq!(&mac_args[mac_args.len() - 2..], [title, body]);
        assert!(mac_args.iter().any(|arg| arg.contains("Glass")));

        let linux = notification_command(Platform::FreeDesktop, title, body, false).unwrap();
        assert_eq!(linux.get_program(), "notify-send");
        let linux_args = args(&linux);
        assert_eq!(&linux_args[linux_args.len() - 3..], ["--", title, body]);
        assert!(!linux_args.iter().any(|arg| arg.contains("sound-name")));
        let loud = notification_command(Platform::FreeDesktop, title, body, true).unwrap();
        assert!(args(&loud).iter().any(|arg| arg.contains("sound-name")));

        let windows = notification_command(Platform::Windows, title, body, false).unwrap();
        assert_eq!(windows.get_program(), "powershell.exe");
        let script = args(&windows).pop().unwrap();
        assert!(!script.contains(title) && !script.contains(body));
        assert!(script.contains("silent='true'") && !script.contains("{audio}"));
        assert_eq!(env(&windows, TOAST_TITLE_ENV).as_deref(), Some(title));
        assert_eq!(env(&windows, TOAST_BODY_ENV).as_deref(), Some(body));
        let loud = notification_command(Platform::Windows, title, body, true).unwrap();
        assert!(args(&loud).pop().unwrap().contains("Notification.Default"));

        assert!(notification_command(Platform::Other, title, body, true).is_none());
    }

    fn workflow(trigger: &str, prompt: &str, enabled: bool) -> WorkflowConfig {
        WorkflowConfig {
            id: trigger.into(),
            name: trigger.into(),
            trigger: trigger.into(),
            prompt: prompt.into(),
            enabled,
            schedule: None,
            project_id: None,
        }
    }

    #[test]
    fn triggers_normalize() {
        assert_eq!(normalize_trigger("/review"), "/review");
        assert_eq!(normalize_trigger(" Review "), "/review");
        assert_eq!(normalize_trigger("//Ship it"), "/ship");
        assert_eq!(normalize_trigger("  "), "");
        assert_eq!(normalize_trigger("/"), "");
    }

    #[test]
    fn workflow_slash_needs_enabled_trigger() {
        assert_eq!(
            workflow("Review", "p", true).slash().as_deref(),
            Some("/review")
        );
        assert_eq!(workflow("/review", "p", false).slash(), None);
        assert_eq!(workflow("", "p", true).slash(), None);
    }

    #[test]
    fn workflow_prompt_takes_args() {
        let plain = workflow("/review", "Review the diff.\n", true);
        assert_eq!(plain.expand(""), "Review the diff.\n");
        assert_eq!(
            plain.expand(" auth module "),
            "Review the diff.\n\nauth module"
        );
        let placed = workflow("/fix", "Fix issue $ARGUMENTS and add a test.", true);
        assert_eq!(placed.expand("#12"), "Fix issue #12 and add a test.");
        assert_eq!(placed.expand(""), "Fix issue  and add a test.");
    }

    #[test]
    fn workflows_match_from_the_composer() {
        let workflows = vec![
            workflow("/review", "r", true),
            workflow("/release", "s", true),
            workflow("/off", "o", false),
        ];
        let (found, args) = match_workflow(&workflows, " /Review  the auth module ").unwrap();
        assert_eq!(found.prompt, "r");
        assert_eq!(args, "the auth module");
        assert_eq!(match_workflow(&workflows, "/release").unwrap().1, "");
        assert!(match_workflow(&workflows, "/rev").is_none());
        assert!(match_workflow(&workflows, "/off").is_none());
        assert!(match_workflow(&workflows, "review").is_none());
        assert!(match_workflow(&workflows, "please /review").is_none());

        let names = |text| {
            workflows_matching(&workflows, text)
                .into_iter()
                .map(|w| w.prompt.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("/re"), ["r", "s"]);
        assert_eq!(names("/rev"), ["r"]);
        assert!(names("/o").is_empty());
        assert!(names("/review now").is_empty());
        assert!(names("re").is_empty());
    }

    #[test]
    fn runtime_mode_round_trip() {
        for mode in RuntimeMode::ALL {
            assert_eq!(RuntimeMode::from_id(mode.id()), *mode);
            assert!(!mode.label().is_empty());
        }
    }

    #[test]
    fn interaction_mode_round_trip() {
        for mode in InteractionMode::ALL {
            assert_eq!(InteractionMode::from_id(mode.id()), *mode);
            assert!(!mode.label().is_empty());
        }
    }

    #[test]
    fn a_new_agent_never_gets_a_removed_agents_variables() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let agent = || CustomProviderConfig {
            id: String::new(),
            label: "Mine".into(),
            program: "mine".into(),
            args: Vec::new(),
            env: Vec::new(),
            default_model: "default".into(),
            enabled: true,
            registry: None,
        };
        let secret = |value: &str| crate::EnvVar {
            name: "KEY".into(),
            value: value.into(),
            sensitive: true,
            ..crate::EnvVar::default()
        };
        let listed = |engine: &Engine, id: &str| {
            engine
                .custom_providers()
                .unwrap()
                .iter()
                .any(|p| p.id == id)
        };
        let rows = |engine: &Engine| engine.settings().unwrap().provider_env;
        let first = engine.add_custom_provider(agent()).unwrap();

        // The secret store refuses: the agent and its rows stay.
        engine
            .set_provider_env(&first, vec![secret(crate::secrets::FAIL_DELETE)])
            .unwrap();
        assert!(engine.remove_custom_provider(&first).is_err());
        assert!(listed(&engine, &first));
        assert!(rows(&engine).contains_key(&first));

        // So does a failed settings write.
        engine
            .set_provider_env(&first, vec![secret("sk-first")])
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings
            .custom_models
            .insert("codex".into(), vec![FAIL_SETTINGS_WRITE.into()]);
        engine
            .inner
            .store
            .set_setting(SETTINGS_KEY, &serde_json::to_string(&settings).unwrap())
            .unwrap();
        assert!(engine.remove_custom_provider(&first).is_err());
        assert!(listed(&engine, &first));
        assert!(rows(&engine).contains_key(&first));
        settings.custom_models.clear();
        engine
            .inner
            .store
            .set_setting(SETTINGS_KEY, &serde_json::to_string(&settings).unwrap())
            .unwrap();

        // Quitting between the two steps leaves a listed agent with nothing.
        drop(engine.forget_provider_instance(&first).unwrap());
        assert!(listed(&engine, &first));
        assert!(!rows(&engine).contains_key(&first));
        assert_ne!(engine.add_custom_provider(agent()).unwrap(), first);
        engine.remove_custom_provider(&first).unwrap();

        // Rows left without an agent keep their id taken.
        for id in engine.custom_providers().unwrap() {
            engine.remove_custom_provider(&id.id).unwrap();
        }
        engine
            .update_settings(|s| {
                let rows = vec![secret("sk-old")];
                s.provider_env.insert(first.clone(), rows);
            })
            .unwrap();
        let second = engine.add_custom_provider(agent()).unwrap();
        assert_ne!(second, first);
        assert!(!rows(&engine).contains_key(&second));
        let left = |s: &mut AppSettings| {
            s.custom_models
                .insert("custom-mine-3".into(), vec!["old".into()]);
        };
        assert_eq!(second, "custom-mine-2");
        engine.update_settings(left).unwrap();
        let other = engine.add_custom_provider(agent()).unwrap();
        assert_eq!(other, "custom-mine-4");
        engine.remove_custom_provider(&other).unwrap();

        // A removed id comes back clean, and its new variables stay.
        engine.remove_custom_provider(&first).unwrap();
        engine.remove_custom_provider(&second).unwrap();
        let third = engine.add_custom_provider(agent()).unwrap();
        assert_eq!(third, first);
        assert!(!rows(&engine).contains_key(&third));
        engine
            .set_provider_env(&third, vec![secret("sk-new")])
            .unwrap();
        let saved = rows(&engine)[&third].clone();
        assert_eq!(
            engine
                .load_vars(&format!("env/{third}"), &saved)
                .map(|vars| vars.len())
                .ok(),
            Some(1)
        );
    }

    #[test]
    fn settings_and_custom_providers_persist() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut settings = engine.settings().unwrap();
        assert_eq!(settings.runtime_mode, RuntimeMode::ApprovalRequired);
        settings.runtime_mode = RuntimeMode::AutoAcceptEdits;
        settings.theme_preset = "one-dark".to_owned();
        settings.dark_mode = true;
        engine.save_settings(&settings).unwrap();
        assert_eq!(engine.settings().unwrap(), settings);

        let custom = CustomProviderConfig {
            id: "my-acp".into(),
            label: "My ACP".into(),
            program: "/usr/local/bin/my-agent".into(),
            args: vec!["--acp".into()],
            env: vec![],
            default_model: "v1".into(),
            enabled: true,
            registry: None,
        };
        engine.upsert_custom_provider(custom.clone()).unwrap();
        assert_eq!(engine.custom_providers().unwrap(), vec![custom]);
        engine.remove_custom_provider("my-acp").unwrap();
        assert!(engine.custom_providers().unwrap().is_empty());
    }

    #[test]
    fn new_enums_round_trip() {
        fn check<T: Copy + PartialEq + std::fmt::Debug>(
            all: &[T],
            id: fn(T) -> &'static str,
            label: fn(T) -> &'static str,
            from_id: fn(&str) -> T,
        ) {
            for v in all {
                assert_eq!(from_id(id(*v)), *v);
                assert!(!label(*v).is_empty());
            }
        }
        check(
            SendShortcut::ALL,
            SendShortcut::id,
            SendShortcut::label,
            SendShortcut::from_id,
        );
        check(
            StreamingMode::ALL,
            StreamingMode::id,
            StreamingMode::label,
            StreamingMode::from_id,
        );
        check(
            DiffLayout::ALL,
            DiffLayout::id,
            DiffLayout::label,
            DiffLayout::from_id,
        );
        check(
            ProjectOrder::ALL,
            ProjectOrder::id,
            ProjectOrder::label,
            ProjectOrder::from_id,
        );
        check(
            PowerProfile::ALL,
            PowerProfile::id,
            PowerProfile::label,
            PowerProfile::from_id,
        );
        check(
            QuitShortcut::ALL,
            QuitShortcut::id,
            QuitShortcut::label,
            QuitShortcut::from_id,
        );
        assert_eq!(SendShortcut::from_id("bogus"), SendShortcut::Enter);
        assert_eq!(SendShortcut::CmdEnter.id(), "cmd-enter");
        assert_eq!(
            serde_json::to_string(&PowerProfile::BatterySaver).unwrap(),
            "\"battery-saver\""
        );
    }

    #[test]
    fn old_saved_json_loads_with_defaults() {
        let old = r#"{"theme_preset":"one-dark","dark_mode":true,"favorite_models":["a/b"]}"#;
        let s: AppSettings = serde_json::from_str(old).unwrap();
        assert_eq!(s.theme_preset, "one-dark");
        assert!(s.dark_mode);
        assert_eq!(s.favorite_models, vec!["a/b"]);
        assert_eq!(s.font_size, 16);
        assert_eq!(s.mono_font_size, 13);
        assert!(s.word_wrap);
        assert!(!s.render_math);
        assert_eq!((s.theme_light, s.theme_dark), (None, None));
        assert_eq!(s.message_width, ChatWidth::Comfortable);
        assert!(s.default_worktree.is_none() && s.show_slash_menu);
        assert!(s.confirm_delete && s.confirm_terminal_close && !s.confirm_archive);
        // What an older version saved is upgraded on load; see
        // `notifications_start_off_and_older_choices_keep_their_meaning`.
        assert!(!s.desktop_notifications && !s.notification_sound && s.open_pr_in_browser);
        assert_eq!(s.auto_fetch_secs, None);
        let empty: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, AppSettings::default());
        let d = AppSettings::default();
        assert_eq!(d.theme_preset, "perihelion");
        assert!(d.dark_mode && !d.onboarding_completed);
    }

    #[test]
    fn only_new_installs_steer_follow_ups() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert!(!engine.settings().unwrap().queue_follow_ups);
        let queues = |saved: &str| {
            engine.inner.store.set_setting(SETTINGS_KEY, saved).unwrap();
            engine.settings().unwrap().queue_follow_ups
        };
        assert!(queues(r#"{"dark_mode":true}"#), "saved before the choice");
        assert!(queues(r#"{"queue_follow_ups":true}"#));
        assert!(!queues(r#"{"queue_follow_ups":false}"#));
    }

    #[test]
    fn quit_keys_hold_on_new_installs_and_stay_direct_for_older_ones() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert_eq!(engine.settings().unwrap().quit_shortcut, QuitShortcut::Hold);
        for (saved, mode) in [
            (r#"{"dark_mode":true}"#, QuitShortcut::Direct),
            (r#"{"quit_shortcut":"direct"}"#, QuitShortcut::Direct),
            (
                r#"{"quit_shortcut":"double-press"}"#,
                QuitShortcut::DoublePress,
            ),
            (r#"{"quit_shortcut":"hold"}"#, QuitShortcut::Hold),
        ] {
            engine.inner.store.set_setting(SETTINGS_KEY, saved).unwrap();
            assert_eq!(engine.settings().unwrap().quit_shortcut, mode, "{saved}");
        }
    }

    #[test]
    fn a_saved_chat_width_moves_to_the_nearest_choice() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        for (saved, width) in [
            (r#"{"chat_width":640}"#, ChatWidth::Comfortable),
            (r#"{"chat_width":920}"#, ChatWidth::Comfortable),
            (r#"{"chat_width":1200}"#, ChatWidth::Wide),
            (
                r#"{"chat_width":1200,"message_width":"full"}"#,
                ChatWidth::Full,
            ),
            (r#"{}"#, ChatWidth::Comfortable),
        ] {
            engine.inner.store.set_setting(SETTINGS_KEY, saved).unwrap();
            assert_eq!(engine.settings().unwrap().message_width, width, "{saved}");
        }
    }

    #[test]
    fn separate_fonts_saved_before_their_sizes_keep_them() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let load = |json: &str| {
            engine.inner.store.set_setting(SETTINGS_KEY, json).unwrap();
            let s = engine.settings().unwrap();
            (s.prompt_font_size, s.terminal_font_size)
        };
        assert_eq!(
            load(r#"{"separate_fonts":true,"font_size":16,"mono_font_size":15}"#),
            (14, 15)
        );
        assert_eq!(load(r#"{"mono_font_size":15}"#), (14, 12));
    }

    #[test]
    fn notifications_start_off_and_older_choices_keep_their_meaning() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let read = || {
            let s = engine.settings().unwrap();
            (s.desktop_notifications, s.notification_sound)
        };
        assert_eq!(read(), (false, false));
        for (saved, mode) in [
            (r#"{"dark_mode":true}"#, (true, true)),
            (
                r#"{"desktop_notifications":true,"notification_sound":false}"#,
                (true, false),
            ),
            // Off meant no sound.
            (
                r#"{"desktop_notifications":false,"notification_sound":true}"#,
                (false, false),
            ),
            // "Sound only", chosen since.
            (
                r#"{"desktop_notifications":false,"notification_sound":true,"in_app_notifications":false}"#,
                (false, true),
            ),
        ] {
            engine.inner.store.set_setting(SETTINGS_KEY, saved).unwrap();
            assert_eq!(read(), mode, "{saved}");
        }
    }

    #[test]
    fn only_new_installs_follow_the_system_appearance() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert!(engine.settings().unwrap().follow_system_appearance);
        // Saved before the choice existed: the chosen mode stays.
        let old = r#"{"theme_preset":"perihelion","dark_mode":false}"#;
        engine.inner.store.set_setting(SETTINGS_KEY, old).unwrap();
        let read = engine.settings().unwrap();
        assert!(!read.follow_system_appearance && !read.dark_mode);
    }

    #[test]
    fn the_old_default_look_moves_to_the_new_one_but_chosen_sizes_stay() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let old = AppSettings {
            theme_preset: "tempa-forge".into(),
            font_size: 13,
            mono_font_size: 14,
            // The old theme had no light look, so this never showed.
            dark_mode: false,
            ..AppSettings::default()
        };
        engine.save_settings(&old).unwrap();
        let read = engine.settings().unwrap();
        assert_eq!(read.theme_preset, "perihelion");
        assert!(read.dark_mode);
        assert_eq!((read.font_size, read.mono_font_size), (16, 14));
        let chosen = AppSettings {
            theme_preset: "nord".into(),
            font_size: 13,
            ..old
        };
        engine.save_settings(&chosen).unwrap();
        assert_eq!(engine.settings().unwrap(), chosen);
        // Themes chosen when the app was called Tempa.
        let raw = r#"{"theme_preset":"tempa-neutral","theme_light":"tempa","theme_dark":"ocean"}"#;
        engine.inner.store.set_setting(SETTINGS_KEY, raw).unwrap();
        let read = engine.settings().unwrap();
        assert_eq!(read.theme_preset, "perihelion-neutral");
        assert_eq!(read.theme_light.as_deref(), Some("perihelion"));
        assert_eq!(read.theme_dark.as_deref(), Some("ocean"));
    }

    #[test]
    fn chats_settle_by_hand_or_after_quiet_days_until_something_happens() {
        use perihelion_core::ThreadStatus;
        const DAY: i64 = 86_400_000;
        let dir = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let mut thread = engine
            .create_thread(&project.id, "Work", crate::Isolation::ProjectRoot)
            .unwrap();
        let start = thread.updated_at;
        let mark = |settled, at| Some(SettleMark { settled, at });

        assert!(!is_settled(&thread, None, 7, start + 7 * DAY));
        assert!(is_settled(&thread, None, 7, start + 7 * DAY + 1));
        assert!(!is_settled(&thread, None, 0, start + 90 * DAY));
        // Bringing a chat back restarts the quiet days.
        let back = mark(false, start + 8 * DAY);
        assert!(!is_settled(&thread, back, 7, start + 9 * DAY));
        assert!(is_settled(&thread, back, 7, start + 16 * DAY));

        let by_hand = mark(true, start);
        assert!(is_settled(&thread, by_hand, 7, start));
        thread.status = ThreadStatus::NeedsApproval;
        assert!(!is_settled(&thread, by_hand, 7, start));
        thread.status = ThreadStatus::Idle;
        thread.updated_at = start + 1;
        assert!(!is_settled(&thread, by_hand, 7, start + 2));

        engine.toggle_pin_thread(thread.id.as_str()).unwrap();
        let settings = engine.settle_threads(&[thread.id.as_str()], true).unwrap();
        assert!(settings.pinned_threads.is_empty());
        assert!(settings.settle_marks[thread.id.as_str()].settled);
    }

    #[test]
    fn one_bad_account_colour_drops_alone() {
        let settings: AppSettings =
            serde_json::from_str(r##"{"account_colors":{"codex@a":"#2563eb","codex@b":7}}"##)
                .unwrap();
        assert_eq!(
            settings.account_colors,
            BTreeMap::from([("codex@a".to_owned(), "#2563eb".to_owned())])
        );
    }

    #[test]
    fn notification_preferences_upgrade_and_save_independently() {
        let legacy: AppSettings =
            serde_json::from_str(r#"{"desktop_notifications":false,"notification_sound":false}"#)
                .unwrap();
        assert!(!legacy.desktop_notifications && !legacy.notification_sound);
        assert!(legacy.notify_on_completed && legacy.notify_on_approval && legacy.notify_on_failed);
        assert!(!legacy.in_app_notifications);
        let muted: AppSettings =
            serde_json::from_str(r#"{"notify_only_in_background":true}"#).unwrap();
        assert!(muted.notify_only_in_background);

        let base = AppSettings::default();
        let ours = AppSettings {
            notify_on_completed: false,
            notify_on_approval: false,
            ..base.clone()
        };
        let current = AppSettings {
            notify_on_failed: false,
            in_app_notifications: true,
            ..base.clone()
        };
        let combined = merge_settings(&base, &ours, &current);
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine.save_settings(&combined).unwrap();
        drop(engine);
        let engine = Engine::open(data.path()).unwrap();
        let read = engine.settings().unwrap();
        assert!(!read.notify_on_completed && !read.notify_on_approval && !read.notify_on_failed);
        assert!(read.in_app_notifications);
        assert!(!read.desktop_notifications && !read.notification_sound);
    }

    #[test]
    fn a_filter_or_saved_view_from_elsewhere_does_not_take_the_settings_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .store()
            .set_setting(
                SETTINGS_KEY,
                r#"{"open_pr_in_browser":true,
                    "pull_request_filter":{"sort":"priority"},
                    "issue_filter":{"state":"snoozed"},
                    "pull_request_views":[{"name":"a"},{"name":"b","filter":{"sort":"priority"}},
                        {"name":"c"}],
                    "issue_views":[7,{"name":"i"}]}"#,
            )
            .unwrap();
        let read = engine.settings().unwrap();
        assert!(read.open_pr_in_browser);
        assert_eq!(read.pull_request_filter, Default::default());
        assert_eq!(read.issue_filter, Default::default());
        let names: Vec<_> = read
            .pull_request_views
            .iter()
            .map(|view| &view.name)
            .collect();
        assert_eq!(names, ["a", "c"]);
        assert_eq!(read.issue_views.len(), 1);
        engine
            .update_settings(|settings| settings.open_pr_in_browser = false)
            .unwrap();
        assert_eq!(engine.settings().unwrap().pull_request_views.len(), 2);
    }

    #[test]
    fn disabling_recovery_purges_saved_drafts_without_touching_the_thread() {
        let dir = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Local draft", crate::Isolation::ProjectRoot)
            .unwrap();
        let mut settings = engine.settings().unwrap();
        assert!(!settings.recover_composer_drafts);
        settings.recover_composer_drafts = true;
        engine.save_settings(&settings).unwrap();
        engine
            .store()
            .save_composer_draft(
                &thread.id,
                &crate::SavedComposerDraft {
                    text: "Not history".into(),
                    reply: None,
                    ..Default::default()
                },
            )
            .unwrap();
        engine
            .store()
            .save_spare_composer_drafts(
                &thread.id,
                &[crate::SavedComposerDraft {
                    text: "Waiting".into(),
                    ..Default::default()
                }],
            )
            .unwrap();
        let spares = || engine.store().spare_composer_drafts(&thread.id).unwrap();
        assert_eq!(spares().len(), 1);
        assert!(
            engine
                .store()
                .saved_composer_draft(&thread.id)
                .unwrap()
                .is_some()
        );

        settings.recover_composer_drafts = false;
        engine.save_settings(&settings).unwrap();
        assert!(!engine.settings().unwrap().recover_composer_drafts);
        assert!(
            engine
                .store()
                .saved_composer_draft(&thread.id)
                .unwrap()
                .is_none()
        );
        assert!(spares().is_empty());
        assert!(engine.store().get_thread(&thread.id).unwrap().is_some());
    }

    #[test]
    fn all_new_settings_persist() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let settings = AppSettings {
            font_size: 15,
            mono_font_size: 13,
            message_width: ChatWidth::Wide,
            default_diff_layout: DiffLayout::Split,
            file_view: FileViewSettings {
                explorer_width: 320,
                render_markdown: true,
                ..Default::default()
            },
            diff_view: DiffView {
                scope: DiffViewScope::LatestTurn,
                file_tree: true,
                hide_tests: true,
            },
            send_shortcut: SendShortcut::CmdEnter,
            streaming_mode: StreamingMode::OnFinish,
            quit_shortcut: QuitShortcut::DoublePress,
            show_slash_menu: false,
            open_file_links_in_panel: true,
            open_side_threads_in_main: true,
            thread_groups_enabled: true,
            thread_group_tint: true,
            thread_group_open: [("active:g".to_owned(), false)].into(),
            effort_bars: true,
            show_skills_in_slash_menu: false,
            resize_image_attachments: false,
            queue_follow_ups: true,
            suggest_next_prompt: false,
            rich_text_composer: false,
            recover_composer_drafts: true,
            confirm_archive: true,
            confirm_delete: false,
            confirm_terminal_close: false,
            custom_title_instructions: "short titles".into(),
            sidebar_row_layout: [("top".to_owned(), vec!["title".to_owned()])].into(),
            project_order: ProjectOrder::Recent,
            pinned_threads: vec!["t1".into()],
            snoozed_threads: vec!["t2".into()],
            start_worktree_from_remote: false,
            auto_fetch_secs: Some(120),
            open_pr_in_browser: false,
            desktop_notifications: false,
            notification_sound: false,
            power_profile: PowerProfile::BatterySaver,
            provider_overrides: vec![ProviderOverride {
                provider_id: "codex".into(),
                binary_path: Some("/opt/codex".into()),
                extra_args: vec!["--x".into()],
            }],
            mcp_servers: vec![McpServerConfig {
                id: "fs".into(),
                name: "Files".into(),
                command: "mcp-fs".into(),
                args: vec!["--ro".into()],
                env: vec![crate::EnvVar {
                    name: "TOKEN_FILE".into(),
                    value: "/run/tok".into(),
                    sensitive: false,
                    ..Default::default()
                }],
                enabled: true,
                ..McpServerConfig::default()
            }],
            workflows: vec![WorkflowConfig {
                id: "w".into(),
                name: "Review".into(),
                trigger: "/review".into(),
                prompt: "review the diff".into(),
                enabled: false,
                schedule: Some(WorkflowSchedule::Daily {
                    hour: 9,
                    minute: 30,
                    weekdays_only: true,
                }),
                project_id: Some("p1".into()),
            }],
            linear_workspace: "acme".into(),
            jira_site: "acme.atlassian.net".into(),
            ..AppSettings::default()
        };
        engine.save_settings(&settings).unwrap();
        assert_eq!(engine.settings().unwrap(), settings);

        let mcp: McpServerConfig =
            serde_json::from_str(r#"{"id":"a","name":"A","command":"c"}"#).unwrap();
        assert!(mcp.enabled && mcp.args.is_empty());
        let old: McpServerConfig =
            serde_json::from_str(r#"{"id":"a","name":"A","command":"c","env":[["K","v"]]}"#)
                .unwrap();
        assert_eq!(
            (old.env[0].value.as_str(), old.env[0].sensitive),
            ("v", false)
        );

        // Workflows saved before schedules existed still load.
        let wf: WorkflowConfig =
            serde_json::from_str(r#"{"id":"w","name":"W","trigger":"/w","prompt":"p"}"#).unwrap();
        assert!(wf.enabled && wf.schedule.is_none() && wf.project_id.is_none());
    }

    #[test]
    fn custom_theme_colors_persist_and_default_empty() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert_eq!(
            engine.settings().unwrap().custom_theme_colors,
            CustomThemeColors::default()
        );
        let mut s = engine.settings().unwrap();
        s.custom_theme_colors = CustomThemeColors {
            accent: "#F0883E".into(),
            ..CustomThemeColors::default()
        };
        engine.save_settings(&s).unwrap();
        assert_eq!(
            engine.settings().unwrap().custom_theme_colors.accent,
            "#F0883E"
        );
        let partial: CustomThemeColors = serde_json::from_str(r##"{"accent":"#123456"}"##).unwrap();
        assert!(partial.background.is_empty() && partial.accent == "#123456");
    }

    #[test]
    fn onboarding_flag_and_mcp_specs() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert!(!engine.settings().unwrap().onboarding_completed);
        assert!(engine.complete_onboarding().unwrap().onboarding_completed);
        assert!(engine.settings().unwrap().onboarding_completed);
        assert!(!engine.reset_onboarding().unwrap().onboarding_completed);

        let mcp = |id: &str, enabled| McpServerConfig {
            id: id.into(),
            name: id.into(),
            command: format!("mcp-{id}"),
            args: vec!["--x".into()],
            env: vec![crate::EnvVar {
                name: "K".into(),
                value: format!("v-{id}"),
                sensitive: false,
                ..Default::default()
            }],
            enabled,
            ..McpServerConfig::default()
        };
        let mut s = engine.settings().unwrap();
        s.mcp_servers = vec![mcp("a", true), mcp("b", false)];
        engine.save_settings(&s).unwrap();
        let specs = engine.enabled_mcp_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "a");
        assert_eq!(specs[0].command, "mcp-a");
        assert_eq!(specs[0].args, vec!["--x"]);
        assert_eq!(specs[0].env, vec![("K".to_owned(), "v-a".to_owned())]);

        // Perihelion's own server comes last once sharing chats is on.
        engine.set_builtin_mcp(Some(perihelion_acp::McpServerSpec {
            name: "perihelion".into(),
            command: "/Applications/Perihelion.app/Contents/MacOS/perihelion".into(),
            args: vec!["mcp-server".into()],
            env: Vec::new(),
            ..Default::default()
        }));
        // Off by default: an agent only gets it once the user opts in.
        assert_eq!(engine.enabled_mcp_specs().len(), 1);
        s.share_chats_with_agents = true;
        engine.save_settings(&s).unwrap();
        let names: Vec<_> = engine
            .enabled_mcp_specs()
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        assert_eq!(names, ["a", "perihelion"]);
        s.share_chats_with_agents = false;
        engine.save_settings(&s).unwrap();
        assert_eq!(engine.enabled_mcp_specs().len(), 1);
        // Letting agents manage chats needs the server too.
        s.agents_manage_chats = true;
        engine.save_settings(&s).unwrap();
        assert_eq!(engine.enabled_mcp_specs().len(), 2);
    }

    #[test]
    fn corrupt_settings_and_providers_are_backed_up_and_error() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let store = engine.store();
        store.set_setting(SETTINGS_KEY, "{not json").unwrap();
        store.set_setting(CUSTOM_PROVIDERS_KEY, "[oops").unwrap();

        assert!(engine.settings().is_err());
        assert_eq!(
            store.get_setting(SETTINGS_BACKUP_KEY).unwrap().as_deref(),
            Some("{not json")
        );
        assert!(engine.custom_providers().is_err());
        assert_eq!(
            store.get_setting(PROVIDERS_BACKUP_KEY).unwrap().as_deref(),
            Some("[oops")
        );
        assert_eq!(
            engine.settings().unwrap_or_default(),
            AppSettings::default()
        );
    }

    #[test]
    fn snoozing_twice_lists_once_and_waking_removes() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine.snooze_thread("t1", None).unwrap();
        assert_eq!(
            engine.snooze_thread("t1", None).unwrap().snoozed_threads,
            ["t1"]
        );
        assert!(engine.wake_thread("t1").unwrap().snoozed_threads.is_empty());
    }

    #[test]
    fn favorite_and_pin_toggle() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let s = engine.toggle_favorite_model("claude/opus").unwrap();
        assert_eq!(s.favorite_models, vec!["claude/opus"]);
        let s = engine.toggle_favorite_model("codex/gpt").unwrap();
        assert_eq!(s.favorite_models.len(), 2);
        let s = engine.toggle_favorite_model("claude/opus").unwrap();
        assert_eq!(s.favorite_models, vec!["codex/gpt"]);
        assert_eq!(engine.settings().unwrap(), s);

        let s = engine.toggle_pin_thread("t1").unwrap();
        assert_eq!(s.pinned_threads, vec!["t1"]);
        let s = engine.toggle_pin_thread("t1").unwrap();
        assert!(s.pinned_threads.is_empty());
    }

    #[test]
    fn provider_overrides_change_agent_launch() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let id = perihelion_acp::presets().remove(0).id;
        let base = engine.agents().into_iter().find(|a| a.id == id).unwrap();

        let mut s = engine.settings().unwrap();
        s.provider_overrides = vec![ProviderOverride {
            provider_id: id.clone(),
            binary_path: Some("/definitely/not/here".into()),
            extra_args: vec!["--extra".into()],
        }];
        engine.save_settings(&s).unwrap();
        let over = engine.agents().into_iter().find(|a| a.id == id).unwrap();
        assert_eq!(over.launch.program, "/definitely/not/here");
        assert!(!over.available);
        let mut expected = base.launch.args.clone();
        expected.push("--extra".into());
        assert_eq!(over.launch.args, expected);

        // A blank path keeps the preset program; only the args change.
        s.provider_overrides[0].binary_path = Some("  ".into());
        engine.save_settings(&s).unwrap();
        let blank = engine.agents().into_iter().find(|a| a.id == id).unwrap();
        assert_eq!(blank.launch.program, base.launch.program);
        assert_eq!(blank.available, base.available);
    }

    #[test]
    fn notify_desktop_is_a_no_op_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut s = engine.settings().unwrap();
        s.desktop_notifications = false;
        engine.save_settings(&s).unwrap();
        engine.notify_desktop("title", "body with \" and ' quotes");
    }

    #[cfg(unix)]
    #[test]
    fn the_environment_names_the_shell_when_the_setting_does_not() {
        let mut settings = AppSettings::default();
        let shell = |s: &AppSettings, env| s.new_terminal_shell(env);
        assert_eq!(shell(&settings, None), None);
        assert_eq!(shell(&settings, Some(" /bin/sh ")), Some("/bin/sh".into()));
        assert_eq!(shell(&settings, Some("/bin/sh -c ls")), None);
        settings.terminal_shell = "/bin/cat".into();
        assert_eq!(shell(&settings, Some("/bin/sh")), Some("/bin/cat".into()));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_shell_is_used_only_when_it_is_installed() {
        let with = |name: &str| AppSettings {
            terminal_shell: name.into(),
            ..AppSettings::default()
        };
        assert_eq!(with("  ").terminal_shell_program(), None);
        assert_eq!(
            with(" /bin/sh ").terminal_shell_program(),
            Some("/bin/sh".into())
        );
        assert!(with("sh").terminal_shell_program().is_some());
        // Arguments are not part of the setting.
        assert_eq!(with("/bin/sh -c ls").terminal_shell_program(), None);
        // Relative paths that do exist from here.
        let here = tempfile::tempdir_in(".").unwrap();
        std::fs::create_dir(here.path().join("bin")).unwrap();
        std::os::unix::fs::symlink("/bin/sh", here.path().join("bin/zsh")).unwrap();
        let folder = here.path().file_name().unwrap().to_str().unwrap();
        for relative in [format!("./{folder}/bin/zsh"), format!("{folder}/bin/zsh")] {
            assert!(std::path::Path::new(&relative).exists());
            assert_eq!(with(&relative).terminal_shell_program(), None, "{relative}");
        }
    }
}
