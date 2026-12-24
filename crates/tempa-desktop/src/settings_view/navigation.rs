//! Public labels only. Never index input values, saved commands or credentials.
use super::SettingsTab;
use tempa_engine::AppSettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Group {
    Composer,
    Agents,
    System,
    Theme,
    Motion,
    Type,
    Background,
    Portable,
    Providers,
    Generators,
    Custom,
    Registry,
    Overrides,
    Environment,
    Login,
    Threads,
    Sidebar,
    Browser,
    Keybindings,
    Git,
    Titles,
    Writing,
    Rules,
    Mcp,
    Workflows,
    Trackers,
    About,
    Diagnostics,
    Storage,
}

impl Group {
    /// Category, section title and alternative terms a person might search for.
    fn info(self) -> (SettingsTab, &'static str, &'static str) {
        match self {
            Self::Composer => (
                SettingsTab::General,
                "Composer & Chat",
                "send keyboard shortcut enter message response streaming paragraphs slash command menu queue follow-ups unsent draft recovery restart local restore",
            ),
            Self::Agents => (
                SettingsTab::General,
                "Agent Defaults",
                "runtime interaction plan edit check turns continue usage limit resume interrupted share history manage chats",
            ),
            Self::System => (
                SettingsTab::General,
                "Notifications & System",
                "desktop notification completed approval failed background focus sound power profile battery performance quit shortcut terminal shell",
            ),
            Self::Theme => (
                SettingsTab::Appearance,
                "Theme",
                "light dark system mode theme preset palette custom colour colors accent create import export vs code",
            ),
            Self::Motion => (
                SettingsTab::Appearance,
                "Accessibility",
                "motion animations transition reduce motion accessibility system preference",
            ),
            Self::Type => (
                SettingsTab::Appearance,
                "Typography & Layout",
                "interface prompt terminal font family size monospace mono code text word wrap chat column width pixels diff split unified diff colors colorblind whitespace collapsed expanded file state",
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
            Self::Providers => (
                SettingsTab::Providers,
                "Agents & Accounts",
                "built-in installed available missing demo agent provider CLI login sign in out accounts ChatGPT Codex OpenAI usage quota limits resets remaining subscription",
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
                "Binary Path Overrides",
                "CLI executable program binary path extra arguments reset",
            ),
            Self::Environment => (
                SettingsTab::Providers,
                "Environment & models",
                "environment variables API keys endpoint secret sensitive router custom model id per agent",
            ),
            Self::Login => (
                SettingsTab::Providers,
                "CLI Sign-in Shortcuts",
                "github gitlab gh glab auth login sign in",
            ),
            Self::Threads => (
                SettingsTab::Workspace,
                "Threads & Worktrees",
                "new thread isolation project root git branch remote archive merge delete confirm",
            ),
            Self::Sidebar => (
                SettingsTab::Workspace,
                "Sidebar",
                "density compact comfortable project order recent sort working section group folder settle",
            ),
            Self::Keybindings => (
                SettingsTab::Keybindings,
                "Workspace Keybindings",
                "keybindings keyboard shortcut hotkey mapping rebind command palette new chat terminal reset unassign",
            ),
            Self::Git => (
                SettingsTab::Workspace,
                "Git & Pull Requests",
                "auto fetch background interval browser PR MR CLI git gh glab",
            ),
            Self::Titles => (
                SettingsTab::Workspace,
                "Text generation",
                "generated chat thread title instructions worktree branch naming prefix model",
            ),
            Self::Writing => (
                SettingsTab::Workspace,
                "Commit & pull request writing",
                "source control writer model conventional commits repository conventions custom instructions templates",
            ),
            Self::Rules => (
                SettingsTab::Workspace,
                "Permission Rules",
                "allow deny execute edit delete command pattern",
            ),
            Self::Mcp => (
                SettingsTab::Integrations,
                "MCP Servers",
                "model context protocol tools command arguments env environment variables",
            ),
            Self::Workflows => (
                SettingsTab::Integrations,
                "Workflows",
                "slash command trigger schedule automation prompt run",
            ),
            Self::Trackers => (
                SettingsTab::Integrations,
                "Issue Trackers",
                "linear workspace jira site link",
            ),
            Self::About => (
                SettingsTab::About,
                "App Information",
                "tempa version setup wizard onboarding system",
            ),
            Self::Browser => (
                SettingsTab::Browser,
                "Browsing",
                "browser pane viewport device phone tablet preset page zoom appearance color scheme light dark system search engine address bar open links default browser in-app external",
            ),
            Self::Diagnostics => (
                SettingsTab::About,
                "Diagnostics & Privacy",
                "local diagnostics operations performance copy export privacy retention clear upload report clipboard",
            ),
            Self::Storage => (
                SettingsTab::About,
                "Storage & Maintenance",
                "database data directory disk usage prune clean unused git worktrees delete clear screenshots",
            ),
        }
    }

    pub(super) fn title(self) -> &'static str {
        self.info().1
    }
    pub(super) fn tab(self) -> SettingsTab {
        self.info().0
    }
    const ALL: &[Self] = &[
        Self::Composer,
        Self::Agents,
        Self::System,
        Self::Theme,
        Self::Motion,
        Self::Type,
        Self::Background,
        Self::Portable,
        Self::Providers,
        Self::Generators,
        Self::Custom,
        Self::Registry,
        Self::Overrides,
        Self::Environment,
        Self::Login,
        Self::Threads,
        Self::Sidebar,
        Self::Browser,
        Self::Keybindings,
        Self::Git,
        Self::Titles,
        Self::Writing,
        Self::Rules,
        Self::Mcp,
        Self::Workflows,
        Self::Trackers,
        Self::About,
        Self::Diagnostics,
        Self::Storage,
    ];

    /// Only compare ordinary interface preferences, never values such as
    /// providers, login state, commands, permissions, or project data.
    fn changed_labels(self, current: &AppSettings, default: &AppSettings) -> Vec<&'static str> {
        let mut labels = Vec::new();
        macro_rules! compare {
            ($($field:ident => $label:literal),* $(,)?) => {{
                $(if current.$field != default.$field { labels.push($label); })*
            }};
        }
        match self {
            Self::Composer => compare! {
                send_shortcut => "Send shortcut",
                streaming_mode => "Streaming display",
                show_slash_menu => "Slash command menu",
            },
            Self::System => compare! {
                desktop_notifications => "Desktop notifications",
                notify_on_completed => "Task completed",
                notify_on_approval => "Needs approval",
                notify_on_failed => "Task failed",
                notify_only_in_background => "Only in background",
                notification_sound => "Notification sound",
                power_profile => "Power profile",
                quit_shortcut => "Quit shortcut",
                terminal_shell => "Terminal shell",
            },
            Self::Theme => {
                compare! {
                    dark_mode => "Light or dark mode",
                    follow_system_appearance => "Follow the system appearance",
                    theme_preset => "Theme preset",
                    theme_light => "Light theme",
                    theme_dark => "Dark theme",
                }
            }
            Self::Motion => compare! { always_reduce_motion => "Reduced motion" },
            Self::Type => compare! {
                font_size => "Interface font size",
                mono_font_size => "Monospace font size",
                chat_width => "Chat width",
                default_diff_layout => "Default diff layout",
                diff_colors => "Diff colors",
                diff_ignore_whitespace => "Hide whitespace changes",
                diff_files_collapsed => "Default diff file state",
                show_git_actions => "Git actions",
                open_changes_proactively => "Open the changes panel proactively",
                ui_font => "Interface font",
                prompt_font => "Prompt font",
                code_font => "Code font",
                terminal_font => "Terminal font",
                separate_fonts => "Separate fonts",
                word_wrap => "Word wrap",
            },
            Self::Background => compare! { background_image => "Background image" },
            Self::Sidebar => compare! {
                sidebar_density => "Sidebar density",
                project_order => "Project sort order",
                working_section => "Working section",
                project_folders => "Group chats by project",
                auto_settle_days => "Settle quiet chats",
            },
            Self::Titles => compare! {
                text_generation => "Text generation",
            },
            Self::Browser => compare! {
                browser_link_target => "Open links in",
                browser_viewport => "Default browser viewport",
                browser_zoom => "Default browser zoom",
                browser_appearance => "Default browser appearance",
                browser_search_engine => "Search engine",
            },
            Self::Keybindings => {
                // Explicitly saving the default chord is not a real change.
                labels.extend(crate::keybindings::SHORTCUTS.iter().filter_map(|shortcut| {
                    current.keybindings.get(shortcut.id).and_then(|stored| {
                        (stored.as_deref() != Some(shortcut.default)).then_some(shortcut.label)
                    })
                }));
            }
            _ => {}
        }
        labels
    }

    pub(super) fn search_results(
        query: &str,
        changed_only: bool,
        settings: &AppSettings,
    ) -> Vec<(Self, Vec<&'static str>)> {
        if !changed_only {
            return Self::search(query)
                .into_iter()
                .map(|group| (group, Vec::new()))
                .collect();
        }
        let default = AppSettings::default();
        let query = query.trim().to_lowercase();
        Self::ALL
            .iter()
            .copied()
            .filter_map(|group| {
                let labels = group.changed_labels(settings, &default);
                if labels.is_empty() {
                    return None;
                }
                let haystack = format!(
                    "{} {} {}",
                    group.tab().label(),
                    group.title(),
                    labels.join(" ")
                )
                .to_lowercase();
                query
                    .split_whitespace()
                    .all(|term| haystack.contains(term))
                    .then_some((group, labels))
            })
            .collect()
    }

    pub(super) fn search(query: &str) -> Vec<Self> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        Self::ALL
            .iter()
            .copied()
            .filter(|group| {
                let (tab, title, terms) = group.info();
                let haystack = format!("{} {title} {terms}", tab.label()).to_lowercase();
                query.split_whitespace().all(|term| haystack.contains(term))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_spans_categories_and_matches_all_terms() {
        assert_eq!(Group::search("  PERMISSION   deny "), [Group::Rules]);
        assert_eq!(Group::search("mono width"), [Group::Type]);
        assert_eq!(Group::search("reduce motion"), [Group::Motion]);
        for query in [
            "ChatGPT",
            "chat gpt",
            "Codex account",
            "OpenAI login",
            "account usage",
            "quota",
        ] {
            assert_eq!(Group::search(query), [Group::Providers]);
        }
        assert_eq!(Group::search("copy diagnostics"), [Group::Diagnostics]);
        assert!(Group::search("workflow gitlab").is_empty());
        assert!(Group::search("  ").is_empty());
    }

    #[test]
    fn changed_preferences_show_public_labels_for_allowlisted_fields_only() {
        let mut settings = AppSettings::default();
        assert!(Group::search_results("", true, &settings).is_empty());
        settings.permission_rules = "sensitive rule".into();
        settings.custom_title_instructions = "sensitive prompt".into();
        settings.default_provider_id = Some("sensitive profile".into());
        settings.share_chats_with_agents = true;
        settings.onboarding_completed = true;
        assert!(Group::search_results("", true, &settings).is_empty());
        settings.always_reduce_motion = true;
        settings.chat_width = 920;
        settings
            .keybindings
            .insert("chat.new".into(), Some("mod-n".into()));
        settings.keybindings.insert("view.files".into(), None);
        assert_eq!(
            Group::search_results("", true, &settings),
            [
                (Group::Motion, vec!["Reduced motion"]),
                (Group::Type, vec!["Chat width"]),
                (Group::Keybindings, vec!["Toggle File Explorer"])
            ]
        );
        assert_eq!(
            Group::search_results("motion", true, &settings),
            [(Group::Motion, vec!["Reduced motion"])]
        );
        for query in ["permission", "sensitive", "monospace", "new chat"] {
            assert!(Group::search_results(query, true, &settings).is_empty());
        }
        assert_eq!(
            Group::search_results("permission", false, &settings),
            [(Group::Rules, vec![])]
        );
    }

    #[test]
    fn all_categories_and_their_sections_are_reachable() {
        for tab in SettingsTab::ALL {
            let results = Group::search(tab.label());
            assert!(results.iter().any(|g| g.tab() == tab));
        }
        for group in Group::ALL {
            assert!(Group::search(group.title()).contains(group));
        }
    }
}
