//! General, Appearance, Workspace, Integrations and About tabs.

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, ThemeMode,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState, Textarea},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, Window, div, img, prelude::FluentBuilder as _,
    px,
};
use tempa_engine::{
    CustomThemeColors, DiffColors, DiffLayout, InteractionMode, McpServerConfig, PowerProfile,
    ProjectOrder, QuitShortcut, RuleAction, RuntimeMode, SendShortcut, SidebarDensity,
    StreamingMode, WorkflowConfig, WorkflowSchedule, parse_permission_rules,
};

use super::{
    Group, Look, Sections, SettingsEvent, SettingsView, card, clear_input, disclosure,
    format_bytes, labeled_field, normalize_hex, parse_env_pairs, read_text, section_with_action,
    setting_row, slugify,
};
use crate::theme::{self, ThemePreset};

pub(super) fn build_summary() -> String {
    format!(
        "Tempa {} · {} · Source revision: {}",
        env!("CARGO_PKG_VERSION"),
        env!("TEMPA_CHANNEL"),
        env!("TEMPA_SOURCE_REV")
    )
}

const UI_FONT_SIZES: [(&str, u16); 7] = [
    ("12", 12),
    ("13", 13),
    ("14", 14),
    ("15", 15),
    ("16", 16),
    ("17", 17),
    ("18", 18),
];
const CHAT_WIDTHS: [(&str, u16); 4] = [("640", 640), ("736", 736), ("920", 920), ("1200", 1200)];
const MONO_FONT_SIZES: [(&str, u16); 6] = [
    ("11", 11),
    ("12", 12),
    ("13", 13),
    ("14", 14),
    ("15", 15),
    ("16", 16),
];

impl SettingsView {
    // ----- Appearance --------------------------------------------------------

    /// Validates the five hex fields, then applies and saves them. `reset`
    /// clears every override instead.
    pub(super) fn apply_colors(
        &mut self,
        reset: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn add_mcp_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let env = parse_env_pairs(&read_text(&self.new_mcp_env, cx));
        let id = format!("mcp-{}", slugify(&name));
        let previous = self.settings.mcp_servers.clone();
        self.settings.mcp_servers.retain(|m| m.id != id);
        self.settings.mcp_servers.push(McpServerConfig {
            id,
            name,
            command,
            args,
            env,
            enabled: true,
        });
        if !self.try_save_settings(cx) {
            self.settings.mcp_servers = previous;
            return;
        }
        for input in [
            self.mcp_name.clone(),
            self.mcp_command.clone(),
            self.mcp_args.clone(),
            self.new_mcp_env.clone(),
        ] {
            clear_input(&input, window, cx);
        }
        self.show_add_mcp = false;
        cx.notify();
    }

    pub(super) fn add_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = read_text(&self.wf_name, cx);
        let trigger = tempa_engine::normalize_trigger(&read_text(&self.wf_trigger, cx));
        let schedule_text = read_text(&self.wf_schedule, cx);
        let prompt = read_text(&self.wf_prompt, cx);
        if name.is_empty() || prompt.is_empty() || (trigger.is_empty() && schedule_text.is_empty())
        {
            self.notice =
                Some("Enter a workflow name, a prompt, and a trigger or schedule.".into());
            cx.notify();
            return;
        }
        let schedule = if schedule_text.is_empty() {
            None
        } else {
            match WorkflowSchedule::parse(&schedule_text) {
                Ok(schedule) => Some(schedule),
                Err(message) => {
                    self.notice = Some(message.into());
                    cx.notify();
                    return;
                }
            }
        };
        let project_id = schedule.and(self.current_project.clone());
        let id = format!("wf-{}", slugify(&name));
        let previous = self.settings.workflows.clone();
        self.settings.workflows.retain(|w| w.id != id);
        self.settings.workflows.push(WorkflowConfig {
            id,
            name,
            trigger,
            prompt,
            enabled: true,
            schedule,
            project_id,
        });
        if !self.try_save_settings(cx) {
            self.settings.workflows = previous;
            return;
        }
        for input in [
            self.wf_name.clone(),
            self.wf_trigger.clone(),
            self.wf_schedule.clone(),
            self.wf_prompt.clone(),
        ] {
            clear_input(&input, window, cx);
        }
        self.show_add_workflow = false;
        cx.notify();
    }

    /// The second line of a workflow row: trigger, schedule (with its
    /// project) and prompt.
    fn workflow_summary(&self, workflow: &WorkflowConfig) -> String {
        let mut parts = Vec::new();
        if !workflow.trigger.is_empty() {
            parts.push(workflow.trigger.clone());
        }
        if let Some(schedule) = workflow.schedule {
            let project = workflow
                .project_id
                .as_ref()
                .and_then(|id| self.projects.iter().find(|p| p.id == *id))
                .map(|p| p.name.as_str());
            parts.push(match project {
                Some(name) => format!("{schedule} in {name}"),
                None => format!("{schedule} in the open project"),
            });
        }
        parts.push(workflow.prompt.clone());
        parts.join("  ·  ")
    }
    // ----- Storage -----------------------------------------------------------

    pub(super) fn refresh_stats(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self.stats_error = None;
        self.stats = None;
        cx.notify();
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

    fn prune_screenshots(&mut self, cx: &mut Context<Self>) {
        if self.pruning {
            return;
        }
        self.pruning = true;
        self.status = Some("Clearing screenshots…".into());
        let engine = self.engine.clone();
        self._prune_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.prune_screenshots() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pruning = false;
                match result {
                    Ok(0) => this.status = Some("No screenshots to remove.".into()),
                    Ok(n) => this.status = Some(format!("Removed {n} screenshot(s).").into()),
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(format!("Couldn't clear screenshots: {error}").into());
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(super) fn render_general_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = Look::new(cx);
        let s = &self.settings;

        let send = self.segmented(
            "send",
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
        let slash = self.toggle(
            "slash-menu",
            "Show slash menu",
            s.show_slash_menu,
            |s, v| s.show_slash_menu = v,
            cx,
        );
        let queue = self.toggle(
            "queue",
            "Queue follow-ups",
            s.queue_follow_ups,
            |s, v| s.queue_follow_ups = v,
            cx,
        );

        let recover = self.toggle(
            "recover-composer-drafts",
            "Recover unsent drafts",
            s.recover_composer_drafts,
            |s, v| s.recover_composer_drafts = v,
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
        let check = self.toggle(
            "check-after-turn",
            "Check after each turn",
            s.check_after_turn,
            |s, v| s.check_after_turn = v,
            cx,
        );
        let resume = self.toggle(
            "resume-after-limit",
            "Continue after usage limit",
            s.resume_after_limit,
            |s, v| s.resume_after_limit = v,
            cx,
        );
        let continue_interrupted = self.toggle(
            "continue-interrupted-turns",
            "Continue interrupted turns",
            s.continue_interrupted_turns,
            |s, v| s.continue_interrupted_turns = v,
            cx,
        );
        let share_chats = self.toggle(
            "share-chats-with-agents",
            "Share chat history with agents",
            s.share_chats_with_agents,
            |s, v| s.share_chats_with_agents = v,
            cx,
        );
        let manage_chats = self.toggle(
            "agents-manage-chats",
            "Let agents start and message chats",
            s.agents_manage_chats,
            |s, v| s.agents_manage_chats = v,
            cx,
        );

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
        let completed = self.toggle(
            "notify-completed",
            "Completed",
            s.notify_on_completed,
            |s, v| s.notify_on_completed = v,
            cx,
        );
        let approval = self.toggle(
            "notify-approval",
            "Approval needed",
            s.notify_on_approval,
            |s, v| s.notify_on_approval = v,
            cx,
        );
        let failed = self.toggle(
            "notify-failed",
            "Failed",
            s.notify_on_failed,
            |s, v| s.notify_on_failed = v,
            cx,
        );
        let background = self.toggle(
            "notify-background-only",
            "Only when Tempa is in the background",
            s.notify_only_in_background,
            |s, v| s.notify_only_in_background = v,
            cx,
        );
        let sound = self.toggle(
            "notify-sound",
            "Notification sound",
            s.notification_sound,
            |s, v| s.notification_sound = v,
            cx,
        );
        let power = self.segmented(
            "power",
            &[
                ("Balanced", PowerProfile::Balanced),
                ("Performance", PowerProfile::Performance),
                ("Battery", PowerProfile::BatterySaver),
            ],
            s.power_profile,
            |this, v, _, cx| this.set(cx, |s| s.power_profile = v),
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

        let section_composer = section_with_action(
                &look,
                Group::Composer.title(),
                None,
                card(
                    &look,
                    vec![
                        setting_row(&look, "Send shortcut", Some("Choose how to submit a message from the composer.".into()), send),
                        setting_row(&look, "Response streaming", Some("Show replies as they arrive, one paragraph at a time, or only when complete.".into()), streaming),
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
                        setting_row(
                            &look,
                            "Recover unsent drafts",
                            Some("Keep draft text and replies on this device, not attachments or queued messages. Turning this off clears saved copies.".into()),
                            recover,
                        ),
                    ],
                ),
            );
        let section_agents = section_with_action(
            &look,
            Group::Agents.title(),
            None,
            card(
                &look,
                vec![
                    setting_row(
                        &look,
                        "Runtime mode",
                        Some(s.runtime_mode.description().into()),
                        runtime,
                    ),
                    setting_row(&look, "Interaction mode", None, interaction),
                    setting_row(
                        &look,
                        "Check after each turn",
                        Some("Run the \"check\" script from tempa.json after edits".into()),
                        check,
                    ),
                    setting_row(
                        &look,
                        "Continue after usage limit",
                        Some("Resume automatically when a rate limit resets".into()),
                        resume,
                    ),
                    setting_row(
                        &look,
                        "Continue interrupted turns",
                        Some("At launch, carry on turns that stopped because Tempa closed".into()),
                        continue_interrupted,
                    ),
                    setting_row(
                        &look,
                        "Share chat history with agents",
                        Some("Expose Tempa's MCP server so agents can search past chats".into()),
                        share_chats,
                    ),
                    setting_row(
                        &look,
                        "Let agents start and message chats",
                        Some(
                            "Agents can open chats in their project, hand them work and \
                                 wait for the reply"
                                .into(),
                        ),
                        manage_chats,
                    ),
                ],
            ),
        );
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
        let section_system = section_with_action(
            &look,
            Group::System.title(),
            None,
            card(
                &look,
                vec![
                    setting_row(
                        &look,
                        "Desktop notifications",
                        Some("Controls system alerts. In-app status and approval prompts are always shown.".into()),
                        desktop,
                    ),
                    setting_row(&look, "Completed", None, completed),
                    setting_row(&look, "Approval needed", None, approval),
                    setting_row(&look, "Failed", None, failed),
                    setting_row(
                        &look,
                        "Only when Tempa is in the background",
                        Some("Mutes automatic alerts while Tempa is in front. Does not apply to Test.".into()),
                        background,
                    ),
                    setting_row(&look, "Notification sound", None, sound),
                    setting_row(&look, "Power profile", None, power),
                    setting_row(
                        &look,
                        "Quit shortcut",
                        Some(
                            "Quit on the first press or require a second press to confirm.".into(),
                        ),
                        quit,
                    ),
                    setting_row(&look, "Terminal shell", Some(shell_note.into()), shell),
                ],
            ),
        );
        vec![
            (Group::Composer, section_composer),
            (Group::Agents, section_agents),
            (Group::System, section_system),
        ]
    }

    pub(super) fn render_appearance_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = Look::new(cx);
        let active_preset = ThemePreset::from_id(&self.settings.theme_preset);
        let dark = cx.theme().is_dark();

        // A fixed-mode preset cannot display the other palette. Name the fallback in
        // the control itself before changing the user's preset.
        let options = if active_preset.has_both_modes() {
            [("Light", false), ("Dark", true)]
        } else if active_preset.default_mode().is_dark() {
            [("Light (Tempa)", false), ("Dark", true)]
        } else {
            [("Light", false), ("Dark (Tempa)", true)]
        };
        let mode_control = self.segmented(
            "color-mode",
            &options,
            dark,
            |this, is_dark, window, cx| {
                this.settings.dark_mode = is_dark;
                this.settings.follow_system_appearance = false;
                let current = ThemePreset::from_id(&this.settings.theme_preset);
                let preset =
                    if !current.has_both_modes() && current.default_mode().is_dark() != is_dark {
                        ThemePreset::default()
                    } else {
                        current
                    };
                this.settings.theme_preset = preset.id().to_owned();
                let mode = if is_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
                theme::apply_preset(preset, mode, Some(window), cx);
                theme::apply_custom_colors(&this.settings.custom_theme_colors, cx);
                this.save_settings(cx);
            },
            cx,
        );

        let preset_grid = h_flex()
            .p_4()
            .gap_2p5()
            .flex_wrap()
            .children(ThemePreset::all().iter().map(|&preset| {
                let selected = preset == active_preset;
                let (bg_c, surf_c, acc_c) = preset.preview_swatches();
                let border = if selected { look.accent } else { look.border };
                let tile_bg = if selected { look.active } else { look.bg };
                let fg = look.fg;
                let muted = look.muted;
                let accent = look.accent;
                Button::new(SharedString::from(format!("preset-{}", preset.id())))
                    .outline()
                    .accessibility_label(preset.label())
                    .toggled(selected)
                    .h_auto()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_color(border)
                    .bg(tile_bg)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.settings.theme_preset = preset.id().to_owned();
                        let mode = preset.default_mode();
                        this.settings.dark_mode = mode.is_dark();
                        this.settings.follow_system_appearance = false;
                        theme::apply_preset(preset, mode, Some(window), cx);
                        theme::apply_custom_colors(&this.settings.custom_theme_colors, cx);
                        this.save_settings(cx);
                    }))
                    .child(
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .child(
                                div()
                                    .size(px(10.))
                                    .rounded_full()
                                    .bg(bg_c)
                                    .border_1()
                                    .border_color(look.border),
                            )
                            .child(
                                div()
                                    .size(px(10.))
                                    .rounded_full()
                                    .bg(surf_c)
                                    .border_1()
                                    .border_color(look.border),
                            )
                            .child(div().size(px(10.)).rounded_full().bg(acc_c)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .when(selected, |d| d.font_medium().text_color(fg))
                            .when(!selected, |d| d.text_color(muted))
                            .child(preset.label()),
                    )
                    .when(selected, |row| {
                        row.child(Icon::new(IconName::Check).xsmall().text_color(accent))
                    })
            }))
            .into_any_element();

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

        let diff_colors = self.segmented(
            "diff-colors",
            &[
                ("Red & green", DiffColors::RedGreen),
                ("Blue & orange", DiffColors::BlueOrange),
            ],
            self.settings.diff_colors,
            |this, v, _, cx| {
                this.set(cx, |s| s.diff_colors = v);
                theme::apply_diff_colors(v, cx);
            },
            cx,
        );
        let hide_whitespace = self.toggle(
            "diff-whitespace",
            "Hide whitespace changes",
            self.settings.diff_ignore_whitespace,
            |s, v| s.diff_ignore_whitespace = v,
            cx,
        );
        let git_actions = self.toggle(
            "show-git-actions",
            "Git actions",
            self.settings.show_git_actions,
            |s, v| s.show_git_actions = v,
            cx,
        );
        let open_changes = self.toggle(
            "open-changes-proactively",
            "Open the changes panel proactively",
            self.settings.open_changes_proactively,
            |s, v| s.open_changes_proactively = v,
            cx,
        );
        let file_state = self.segmented(
            "diff-file-state",
            &[("Collapsed", true), ("Expanded", false)],
            self.settings.diff_files_collapsed,
            |this, v, _, cx| this.set(cx, |s| s.diff_files_collapsed = v),
            cx,
        );

        let c = &self.settings.custom_theme_colors;
        let has_custom_colors = !c.background.is_empty()
            || !c.sidebar.is_empty()
            || !c.surface.is_empty()
            || !c.accent.is_empty()
            || !c.foreground.is_empty();

        let color_field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_xs().text_color(look.muted).child(label))
                .child(
                    Input::new(input)
                        .aria_label(label)
                        .px_3()
                        .h(theme::layout::input_h()),
                )
        };
        let custom_colors_disclosure = disclosure(
            "toggle-custom-colors",
            "Custom Color Overrides",
            has_custom_colors.then(|| SharedString::from("Active")),
            self.show_custom_colors,
            |this, _| this.show_custom_colors = !this.show_custom_colors,
            |cx| {
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child("Override preset colours with #RRGGBB hex values. Leave blank to keep preset defaults."),
                    )
                    .child(
                        h_flex()
                            .gap_2p5()
                            .child(color_field("Background", &self.color_background))
                            .child(color_field("Sidebar", &self.color_sidebar))
                            .child(color_field("Surface", &self.color_surface)),
                    )
                    .child(
                        h_flex()
                            .gap_2p5()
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
                                    .label("Reset")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_colors(true, window, cx)
                                    })),
                            ),
                    )
                    .into_any_element()
            },
            &look,
            cx,
        );

        let section_theme = section_with_action(
            &look,
            Group::Theme.title(),
            None,
            card(
                &look,
                vec![
                    setting_row(
                        &look,
                        "Color mode",
                        Some(
                            "Tempa Neutral supports both modes. Other presets use their own light or dark palette."
                                .into(),
                        ),
                        mode_control,
                    ),
                    preset_grid,
                ],
            ),
        );
        let motion = self.segmented(
            "motion-mode",
            &[("Follow system", false), ("Always reduce", true)],
            self.settings.always_reduce_motion,
            |this, forced, _, cx| {
                let old = this.settings.always_reduce_motion;
                this.settings.always_reduce_motion = forced;
                if this.try_save_settings(cx) {
                    crate::motion_preference::choose(this.settings.always_reduce_motion, cx);
                } else {
                    this.settings.always_reduce_motion = old;
                }
            },
            cx,
        );
        let section_motion = section_with_action(
            &look,
            Group::Motion.title(),
            None,
            card(
                &look,
                vec![setting_row(
                    &look,
                    "Reduced motion",
                    Some("Use your system setting or reduce animations in Tempa only.".into()),
                    motion,
                )],
            ),
        );
        let section_type = section_with_action(
            &look,
            Group::Type.title(),
            None,
            card(
                &look,
                vec![
                    setting_row(&look, "Interface font size (px)", None, ui_size),
                    setting_row(&look, "Monospace font size (px)", None, mono_size),
                    setting_row(&look, "Chat column width (px)", None, chat_width),
                    setting_row(&look, "Default diff layout", None, diff),
                    setting_row(&look, "Diff colors", None, diff_colors),
                    setting_row(&look, "Hide whitespace changes", None, hide_whitespace),
                    setting_row(&look, "Default diff file state", None, file_state),
                    setting_row(&look, "Git actions", None, git_actions),
                    setting_row(
                        &look,
                        "Open the changes panel proactively",
                        None,
                        open_changes,
                    ),
                ],
            ),
        );
        vec![
            (Group::Theme, section_theme),
            (Group::Motion, section_motion),
            (Group::Type, section_type),
            (Group::Colors, custom_colors_disclosure),
            (Group::Portable, self.render_portable(cx)),
        ]
    }

    pub(super) fn render_workspace_tab(&self, cx: &mut Context<Self>) -> Sections {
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
            "Start worktrees from remote",
            s.start_worktree_from_remote,
            |s, v| s.start_worktree_from_remote = v,
            cx,
        );
        let archive_merged = self.toggle(
            "archive-merged",
            "Archive chats when a pull request merges",
            s.archive_merged_chats,
            |s, v| s.archive_merged_chats = v,
            cx,
        );
        let confirm_archive = self.toggle(
            "confirm-archive",
            "Confirm before archiving",
            s.confirm_archive,
            |s, v| s.confirm_archive = v,
            cx,
        );
        let confirm_delete = self.toggle(
            "confirm-delete",
            "Confirm before deleting",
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
        let working_section = self.toggle(
            "working-section",
            "Working section",
            s.working_section,
            |s, v| s.working_section = v,
            cx,
        );
        let project_folders = self.toggle(
            "project-folders",
            "Group chats by project",
            s.project_folders,
            |s, v| s.project_folders = v,
            cx,
        );
        let auto_settle = self.segmented(
            "auto-settle",
            &[("Off", 0u32), ("3 days", 3), ("7 days", 7), ("14 days", 14)],
            s.auto_settle_days,
            |this, v, _, cx| this.set(cx, |s| s.auto_settle_days = v),
            cx,
        );

        let fetch = self.segmented(
            "fetch",
            &[("Off", 0u32), ("60s", 60), ("300s", 300)],
            s.auto_fetch_secs,
            |this, v, _, cx| this.set(cx, |s| s.auto_fetch_secs = v),
            cx,
        );
        let open_pr = self.toggle(
            "open-pr",
            "Open pull requests in browser",
            s.open_pr_in_browser,
            |s, v| s.open_pr_in_browser = v,
            cx,
        );
        let cli_badges =
            h_flex()
                .flex_wrap()
                .gap_3()
                .children(self.clis.iter().map(|&(tool, available)| {
                    let color = if available { look.added } else { look.faint };
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().text_xs().font_family(look.mono.clone()).child(tool))
                        .child(div().text_xs().text_color(color).child(if available {
                            "Installed"
                        } else {
                            "Missing"
                        }))
                }));

        let title_badge = (!s.custom_title_instructions.trim().is_empty())
            .then(|| SharedString::from("Configured"));
        let title_disclosure = disclosure(
            "toggle-title-instructions",
            "Custom Thread Title Prompt",
            title_badge,
            self.show_title_instructions,
            |this, _| this.show_title_instructions = !this.show_title_instructions,
            |cx| {
                h_flex()
                    .gap_2p5()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.title_instructions)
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
        let rules_disclosure = disclosure(
            "toggle-permission-rules",
            "Permission Rules",
            rules_badge,
            self.show_permission_rules,
            |this, _| this.show_permission_rules = !this.show_permission_rules,
            |cx| self.render_permission_rules(&look, cx),
            &look,
            cx,
        );

        let section_threads = section_with_action(
                &look,
                Group::Threads.title(),
                None,
                card(
                    &look,
                    vec![
                        setting_row(&look, "Where new threads work", Some("A worktree uses a separate checkout. Project root uses the files in your open folder.".into()), isolation),
                        setting_row(
                            &look,
                            "Start worktrees from remote",
                            Some("Branch new worktrees from the remote default branch".into()),
                            from_remote,
                        ),
                        setting_row(
                            &look,
                            "Archive chats when PR merges",
                            Some(
                                "Removes clean worktrees automatically while keeping the branch"
                                    .into(),
                            ),
                            archive_merged,
                        ),
                        setting_row(&look, "Confirm before archiving", None, confirm_archive),
                        setting_row(&look, "Confirm before deleting", None, confirm_delete),
                    ],
                ),
            );
        let section_sidebar = section_with_action(
            &look,
            Group::Sidebar.title(),
            None,
            card(
                &look,
                vec![
                    setting_row(&look, "Sidebar density", None, density),
                    setting_row(
                        &look,
                        "Group chats by project",
                        Some("Folders in place of one list with the newest chat first".into()),
                        project_folders,
                    ),
                    setting_row(&look, "Project order", None, order),
                    setting_row(
                        &look,
                        "Working section",
                        Some("Collect running chats below the ones that wait for you".into()),
                        working_section,
                    ),
                    setting_row(
                        &look,
                        "Settle quiet chats",
                        Some("Move chats without activity to Settled".into()),
                        auto_settle,
                    ),
                ],
            ),
        );
        let section_git = section_with_action(
            &look,
            Group::Git.title(),
            None,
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
                        Some("Open a pull request right after creating it".into()),
                        open_pr,
                    ),
                    setting_row(
                        &look,
                        "CLI tools",
                        Some("git for repos; gh and glab for PRs/MRs".into()),
                        cli_badges,
                    ),
                ],
            ),
        );
        vec![
            (Group::Threads, section_threads),
            (Group::Sidebar, section_sidebar),
            (Group::Git, section_git),
            (Group::Titles, title_disclosure),
            (Group::Rules, rules_disclosure),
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

    pub(super) fn render_integrations_tab(&self, cx: &mut Context<Self>) -> Sections {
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
                    .px_4()
                    .py_3()
                    .gap_3()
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
                            )
                            .when(!server.env.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("{} env var(s)", server.env.len())),
                                )
                            }),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("mcp-on-{id}")))
                            .accessibility_label(format!("Enable {}", server.name))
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
                            .accessibility_label(format!("Remove {}", server.name))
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
                    .px_4()
                    .py_3()
                    .gap_3()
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
                                    .child(self.workflow_summary(workflow)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("wf-run-{id}")))
                            .ghost()
                            .small()
                            .icon(IconName::Play)
                            .label("Run")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SettingsEvent::RunWorkflow(run_id.clone()));
                            })),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("wf-on-{id}")))
                            .accessibility_label(format!("Enable {}", workflow.name))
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
                            .accessibility_label(format!("Remove {}", workflow.name))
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

        let linear_url = (!self.settings.linear_workspace.is_empty())
            .then(|| format!("https://linear.app/{}", self.settings.linear_workspace));
        let jira_url = (!self.settings.jira_site.is_empty()).then(|| {
            let site = &self.settings.jira_site;
            if site.starts_with("http://") || site.starts_with("https://") {
                site.clone()
            } else {
                format!("https://{site}")
            }
        });

        let form_box = |children: Vec<AnyElement>| {
            v_flex()
                .p_4()
                .gap_3()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .children(children)
                .into_any_element()
        };

        let empty_row = |text: &'static str| {
            div()
                .p_4()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .text_xs()
                .text_color(muted)
                .child(text)
                .into_any_element()
        };

        let mcp_add_btn = Button::new("toggle-add-mcp")
            .ghost()
            .small()
            .icon(if self.show_add_mcp {
                IconName::Close
            } else {
                IconName::Plus
            })
            .label(if self.show_add_mcp {
                "Cancel"
            } else {
                "Add server"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.show_add_mcp = !this.show_add_mcp;
                cx.notify();
            }))
            .into_any_element();

        let wf_add_btn = Button::new("toggle-add-wf")
            .ghost()
            .small()
            .icon(if self.show_add_workflow {
                IconName::Close
            } else {
                IconName::Plus
            })
            .label(if self.show_add_workflow {
                "Cancel"
            } else {
                "Add workflow"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.show_add_workflow = !this.show_add_workflow;
                cx.notify();
            }))
            .into_any_element();

        let section_mcp = section_with_action(
                &look,
                Group::Mcp.title(),
                Some(mcp_add_btn),
                v_flex()
                    .gap_2()
                    .child(if mcp_rows.is_empty() {
                        empty_row("No MCP servers yet. Add a server to make its tools available to compatible agents.")
                    } else {
                        card(&look, mcp_rows)
                    })
                    .when(self.show_add_mcp, |this| {
                        this.child(form_box(vec![
                            div().text_xs().text_color(muted).child("Enter a name and command. A matching server name replaces the existing configuration.").into_any_element(),
                            h_flex().flex_wrap().items_end()
                                .gap_2p5()
                                .child(
                                    labeled_field(&look, "Server name", &self.mcp_name),
                                )
                                .child(
                                    labeled_field(&look, "Command", &self.mcp_command),
                                )
                                .into_any_element(),
                            h_flex().flex_wrap().items_end()
                                .gap_2p5()
                                .child(
                                    labeled_field(&look, "Arguments (optional)", &self.mcp_args),
                                )
                                .child(
                                    labeled_field(&look, "Environment variables (optional)", &self.new_mcp_env),
                                )
                                .into_any_element(),
                            h_flex()
                                .justify_end()
                                .child(
                                    Button::new("mcp-add")
                                        .primary()
                                        .small()
                                        .label("Add MCP server")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_mcp_server(window, cx)
                                        })),
                                )
                                .into_any_element(),
                        ]))
                    })
                    .into_any_element(),
            );
        let section_workflows = section_with_action(
                &look,
                Group::Workflows.title(),
                Some(wf_add_btn),
                v_flex()
                    .gap_2()
                    .child(if workflow_rows.is_empty() {
                        empty_row("No workflows yet. Add a prompt to run with a slash command, on a schedule, or both.")
                    } else {
                        card(&look, workflow_rows)
                    })
                    .when(self.show_add_workflow, |this| {
                        this.child(form_box(vec![
                            div().text_xs().text_color(muted).child("Enter a name and prompt, then set a slash command, a schedule, or both. A matching name replaces the existing workflow.").into_any_element(),
                            h_flex().flex_wrap().items_end()
                                .gap_2p5()
                                .child(labeled_field(&look, "Workflow name", &self.wf_name))
                                .child(
                                    labeled_field(&look, "Slash command", &self.wf_trigger),
                                )
                                .child(
                                    labeled_field(&look, "Schedule", &self.wf_schedule),
                                )
                                .into_any_element(),
                            h_flex().flex_wrap().items_end()
                                .gap_2p5()
                                .child(
                                    labeled_field(&look, "Prompt", &self.wf_prompt),
                                )
                                .child(
                                    Button::new("wf-add")
                                        .primary()
                                        .small()
                                        .label("Add workflow")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_workflow(window, cx)
                                        })),
                                )
                                .into_any_element(),
                        ]))
                    })
                    .into_any_element(),
            );
        let section_trackers = section_with_action(
            &look,
            Group::Trackers.title(),
            None,
            form_box(vec![
                h_flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2p5()
                    .child(labeled_field(&look, "Linear workspace", &self.linear))
                    .child(labeled_field(&look, "Jira site", &self.jira))
                    .into_any_element(),
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("trackers-save")
                            .primary()
                            .small()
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
                    .when_some(linear_url, |row, url| {
                        row.child(
                            Button::new("open-linear")
                                .outline()
                                .small()
                                .icon(IconName::ExternalLink)
                                .label("Linear")
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .when_some(jira_url, |row, url| {
                        row.child(
                            Button::new("open-jira")
                                .outline()
                                .small()
                                .icon(IconName::ExternalLink)
                                .label("Jira")
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .into_any_element(),
            ]),
        );
        vec![
            (Group::Mcp, section_mcp),
            (Group::Workflows, section_workflows),
            (Group::Trackers, section_trackers),
        ]
    }

    pub(super) fn render_about_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = Look::new(cx);
        let muted = look.muted;

        let about = h_flex()
            .flex_wrap()
            .p_5()
            .gap_4()
            .items_center()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(img(theme::logo_image()).size(px(52.)).rounded(px(12.)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_base().font_semibold().child("Tempa"))
                    .child(div().text_xs().text_color(muted).child(build_summary())),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1p5()
                    .child(
                        Button::new("copy-build-info")
                            .outline()
                            .small()
                            .icon(IconName::Copy)
                            .label("Copy build info")
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(build_summary()));
                                this.status = Some("Build info copied.".into());
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("setup-wizard")
                            .outline()
                            .small()
                            .icon(IconName::Rocket)
                            .label("Open setup wizard")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = this.engine.reset_onboarding();
                                cx.emit(SettingsEvent::OpenOnboarding);
                            })),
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
                stat_row("Database", format_bytes(stats.db_bytes)),
                stat_row(
                    "Worktrees",
                    format!(
                        "{} ({})",
                        stats.worktree_count,
                        format_bytes(stats.worktrees_bytes)
                    ),
                ),
                stat_row("Data directory", stats.data_dir.display().to_string()),
            ],
            None => vec![stat_row(
                "Storage",
                self.stats_error
                    .as_ref()
                    .map_or_else(|| "Loading…".to_owned(), |e| e.to_string()),
            )],
        };

        let maintenance = h_flex()
            .flex_wrap()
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
                Button::new("prune-screenshots")
                    .outline()
                    .small()
                    .label("Clear screenshots")
                    .disabled(self.pruning)
                    .on_click(cx.listener(|this, _, _, cx| this.prune_screenshots(cx))),
            );

        let section_storage = section_with_action(
                &look,
                Group::Storage.title(),
                Some(Button::new("refresh-storage").ghost().small().icon(IconName::RefreshCw)
                    .label(if self.stats_error.is_some() { "Retry" } else { "Refresh" })
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_stats(cx))).into_any_element()),
                v_flex()
                    .gap_2p5()
                    .child(card(&look, stat_rows))
                    .child(div().text_xs().text_color(muted).child("Pruning keeps active or modified worktrees. Clearing removes device screenshots from Tempa’s data folder."))
                    .child(maintenance)
                    .into_any_element(),
            );
        vec![
            (Group::About, about),
            (Group::Diagnostics, self.render_diagnostics(&look, cx)),
            (Group::Storage, section_storage),
        ]
    }
}

#[cfg(test)]
mod accessibility_tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};
    use tempa_engine::Engine;

    #[gpui_kit::test]
    fn appearance_motion_choice_applies_and_survives_reopen(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let handle = cx.open_window(gpui_kit::size(px(900.), px(720.)), |window, app| {
            let view = app.new(|cx| {
                let mut v = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                v.open_group(Group::Motion, window, cx);
                v
            });
            Root::new(view, window, app)
        });
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            w.render_frame(app);
            assert!(!engine.settings().unwrap().always_reduce_motion);
            w.click("motion-mode-1", app);
            assert!(app.reduce_motion());
            assert!(
                Engine::open(data.path())
                    .unwrap()
                    .settings()
                    .unwrap()
                    .always_reduce_motion
            );
            w.render_frame(app);
            w.click("motion-mode-0", app);
            assert!(!engine.settings().unwrap().always_reduce_motion);
            assert!(!app.reduce_motion());
        })
        .unwrap();
    }
}

#[cfg(test)]
mod notification_tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};
    use tempa_engine::Engine;

    #[gpui_kit::test]
    fn notification_switches_save_independently_without_posting(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut settings = None;
        let handle = cx.open_window(gpui_kit::size(px(1200.), px(1050.)), |window, cx| {
            let view = cx.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                view.open_group(Group::System, window, cx);
                view
            });
            settings = Some(view.clone());
            Root::new(view, window, cx)
        });
        let settings = settings.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            for id in [
                "notify-completed",
                "notify-approval",
                "notify-failed",
                "notify-background-only",
            ] {
                window.click(id, app);
                window.render_frame(app);
            }
            let prefs = engine.settings().unwrap();
            assert!(prefs.desktop_notifications && prefs.notification_sound);
            assert!(
                !prefs.notify_on_completed && !prefs.notify_on_approval && !prefs.notify_on_failed
            );
            assert!(prefs.notify_only_in_background);
            window.click("notify-desktop", app);
            assert!(!engine.settings().unwrap().desktop_notifications);
            assert!(settings.read(app).settings.notify_only_in_background);
        })
        .unwrap();
    }
}
