//! Public labels only. Never index input values, saved commands or credentials.
use super::SettingsTab;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Group {
    Composer,
    Agents,
    System,
    Theme,
    Motion,
    Type,
    Colors,
    Portable,
    Providers,
    Custom,
    Registry,
    Overrides,
    Login,
    Threads,
    Sidebar,
    Keybindings,
    Git,
    Titles,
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
                "send keyboard shortcut enter message response streaming paragraphs slash command menu queue follow-ups",
            ),
            Self::Agents => (
                SettingsTab::General,
                "Agent Defaults",
                "runtime interaction plan edit check turns continue usage limit resume interrupted share history manage chats",
            ),
            Self::System => (
                SettingsTab::General,
                "Notifications & System",
                "desktop notification completed approval failed background focus sound power profile battery performance quit shortcut",
            ),
            Self::Theme => (
                SettingsTab::Appearance,
                "Theme",
                "light dark mode theme preset palette",
            ),
            Self::Motion => (
                SettingsTab::Appearance,
                "Accessibility",
                "motion animations transition reduce motion accessibility system preference",
            ),
            Self::Type => (
                SettingsTab::Appearance,
                "Typography & Layout",
                "interface font size monospace mono code text chat column width pixels diff split unified",
            ),
            Self::Colors => (
                SettingsTab::Appearance,
                "Custom Color Overrides",
                "background sidebar surface accent foreground text hex colour colors palette",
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
                "density compact comfortable project order recent sort",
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
                "Custom Thread Title Prompt",
                "generated chat thread title instructions",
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
        Self::Colors,
        Self::Portable,
        Self::Providers,
        Self::Custom,
        Self::Registry,
        Self::Overrides,
        Self::Login,
        Self::Threads,
        Self::Sidebar,
        Self::Keybindings,
        Self::Git,
        Self::Titles,
        Self::Rules,
        Self::Mcp,
        Self::Workflows,
        Self::Trackers,
        Self::About,
        Self::Diagnostics,
        Self::Storage,
    ];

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
