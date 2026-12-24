//! The pages of Settings: their order in the list beside them, and the pages
//! made of plain preferences. Names, order and wording follow T3 Code's.

use super::{
    Group, Look, Sections, SettingsView, card, disclosure, read_text, section_with_action,
    setting_row,
};
use crate::motion::Button;
use crate::theme;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, Textarea},
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, div, px,
};
use tempa_engine::{
    DiffColors, DiffLayout, InteractionMode, PowerProfile, ProjectOrder, QuitShortcut, RuleAction,
    RuntimeMode, SendShortcut, SidebarDensity, StreamingMode, parse_permission_rules,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsTab {
    General,
    Appearance,
    Chat,
    Diffs,
    Keybindings,
    Providers,
    Tools,
    Threads,
    Browser,
    Devices,
    ScheduledTasks,
    SourceControl,
    Worktrees,
    Maintenance,
    About,
}

impl SettingsTab {
    /// The list beside the page. Space alone sets a group without a heading apart.
    pub(super) const GROUPS: [(Option<&'static str>, &'static [Self]); 4] = [
        (
            None,
            &[
                Self::General,
                Self::Appearance,
                Self::Chat,
                Self::Diffs,
                Self::Keybindings,
            ],
        ),
        (
            Some("Agents"),
            &[
                Self::Providers,
                Self::Tools,
                Self::Threads,
                Self::Browser,
                Self::Devices,
                Self::ScheduledTasks,
            ],
        ),
        (Some("Code"), &[Self::SourceControl, Self::Worktrees]),
        (None, &[Self::Maintenance, Self::About]),
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Chat => "Chat",
            Self::Diffs => "Diffs & pull requests",
            Self::Keybindings => "Keybindings",
            Self::Providers => "Providers",
            Self::Tools => "Tools",
            Self::Threads => "Threads",
            Self::Browser => "Browser",
            Self::Devices => "Devices",
            Self::ScheduledTasks => "Scheduled tasks",
            Self::SourceControl => "Source control & issues",
            Self::Worktrees => "Worktrees",
            Self::Maintenance => "Maintenance",
            Self::About => "About",
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings2,
            Self::Appearance => IconName::Palette,
            Self::Chat => IconName::MessageSquareText,
            Self::Diffs => IconName::FileDiff,
            Self::Keybindings => IconName::Keyboard,
            Self::Providers => IconName::Bot,
            Self::Tools => IconName::Plug,
            Self::Threads => IconName::MessagesSquare,
            Self::Browser => IconName::Globe,
            Self::Devices => IconName::Smartphone,
            Self::ScheduledTasks => IconName::CalendarClock,
            Self::SourceControl => IconName::GitBranch,
            Self::Worktrees => IconName::FolderTree,
            Self::Maintenance => IconName::Wrench,
            Self::About => IconName::Info,
        }
    }
}

impl SettingsView {
    pub(super) fn render_page(&self, tab: SettingsTab, cx: &mut Context<Self>) -> Sections {
        match tab {
            SettingsTab::General => self.general_page(cx),
            SettingsTab::Appearance => self.render_appearance_tab(cx),
            SettingsTab::Chat => self.chat_page(cx),
            SettingsTab::Diffs => self.diffs_page(cx),
            SettingsTab::Keybindings => self.render_keybindings_tab(cx),
            SettingsTab::Providers => self.render_providers_tab(cx),
            SettingsTab::Tools => self.tools_page(cx),
            SettingsTab::Threads => self.threads_page(cx),
            SettingsTab::Browser => self.render_browser_tab(cx),
            SettingsTab::Devices => self.render_devices_tab(cx),
            SettingsTab::ScheduledTasks => self.scheduled_page(cx),
            SettingsTab::SourceControl => self.source_control_page(cx),
            SettingsTab::Worktrees => self.worktrees_page(cx),
            SettingsTab::Maintenance => self.maintenance_page(cx),
            SettingsTab::About => self.about_page(cx),
        }
    }

    fn general_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let desktop = h_flex()
            .gap_2()
            .items_center()
            .child(
                Button::new("notify-test")
                    .ghost()
                    .small()
                    .label("Test")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.settings.desktop_notifications {
                            crate::notify_desktop(
                                cx,
                                &this.engine,
                                "Tempa",
                                "Notifications are working.",
                                this.settings.notification_sound,
                            );
                            this.status = Some("Test notification sent.".into());
                        } else {
                            this.status = Some("Turn on desktop notifications first.".into());
                        }
                        cx.notify();
                    })),
            )
            .child(self.toggle(
                "notify-desktop",
                "Desktop notifications",
                s.desktop_notifications,
                |s, v| s.desktop_notifications = v,
                cx,
            ));
        let notifications = vec![
            setting_row(
                &look,
                "Desktop notifications",
                Some("System alerts when a thread finishes, fails, or needs approval. Status and approval prompts inside Tempa always show.".into()),
                desktop,
            ),
            self.switch_row(&look, "notify-completed", "Completed", "", s.notify_on_completed, |s, v| s.notify_on_completed = v, cx),
            self.switch_row(&look, "notify-approval", "Approval needed", "", s.notify_on_approval, |s, v| s.notify_on_approval = v, cx),
            self.switch_row(&look, "notify-failed", "Failed", "", s.notify_on_failed, |s, v| s.notify_on_failed = v, cx),
            self.switch_row(
                &look,
                "notify-background-only",
                "Only when Tempa is in the background",
                "Mutes automatic alerts while Tempa is in front. Does not apply to Test.",
                s.notify_only_in_background,
                |s, v| s.notify_only_in_background = v,
                cx,
            ),
            self.switch_row(&look, "notify-sound", "Notification sound", "", s.notification_sound, |s, v| s.notification_sound = v, cx),
        ];

        let order = self.segmented(
            "order",
            "Project order",
            &[
                ("Oldest", ProjectOrder::Oldest),
                ("Name", ProjectOrder::Name),
                ("Recent", ProjectOrder::Recent),
            ],
            s.project_order,
            |this, v, _, cx| this.set(cx, |s| s.project_order = v),
            cx,
        );
        let density = self.segmented(
            "density",
            "Sidebar density",
            &[
                ("Comfortable", SidebarDensity::Comfortable),
                ("Compact", SidebarDensity::Compact),
            ],
            s.sidebar_density,
            |this, v, _, cx| this.set(cx, |s| s.sidebar_density = v),
            cx,
        );
        let sidebar = vec![
            self.switch_row(
                &look,
                "project-folders",
                "Group threads by project",
                "Folders in place of one list with the newest thread first.",
                s.project_folders,
                |s, v| s.project_folders = v,
                cx,
            ),
            setting_row(
                &look,
                "Project order",
                Some("Order of projects in the sidebar project picker and command palette.".into()),
                order,
            ),
            self.switch_row(
                &look,
                "working-section",
                "Working section",
                "Fold working threads into a Working section. They return to the top of the list when they need you.",
                s.working_section,
                |s, v| s.working_section = v,
                cx,
            ),
            setting_row(&look, "Sidebar density", None, density),
        ];

        let quit = self.segmented(
            "quit",
            "Quit shortcut",
            &[
                ("Direct", QuitShortcut::Direct),
                ("Double press", QuitShortcut::DoublePress),
            ],
            s.quit_shortcut,
            |this, v, _, cx| this.set(cx, |s| s.quit_shortcut = v),
            cx,
        );
        let confirmations = vec![
            self.switch_row(
                &look,
                "confirm-archive",
                "Archive confirmation",
                "Ask before archiving a thread.",
                s.confirm_archive,
                |s, v| s.confirm_archive = v,
                cx,
            ),
            self.switch_row(
                &look,
                "confirm-delete",
                "Delete confirmation",
                "Ask before deleting a thread and its chat history.",
                s.confirm_delete,
                |s, v| s.confirm_delete = v,
                cx,
            ),
            setting_row(
                &look,
                "Quit shortcut",
                Some("Quit on the first press, or press twice to confirm.".into()),
                quit,
            ),
        ];

        let shell_note = if s.terminal_shell.is_empty() || s.terminal_shell_program().is_some() {
            "Executable name or full path, without arguments. Used for new terminals when the project does not choose one."
        } else {
            "That shell was not found. New terminals use your login shell."
        };
        let shell = div().w(px(220.)).child(
            Input::new(&self.terminal_shell)
                .aria_label("Terminal shell")
                .h(theme::layout::input_h()),
        );
        vec![
            self.section(&look, Group::System, notifications),
            self.section(&look, Group::Sidebar, sidebar),
            self.section(&look, Group::Confirmations, confirmations),
            self.section(
                &look,
                Group::Terminal,
                vec![setting_row(
                    &look,
                    "Terminal shell",
                    Some(shell_note.into()),
                    shell,
                )],
            ),
        ]
    }

    fn chat_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let send = self.segmented(
            "send",
            "Send shortcut",
            &[
                ("Enter", SendShortcut::Enter),
                (
                    if cfg!(target_os = "macos") {
                        "Cmd+Enter"
                    } else {
                        "Ctrl+Enter"
                    },
                    SendShortcut::CmdEnter,
                ),
            ],
            s.send_shortcut,
            |this, v, _, cx| this.set(cx, |s| s.send_shortcut = v),
            cx,
        );
        let composer = vec![
            setting_row(
                &look,
                "Send shortcut",
                Some("Choose when Enter sends a prompt or inserts a new line.".into()),
                send,
            ),
            self.switch_row(
                &look,
                "slash-menu",
                "Show / menu",
                "Open the command menu when typing / in the composer.",
                s.show_slash_menu,
                |s, v| s.show_slash_menu = v,
                cx,
            ),
            self.switch_row(
                &look,
                "recover-composer-drafts",
                "Recover unsent drafts",
                "Keep draft text and replies on this device, not attachments or queued messages. Turning this off clears saved copies.",
                s.recover_composer_drafts,
                |s, v| s.recover_composer_drafts = v,
                cx,
            ),
        ];
        let follow_ups = vec![self.switch_row(
            &look,
            "queue",
            "Queue follow-ups",
            "Hold messages sent while the agent is busy.",
            s.queue_follow_ups,
            |s, v| s.queue_follow_ups = v,
            cx,
        )];
        vec![
            self.section(&look, Group::Composer, composer),
            self.section(&look, Group::FollowUps, follow_ups),
        ]
    }

    fn diffs_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let colors = self.segmented(
            "diff-colors",
            "Diff colors",
            &[
                ("Red & green", DiffColors::RedGreen),
                ("Blue & orange", DiffColors::BlueOrange),
            ],
            s.diff_colors,
            |this, v, _, cx| {
                this.set(cx, |s| s.diff_colors = v);
                theme::apply_diff_colors(v, cx);
            },
            cx,
        );
        let file_state = self.segmented(
            "diff-file-state",
            "Default diff file state",
            &[("Expanded", false), ("Collapsed", true)],
            s.diff_files_collapsed,
            |this, v, _, cx| this.set(cx, |s| s.diff_files_collapsed = v),
            cx,
        );
        let layout = self.segmented(
            "diff-layout",
            "Diff layout",
            &[
                ("Unified", DiffLayout::Unified),
                ("Split", DiffLayout::Split),
            ],
            s.default_diff_layout,
            |this, v, _, cx| this.set(cx, |s| s.default_diff_layout = v),
            cx,
        );
        let diffs = vec![
            setting_row(
                &look,
                "Diff colors",
                Some("Choose colors for additions and deletions, including change counts.".into()),
                colors,
            ),
            self.switch_row(
                &look,
                "diff-whitespace",
                "Hide whitespace changes",
                "Set whether the diff panel ignores whitespace-only edits by default.",
                s.diff_ignore_whitespace,
                |s, v| s.diff_ignore_whitespace = v,
                cx,
            ),
            setting_row(
                &look,
                "Default diff file state",
                Some("Start with files expanded or collapsed when opening diffs.".into()),
                file_state,
            ),
            setting_row(
                &look,
                "Diff layout",
                Some("Show diffs stacked or side by side.".into()),
                layout,
            ),
            self.switch_row(
                &look,
                "open-changes-proactively",
                "Open the changes panel proactively",
                "Open Changes after a turn that edits at least 3 files or 50 lines.",
                s.open_changes_proactively,
                |s, v| s.open_changes_proactively = v,
                cx,
            ),
            self.switch_row(
                &look,
                "show-git-actions",
                "Git actions",
                "Show the commit row in the changes panel.",
                s.show_git_actions,
                |s, v| s.show_git_actions = v,
                cx,
            ),
        ];
        let pull_requests = vec![self.switch_row(
            &look,
            "open-pr",
            "Open new pull requests in the browser",
            "Open a pull request on its host right after creating it.",
            s.open_pr_in_browser,
            |s, v| s.open_pr_in_browser = v,
            cx,
        )];
        vec![
            self.section(&look, Group::Diffs, diffs),
            self.section(&look, Group::PullRequests, pull_requests),
        ]
    }

    fn tools_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let own = vec![
            self.switch_row(
                &look,
                "share-chats-with-agents",
                "Share chat history with agents",
                "Expose Tempa's MCP server so agents can search past chats.",
                s.share_chats_with_agents,
                |s, v| s.share_chats_with_agents = v,
                cx,
            ),
            self.switch_row(
                &look,
                "agents-manage-chats",
                "Let agents start and message chats",
                "Agents can open chats in their project, hand them work and wait for the reply.",
                s.agents_manage_chats,
                |s, v| s.agents_manage_chats = v,
                cx,
            ),
        ];
        vec![
            self.section(&look, Group::OwnTools, own),
            (Group::Mcp, self.render_mcp_section(&look, cx)),
        ]
    }

    fn threads_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let isolation = self.segmented(
            "isolation",
            "New threads",
            &[("New worktree", true), ("Local checkout", false)],
            s.default_worktree,
            |this, v, _, cx| this.set(cx, |s| s.default_worktree = v),
            cx,
        );
        let runtime_options: Vec<(&'static str, RuntimeMode)> =
            RuntimeMode::ALL.iter().map(|&m| (m.label(), m)).collect();
        let runtime = self.segmented(
            "runtime",
            "Permissions",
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
            "Interaction mode",
            &interaction_options,
            s.interaction_mode,
            |this, v, _, cx| this.set(cx, |s| s.interaction_mode = v),
            cx,
        );
        let streaming = self.segmented(
            "stream",
            "Response streaming",
            &[
                ("Live", StreamingMode::Live),
                ("Paragraphs", StreamingMode::Paragraphs),
                ("On finish", StreamingMode::OnFinish),
            ],
            s.streaming_mode,
            |this, v, _, cx| this.set(cx, |s| s.streaming_mode = v),
            cx,
        );
        let new_threads = vec![
            setting_row(
                &look,
                "New threads",
                Some("Where new threads start. A worktree is a separate checkout; a project can override it.".into()),
                isolation,
            ),
            setting_row(
                &look,
                "Permissions",
                Some(s.runtime_mode.description().into()),
                runtime,
            ),
            setting_row(&look, "Interaction mode", None, interaction),
            setting_row(
                &look,
                "Response streaming",
                Some("Show replies as they arrive, one paragraph at a time, or only when complete.".into()),
                streaming,
            ),
            self.switch_row(
                &look,
                "check-after-turn",
                "Check after each turn",
                "Run the \"check\" script from tempa.json after edits.",
                s.check_after_turn,
                |s, v| s.check_after_turn = v,
                cx,
            ),
        ];
        let usage_limits = vec![
            self.switch_row(
                &look,
                "resume-after-limit",
                "Resume after usage limits",
                "Automatically resume threads when their usage limits reset.",
                s.resume_after_limit,
                |s, v| s.resume_after_limit = v,
                cx,
            ),
            self.switch_row(
                &look,
                "snooze-until-limit-reset",
                "Snooze until limits reset",
                "Snooze a thread stopped on a usage limit until the limit resets.",
                s.snooze_until_limit_reset,
                |s, v| s.snooze_until_limit_reset = v,
                cx,
            ),
        ];
        let settle_days = self.segmented(
            "auto-settle",
            "Auto-settle inactive threads",
            &[("Off", 0u32), ("3 days", 3), ("7 days", 7), ("14 days", 14)],
            s.auto_settle_days,
            |this, v, _, cx| this.set(cx, |s| s.auto_settle_days = v),
            cx,
        );
        let settle = vec![
            setting_row(
                &look,
                "Auto-settle inactive threads",
                Some("Sidebar threads with no activity for this long settle automatically. Any new activity un-settles a thread.".into()),
                settle_days,
            ),
            self.switch_row(
                &look,
                "archive-merged",
                "Archive merged threads",
                "Archive a thread when its pull request merges, and remove its clean worktree. The branch stays.",
                s.archive_merged_chats,
                |s, v| s.archive_merged_chats = v,
                cx,
            ),
        ];

        let title_badge = (!s.custom_title_instructions.trim().is_empty())
            .then(|| SharedString::from("Configured"));
        let titles = disclosure(
            "toggle-title-instructions",
            Group::Titles.title(),
            title_badge,
            self.show_title_instructions,
            |this, _| this.show_title_instructions = !this.show_title_instructions,
            |cx| {
                h_flex()
                    .gap_2p5()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.title_instructions)
                                .aria_label(Group::Titles.title())
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        Button::new("save-title-instructions")
                            .primary()
                            .small()
                            .label("Save")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let text = read_text(&this.title_instructions, cx);
                                this.set(cx, |s| s.custom_title_instructions = text);
                            })),
                    )
                    .into_any_element()
            },
            &look,
            cx,
        );
        let (parsed_rules, _) = parse_permission_rules(&s.permission_rules);
        let rules_badge = (!parsed_rules.is_empty())
            .then(|| SharedString::from(format!("{} rule(s)", parsed_rules.len())));
        let rules = disclosure(
            "toggle-permission-rules",
            Group::Rules.title(),
            rules_badge,
            self.show_permission_rules,
            |this, _| this.show_permission_rules = !this.show_permission_rules,
            |cx| self.render_permission_rules(&look, cx),
            &look,
            cx,
        );
        vec![
            self.section(&look, Group::Threads, new_threads),
            (Group::Rules, rules),
            self.section(&look, Group::UsageLimits, usage_limits),
            self.section(&look, Group::Settle, settle),
            (Group::Titles, titles),
        ]
    }

    fn render_permission_rules(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let saved = &self.settings.permission_rules;
        let (rules, errors) = parse_permission_rules(saved);
        let summary = if saved.trim().is_empty() {
            "Each line is allow or deny, a tool kind (execute, edit, delete, any), and a pattern where * matches anything.".to_owned()
        } else {
            let allow = rules
                .iter()
                .filter(|r| r.action == RuleAction::Allow)
                .count();
            let deny = rules.len() - allow;
            format!(
                "{allow} allow and {deny} deny rule(s). Deny wins; chained shell commands (; && | >) are never auto-allowed."
            )
        };
        v_flex()
            .gap_2p5()
            .child(div().text_xs().text_color(look.muted).child(summary))
            .child(Textarea::new(&self.permission_rules).p_1())
            .children(errors.iter().map(|error| {
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(format!("Line {}: {}.", error.line, error.message))
            }))
            .child(
                h_flex().justify_end().child(
                    Button::new("save-permission-rules")
                        .primary()
                        .small()
                        .label("Save rules")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let text = this.permission_rules.read(cx).value().to_string();
                            this.set(cx, |s| s.permission_rules = text);
                        })),
                ),
            )
            .into_any_element()
    }

    fn source_control_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let tools = self
            .clis
            .iter()
            .map(|&(tool, available)| {
                let (state, color) = if available {
                    ("Installed", look.added)
                } else {
                    ("Missing", look.faint)
                };
                let (title, note) = match tool {
                    "gh" => ("GitHub CLI", "gh opens and merges pull requests on GitHub."),
                    "glab" => (
                        "GitLab CLI",
                        "glab opens and merges merge requests on GitLab.",
                    ),
                    _ => ("Git", "git runs every branch, worktree and diff."),
                };
                setting_row(
                    &look,
                    title,
                    Some(note.into()),
                    div().text_xs().text_color(color).child(state),
                )
            })
            .collect();
        vec![
            self.section(&look, Group::Git, tools),
            (Group::Trackers, self.trackers_section(&look, cx)),
        ]
    }

    fn worktrees_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let branches = vec![self.switch_row(
            &look,
            "from-remote",
            "Start from remote",
            "Uses the latest commit of the remote's default branch. Uses your local branch if that one is missing.",
            self.settings.start_worktree_from_remote,
            |s, v| s.start_worktree_from_remote = v,
            cx,
        )];
        let clean = setting_row(
            &look,
            "Unused worktrees",
            Some("Remove worktrees no thread uses. Active and modified worktrees stay.".into()),
            self.prune_worktrees_button(cx),
        );
        vec![
            self.section(&look, Group::NewWorktrees, branches),
            self.section(&look, Group::Cleanup, vec![clean]),
        ]
    }

    fn maintenance_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let fetch = self.segmented(
            "fetch",
            "Git fetch interval",
            &[("Off", 0u32), ("1 minute", 60), ("5 minutes", 300)],
            s.auto_fetch_secs,
            |this, v, _, cx| this.set(cx, |s| s.auto_fetch_secs = v),
            cx,
        );
        let power = self.segmented(
            "power",
            "Power profile",
            &[
                ("Balanced", PowerProfile::Balanced),
                ("Performance", PowerProfile::Performance),
                ("Battery", PowerProfile::BatterySaver),
            ],
            s.power_profile,
            |this, v, _, cx| this.set(cx, |s| s.power_profile = v),
            cx,
        );
        let background = vec![
            self.switch_row(
                &look,
                "continue-interrupted-turns",
                "Continue threads after restarts",
                "At launch, carry on turns that stopped because Tempa closed.",
                s.continue_interrupted_turns,
                |s, v| s.continue_interrupted_turns = v,
                cx,
            ),
            setting_row(&look, "Power profile", None, power),
            setting_row(
                &look,
                "Git fetch interval",
                Some("Run git fetch in the background.".into()),
                fetch,
            ),
        ];
        vec![
            self.section(&look, Group::Activity, background),
            (Group::Storage, self.storage_section(&look, cx)),
            (Group::Diagnostics, self.render_diagnostics(&look, cx)),
        ]
    }

    /// `group` with its rows in one card.
    pub(super) fn section(
        &self,
        look: &Look,
        group: Group,
        rows: Vec<AnyElement>,
    ) -> (Group, AnyElement) {
        let body = section_with_action(look, group.title(), None, card(look, rows));
        (group, body)
    }

    /// A row with a switch; an empty `note` leaves the second line out.
    #[allow(clippy::too_many_arguments)]
    fn switch_row(
        &self,
        look: &Look,
        id: &'static str,
        title: &'static str,
        note: &'static str,
        on: bool,
        apply: fn(&mut tempa_engine::AppSettings, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = (!note.is_empty()).then(|| note.into());
        setting_row(look, title, note, self.toggle(id, title, on, apply, cx))
    }
}
