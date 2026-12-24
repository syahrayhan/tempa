//! Workflows, issue trackers, About and storage.

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, ElementExt as _, Sizable as _, StyledExt as _, button::ButtonVariants as _,
    h_flex, switch::Switch, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, img, prelude::FluentBuilder as _, px,
};
use tempa_engine::{WorkflowConfig, WorkflowSchedule};

use super::{
    Group, Look, Sections, SettingsEvent, SettingsView, card, clear_input, format_bytes,
    labeled_field, read_text, section_with_action, setting_row, slugify,
};
use crate::theme::{self};

pub(super) fn build_summary() -> String {
    format!(
        "Tempa {} · {} · Source revision: {}",
        env!("CARGO_PKG_VERSION"),
        env!("TEMPA_CHANNEL"),
        env!("TEMPA_SOURCE_REV")
    )
}

impl SettingsView {
    // ----- Integrations ------------------------------------------------------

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

    pub(super) fn scheduled_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let muted = look.muted;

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
                        this.child(form_box(&look, vec![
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
        vec![(Group::Workflows, section_workflows)]
    }

    /// Links to the team's issue trackers.
    pub(super) fn trackers_section(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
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

        section_with_action(
            look,
            Group::Trackers.title(),
            None,
            form_box(
                look,
                vec![
                    h_flex()
                        .flex_wrap()
                        .items_end()
                        .gap_2p5()
                        .child(labeled_field(look, "Linear workspace", &self.linear))
                        .child(labeled_field(look, "Jira site", &self.jira))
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
                ],
            ),
        )
    }

    pub(super) fn about_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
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
            .when_some(look.found(Group::About.title()), |card, target| {
                card.bg(look.active)
                    .on_prepaint(move |bounds, window, _| target.reach(bounds, window))
            })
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

        let legal = self.license_rows(&look, cx);
        vec![
            (Group::About, about),
            self.section(&look, Group::Licenses, legal),
        ]
    }

    pub(super) fn prune_worktrees_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("prune-worktrees")
            .outline()
            .small()
            .label(if self.pruning {
                "Removing…"
            } else {
                "Remove unused"
            })
            .disabled(self.pruning)
            .on_click(cx.listener(|this, _, _, cx| this.prune_worktrees(cx)))
    }

    pub(super) fn storage_section(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let muted = look.muted;
        let stat_row = |label: &'static str, value: String| {
            setting_row(
                look,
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
                stat_row("Screenshots", format_bytes(stats.screenshots_bytes)),
                stat_row("Logs", format_bytes(stats.logs_bytes)),
                stat_row("Data directory", stats.data_dir.display().to_string()),
            ],
            None => vec![stat_row(
                "Storage",
                self.stats_error
                    .as_ref()
                    .map_or_else(|| "Loading…".to_owned(), |e| e.to_string()),
            )],
        };

        let mut rows = stat_rows;
        rows.extend(self.cleanup_run_rows(look, cx));
        rows.push(setting_row(
            look,
            "Device screenshots",
            Some(
                "Remove the screenshots of simulators and emulators from Tempa's data folder."
                    .into(),
            ),
            Button::new("prune-screenshots")
                .outline()
                .small()
                .label("Clear screenshots")
                .disabled(self.pruning)
                .on_click(cx.listener(|this, _, _, cx| this.prune_screenshots(cx))),
        ));
        section_with_action(
            look,
            Group::Storage.title(),
            Some(
                Button::new("refresh-storage")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label(if self.stats_error.is_some() {
                        "Retry"
                    } else {
                        "Refresh"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_stats(cx)))
                    .into_any_element(),
            ),
            card(look, rows),
        )
    }
}

fn form_box(look: &Look, children: Vec<AnyElement>) -> AnyElement {
    v_flex()
        .p_4()
        .gap_3()
        .rounded(look.radius)
        .border_1()
        .border_color(look.border)
        .bg(look.surface)
        .children(children)
        .into_any_element()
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
        for (label, forced) in [("Always reduce", true), ("Follow system", false)] {
            cx.update_window(handle.into(), |_, w, app| {
                w.render_frame(app);
                assert_ne!(engine.settings().unwrap().always_reduce_motion, forced);
                w.click("motion-mode", app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, app| {
                w.render_frame(app);
                super::super::choose_menu_item(w, label, app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|app| assert_eq!(app.reduce_motion(), forced));
            let reopened = Engine::open(data.path()).unwrap().settings().unwrap();
            assert_eq!(reopened.always_reduce_motion, forced);
        }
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
