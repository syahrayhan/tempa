//! Public labels only. Never index input values, saved commands or credentials.
use super::SettingsTab;
use perihelion_engine::AppSettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Group {
    System,
    Sidebar,
    Confirmations,
    Display,
    Terminal,
    Transcription,
    SpeechServices,
    Recognition,
    Dictionary,
    TranscriptCleanup,
    Microphone,
    ReadAloud,
    Theme,
    Interface,
    Motion,
    Type,
    Background,
    Portable,
    Composer,
    FollowUps,
    FileLinks,
    OpeningThreads,
    ChatActivity,
    ScreenReader,
    Diffs,
    PullRequests,
    Actions,
    Keybindings,
    SnapShots,
    Providers,
    AgentUpdates,
    Accounts,
    UsageAccess,
    UsageProviders,
    Generators,
    Custom,
    Registry,
    Overrides,
    Environment,
    Models,
    Runtime,
    Login,
    OwnTools,
    ToolApprovals,
    Mcp,
    OutsideAgents,
    Labs,
    NewProjects,
    Threads,
    Rules,
    Snooze,
    UsageLimits,
    Settle,
    Titles,
    Browser,
    Devices,
    DeviceSources,
    Wifi,
    ScheduledTasks,
    Workflows,
    Git,
    Github,
    Hosts,
    Repositories,
    Writing,
    Trackers,
    SecretProviders,
    SavedSecrets,
    NewWorktrees,
    Branches,
    Cleanup,
    Updates,
    Activity,
    Storage,
    Processes,
    Diagnostics,
    About,
    Licenses,
    Archived,
    AppUpdates,
}

/// Where a search result leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub(super) group: Group,
    /// The row's title, or the section's.
    pub(super) title: &'static str,
}

impl Group {
    /// Page, section title and alternative terms a person might search for.
    fn info(self) -> (SettingsTab, &'static str, &'static str) {
        match self {
            Self::System => (
                SettingsTab::General,
                "Notifications",
                "desktop notification alert completed approval failed sound toast in-app off",
            ),
            Self::Sidebar => (
                SettingsTab::General,
                "Sidebar",
                "density compact thread rows layout customize branch provider title wrap height project order recent sort working section group folder navigation entries hide show links pull requests issues usage",
            ),
            Self::Confirmations => (
                SettingsTab::General,
                "Confirmations",
                "confirm unpin archive delete quit shortcut hold double press ask",
            ),
            Self::Display => (
                SettingsTab::General,
                "Display",
                "show usage consumed used left limits time format clock 12-hour 24-hour am pm",
            ),
            Self::Terminal => (
                SettingsTab::General,
                "Terminal",
                "terminal shell zsh bash fish",
            ),
            Self::Transcription => (
                SettingsTab::Voice,
                "Transcription",
                "voice input dictation dictate microphone speech to text transcribe audio apple shortcut hold toggle",
            ),
            Self::SpeechServices => (
                SettingsTab::Voice,
                "Cloud services",
                "speech api key openai openrouter elevenlabs whisper scribe custom compatible dictation",
            ),
            Self::Recognition => (
                SettingsTab::Voice,
                "Recognition",
                "spoken language translate english silence filter filler words um uh",
            ),
            Self::Dictionary => (
                SettingsTab::Voice,
                "Dictionary",
                "custom words terms names spelling aliases project vocabulary",
            ),
            Self::TranscriptCleanup => (
                SettingsTab::Voice,
                "Transcript cleanup",
                "punctuation correction cue instructions text generation skip",
            ),
            Self::Microphone => (
                SettingsTab::Voice,
                "Microphone",
                "input device priority test loopback record playback",
            ),
            Self::ReadAloud => (
                SettingsTab::Voice,
                "Read aloud",
                "text to speech tts system voice speak replies speed code elevenlabs grok openrouter",
            ),
            Self::Theme => (
                SettingsTab::Appearance,
                "Themes",
                "light dark system mode color scheme appearance theme preset palette custom colour colors accent create import export vs code open vsx community search install",
            ),
            Self::Interface => (
                SettingsTab::Appearance,
                "Interface",
                "contrast colors colours borders shared right panel width chat column html preview width effort composer context branch worktree math latex panel animations thread groups color background",
            ),
            Self::Motion => (
                SettingsTab::Appearance,
                "Accessibility",
                "motion animations transition reduce motion accessibility system preference",
            ),
            Self::Type => (
                SettingsTab::Appearance,
                "Typography",
                "interface prompt terminal font family size monospace mono code text word wrap",
            ),
            Self::Background => (
                SettingsTab::Appearance,
                "Background",
                "background image wallpaper photo picture behind conversation",
            ),
            Self::Portable => (
                SettingsTab::Appearance,
                "Portable preferences",
                "preset settings import export themes appearance shortcut keybindings transfer json backup restore",
            ),
            Self::Composer => (
                SettingsTab::Chat,
                "Composer",
                "send keyboard shortcut enter message slash command menu unsent draft recovery restart local restore image picture pixels skills advanced",
            ),
            Self::FollowUps => (
                SettingsTab::Chat,
                "Follow-ups",
                "queue follow-ups steer busy running",
            ),
            Self::FileLinks => (
                SettingsTab::Chat,
                "File links",
                "open file link dialog side panel preview",
            ),
            Self::OpeningThreads => (
                SettingsTab::Chat,
                "Opening threads",
                "open chat scroll position last message end jump reading",
            ),
            Self::ChatActivity => (
                SettingsTab::Chat,
                "Activity",
                "tool calls hide show commands edits searches zen quiet noise thinking successful",
            ),
            Self::ScreenReader => (
                SettingsTab::Chat,
                "Screen reader",
                "accessibility voiceover announce announcements status messages window title",
            ),
            Self::Diffs => (
                SettingsTab::Diffs,
                "Diffs",
                "diff split unified colors colorblind whitespace collapsed expanded file state git actions changes panel",
            ),
            Self::PullRequests => (
                SettingsTab::Diffs,
                "Pull requests",
                "browser PR MR merge request",
            ),
            Self::Actions => (
                SettingsTab::Projects,
                "Actions",
                "project scripts commands run test lint build setup worktree settle preview shortcut import perihelion.json",
            ),
            Self::Keybindings => (
                SettingsTab::Keybindings,
                "Workspace Keybindings",
                "keybindings keyboard shortcut hotkey mapping rebind command palette new chat terminal reset unassign",
            ),
            Self::SnapShots => (
                SettingsTab::SnapShots,
                "SnapShots",
                "snapshots screenshot capture window screen recording accessibility app text shortcut sound flash animation",
            ),
            Self::Providers => (
                SettingsTab::Providers,
                "Providers",
                "built-in installed available missing demo agent provider check for provider updates CLI login sign in out accounts ChatGPT Codex OpenAI usage quota limits resets remaining subscription",
            ),
            Self::AgentUpdates => (
                SettingsTab::Providers,
                "Agent updates",
                "cli version release upgrade update all npm pnpm bun homebrew automatic",
            ),
            Self::Accounts => (
                SettingsTab::Providers,
                "Accounts",
                "named profiles switch default rename remove",
            ),
            Self::UsageAccess => (
                SettingsTab::Providers,
                "Usage access",
                "usage page cost tokens history read allow refuse retention keep days",
            ),
            Self::UsageProviders => (
                SettingsTab::Providers,
                "Usage providers",
                "add hub cliproxyapi http source bearer token management key",
            ),
            Self::Generators => (
                SettingsTab::Providers,
                "Text generators",
                "model api openai anthropic openrouter custom compatible key titles commit messages",
            ),
            Self::Custom => (
                SettingsTab::Providers,
                "Custom ACP Providers",
                "local agent custom binary program arguments model",
            ),
            Self::Registry => (
                SettingsTab::Providers,
                "ACP Registry",
                "discover install download update remove agent registry catalog",
            ),
            Self::Overrides => (
                SettingsTab::Providers,
                "Setup",
                "binary path overrides CLI executable program extra launch arguments reset",
            ),
            Self::Environment => (
                SettingsTab::Providers,
                "Environment",
                "environment variables API keys endpoint secret sensitive router per agent",
            ),
            Self::Models => (
                SettingsTab::Providers,
                "Models",
                "custom model id per agent",
            ),
            Self::Runtime => (
                SettingsTab::Providers,
                "Runtime",
                "auto-compact window after hidden skills",
            ),
            Self::Login => (
                SettingsTab::Providers,
                "CLI Sign-in Shortcuts",
                "github gitlab gh glab auth login sign in",
            ),
            Self::OwnTools => (
                SettingsTab::Tools,
                "Perihelion tools",
                "share history search manage chats threads agents start message",
            ),
            Self::ToolApprovals => (
                SettingsTab::Tools,
                "Always allowed tools",
                "always allow in this project approval revoke reset chats tool",
            ),
            Self::OutsideAgents => (
                SettingsTab::Tools,
                "Outside agents",
                "mcp client claude code codex terminal token revoke sharing access",
            ),
            Self::Mcp => (
                SettingsTab::Tools,
                "MCP Servers",
                "model context protocol tools command arguments env environment variables",
            ),
            Self::NewProjects => (
                SettingsTab::Threads,
                "New projects",
                "add project base directory folder clone destination ghq host owner repository root layout",
            ),
            Self::Threads => (
                SettingsTab::Threads,
                "New threads",
                "isolation worktree project root runtime permission mode interaction plan edit response streaming paragraphs check turns",
            ),
            Self::Rules => (
                SettingsTab::Threads,
                "Permission Rules",
                "allow deny execute edit delete command pattern",
            ),
            Self::Snooze => (
                SettingsTab::Threads,
                "Snooze",
                "snooze options presets menu later tonight tomorrow next week",
            ),
            Self::UsageLimits => (
                SettingsTab::Threads,
                "Usage limits",
                "continue resume rate limit reset snooze until limits reset",
            ),
            Self::Settle => (
                SettingsTab::Threads,
                "Auto-settle",
                "settle inactive days archive merge pull request keep",
            ),
            Self::Titles => (
                SettingsTab::Threads,
                "Text generation",
                "generated chat thread titles branch names source control content default provider model prompt custom",
            ),
            Self::Browser => (
                SettingsTab::Browser,
                "Browsing",
                "browser pane profiles cookies logins import safari firefox incognito recording video keys mouse agent floating preview viewport device phone tablet preset page zoom appearance color scheme light dark system search engine address bar open links default browser in-app external claude chrome extension",
            ),
            Self::Devices => (
                SettingsTab::Devices,
                "Devices",
                "simulator emulator ios android xcode adb ffmpeg device hub agents versions",
            ),
            Self::DeviceSources => (
                SettingsTab::Devices,
                "Device sources",
                "add source machine over ssh remote mac linux host phone simulator simlock pool",
            ),
            Self::Wifi => (
                SettingsTab::Devices,
                "Android over Wi-Fi",
                "adb pair connect wireless debugging phone",
            ),
            Self::ScheduledTasks => (
                SettingsTab::ScheduledTasks,
                "Scheduled tasks",
                "schedule automation cron interval daily weekly once run now prompt new task",
            ),
            Self::Workflows => (
                SettingsTab::ScheduledTasks,
                "Workflows",
                "slash command trigger schedule automation prompt run",
            ),
            Self::Hosts => (
                SettingsTab::SourceControl,
                "Source control providers",
                "host github gitlab forgejo gitea codeberg bitbucket atlassian azure devops data center token email server fj gt glab gh az switch off rescan sign in",
            ),
            Self::Github => (
                SettingsTab::SourceControl,
                "GitHub",
                "token account login sign in enterprise gh rescan GH_TOKEN keychain",
            ),
            Self::Git => (
                SettingsTab::SourceControl,
                "Command line tools",
                "CLI git gh glab github gitlab installed missing",
            ),
            Self::Repositories => (
                SettingsTab::SourceControl,
                "Repositories",
                "automatically pull default branch fast forward merge squash rebase method pull request",
            ),
            Self::Writing => (
                SettingsTab::SourceControl,
                "Commits & pull requests",
                "repository conventions conventional commits custom instructions commit messages change merge request titles descriptions body style prompt writer model templates",
            ),
            Self::Trackers => (
                SettingsTab::SourceControl,
                "Issue trackers",
                "linear workspace jira site link connect api key token account team project binding issues",
            ),
            Self::SecretProviders => (
                SettingsTab::Secrets,
                "Secret providers",
                "1password op cli reference credential key token vault refresh",
            ),
            Self::SavedSecrets => (
                SettingsTab::Secrets,
                "Saved secrets",
                "keychain sensitive environment variables api keys tokens stored",
            ),
            Self::NewWorktrees => (
                SettingsTab::Worktrees,
                "Creation",
                "git worktree new worktrees remote origin start",
            ),
            Self::Branches => (SettingsTab::Worktrees, "Branches", "git worktree branch"),
            Self::Cleanup => (
                SettingsTab::Worktrees,
                "Cleanup",
                "prune clean unused git worktrees remove",
            ),
            Self::Updates => (
                SettingsTab::Maintenance,
                "Updates",
                "provider agent CLI version releases interrupted continue restart",
            ),
            Self::Activity => (
                SettingsTab::Maintenance,
                "Background activity",
                "auto fetch interval power profile battery performance locked pause advanced health",
            ),
            Self::Storage => (
                SettingsTab::Maintenance,
                "Storage",
                "database data directory disk usage delete clear screenshots",
            ),
            Self::Processes => (
                SettingsTab::Maintenance,
                "Processes",
                "live processes child memory cpu usage resource history kill stop agents terminals",
            ),
            Self::Diagnostics => (
                SettingsTab::Maintenance,
                "Diagnostics & Privacy",
                "local diagnostics operations performance logs failures errors warnings copy export privacy retention clear upload report clipboard opentelemetry otlp receiver collector metrics",
            ),
            Self::Labs => (
                SettingsTab::Labs,
                "Labs",
                "beta experimental pop out popout thread chat window sidebar folders worktree",
            ),
            Self::Licenses => (
                SettingsTab::About,
                "Legal",
                "open source licenses licences third-party notices",
            ),
            Self::Archived => (
                SettingsTab::Archive,
                "Archived threads",
                "archive restore unarchive reopen deleted history projects chats",
            ),
            Self::AppUpdates => (
                SettingsTab::About,
                "Updates",
                "upgrade release download stable nightly channel new version",
            ),
            Self::About => (
                SettingsTab::About,
                "App Information",
                "perihelion version copy build info welcome page setup onboarding system",
            ),
        }
    }

    /// The titles of its rows, each a search result of its own.
    fn rows(self) -> &'static [&'static str] {
        match self {
            Self::SnapShots => &[
                "Include app text",
                "Capture shortcut",
                "Capture sound",
                "Capture flash",
                "Capture animations",
            ],
            Self::System => &[
                "Thread notifications",
                "Only when a thread needs you",
                "In-app notifications",
            ],
            Self::Sidebar => &[
                "Navigation entries",
                "Project order",
                "Working section",
                "Sidebar thread rows",
            ],
            Self::Confirmations => &[
                "Unpin confirmation",
                "Archive confirmation",
                "Delete confirmation",
                "Terminal close confirmation",
                "Quit shortcut",
            ],
            Self::SecretProviders => &["1Password", "Check a reference"],
            Self::Display => &["Show usage consumed", "Time format"],
            Self::Terminal => &["Terminal shell"],
            Self::Interface => &[
                "Contrast",
                "Shared panel width",
                "Chat width",
                "HTML preview width",
                "Effort display",
                "Render math",
                "Panel animations",
                "Composer context",
                "Thread details",
            ],
            Self::Motion => &["Reduced motion"],
            Self::Type => &[
                "Interface font",
                "Prompt font",
                "Code font",
                "Monospace font",
                "Terminal font",
                "Word wrap",
                "Separate fonts",
            ],
            Self::Background => &["Background image"],
            Self::Transcription => &[
                "Transcribe with",
                "Test model",
                "Raw audio",
                "Dictation shortcut",
            ],
            Self::SpeechServices => &[
                "OpenAI",
                "Grok Voice Transcribe",
                "OpenRouter",
                "ElevenLabs",
                "Custom (OpenAI-compatible)",
            ],
            Self::Recognition => &[
                "Language",
                "Translate to English",
                "Silence filtering",
                "Remove filler words",
            ],
            Self::Dictionary => &["Your dictionary", "Project dictionary"],
            Self::TranscriptCleanup => &[
                "Clean up transcripts",
                "Cleanup model",
                "Cleanup instructions",
                "Correction cue",
            ],
            Self::Microphone => &["Microphone", "Test microphone"],
            Self::ReadAloud => &[
                "Speech provider",
                "Model",
                "Voice",
                "Reading speed",
                "Read code blocks",
                "Preview",
            ],
            Self::Composer => &[
                "Send shortcut",
                "Show / menu",
                "Rich text composer",
                "Recover unsent drafts",
                "Resize image attachments",
                "Show skills in slash menu",
            ],
            Self::FollowUps => &["Follow-up behavior"],
            Self::FileLinks => &["Open file links in", "Open subagents and side chats in"],
            Self::OpeningThreads => &["Open threads at your last message"],
            Self::ChatActivity => &["Tool calls in chat"],
            Self::ScreenReader => &["Screen reader announcements", "Screen reader window title"],
            Self::Diffs => &[
                "Diff colors",
                "Hide whitespace changes",
                "Default diff file state",
                "Diff layout",
                "Open pull requests and changes panels proactively",
                "Git actions",
                "Open pull requests in Perihelion",
            ],
            Self::PullRequests => &["Open new pull requests in the browser"],
            Self::Actions => &["Add action"],
            Self::OwnTools => &[
                "Share chat history with agents",
                "Let agents start and message chats",
            ],
            Self::NewProjects => &["Add project starts in", "Clone into host folders"],
            Self::Threads => &[
                "New threads",
                "Permissions",
                "Interaction mode",
                "Response streaming",
                "Suggest next prompt",
                "Check after each turn",
                "Fallback model",
            ],
            Self::Snooze => &["Snooze options"],
            Self::UsageLimits => &["Resume after usage limits"],
            Self::Settle => &[
                "Auto-settle merged threads",
                "Auto-settle inactive threads",
                "Days of inactivity before auto-settle",
                "Keep threads with a PR",
                "Archive merged threads",
            ],
            Self::Browser => &[
                "Browser profiles",
                "Agent browser access",
                "Auto-show floating preview",
                "Open links in",
                "Default browser viewport",
                "Default browser zoom",
                "Default browser appearance",
                "Search engine",
                "Browser recording frame rate",
                "Show key presses in recordings",
                "Show mouse presses in recordings",
            ],
            Self::Providers => &["Status", "Display name", "Accent color", "Usage access"],
            Self::AgentUpdates => &[
                "Update all providers",
                "Automatically update provider CLIs",
                "Health check interval",
            ],
            Self::Accounts => &["Terminal account"],
            Self::Overrides => &["Binary path", "Launch arguments", "Command"],
            Self::Runtime => &[
                "Auto-compact after",
                "Compact idle threads",
                "Hidden skills",
            ],
            Self::UsageAccess => &[
                "Claude Code",
                "Codex",
                "OpenCode",
                "Antigravity",
                "Pi",
                "GitHub Copilot",
                "Muse Code",
                "Cursor",
                "Usage history",
            ],
            Self::Devices => &[
                "Use devices",
                "Agents can use devices",
                "Device hub",
                "iOS",
                "Android",
            ],
            Self::DeviceSources => &["Local simulators"],
            Self::Wifi => &["Pair", "Connect"],
            Self::Titles => &["Text generation model", "Thread title instructions"],
            Self::Github => &["GitHub token", "GitHub account"],
            Self::Hosts => &[
                "Sign-ins",
                "GitHub",
                "GitLab",
                "Forgejo / Gitea",
                "Bitbucket",
                "Bitbucket access token",
                "Atlassian email and API token",
                "Bitbucket Data Center",
                "Azure DevOps",
                "GitCafe",
                "GitCafe token",
                "TanStack Source",
                "TanStack Source token",
                "Cursor Origin",
            ],
            Self::Trackers => &["Linear", "Jira Cloud"],
            Self::Repositories => &["Automatically pull", "Default merge method"],
            Self::Writing => &[
                "Source control writer model",
                "Commit and pull request writing",
                "Follow pull request templates",
                "Remove agent credits when merging",
                "Review guides",
                "Review guide model",
                "Review guide instructions",
            ],
            Self::NewWorktrees => &["Worktree location", "Start from remote", "Submodules"],
            Self::Branches => &["Worktree branch naming"],
            Self::Cleanup => &[
                "Automatic worktree cleanup",
                "Unused worktrees",
                "Delete worktrees with deleted threads",
                "Delete merged worktrees",
                "Delete inactive worktrees",
                "Delete settled worktrees",
                "Delete unchanged worktrees",
                "Keep worktrees with local changes",
            ],
            Self::Updates => &["Provider update checks", "Continue threads after restarts"],
            Self::Activity => &[
                "Background activity",
                "Shared policy",
                "Git fetch interval",
                "Provider health interval",
                "Pause when host is locked",
                "Pause on host low power",
                "Pause on battery",
                "Reset background activity",
                "Keep awake while agents work",
            ],
            Self::Storage => &[
                "Delete old browser artifacts",
                "Delete old rotated logs",
                "Delete now",
                "Device screenshots",
            ],
            Self::Labs => &[
                "Thread groups",
                "Group color background",
                "Group threads by project",
                "Two-line folder rows",
                "Broadcast mode",
                "Thread pop-out windows",
                "Fast worktree checkout",
                "Delete old tool calls",
            ],
            Self::Licenses => &["Open source licenses"],
            Self::Processes => &["Running processes", "Resource history"],
            Self::Diagnostics => &[
                "Export to an OpenTelemetry receiver",
                "Receiver endpoint",
                "Receiver headers",
                "Collect local operation diagnostics",
                "Recent failures",
                "Live logs",
            ],
            Self::OutsideAgents => &["Add an outside agent"],
            Self::AppUpdates => &[
                "Version",
                "Check for Perihelion updates",
                "Update track",
                "perihelion command",
            ],
            _ => &[],
        }
    }

    /// More words a row is found by: what it was called before, and the rows
    /// that only show after a choice in it.
    fn row_words(row: &str) -> &'static str {
        match row {
            "Approval or input needed" => "approval needed needs approval asks a question",
            "perihelion command" => "cli terminal shell path install command line tool",
            "Only when a thread needs you" => "task completed finished quiet",
            "Failed" => "task failed",
            "Group threads by project" => "group chats by project",
            "Separate fonts" => "prompt font code font terminal font",
            "Interface font" | "Prompt font" | "Code font" | "Monospace font" | "Terminal font" => {
                "font family size"
            }
            "Show / menu" => "show slash command menu",
            "Default browser appearance" => "color scheme light dark",
            "Search engine" => "custom search url",
            "New threads" => "where new threads work git worktree project root",
            "Permissions" => "runtime mode",
            "Health check interval" => "refresh availability background probes seconds off",
            "Resume after usage limits" => "continue after usage limit",
            "Continue threads after restarts" => "continue interrupted turns",
            "Auto-settle inactive threads" => "settle quiet chats",
            "Auto-settle merged threads" => "settle chats when a pull request merges or closes",
            "Archive merged threads" => "archive chats when a pull request merges",
            "Git fetch interval" => "auto-fetch interval",
            "Background activity" => "power profile balanced performance battery saver advanced",
            "Compact idle threads" => "claude prompt cache expires tokens /compact idle",
            "Delete old tool calls" => "database size storage disk history prune reasoning output",
            "Provider update checks" => "newer versions available codex claude",
            "Keep awake while agents work" => {
                "caffeinate sleep prevent stay awake power laptop lid inhibit"
            }
            "Start from remote" => "start worktrees from remote",
            "Submodules" => "git submodule recursive top level skip",
            "Worktree location" => "worktrees folder directory disk",
            "Fast worktree checkout" => "apfs clone copy on write speed",
            "Delete now" => "storage cleanup run now results report removed kept failed",
            "Delete inactive worktrees" => "worktree cleanup retention days disk",
            "Thread title instructions" => "rename regenerate style prompt",
            "Worktree branch naming" => {
                "branch prefix static semantic branch naming instructions custom"
            }
            "Commit and pull request writing" => {
                "custom commit and pull request instructions style"
            }
            _ => "",
        }
    }

    pub(super) fn title(self) -> &'static str {
        self.info().1
    }
    pub(super) fn tab(self) -> SettingsTab {
        self.info().0
    }
    /// In the order the pages show them.
    const ALL: &[Self] = &[
        Self::System,
        Self::Sidebar,
        Self::Confirmations,
        Self::Display,
        Self::Terminal,
        Self::Transcription,
        Self::SpeechServices,
        Self::Recognition,
        Self::Dictionary,
        Self::TranscriptCleanup,
        Self::Microphone,
        Self::ReadAloud,
        Self::Theme,
        Self::Interface,
        Self::Motion,
        Self::Type,
        Self::Background,
        Self::Portable,
        Self::Composer,
        Self::FollowUps,
        Self::FileLinks,
        Self::OpeningThreads,
        Self::ChatActivity,
        Self::ScreenReader,
        Self::Diffs,
        Self::PullRequests,
        Self::Actions,
        Self::Keybindings,
        Self::SnapShots,
        Self::Providers,
        Self::AgentUpdates,
        Self::Accounts,
        Self::Overrides,
        Self::Environment,
        Self::Models,
        Self::Runtime,
        Self::Custom,
        Self::Registry,
        Self::UsageAccess,
        Self::UsageProviders,
        Self::Generators,
        Self::Login,
        Self::OwnTools,
        Self::ToolApprovals,
        Self::Mcp,
        Self::OutsideAgents,
        Self::NewProjects,
        Self::Threads,
        Self::Rules,
        Self::Snooze,
        Self::UsageLimits,
        Self::Settle,
        Self::Titles,
        Self::Browser,
        Self::Devices,
        Self::DeviceSources,
        Self::Wifi,
        Self::ScheduledTasks,
        Self::Workflows,
        Self::Git,
        Self::Github,
        Self::Hosts,
        Self::Repositories,
        Self::Writing,
        Self::Trackers,
        Self::NewWorktrees,
        Self::Branches,
        Self::Cleanup,
        Self::SecretProviders,
        Self::SavedSecrets,
        Self::Updates,
        Self::Activity,
        Self::Storage,
        Self::Processes,
        Self::Diagnostics,
        Self::Labs,
        Self::About,
        Self::Licenses,
        Self::Archived,
        Self::AppUpdates,
    ];

    /// Puts the interface preferences of this section back to their defaults
    /// and names the ones that were not. Never touches providers, sign-ins,
    /// commands, permissions or project data.
    fn restore(self, current: &mut AppSettings, default: &AppSettings) -> Vec<&'static str> {
        let mut labels = Vec::new();
        macro_rules! restore {
            ($($field:ident => $label:literal),* $(,)?) => {{
                $(if current.$field != default.$field {
                    current.$field = default.$field.clone();
                    labels.push($label);
                })*
            }};
        }
        match self {
            Self::System => restore! {
                desktop_notifications => "Thread notifications",
                notification_sound => "Notification sound",
                notify_on_completed => "Only when a thread needs you",
                in_app_notifications => "In-app notifications",
                notify_on_approval => "Approval or input needed",
                notify_on_failed => "Failed",
                notify_only_in_background => "Only when Perihelion is in the background",
            },
            Self::Sidebar => restore! {
                hidden_navigation => "Navigation entries",
                project_order => "Project order",
                working_section => "Working section",
                sidebar_row_layout => "Sidebar thread rows",
            },
            Self::Confirmations => restore! {
                confirm_unpin => "Unpin confirmation",
                confirm_archive => "Archive confirmation",
                confirm_delete => "Delete confirmation",
                confirm_terminal_close => "Terminal close confirmation",
                quit_shortcut => "Quit shortcut",
            },
            Self::Display => restore! {
                show_usage_consumed => "Show usage consumed",
                time_format => "Time format",
            },
            Self::Terminal => restore! { terminal_shell => "Terminal shell" },
            Self::Theme => restore! {
                follow_system_appearance => "Follow the system appearance",
                theme_preset => "Theme preset",
                theme_light => "Light theme",
                theme_dark => "Dark theme",
            },
            Self::Interface => restore! {
                appearance_contrast => "Contrast",
                shared_panel_width => "Shared panel width",
                message_width => "Chat width",
                html_preview_width => "HTML preview width",
                effort_bars => "Effort display",
                render_math => "Render math",
                panel_animation_ms => "Panel animations",
                composer_context => "Composer context",
                hidden_details => "Thread details",
            },
            Self::Motion => restore! { always_reduce_motion => "Reduced motion" },
            Self::Type => restore! {
                ui_font => "Interface font",
                prompt_font => "Prompt font",
                code_font => "Code font",
                terminal_font => "Terminal font",
                separate_fonts => "Separate fonts",
                prompt_font_size => "Prompt font size",
                terminal_font_size => "Terminal font size",
                word_wrap => "Word wrap",
                font_size => "Interface font size",
                mono_font_size => "Monospace font size",
            },
            Self::Transcription => {
                if current.voice.shortcut != default.voice.shortcut {
                    current.voice.shortcut = default.voice.shortcut;
                    labels.push("Dictation shortcut");
                }
                if current.voice.raw_audio != default.voice.raw_audio {
                    current.voice.raw_audio = default.voice.raw_audio;
                    labels.push("Raw audio");
                }
            }
            Self::Recognition => {
                macro_rules! voice {
                    ($($field:ident => $label:literal),*) => {$(
                        if current.voice.$field != default.voice.$field {
                            current.voice.$field.clone_from(&default.voice.$field);
                            labels.push($label);
                        }
                    )*};
                }
                voice!(
                    language => "Language",
                    translate => "Translate to English",
                    silence_filtering => "Silence filtering",
                    remove_fillers => "Remove filler words"
                );
            }
            Self::TranscriptCleanup => {
                if current.voice.cleanup != default.voice.cleanup {
                    current.voice.cleanup = default.voice.cleanup;
                    labels.push("Clean up transcripts");
                }
                // The instructions stay, as every prompt the user wrote does.
                if current.voice.cleanup_model != default.voice.cleanup_model {
                    current.voice.cleanup_model = None;
                    labels.push("Cleanup model");
                }
            }
            Self::ReadAloud => {
                if current.voice.read_aloud != default.voice.read_aloud
                    || current.voice.read_cloud != default.voice.read_cloud
                {
                    current.voice.read_aloud = default.voice.read_aloud;
                    current.voice.read_cloud = default.voice.read_cloud;
                    labels.push("Speech provider");
                }
                if current.voice.read_model != default.voice.read_model {
                    current.voice.read_model.clear();
                    labels.push("Model");
                }
                if current.voice.read_voice != default.voice.read_voice {
                    current.voice.read_voice.clear();
                    labels.push("Voice");
                }
                if current.voice.read_speed != default.voice.read_speed {
                    current.voice.read_speed = default.voice.read_speed;
                    labels.push("Reading speed");
                }
                if current.voice.read_code != default.voice.read_code {
                    current.voice.read_code = default.voice.read_code;
                    labels.push("Read code blocks");
                }
            }
            Self::Composer => restore! {
                send_shortcut => "Send shortcut",
                show_slash_menu => "Show / menu",
                rich_text_composer => "Rich text composer",
                resize_image_attachments => "Resize image attachments",
                show_skills_in_slash_menu => "Show skills in slash menu",
            },
            Self::FollowUps => restore! { queue_follow_ups => "Follow-up behavior" },
            Self::FileLinks => restore! {
                open_file_links_in_panel => "Open file links in",
                open_side_threads_in_main => "Open subagents and side chats in",
            },
            Self::OpeningThreads => restore! {
                open_threads_at_last_message => "Open threads at your last message",
            },
            Self::ChatActivity => restore! { tool_calls => "Tool calls in chat" },
            Self::ScreenReader => restore! {
                screen_reader_announcements => "Screen reader announcements",
                screen_reader_window_title => "Screen reader window title",
            },
            Self::Diffs => restore! {
                diff_colors => "Diff colors",
                diff_ignore_whitespace => "Hide whitespace changes",
                diff_files_collapsed => "Default diff file state",
                default_diff_layout => "Diff layout",
                open_changes_proactively => "Open pull requests and changes panels proactively",
                show_git_actions => "Git actions",
                pull_request_links_open_in_app => "Open pull requests in Perihelion",
            },
            Self::Labs => restore! {
                thread_groups_enabled => "Thread groups",
                thread_group_tint => "Group color background",
                project_folders => "Group threads by project",
                two_line_folder_rows => "Two-line folder rows",
                broadcast_mode => "Broadcast mode",
                thread_popout_windows => "Thread pop-out windows",
                fast_worktree_checkout => "Fast worktree checkout",
                delete_old_tool_calls => "Delete old tool calls",
            },
            Self::PullRequests => restore! {
                open_pr_in_browser => "Open new pull requests in the browser",
            },
            Self::NewProjects => restore! {
                add_project_base => "Add project starts in",
                clone_into_host_folders => "Clone into host folders",
            },
            Self::Threads => restore! {
                streaming_mode => "Response streaming",
                suggest_next_prompt => "Suggest next prompt",
            },
            Self::Repositories => restore! {
                auto_pull => "Automatically pull",
                merge_method => "Default merge method",
            },
            Self::Writing => restore! {
                remove_agent_credits_on_merge => "Remove agent credits when merging",
            },
            Self::Snooze => restore! { snooze_presets => "Snooze options" },
            Self::Titles => {
                // The user's own instructions stay, as every prompt does.
                let own = &current.text_generation;
                let restored = perihelion_engine::TextGenerationSettings {
                    branch_instructions: own.branch_instructions.clone(),
                    custom_instructions: own.custom_instructions.clone(),
                    ..default.text_generation.clone()
                };
                if *own != restored {
                    current.text_generation = restored;
                    labels.push("Text generation");
                }
            }
            Self::Settle => restore! {
                auto_settle_merged => "Auto-settle merged threads",
                auto_settle_days => "Auto-settle inactive threads",
                settle_keep_pr => "Keep threads with a PR",
            },
            Self::Browser => restore! {
                browser_auto_float => "Auto-show floating preview",
                browser_link_target => "Open links in",
                browser_viewport => "Default browser viewport",
                browser_zoom => "Default browser zoom",
                browser_appearance => "Default browser appearance",
                browser_search_engine => "Search engine",
                browser_recording_frame_rate => "Browser recording frame rate",
                browser_recording_show_keys => "Show key presses in recordings",
                browser_recording_show_mouse => "Show mouse presses in recordings",
            },
            Self::Activity => restore! {
                power_profile => "Background activity",
                auto_fetch_secs => "Git fetch interval",
                provider_health_secs => "Provider health interval",
                pause_when_locked => "Pause when host is locked",
                pause_when_low_power => "Pause on host low power",
                pause_when_on_battery => "Pause on battery",
                keep_awake => "Keep awake while agents work",
            },
            Self::NewWorktrees => restore! { start_worktree_from_remote => "Start from remote" },
            Self::Cleanup => restore! { cleanup => "Cleanup rules" },
            // Whether capture is on at all is consent, not a preference.
            Self::SnapShots => {
                macro_rules! snap {
                    ($($field:ident => $label:literal),*) => {$(
                        if current.snap_shot.$field != default.snap_shot.$field {
                            current.snap_shot.$field.clone_from(&default.snap_shot.$field);
                            labels.push($label);
                        }
                    )*};
                }
                snap!(
                    include_app_text => "Include app text",
                    shortcut => "Capture shortcut",
                    play_sound => "Capture sound",
                    sound => "Capture sound",
                    flash => "Capture flash",
                    animations => "Capture animations"
                );
                labels.dedup();
            }
            Self::Keybindings => {
                // Explicitly saving the default chord is not a real change.
                labels.extend(crate::keybindings::SHORTCUTS.iter().filter_map(|shortcut| {
                    current.keybindings.get(shortcut.id).and_then(|stored| {
                        (stored.as_deref() != shortcut.default_chord()).then_some(shortcut.label)
                    })
                }));
                if !labels.is_empty() {
                    current.keybindings.clone_from(&default.keybindings);
                }
            }
            _ => {}
        }
        labels
    }

    /// Restores the interface preferences; names what changed.
    pub(super) fn restore_all(settings: &mut AppSettings) -> Vec<&'static str> {
        let default = AppSettings::default();
        Self::ALL
            .iter()
            .flat_map(|group| group.restore(settings, &default))
            .collect()
    }

    /// Every section and row, with its page and search words.
    pub(super) fn entries() -> Vec<(Found, &'static str, String)> {
        let mut entries: Vec<(Found, &'static str, String)> = Vec::new();
        for &group in Self::ALL {
            let (tab, title, terms) = group.info();
            let page = tab.label();
            let rows = group
                .rows()
                .iter()
                .map(|&row| (row, Self::row_words(row).to_owned()));
            for (title, words) in std::iter::once((title, terms.to_owned())).chain(rows) {
                if !entries.iter().any(|(found, _, _)| found.title == title) {
                    entries.push((Found { group, title }, page, words));
                }
            }
        }
        entries
    }

    /// Settings and sections whose words match every term, titles first.
    pub(super) fn search(query: &str) -> Vec<Found> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let has = |text: &str| query.split_whitespace().all(|term| text.contains(term));
        let mut found: Vec<(u8, Found)> = Vec::new();
        for &group in Self::ALL {
            let (tab, title, terms) = group.info();
            let page = tab.label().to_lowercase();
            // The other words of a section lead to the section, not to each row.
            let words = format!("{page} {} {}", title.to_lowercase(), terms.to_lowercase());
            let rows = group
                .rows()
                .iter()
                .map(|&row| (row, Self::row_words(row).to_owned()));
            for (title, words) in std::iter::once((title, words)).chain(rows) {
                let name = title.to_lowercase();
                let rank = if name.starts_with(&query) {
                    0
                } else if has(&name) {
                    1
                } else if has(&format!("{page} {name} {words}")) {
                    2
                } else {
                    continue;
                };
                found.push((rank, Found { group, title }));
            }
        }
        found.sort_by_key(|(rank, _)| *rank);
        found.dedup_by_key(|(_, found)| *found);
        found.into_iter().map(|(_, found)| found).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(query: &str) -> Vec<&'static str> {
        Group::search(query).iter().map(|f| f.title).collect()
    }

    #[test]
    fn search_finds_rows_first_and_sections_by_their_other_words() {
        assert_eq!(titles("  PERMISSION   deny "), ["Permission Rules"]);
        assert_eq!(titles("interface font"), ["Interface font", "Typography"]);
        assert_eq!(titles("reduce motion"), ["Reduced motion", "Accessibility"]);
        for query in [
            "ChatGPT",
            "chat gpt",
            "Codex account",
            "OpenAI login",
            "quota",
        ] {
            assert_eq!(titles(query), ["Providers"]);
        }
        assert_eq!(titles("copy diagnostics"), ["Diagnostics & Privacy"]);
        for query in ["simlock", "device pool"] {
            assert_eq!(titles(query), ["Device sources"], "{query}");
        }
        for (query, first) in [
            ("Custom search URL", "Search engine"),
            ("Terminal font", "Separate fonts"),
            ("color scheme", "Themes"),
            (
                "Continue interrupted turns",
                "Continue threads after restarts",
            ),
            ("Settle quiet chats", "Auto-settle inactive threads"),
            ("Hidden skills", "Runtime"),
            ("Copy build info", "App Information"),
        ] {
            assert!(titles(query).contains(&first), "{query}");
        }
        assert!(titles("workflow gitlab").is_empty());
        assert!(titles("  ").is_empty());
    }

    #[test]
    fn restoring_defaults_names_and_resets_interface_preferences_only() {
        let mut settings = AppSettings::default();
        assert!(Group::restore_all(&mut settings).is_empty());
        settings.permission_rules = "sensitive rule".into();
        settings.custom_title_instructions = "sensitive prompt".into();
        settings.voice.cleanup_instructions = "sensitive prompt".into();
        settings.default_provider_id = Some("sensitive profile".into());
        settings.share_chats_with_agents = true;
        settings.onboarding_completed = true;
        let kept = settings.clone();
        assert!(Group::restore_all(&mut settings).is_empty());
        settings.voice.cleanup_model = Some(perihelion_engine::TextModel::Off);
        settings.always_reduce_motion = true;
        settings.message_width = perihelion_engine::ChatWidth::Wide;
        settings
            .keybindings
            .insert("chat.new".into(), Some("mod-n".into()));
        settings.keybindings.insert("view.files".into(), None);
        assert_eq!(
            Group::restore_all(&mut settings),
            [
                "Cleanup model",
                "Chat width",
                "Reduced motion",
                "Toggle File Explorer"
            ]
        );
        assert_eq!(settings, kept);
    }

    #[test]
    fn restoring_defaults_turns_start_from_remote_on_again() {
        let mut settings = AppSettings {
            start_worktree_from_remote: false,
            ..Default::default()
        };
        assert_eq!(Group::restore_all(&mut settings), ["Start from remote"]);
        assert!(settings.start_worktree_from_remote);
    }

    #[test]
    fn every_page_and_section_is_reachable() {
        for (_, tabs) in SettingsTab::GROUPS {
            for tab in tabs {
                assert!(
                    Group::search(tab.label())
                        .iter()
                        .any(|f| f.group.tab() == *tab)
                );
            }
        }
        for &group in Group::ALL {
            let found = Group::search(group.title());
            assert!(
                found
                    .iter()
                    .any(|f| f.group == group && f.title == group.title())
            );
        }
    }
}
