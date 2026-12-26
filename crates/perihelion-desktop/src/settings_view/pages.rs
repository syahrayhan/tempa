//! The pages of Settings: their order in the list beside them, and the pages
//! made of plain preferences. Names, order and wording follow T3 Code's.

use super::{
    Group, Look, Sections, SettingsView, card, disclosure, managed_block, managed_note,
    section_with_action, setting_row,
};
use crate::motion::Button;
use crate::theme;
use crate::workspace::project_overrides::{MERGE_METHOD_NOTE, MERGE_METHODS};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, Textarea},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, div, px,
};
use perihelion_engine::{
    DiffColors, DiffLayout, InteractionMode, ProjectOrder, QuitShortcut, RuleAction, RuntimeMode,
    ScreenReaderAnnouncements, SendShortcut, StreamingMode, TaskAgent, TimeFormat,
    ToolCallVisibility, parse_permission_rules,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsTab {
    General,
    Voice,
    Appearance,
    Chat,
    Diffs,
    Keybindings,
    SnapShots,
    Providers,
    Tools,
    Threads,
    Browser,
    Devices,
    ScheduledTasks,
    SourceControl,
    Worktrees,
    Secrets,
    Maintenance,
    Labs,
    About,
    Archive,
}

impl SettingsTab {
    /// The list beside the page. Space alone sets a group without a heading apart.
    pub(super) const GROUPS: [(Option<&'static str>, &'static [Self]); 4] = [
        (
            None,
            &[
                Self::General,
                Self::Voice,
                Self::Appearance,
                Self::Chat,
                Self::Diffs,
                Self::Keybindings,
                Self::SnapShots,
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
        (
            None,
            &[
                Self::Secrets,
                Self::Maintenance,
                Self::Labs,
                Self::About,
                Self::Archive,
            ],
        ),
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Voice => "Voice",
            Self::Appearance => "Appearance",
            Self::Chat => "Chat",
            Self::Diffs => "Diffs & pull requests",
            Self::Keybindings => "Keybindings",
            Self::SnapShots => "SnapShots",
            Self::Providers => "Providers",
            Self::Tools => "Tools",
            Self::Threads => "Threads",
            Self::Browser => "Browser",
            Self::Devices => "Devices",
            Self::ScheduledTasks => "Scheduled tasks",
            Self::SourceControl => "Source control & issues",
            Self::Worktrees => "Worktrees",
            Self::Secrets => "Secrets",
            Self::Maintenance => "Maintenance",
            Self::Labs => "Labs",
            Self::About => "About",
            Self::Archive => "Archive",
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings2,
            Self::Voice => IconName::Mic,
            Self::Appearance => IconName::Palette,
            Self::Chat => IconName::MessageSquareText,
            Self::Diffs => IconName::FileDiff,
            Self::Keybindings => IconName::Keyboard,
            Self::SnapShots => IconName::Camera,
            Self::Providers => IconName::Bot,
            Self::Tools => IconName::Plug,
            Self::Threads => IconName::MessagesSquare,
            Self::Browser => IconName::Globe,
            Self::Devices => IconName::Smartphone,
            Self::ScheduledTasks => IconName::CalendarClock,
            Self::SourceControl => IconName::GitBranch,
            Self::Worktrees => IconName::FolderTree,
            Self::Secrets => IconName::KeyRound,
            Self::Maintenance => IconName::Wrench,
            Self::Labs => IconName::Sparkles,
            Self::About => IconName::Info,
            Self::Archive => IconName::Archive,
        }
    }
}

/// The last row of a section that keeps some rows out of the way.
fn advanced_toggle(open: bool, cx: &mut Context<SettingsView>) -> AnyElement {
    let chevron = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    div()
        .px_2()
        .py_1()
        .child(
            Button::new("chat-advanced")
                .ghost()
                .small()
                .icon(chevron)
                .label("Advanced")
                .aria_expanded(open)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_chat_advanced = !this.show_chat_advanced;
                    cx.notify();
                })),
        )
        .into_any_element()
}

impl SettingsView {
    pub(super) fn render_page(&self, tab: SettingsTab, cx: &mut Context<Self>) -> Sections {
        match tab {
            SettingsTab::General => self.general_page(cx),
            SettingsTab::Voice => self.voice_page(cx),
            SettingsTab::Appearance => self.render_appearance_tab(cx),
            SettingsTab::Chat => self.chat_page(cx),
            SettingsTab::Diffs => self.diffs_page(cx),
            SettingsTab::Keybindings => self.render_keybindings_tab(cx),
            SettingsTab::SnapShots => self.snapshots_page(cx),
            SettingsTab::Providers => self.render_providers_tab(cx),
            SettingsTab::Tools => self.tools_page(cx),
            SettingsTab::Threads => self.threads_page(cx),
            SettingsTab::Browser => self.render_browser_tab(cx),
            SettingsTab::Devices => self.render_devices_tab(cx),
            SettingsTab::ScheduledTasks => self.scheduled_page(cx),
            SettingsTab::SourceControl => self.source_control_page(cx),
            SettingsTab::Worktrees => self.worktrees_page(cx),
            SettingsTab::Secrets => self.secrets_page(cx),
            SettingsTab::Maintenance => self.maintenance_page(cx),
            SettingsTab::Labs => self.labs_page(cx),
            SettingsTab::About => self.about_page(cx),
            SettingsTab::Archive => self.archive_page(cx),
        }
    }

    fn general_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let mode = self.choice(
            "notify-mode",
            "Thread notifications",
            [
                ("Off", (false, false)),
                ("Notifications only", (true, false)),
                ("Sound only", (false, true)),
                ("Notifications with sound", (true, true)),
            ]
            .map(|(label, mode)| (label.into(), mode))
            .into(),
            (s.desktop_notifications, s.notification_sound),
            |s, (desktop, sound)| {
                s.desktop_notifications = desktop;
                s.notification_sound = sound;
            },
            cx,
        );
        let off = !s.desktop_notifications && !s.notification_sound;
        let needed_locked = self.locked_by(&["notify_on_completed"]);
        let thread_notifications = h_flex()
            .gap_2()
            .items_center()
            .child(
                Button::new("notify-test")
                    .ghost()
                    .small()
                    .label("Test")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let s = &this.settings;
                        this.status = Some(if s.desktop_notifications {
                            let sound = s.notification_sound;
                            let body = "Notifications are working.";
                            crate::notify_desktop(cx, &this.engine, "Perihelion", body, sound);
                            "Test notification sent.".into()
                        } else if s.notification_sound {
                            crate::play_notification_sound();
                            "Test sound played.".into()
                        } else {
                            "Turn on thread notifications first.".into()
                        });
                        cx.notify();
                    })),
            )
            .child(mode);
        let mut notifications = vec![
            setting_row(
                &look,
                "Thread notifications",
                Some("System alerts when a thread finishes, fails, or needs input or approval. Applies to this device while Perihelion is open.".into()),
                thread_notifications,
            ),
            setting_row(
                &look,
                "Only when a thread needs you",
                Some("Approvals, questions and failures. Finished turns stay quiet.".into()),
                managed_note(
                    needed_locked.clone(),
                    Switch::new("notify-needed")
                        .accessibility_label("Only when a thread needs you")
                        .checked(!s.notify_on_completed)
                        .disabled(off || needed_locked.is_some())
                        .on_click(cx.listener(|this, needed: &bool, _, cx| {
                            let needed = *needed;
                            this.set(cx, |s| s.notify_on_completed = !needed);
                        })),
                ),
            ),
            self.switch_row(
                &look,
                "notify-in-app",
                "In-app notifications",
                "Show a toast when another thread finishes, fails, or needs input or approval while this app has focus.",
                s.in_app_notifications,
                |s, v| s.in_app_notifications = v,
                cx,
            ),
        ];
        // Older versions had these switches. One shows only to undo what was chosen there.
        if s.notify_only_in_background {
            notifications.push(self.switch_row(
                &look,
                "notify-background",
                "Only when Perihelion is in the background",
                "",
                true,
                |s, v| s.notify_only_in_background = v,
                cx,
            ));
        }
        if !s.notify_on_approval {
            notifications.push(self.switch_row(
                &look,
                "notify-approval",
                "Approval or input needed",
                "",
                false,
                |s, v| s.notify_on_approval = v,
                cx,
            ));
        }
        if !s.notify_on_failed {
            notifications.push(self.switch_row(
                &look,
                "notify-failed",
                "Failed",
                "",
                false,
                |s, v| s.notify_on_failed = v,
                cx,
            ));
        }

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
        let sidebar = vec![
            self.navigation_entries_row(&look, cx),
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
            self.render_row_layout(&look, cx),
        ];

        let quit = self.choice(
            "quit",
            "Quit shortcut",
            QuitShortcut::ALL
                .iter()
                .map(|&mode| (mode.label().into(), mode))
                .collect(),
            s.quit_shortcut,
            |s, v| s.quit_shortcut = v,
            cx,
        );
        let confirmations = vec![
            self.switch_row(
                &look,
                "confirm-unpin",
                "Unpin confirmation",
                "Ask before unpinning a thread from the pinned section.",
                s.confirm_unpin,
                |s, v| s.confirm_unpin = v,
                cx,
            ),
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
            self.switch_row(
                &look,
                "confirm-terminal-close",
                "Terminal close confirmation",
                "Ask before closing terminals and stopping their running processes.",
                s.confirm_terminal_close,
                |s, v| s.confirm_terminal_close = v,
                cx,
            ),
            setting_row(
                &look,
                "Quit shortcut",
                Some("Hold mode also quits on two quick presses.".into()),
                quit,
            ),
        ];

        let consumed = self.switch_row(
            &look,
            "show-usage-consumed",
            "Show usage consumed",
            "Fill usage limit bars from 0% to 100% used instead of draining the remaining allowance.",
            s.show_usage_consumed,
            |s, v| s.show_usage_consumed = v,
            cx,
        );
        let display = vec![
            consumed,
            setting_row(
                &look,
                "Time format",
                Some("System default follows your OS clock preference.".into()),
                self.choice(
                    "time-format",
                    "Time format",
                    TimeFormat::ALL
                        .iter()
                        .map(|&format| (format.label().into(), format))
                        .collect(),
                    s.time_format,
                    |s, v| s.time_format = v,
                    cx,
                ),
            ),
        ];

        let shell_note = if s.terminal_shell.is_empty() || s.terminal_shell_program().is_some() {
            "Executable name or full path, without arguments. Used for new terminals when the project does not choose one."
        } else {
            "That shell was not found. New terminals use your login shell."
        };
        let locked = self.locked_by(&["terminal_shell"]);
        let shell = div().w(px(220.)).child(
            Input::new(&self.terminal_shell)
                .aria_label("Terminal shell")
                .disabled(locked.is_some())
                .h(theme::layout::input_h()),
        );
        let shell = managed_note(locked, shell);
        vec![
            self.section(&look, Group::System, notifications),
            self.section(&look, Group::Sidebar, sidebar),
            self.section(&look, Group::Confirmations, confirmations),
            self.section(&look, Group::Display, display),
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
        let mut composer = vec![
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
                "rich-text-composer",
                "Rich text composer",
                "Style Markdown as you type, and carry lists, quotes and code blocks over new lines.",
                s.rich_text_composer,
                |s, v| s.rich_text_composer = v,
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
            self.switch_row(
                &look,
                "resize-image-attachments",
                "Resize image attachments",
                "Scale attached images to at most 2000px on the longest edge. Turn off to keep original dimensions up to 10 MB; some providers reject oversized images in long threads.",
                s.resize_image_attachments,
                |s, v| s.resize_image_attachments = v,
                cx,
            ),
            advanced_toggle(self.show_chat_advanced, cx),
        ];
        if self.show_chat_advanced {
            composer.push(self.switch_row(
                &look,
                "skills-in-slash-menu",
                "Show skills in slash menu",
                "Also include skills in the / command menu. Skills always appear when you type $.",
                s.show_skills_in_slash_menu,
                |s, v| s.show_skills_in_slash_menu = v,
                cx,
            ));
        }
        let behavior = self.segmented(
            "follow-up-behavior",
            "Follow-up behavior",
            &[("Queue", true), ("Steer", false)],
            s.queue_follow_ups,
            |this, v, _, cx| this.set(cx, |s| s.queue_follow_ups = v),
            cx,
        );
        // The chord that does the other one, as the send shortcut leaves it.
        let other = match (s.send_shortcut, cfg!(target_os = "macos")) {
            (SendShortcut::Enter, true) => "⌘ + Enter",
            (SendShortcut::Enter, false) => "Ctrl + Enter",
            (SendShortcut::CmdEnter, true) => "⌘ + Shift + Enter",
            (SendShortcut::CmdEnter, false) => "Ctrl + Shift + Enter",
        };
        let follow_ups = vec![setting_row(
            &look,
            "Follow-up behavior",
            Some(format!("Queue follow-ups while the agent runs or steer the current run. Press {other} to do the opposite for one message.").into()),
            behavior,
        )];
        let target = self.segmented(
            "file-links",
            "Open file links in",
            &[("Dialog", false), ("Side panel", true)],
            s.open_file_links_in_panel,
            |this, v, _, cx| this.set(cx, |s| s.open_file_links_in_panel = v),
            cx,
        );
        let side = self.segmented(
            "side-thread-open-target",
            "Open subagents and side chats in",
            &[("Side panel", false), ("Main view", true)],
            s.open_side_threads_in_main,
            |this, v, _, cx| this.set(cx, |s| s.open_side_threads_in_main = v),
            cx,
        );
        let side_hint = if cfg!(target_os = "macos") {
            "Where a click opens a subagent or a side chat. ⌘-click or middle-click opens it in the other place."
        } else {
            "Where a click opens a subagent or a side chat. Ctrl-click or middle-click opens it in the other place."
        };
        let side = setting_row(
            &look,
            "Open subagents and side chats in",
            Some(side_hint.into()),
            side,
        );
        let mut file_links = vec![setting_row(
            &look,
            "Open file links in",
            Some("Where a click on a file in the chat opens it. The dialog leaves the side panel as it is.".into()),
            target,
        )];
        file_links.push(side);
        let calls = ToolCallVisibility::ALL.map(|mode| (mode.label(), mode));
        let calls = self.segmented(
            "tool-calls",
            "Tool calls in chat",
            &calls,
            s.tool_calls,
            |this, v, _, cx| this.set(cx, |s| s.tool_calls = v),
            cx,
        );
        let activity = vec![setting_row(
            &look,
            "Tool calls in chat",
            Some("Hide the commands, edits, and searches agents run. Hide successful keeps failures. Zen shows only final answers. Approvals, questions, and errors always show.".into()),
            calls,
        )];
        let levels = ScreenReaderAnnouncements::ALL.map(|level| (level.label(), level));
        let levels = self.segmented(
            "screen-reader-announcements",
            "Screen reader announcements",
            &levels,
            s.screen_reader_announcements,
            |this, v, _, cx| this.set(cx, |s| s.screen_reader_announcements = v),
            cx,
        );
        let screen_reader = vec![
            setting_row(
                &look,
                "Screen reader announcements",
                Some("What a screen reader hears from the open thread: a turn starting, needing you, and ending. Status and messages adds what the agent writes before its last message. Everything adds each step.".into()),
                levels,
            ),
            self.switch_row(
                &look,
                "screen-reader-window-title",
                "Screen reader window title",
                "Start the window title with the thread's status, like Needs approval, and its name, so screen readers read them first when you switch apps. Taskbars, shared screens, and time trackers see it too.",
                s.screen_reader_window_title,
                |s, v| s.screen_reader_window_title = v,
                cx,
            ),
        ];
        let opening = vec![self.switch_row(
            &look,
            "open-at-last-message",
            "Open threads at your last message",
            "Show your last message at the top with the reply below it, instead of jumping to the end.",
            s.open_threads_at_last_message,
            |s, v| s.open_threads_at_last_message = v,
            cx,
        )];
        vec![
            self.section(&look, Group::Composer, composer),
            self.section(&look, Group::FollowUps, follow_ups),
            self.section(&look, Group::FileLinks, file_links),
            self.section(&look, Group::OpeningThreads, opening),
            self.section(&look, Group::ChatActivity, activity),
            self.section(&look, Group::ScreenReader, screen_reader),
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
                "Open pull requests and changes panels proactively",
                "Open linked pull requests first. Otherwise, open Changes for edits to at least 3 files or 50 lines.",
                s.open_changes_proactively,
                |s, v| s.open_changes_proactively = v,
                cx,
            ),
            self.switch_row(
                &look,
                "show-git-actions",
                "Git actions",
                "Show Git actions in thread details and the commit row in the changes panel.",
                s.show_git_actions,
                |s, v| s.show_git_actions = v,
                cx,
            ),
            self.switch_row(
                &look,
                "pull-request-links-in-app",
                "Open pull requests in Perihelion",
                "Clicking a pull request, issue or commit link opens it in Perihelion. Turn off to open them like any other link.",
                s.pull_request_links_open_in_app,
                |s, v| s.pull_request_links_open_in_app = v,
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

    /// Features still being tried out, each off until switched on.
    fn labs_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let rows = vec![self.switch_row(
            &look,
            "thread-popout-windows",
            "Thread pop-out windows",
            "Follow a chat in a window of its own. You keep typing in the main window.",
            self.settings.thread_popout_windows,
            |s, v| s.thread_popout_windows = v,
            cx,
        )];
        vec![self.section(&look, Group::Labs, rows)]
    }

    fn tools_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let own = vec![
            self.switch_row(
                &look,
                "share-chats-with-agents",
                "Share chat history with agents",
                "Expose Perihelion's MCP server so agents can search past chats.",
                s.share_chats_with_agents,
                |s, v| s.share_chats_with_agents = v,
                cx,
            ),
            self.switch_row(
                &look,
                "agents-manage-chats",
                "Let agents start and message chats",
                "Agents can open chats in their project, hand them work and wait for the reply. \
                 The perihelion command counts as you, also when an agent runs it in a shell.",
                s.agents_manage_chats,
                |s, v| s.agents_manage_chats = v,
                cx,
            ),
        ];
        vec![
            self.section(&look, Group::OwnTools, own),
            (Group::ToolApprovals, self.render_tool_approvals(&look, cx)),
            (Group::Mcp, self.render_mcp_section(&look, cx)),
            self.section(&look, Group::OutsideAgents, self.outside_rows(&look, cx)),
        ]
    }

    fn threads_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let isolation = self.segmented(
            "isolation",
            "New threads",
            &[
                ("Default", None),
                ("New worktree", Some(true)),
                ("Local checkout", Some(false)),
            ],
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
        let mut fallbacks = vec![("None".into(), None)];
        for agent in self.writing.agents.iter().filter(|a| a.available) {
            let scope = agent.provider_scope();
            let models = agent.models.iter().filter(|m| m.id != "default");
            let listed = std::iter::once((None, "default model"))
                .chain(models.map(|m| (Some(m.id.clone()), m.label.as_str())));
            for (model, label) in listed {
                let name = format!("{}, {label}", agent.label).into();
                let scope = scope.clone();
                fallbacks.push((name, Some(TaskAgent { scope, model })));
            }
        }
        let fallback = self.choice(
            "fallback-model",
            "Fallback model",
            fallbacks,
            s.fallback_model.clone(),
            |s, v| s.fallback_model = v,
            cx,
        );
        let new_threads = vec![
            setting_row(
                &look,
                "Fallback model",
                Some("Used for new threads when the default model's provider is out of usage.".into()),
                fallback,
            ),
            setting_row(
                &look,
                "New threads",
                Some("Where new threads start. A worktree is a separate checkout. Default follows the repository's perihelion.json, then New worktree; a project can override it.".into()),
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
                "suggest-next-prompt",
                "Suggest next prompt",
                "Show a predicted next message in the empty composer, from agents that offer one. Each uses a request from your plan. Chats already open follow after a restart.",
                s.suggest_next_prompt,
                |s, v| s.suggest_next_prompt = v,
                cx,
            ),
            self.switch_row(
                &look,
                "check-after-turn",
                "Check after each turn",
                "Run the \"check\" script from perihelion.json after edits.",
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
            self.section(&look, Group::NewProjects, self.new_project_rows(&look, cx)),
            self.section(&look, Group::Threads, new_threads),
            (Group::Rules, rules),
            self.section(&look, Group::Snooze, self.snooze_section(&look, cx)),
            self.section(&look, Group::UsageLimits, usage_limits),
            self.section(&look, Group::Settle, self.settle_rows(&look, cx)),
            self.section(&look, Group::Titles, self.text_generation_rows(&look, cx)),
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
        let locked = self.locked_by(&["permission_rules"]);
        let rules = Textarea::new(&self.permission_rules)
            .p_1()
            .disabled(locked.is_some());
        let fixed = locked.is_some();
        v_flex()
            .gap_2p5()
            .child(div().text_xs().text_color(look.muted).child(summary))
            .child(managed_block(locked, rules))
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
                        .disabled(fixed)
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
        let mut writing = self.source_control_writing_rows(&look, cx);
        writing.extend(self.review_guide_rows(&look, cx));
        writing.push(self.switch_row(
            &look,
            "remove-agent-credits",
            "Remove agent credits when merging",
            "Leave agent credit lines out of merge and squash messages, keeping human co-authors. Includes auto-merge.",
            self.settings.remove_agent_credits_on_merge,
            |s, v| s.remove_agent_credits_on_merge = v,
            cx,
        ));
        let method = self.pick(
            "merge-method",
            "Default merge method",
            MERGE_METHODS
                .iter()
                .map(|&(label, name)| (label.into(), name))
                .collect(),
            MERGE_METHODS
                .iter()
                .map(|&(_, name)| name)
                .find(|name| *name == self.settings.merge_method)
                .unwrap_or_default(),
            |this, v, _, cx| this.set(cx, |s| s.merge_method = v.into()),
            cx,
        );
        let mut repositories = vec![self.switch_row(
            &look,
            "auto-pull",
            "Automatically pull",
            "Keeps the default branch current when the checkout has no local changes or commits. Projects can override it.",
            self.settings.auto_pull,
            |s, v| s.auto_pull = v,
            cx,
        )];
        repositories.push(setting_row(
            &look,
            "Default merge method",
            Some(MERGE_METHOD_NOTE.into()),
            method,
        ));
        vec![
            self.section(&look, Group::Git, tools),
            self.section(&look, Group::Hosts, self.source_hosts_rows(&look, cx)),
            self.section(&look, Group::Github, self.github_section(&look, cx)),
            self.section(&look, Group::Repositories, repositories),
            self.section(&look, Group::Writing, writing),
            (Group::Trackers, self.trackers_section(&look, cx)),
        ]
    }

    fn worktrees_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let from_remote = self.switch_row(
            &look,
            "from-remote",
            "Start from remote",
            "Uses the latest commit of the remote's default branch. Uses your local branch if that one is missing.",
            self.settings.start_worktree_from_remote,
            |s, v| s.start_worktree_from_remote = v,
            cx,
        );
        let mut creation = self.new_worktree_rows(&look, cx);
        // After the location, which comes first.
        creation.insert(1, from_remote);
        let branches = self.branch_naming_rows(&look, cx);
        let mut clean = vec![setting_row(
            &look,
            "Unused worktrees",
            Some(
                "Remove worktrees no thread uses. Worktrees with changes or commits that are not pushed stay."
                    .into(),
            ),
            self.prune_worktrees_button(cx),
        )];
        clean.extend(self.unused_result_rows(&look));
        clean.extend(self.project_cleanup_row(&look, cx));
        clean.extend(self.cleanup_rule_rows(&look, cx));
        vec![
            self.section(&look, Group::NewWorktrees, creation),
            self.section(&look, Group::Branches, branches),
            self.section(&look, Group::Cleanup, clean),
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
    pub(super) fn switch_row(
        &self,
        look: &Look,
        id: &'static str,
        title: &'static str,
        note: &'static str,
        on: bool,
        apply: fn(&mut perihelion_engine::AppSettings, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = (!note.is_empty()).then(|| note.into());
        setting_row(look, title, note, self.toggle(id, title, on, apply, cx))
    }
}
