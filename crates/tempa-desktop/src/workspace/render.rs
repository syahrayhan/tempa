//! Rendering of the workspace and its parts.

mod child_threads;
mod composer;
mod composer_controls;
#[cfg(test)]
mod compound_rows_test;
pub(super) mod context_menu;
pub(super) mod details_card;
mod model_picker;
mod timeline;
mod transcript_actions;

use super::*;
use crate::motion::{FadeIn as _, Row};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ThemeStyled as _, text::TextViewState};
use gpui_kit::{Animation, AnimationExt as _, relative};

/// The right panel leaves the chat at least this much room.
const CHAT_MIN_W: Pixels = px(300.);

impl Workspace {
    pub(super) fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .px_6()
            .py_8()
            .items_center()
            .justify_center()
            .text_center()
            .gap_3()
            .child(
                img(theme::logo_image())
                    .size(px(72.))
                    .rounded(px(16.))
                    .shadow_md(),
            )
            .child(div().mt_2().text_2xl().font_semibold().child("Tempa"))
            .child(
                div()
                    .text_lg()
                    .font_medium()
                    .child("Open a folder to start"),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Each chat works in its own git worktree, and its history follows you \
                         when you switch agents mid-thread.",
                    ),
            )
            .child(
                h_flex()
                    .mt_4()
                    .gap_3()
                    .child(
                        Button::new("welcome-open")
                            .primary()
                            .label("Open folder…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_folder(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("welcome-demo")
                            .outline()
                            .label("Try the demo project")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_demo(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_item(
        &self,
        open: &OpenThread,
        item: &Item,
        row: usize,
        roomy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let expanded = open.expanded.contains(&item.id);
        let item_id = item.id.clone();
        let toggle = cx.listener(move |this, _, _, cx| {
            if let Some(open) = &mut this.open {
                if !open.expanded.remove(&item_id) {
                    open.expanded.insert(item_id.clone());
                }
                cx.notify();
            }
        });

        match item.kind {
            ItemKind::UserMessage => self.render_prompt(open, item, roomy, toggle, window, cx),
            ItemKind::AssistantMessage => self.render_reply(open, item, row, window, cx),
            ItemKind::Reasoning
            | ItemKind::CommandExecution
            | ItemKind::ToolCall
            | ItemKind::FileChange => self.render_step(item, expanded, toggle, cx),
            ItemKind::ProposedPlan => {
                let entries: Vec<(String, String)> = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("entries"))
                    .and_then(|entries| entries.as_array())
                    .map(|entries| {
                        entries
                            .iter()
                            .map(|entry| {
                                let field = |name: &str| {
                                    entry
                                        .get(name)
                                        .and_then(|value| value.as_str())
                                        .unwrap_or_default()
                                        .to_string()
                                };
                                (field("content"), field("status"))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if entries.is_empty() {
                    return div()
                        .text_sm()
                        .text_color(palette.text_secondary)
                        .child(item.text.clone())
                        .into_any_element();
                }
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Plan"),
                    )
                    .children(entries.into_iter().map(|(content, status)| {
                        let done = status == "completed";
                        h_flex()
                            .items_start()
                            .gap_2()
                            .text_sm()
                            .text_color(if done {
                                cx.theme().muted_foreground
                            } else {
                                palette.text_secondary
                            })
                            .child(
                                Icon::new(if done {
                                    IconName::CircleCheck
                                } else if status == "in_progress" {
                                    IconName::CircleDot
                                } else {
                                    IconName::Circle
                                })
                                .small()
                                .mt_0p5(),
                            )
                            .child(div().min_w_0().child(content))
                    }))
                    .into_any_element()
            }
            ItemKind::Error => h_flex()
                .items_start()
                .gap_2()
                .text_sm()
                .text_color(palette.removed)
                .child(Icon::new(IconName::CircleAlert).small().mt_0p5())
                .child(div().min_w_0().child(item.text.clone()))
                .into_any_element(),
            ItemKind::RunInterruptResult => div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Stopped before finishing.")
                .into_any_element(),
            ItemKind::HandoffMarker => self.render_handoff(item, expanded, toggle, cx),
        }
    }

    /// The command palette floating over the work area, with a dimmed backdrop
    /// that closes it on click.
    fn render_palette_overlay(
        &self,
        frame: crate::motion::SurfaceFrame,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scrim = gpui_kit::hsla(0., 0., 0., if cx.theme().is_dark() { 0.45 } else { 0.2 });
        let Some((view, _, _)) = self.palette.as_ref() else {
            return frame.palette_exit(scrim);
        };
        Some(
            div()
                .id("palette-overlay")
                .test_support()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(72.))
                .px_6()
                .bg(scrim)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .max_w(px(640.))
                        .h(px(440.))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .rounded(cx.theme().radius_lg)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().popover)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .opacity(frame.opacity())
                        .child(view.clone())
                        .child(frame.capture()),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_handoff(
        &self,
        item: &Item,
        expanded: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let detail = item.detail.clone().unwrap_or_default();
        let text = |name: &str| detail.get(name).and_then(|value| value.as_str());
        let number = |name: &str| detail.get(name).and_then(|value| value.as_u64());
        let Some(to_provider) = text("to_provider") else {
            // A merge-back marker carries only its summary line.
            return h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .rounded(cx.theme().radius)
                .bg(palette.inset)
                .text_xs()
                .text_color(palette.text_secondary)
                .child(Icon::new(IconName::GitMerge).small())
                .child(item.text.clone())
                .into_any_element();
        };
        let target = self.agent_label(to_provider, text("to_model").unwrap_or_default());
        let strategy = match text("strategy") {
            Some("delta_since_target_last_seen") => "Only what it missed since its last turn",
            Some("fork_delta_summary") => "The fork's work, merged back",
            _ => "The whole thread, within budget",
        };
        let micros = number("elapsed_micros").unwrap_or(0);
        let omitted = number("omitted").unwrap_or(0);
        v_flex()
            .rounded(cx.theme().radius)
            .bg(palette.inset)
            .child(
                transcript_actions::disclosure(
                    SharedString::from(format!("handoff-{}", item.id)),
                    format!("Handed off to {target}"),
                    expanded,
                )
                    .w_full()
                    .px_3()
                    .text_color(palette.text_secondary)
                    .on_click(toggle)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().flex_none().child("Handed off to"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_medium()
                                    .text_color(cx.theme().foreground)
                                    .child(target),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_3()
                            .font_family(mono)
                            .child(format!(
                                "{} / {} tok",
                                compact(number("tokens").unwrap_or(0)),
                                compact(tempa_engine_token_cap())
                            ))
                            .child(format!("{:.1} ms", micros as f64 / 1000.)),
                    ),
            )
            .when(expanded, |this| {
                this.child(
                    v_flex()
                        .px_3()
                        .pb_2()
                        .gap_0p5()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(strategy)
                        .child(format!(
                            "{} items carried intact, {} left out. Nothing was summarised by a model.",
                            number("items").unwrap_or(0),
                            omitted
                        ))
                        .when(omitted > 0, |this| {
                            this.child("The new agent can read left-out items on demand.")
                        }),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_permission(
        &self,
        permission: &Permission,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        // Icon in a gutter on the left; the question and its answers share one
        // left edge to its right, so the card reads top to bottom.
        h_flex()
            .opacity(self.motion.permission.opacity())
            .items_start()
            .p_3()
            .gap_2p5()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(palette.warning.opacity(0.35))
            .bg(palette.warning_surface)
            .child(
                Icon::new(IconName::ShieldAlert)
                    .small()
                    .mt_0p5()
                    .text_color(palette.warning),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(palette.text_secondary)
                            .child("The agent asks for permission"),
                    )
                    .child(div().text_sm().child(permission.title.clone()))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .children(permission.options.iter().enumerate().map(
                                |(ix, (id, label))| {
                                    let id = id.clone();
                                    let button =
                                        Button::new(SharedString::from(format!("permission-{id}")))
                                            .small()
                                            .label(label.clone())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.answer_permission(Some(id.clone()), cx)
                                            }));
                                    if ix == 0 {
                                        button.primary()
                                    } else {
                                        button.outline()
                                    }
                                },
                            ))
                            // An agent that offers no choices can still be turned down.
                            .when(permission.options.is_empty(), |this| {
                                this.child(
                                    Button::new("permission-cancel")
                                        .outline()
                                        .small()
                                        .label("Don't allow")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.answer_permission(None, cx)
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// A ghost dropdown button that picks one of `choices` and calls `on_select`.
    /// Cards that sit right above the composer: the slash menu, the queued
    /// follow-up and the new-branch bar.
    pub(super) fn render_composer_extras(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let mut out: Vec<AnyElement> = Vec::new();

        if let Some(recovery) = self.render_spare_draft(&open.thread.id, cx) {
            out.push(recovery);
        }

        if self.settings.show_slash_menu {
            let typed = self.composer.read(cx).value().to_string();
            let workflows: Vec<(String, String, String)> =
                tempa_engine::workflows_matching(&self.settings.workflows, &typed)
                    .into_iter()
                    .filter_map(|w| Some((w.slash()?, w.name.clone(), w.expand(""))))
                    .collect();
            // A workflow with a built-in's name replaces it, as on Enter.
            let commands: Vec<SlashCommand> = slash_matches(&typed)
                .into_iter()
                .filter(|command| {
                    !workflows
                        .iter()
                        .any(|(slash, _, _)| slash == command.name())
                })
                .collect();
            if !commands.is_empty() || !workflows.is_empty() {
                out.push(
                    v_flex()
                        .p_1()
                        .rounded(cx.theme().radius_lg)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(palette.surface)
                        .shadow_md()
                        .children(commands.into_iter().map(|command| {
                            ListItem::new(SharedString::from(format!("slash-{}", command.name())))
                                .h(px(28.))
                                .px_2()
                                .rounded(cx.theme().radius)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_slash(command, "", window, cx)
                                }))
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .child(
                                            div()
                                                .w(px(84.))
                                                .flex_none()
                                                .text_sm()
                                                .font_family(mono.clone())
                                                .child(command.name()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(command.description()),
                                        ),
                                )
                        }))
                        .children(workflows.into_iter().map(|(slash, name, prompt)| {
                            ListItem::new(SharedString::from(format!("workflow-{slash}")))
                                .h(px(28.))
                                .px_2()
                                .rounded(cx.theme().radius)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_workflow_here(prompt.clone(), window, cx)
                                }))
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .child(
                                            div()
                                                .w(px(84.))
                                                .flex_none()
                                                .text_sm()
                                                .font_family(mono.clone())
                                                .child(slash),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("Workflow: {name}")),
                                        ),
                                )
                        }))
                        .reveal("slash-suggestions-enter"),
                );
            }
        }

        if let Some(matches) = self.mention_matches(cx) {
            out.push(
                v_flex()
                    .p_1()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .shadow_md()
                    .children(matches.into_iter().enumerate().map(|(ix, path)| {
                        let (dir, name) = match path.rsplit_once('/') {
                            Some((dir, name)) => (dir.to_string(), name.to_string()),
                            None => (String::new(), path.clone()),
                        };
                        let pick = path.clone();
                        ListItem::new(SharedString::from(format!("mention-{ix}")))
                            .h(px(28.))
                            .px_2()
                            .rounded(cx.theme().radius)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.accept_mention(&pick, window, cx)
                            }))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .min_w_0()
                                    .child(Icon::new(IconName::File).xsmall())
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_sm()
                                            .font_family(mono.clone())
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(dir),
                                    )
                                    .when(ix == 0, |this| {
                                        this.child(
                                            div()
                                                .ml_auto()
                                                .flex_none()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Enter"),
                                        )
                                    }),
                            )
                    }))
                    .reveal("mention-suggestions-enter"),
            );
        }

        if let Some(trust) = self.render_script_trust(open, cx) {
            out.push(trust);
        }

        if let Some(resume) = self.render_resume(open, cx) {
            out.push(resume);
        }

        if let Some(interrupted) = self.render_interrupted(open, cx) {
            out.push(interrupted);
        }

        if let Some(queue) = self.render_queue(open, cx) {
            out.push(queue);
        }

        if let Some(plan) = self.render_plan_approval(open, cx) {
            out.push(plan);
        }

        if let Some(split) = self.render_split_card(open, cx) {
            out.push(split);
        }

        if let Some(check) = self.render_check(open, cx) {
            out.push(check);
        }

        if let Some(comparison) = &self.open_comparison
            && let Some(open) = &self.open
        {
            let others = comparison.candidates.len().saturating_sub(1);
            let text = match &comparison.winner {
                Some(winner) if *winner == open.thread.id => {
                    format!(
                        "You kept this result over {others} other {}.",
                        agents_word(others)
                    )
                }
                Some(_) => "Another agent's result was kept for this task.".to_string(),
                None => format!("{others} other {} got the same task.", agents_word(others)),
            };
            out.push(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .text_xs()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .text_color(palette.text_secondary)
                    .child(Icon::new(IconName::Sparkles).xsmall())
                    .child(div().flex_1().min_w_0().truncate().child(text))
                    .child(
                        Button::new("compare-open-review")
                            .ghost()
                            .xsmall()
                            .label("Compare results")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_review(window, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }

        if self.compare_bar_open {
            let picks = self.compare_picks.clone();
            let chips = self
                .agents
                .iter()
                .enumerate()
                .filter(|(_, agent)| can_compare(agent))
                .map(|(ix, agent)| {
                    let picked = picks.contains(&agent.id);
                    let id = agent.id.clone();
                    Button::new(("compare-agent", ix))
                        .xsmall()
                        .when(picked, |b| b.primary())
                        .when(!picked, |b| b.ghost())
                        .label(agent.label.clone())
                        .selected(picked)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_compare_pick(&id, cx)),
                        )
                });
            let count = picks.len();
            out.push(
                v_flex()
                    .px_3p5()
                    .py_2p5()
                    .gap_2p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_secondary)
                                    .mr_1()
                                    .child("Compare"),
                            )
                            .children(chips),
                    )
                    .child(
                        h_flex()
                            .gap_2p5()
                            .child(Icon::new(IconName::Sparkles).xsmall())
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.compare_input)
                                        .px_3()
                                        .h(theme::layout::input_h()),
                                ),
                            )
                            .child(
                                Button::new("compare-submit")
                                    .primary()
                                    .xsmall()
                                    .label(format!("Run {count} {}", agents_word(count)))
                                    .disabled(count < tempa_engine::MIN_COMPARE_AGENTS)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_comparison_from_input(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("compare-cancel")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.compare_bar_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        if self.delegate_bar_open {
            out.push(
                h_flex()
                    .px_3p5()
                    .py_2p5()
                    .gap_2p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .child(Icon::new(IconName::Bot).xsmall())
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.delegate_input)
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        Button::new("delegate-submit")
                            .primary()
                            .xsmall()
                            .label("Delegate Subagent")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delegate_from_input(window, cx)
                            })),
                    )
                    .child(
                        Button::new("delegate-cancel")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.delegate_bar_open = false;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }

        if self.branch_bar_open {
            out.push(
                h_flex()
                    .px_3p5()
                    .py_2p5()
                    .gap_2p5()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .child(Icon::new(IconName::GitBranch).xsmall())
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.branch_input)
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        Button::new("branch-create")
                            .primary()
                            .xsmall()
                            .label("Create")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.create_branch_from_input(cx)),
                            ),
                    )
                    .child(
                        Button::new("branch-cancel")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.branch_bar_open = false;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// The empty-chat start screen: guardrail pill and starter prompts.
    pub(super) fn render_start_screen(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let branch = open
            .branches
            .iter()
            .find(|branch| branch.is_current)
            .map(|branch| branch.name.clone())
            .or_else(|| open.thread.branch.clone())
            .unwrap_or_else(|| "project folder".to_string());
        // The same icon and words as the permission picker in the composer, so
        // the guardrail reads as one setting; Plan shows only while it is on.
        let mut guardrail = self.runtime_mode.label().to_string();
        if self.interaction_mode == InteractionMode::Plan {
            guardrail.push_str(" \u{b7} Plan");
        }
        let pill = h_flex()
            .gap_1p5()
            .items_center()
            .px_2p5()
            .py_1()
            .rounded(px(999.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(palette.surface)
            .text_xs()
            .text_color(palette.text_secondary)
            .child(Icon::new(permission_icon(self.runtime_mode)).xsmall())
            .child(guardrail);
        let cards = STARTER_PROMPTS
            .iter()
            .enumerate()
            .map(|(ix, (icon, prompt))| {
                let text = *prompt;
                Row::new(
                    h_flex(),
                    SharedString::from(format!("starter-{ix}")),
                    palette.surface,
                    palette.accent_surface,
                )
                .cursor_pointer()
                .gap_2p5()
                .items_center()
                .p_3p5()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(cx.theme().border)
                .hover(|this| this.border_color(palette.accent))
                .child(Icon::new(*icon).small().text_color(palette.accent))
                .child(div().flex_1().min_w_0().text_sm().child(text))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.composer.update(cx, |state, cx| {
                        state.set_value(text, window, cx);
                        state.focus(window, cx);
                    });
                    this.schedule_composer_draft_save(cx);
                }))
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap_4()
            .px_6()
            .py_6()
            .child(img(theme::logo_image()).size(px(40.)).rounded(px(10.)))
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child("What should we forge?"),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_sm()
                    .text_color(muted)
                    .child(open.project.name.clone())
                    .child(Icon::new(IconName::GitBranch).xsmall())
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(branch),
                    ),
            )
            .child(pill)
            .child(
                div()
                    .mt_2()
                    .w_full()
                    .max_w(px(600.))
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    .children(cards),
            )
            .into_any_element()
    }

    fn render_transcript_row(
        &self,
        open: &OpenThread,
        rows: &transcript::Rows,
        ix: usize,
        roomy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use transcript::Row;
        let width = self.chat_max_width();
        let gap = px(theme::layout::TRANSCRIPT_GAP_PX);
        let inset = self.details_inset();
        // The card's room is taken from the empty side first.
        let lane = move |el: gpui_kit::Div| {
            h_flex()
                .items_start()
                .w_full()
                .child(div().flex_1())
                .child(el)
                .child(div().flex_1().min_w(inset))
        };
        let column = |el: AnyElement| v_flex().w_full().max_w(width).px_6().child(el);
        let indented = |el| div().pl(px(18.)).child(el).into_any_element();
        if let Some(&row) = rows.entries.get(ix) {
            let el = match row {
                Row::Item(i) => self.render_item(open, &open.items[i], ix, roomy, window, cx),
                Row::Indented(i) => {
                    indented(self.render_item(open, &open.items[i], ix, roomy, window, cx))
                }
                Row::Header { start, end, folded } => {
                    let steps = &open.items[start..end];
                    v_flex()
                        .gap_0p5()
                        .child(self.render_trace_header(steps, start, folded, cx))
                        .when(!folded, |header| {
                            header.child(indented(
                                self.render_item(open, &steps[0], ix, roomy, window, cx),
                            ))
                        })
                        .into_any_element()
                }
                Row::Fold { start, end, folded } => {
                    self.render_turn_fold(open, start, end, folded, cx)
                }
                Row::Working { .. } => self.render_working(open, window, cx),
            };
            let found = !matches!(row, Row::Fold { .. } | Row::Working { .. })
                && self.is_find_selection(&open.thread.id, &open.items[row.item()].id);
            return div()
                .w_full()
                .when(ix != 0, |el| {
                    el.pt(self.row_gap(open, rows.entries[ix - 1], row))
                })
                .child(lane(
                    column(el).when(found, |el| el.bg(theme::palette(cx).accent_surface)),
                ))
                .into_any_element();
        }

        let preparing = self.preparing_open();
        let row = |el: AnyElement| lane(column(el));
        let mut rows: Vec<AnyElement> = Vec::new();
        if preparing && open.running.is_none() {
            let label = self
                .agents
                .get(self.agent_ix)
                .map(|a| format!("Starting {}…", a.label))
                .unwrap_or_else(|| "Starting agent…".to_owned());
            rows.push(row(transcript_actions::pending_status(label, cx)).into_any_element());
        }
        // While a step or the reply is on its way, that row says it all.
        let quiet = open
            .items
            .last()
            .is_none_or(|item| item.status != ItemStatus::InProgress);
        if open.running.is_some() && open.permission.is_none() && quiet {
            rows.push(row(timeline::thinking(cx)).into_any_element());
        }
        if let Some(permission) = &open.permission {
            rows.push(row(self.render_permission(permission, cx)).into_any_element());
        }
        if !open.changes.is_empty() && open.running.is_none() {
            rows.push(row(self.render_changes_card(open, cx)).into_any_element());
        }

        let has_gap = ix > 0 && !rows.is_empty();
        v_flex()
            .w_full()
            .gap(gap)
            .when(has_gap, |footer| footer.pt(gap))
            .children(rows)
            .into_any_element()
    }

    pub(super) fn render_chat(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let child_threads = self.render_child_threads(open, cx);
        v_flex()
            .id("chat-drop")
            .key_context("TempaChat")
            .size_full()
            .min_h_0()
            .on_drop(cx.listener(|this, paths: &gpui_kit::ExternalPaths, _, cx| {
                let Some(workdir) = this.open.as_ref().map(|open| open.workdir.clone()) else {
                    return;
                };
                for path in paths.paths() {
                    composer_attachments::add_attachment(
                        &mut this.attached_files,
                        &mut this.attachment_origins,
                        path,
                        &workdir,
                        false,
                    );
                }
                cx.notify();
            }))
            .children(child_threads)
            .children(self.render_thread_find(open, cx))
            .child(self.render_conversation(open, cx))
            .into_any_element()
    }

    /// The messages, the composer under them and the details card beside both.
    fn render_conversation(&self, open: &OpenThread, cx: &mut Context<Self>) -> gpui_kit::Div {
        let max_width = self.chat_max_width();
        let inset = self.details_inset();
        if self.card_inset.replace(inset) != inset {
            // Messages wrap at another width; heights kept from before are off.
            self.transcript_scroll.remeasure();
        }
        let empty = open.items.is_empty() && !self.preparing_open();
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .child(if empty {
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_start_screen(open, cx))
                    .child(div().flex_none().w(inset))
                    .into_any_element()
            } else {
                let max_y = f32::from(self.transcript_scroll.max_offset_for_scrollbar().y);
                let scrolled_y =
                    -f32::from(self.transcript_scroll.scroll_px_offset_for_scrollbar().y);
                let show_scroll_bottom = max_y > 40.0 && scrolled_y < max_y - 32.0;
                let scroll_bottom = show_scroll_bottom.then(|| {
                    let palette = theme::palette(cx);
                    h_flex()
                        .absolute()
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(
                            div()
                                .rounded(theme::layout::radius_pill())
                                .bg(palette.surface)
                                .border_1()
                                .border_color(cx.theme().border)
                                .shadow_md()
                                .child(
                                    Button::new("scroll-to-bottom")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ChevronDown)
                                        .accessibility_label("Scroll to bottom")
                                        .tooltip("Scroll to bottom")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.smooth_scroll_to(
                                                scroll::Destination::Tail,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .with_animation(
                            "scroll-bottom-enter",
                            Animation::new(Duration::from_millis(180))
                                .with_easing(|t| 1.0 - (1.0 - t).powi(3)),
                            |el, t| el.bottom(px(6. + 6. * t)).opacity(t),
                        )
                });
                let thread = open.thread.id.clone();
                // Rows can't ask the list for its size while it lays them out.
                let width = self.transcript_scroll.viewport_bounds().size.width;
                let roomy = timeline::is_roomy(width, max_width, inset);
                let scroll = gpui_kit::list(
                    self.transcript_scroll.clone(),
                    cx.processor(move |this, ix, window, cx| {
                        let Some(open) = this.open.as_ref().filter(|open| open.thread.id == thread)
                        else {
                            return div().into_any_element();
                        };
                        this.render_transcript_row(open, &rows, ix, roomy, window, cx)
                    }),
                )
                .size_full()
                .pt(scroll::PAD_TOP)
                .pb(scroll::PAD_BOTTOM);
                div()
                    .id("transcript")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(scroll)
                    .children(self.render_marker_overlay(open, cx))
                    .children(scroll_bottom)
                    .into_any_element()
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .child(div().flex_1())
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(max_width)
                            .px_6()
                            .pb_5()
                            .gap_2p5()
                            .children(self.render_composer_extras(open, cx))
                            .child(self.render_composer(open, cx)),
                    )
                    .child(div().flex_1().min_w(inset)),
            )
            .child(self.measure_chat(cx))
            .children(self.render_details_card(open, cx))
    }

    /// The dismissible banner for `self.notice`, shown over every panel.
    fn render_notice(
        &self,
        notice: SharedString,
        frame: &crate::motion::SurfaceFrame,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        h_flex()
            .relative()
            .opacity(frame.opacity())
            .flex_none()
            .mx_4()
            .mt_2()
            .px_3p5()
            .py_2()
            .gap_2p5()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(palette.inset)
            .text_xs()
            .text_color(palette.text_secondary)
            .child(
                div()
                    .id("notice-brand")
                    .test_support()
                    .flex_none()
                    .child(img(theme::logo_image()).size(px(20.))),
            )
            .child(div().flex_1().min_w_0().child(notice))
            .child(
                Button::new("dismiss-notice")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Dismiss")
                    .on_click(
                        cx.listener(|this, event: &gpui_kit::ClickEvent, window, cx| {
                            this.notice = None;
                            if matches!(event, gpui_kit::ClickEvent::Keyboard(_)) {
                                this.focus_content(window, cx);
                            }
                            cx.notify();
                        }),
                    ),
            )
            .child(frame.capture())
            .into_any_element()
    }

    pub(super) fn render_memory(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let query = self.memory_query.as_str();
        let visible: Vec<&Memory> = self
            .memories
            .iter()
            .filter(|memory| memory_matches(memory, query))
            .collect();
        let muted = cx.theme().muted_foreground;
        let rows = visible.iter().copied().map(|memory| {
            let anchor = memory.anchor.as_ref().map(|anchor| match &anchor.symbol {
                Some(symbol) => format!("{}::{symbol}", anchor.path),
                None => anchor.path.clone(),
            });
            let row = h_flex()
                .items_start()
                .px_4()
                .py_3()
                .gap_3()
                .border_t_1()
                .border_color(cx.theme().border);
            if self.editing_memory.as_ref() == Some(&memory.id) {
                return div()
                    .on_action(cx.listener(
                        |this, _: &gpui_kit::component::input::Escape, _, cx| {
                            this.cancel_memory_edit(cx)
                        },
                    ))
                    .child(
                        row.items_center()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.memory_edit_input)
                                        .px_3()
                                        .h(theme::layout::input_h()),
                                ),
                            )
                            .child(
                                Button::new(SharedString::from(format!("cancel-{}", memory.id)))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Cancel editing")
                                    .tooltip("Cancel")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.cancel_memory_edit(cx)),
                                    ),
                            ),
                    )
                    .into_any_element();
            }
            let stale = memory.freshness == MemoryFreshness::Stale;
            let orphaned = memory.freshness == MemoryFreshness::Orphaned;
            let verify_target = memory.clone();
            let edit_target = memory.clone();
            let forget_id = memory.id.clone();
            row.child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().child(memory.text.clone()))
                    .when(anchor.is_some() || stale || orphaned, |this| {
                        this.child(
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .text_color(muted)
                                .when_some(anchor, |this, anchor| {
                                    this.child(div().font_family(mono.clone()).child(anchor))
                                })
                                .when(stale, |this| this.child(div().child("code changed")))
                                .when(orphaned, |this| {
                                    this.child(div().child("file removed · not shared"))
                                }),
                        )
                    }),
            )
            .when(stale, |this| {
                this.child(
                    Button::new(SharedString::from(format!("verify-{}", memory.id)))
                        .ghost()
                        .xsmall()
                        .icon(IconName::RefreshCw)
                        .accessibility_label("Re-anchor to current code")
                        .tooltip("Re-anchor to current code")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.verify_memory(&verify_target, cx)
                        })),
                )
            })
            .child(
                Button::new(SharedString::from(format!("edit-{}", memory.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Pencil)
                    .accessibility_label("Edit this memory")
                    .tooltip("Edit")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_memory_edit(&edit_target, window, cx)
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("forget-{}", memory.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Trash)
                    .accessibility_label("Forget this memory")
                    .tooltip("Forget")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.forget_memory(&forget_id, cx)),
                    ),
            )
            .into_any_element()
        });

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                theme::layout::panel_header(cx)
                    .child(
                        Button::new("memory-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .accessibility_label("Back to chat")
                            .tooltip("Back to chat")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.panel = Panel::Chat;
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().font_medium().child("Project memory"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "Shared automatically with every agent in this project \
                             — including active chats.",
                            ),
                    ),
            )
            .child(
                div()
                    .id("memory-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(self.chat_max_width())
                            .mx_auto()
                            .px_6()
                            .py_5()
                            .gap_4()
                            .child(
                                h_flex()
                                    .gap_2p5()
                                    .child(
                                        div().flex_1().child(
                                            Input::new(&self.memory_text)
                                                .px_3()
                                                .h(theme::layout::input_h()),
                                        ),
                                    )
                                    .child(
                                        Button::new("memory-add")
                                            .primary()
                                            .small()
                                            .label("Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add_memory(window, cx)
                                            })),
                                    ),
                            )
                            .when(
                                self.memories.len() > 3 || !self.memory_query.is_empty(),
                                |this| {
                                    this.child(
                                        Input::new(&self.memory_filter)
                                            .px_3()
                                            .h(theme::layout::input_h()),
                                    )
                                },
                            )
                            .child(if visible.is_empty() {
                                let (title, hint) = if self.memories.is_empty() {
                                    (
                                        "Nothing remembered yet",
                                        "Add a note above or type /remember in chat. \
                                         Mention a file path to tie it to code.",
                                    )
                                } else {
                                    ("No memory matches", "Try other words or a file path.")
                                };
                                v_flex()
                                    .py_8()
                                    .items_center()
                                    .gap_1()
                                    .child(div().text_sm().child(title))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(hint),
                                    )
                                    .into_any_element()
                            } else {
                                v_flex()
                                    .rounded(cx.theme().radius_lg)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(palette.surface)
                                    .children(rows)
                                    .into_any_element()
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_terminal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.terminal_open {
            return None;
        }
        let cwd = &self.terminal_dir();
        let terminal = self.active_terminal_view()?;
        let tabs = self.terminals.get(cwd)?.len();
        let active = self
            .active_terminal
            .get(cwd)
            .copied()
            .unwrap_or(0)
            .min(tabs - 1);
        let palette = theme::palette(cx);
        let labels: Vec<SharedString> = self
            .terminals
            .get(cwd)?
            .iter()
            .enumerate()
            .map(|(ix, view)| {
                view.read(cx)
                    .label()
                    .unwrap_or_else(|| format!("Shell {}", ix + 1).into())
            })
            .collect();
        Some(
            v_flex()
                .size_full()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(palette.terminal)
                .child(
                    h_flex()
                        .h(theme::layout::terminal_bar_h())
                        .flex_none()
                        .px_3()
                        .gap_1p5()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .children(labels.into_iter().enumerate().map(|(ix, label)| {
                            h_flex()
                                .gap_0p5()
                                .child(
                                    Button::new(SharedString::from(format!("terminal-tab-{ix}")))
                                        .ghost()
                                        .xsmall()
                                        .label(label)
                                        .toggled(ix == active)
                                        .selected(ix == active)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_terminal_tab(ix, window, cx)
                                        })),
                                )
                                .when(ix == active, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "terminal-tab-close-{ix}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::X)
                                        .accessibility_label("Close shell")
                                        .tooltip("Close this shell")
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.close_terminal_tab(ix, window, cx)
                                            }),
                                        ),
                                    )
                                })
                        }))
                        .child(
                            Button::new("terminal-add")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .accessibility_label("New shell")
                                .tooltip("New shell")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_terminal_tab(window, cx)
                                })),
                        )
                        .child(
                            Button::new("terminal-to-chat")
                                .ghost()
                                .xsmall()
                                .icon(IconName::MessageSquare)
                                .label("Send to chat")
                                .tooltip("Put this shell's recent output in the message box")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.terminal_to_chat(window, cx)
                                })),
                        )
                        .child(
                            Button::new("terminal-clear")
                                .ghost()
                                .xsmall()
                                .label("Clear")
                                .tooltip("Clear the screen")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(terminal) = this.active_terminal_view().cloned() {
                                        terminal.update(cx, |terminal, cx| terminal.clear(cx));
                                    }
                                })),
                        )
                        .child(
                            Button::new("terminal-restart")
                                .ghost()
                                .xsmall()
                                .icon(IconName::RefreshCw)
                                .accessibility_label("Restart shell")
                                .tooltip("Restart this shell")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(terminal) = this.active_terminal_view().cloned() {
                                        terminal
                                            .update(cx, |terminal, cx| terminal.restart_shell(cx));
                                    }
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .pl_2()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(short_path(cwd)),
                        )
                        .child(
                            Button::new("terminal-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label("Hide terminal")
                                .tooltip("Hide terminal")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_terminal(window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px_4()
                        .py_2()
                        .child(terminal.clone()),
                )
                .into_any_element(),
        )
    }

    /// Unified single-slot right inspector dock (`Files`, `SideChat`, `Browser`).
    fn render_right_dock(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active = self
            .right_dock
            .filter(|_| self.panel != Panel::Onboarding)?;
        let content: AnyElement = match active {
            RightDockTab::Files => self
                .file_explorer
                .as_ref()
                .map(|(view, _)| view.clone().into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
            RightDockTab::SideChat => self
                .render_side_chat(cx)
                .unwrap_or_else(|| div().into_any_element()),
            RightDockTab::Browser => self
                .browser
                .as_ref()
                .map(|(view, _)| view.clone().into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
        };

        let dock_tab = |id: &'static str,
                        icon: IconName,
                        label: &'static str,
                        tab: RightDockTab,
                        disabled: bool| {
            let selected = active == tab;
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .label(label)
                .toggled(selected)
                .selected(selected)
                .disabled(disabled)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.open_dock_tab(tab, window, cx)),
                )
        };

        Some(
            v_flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(header::column_header(
                    "dock-header",
                    false,
                    true,
                    h_flex()
                        .child(dock_tab(
                            "dock-tab-files",
                            IconName::Folder,
                            "Files",
                            RightDockTab::Files,
                            self.open.is_none(),
                        ))
                        .child(dock_tab(
                            "dock-tab-side-chat",
                            IconName::MessageSquareText,
                            "Side",
                            RightDockTab::SideChat,
                            self.open.is_none(),
                        ))
                        .child(dock_tab(
                            "dock-tab-browser",
                            IconName::Globe,
                            "Web",
                            RightDockTab::Browser,
                            false,
                        ))
                        .child(div().flex_1().min_w_0())
                        .child(
                            Button::new("dock-close")
                                .ghost()
                                .xsmall()
                                .flex_none()
                                .icon(IconName::X)
                                .accessibility_label("Close inspector")
                                .tooltip("Close inspector")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_right_dock(window, cx)
                                })),
                        ),
                    window,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(content),
                )
                .into_any_element(),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::motion::Edge;
        self.sync_browser_visibility(cx);
        self.sync_attachment_previews(window, cx);
        self.note_closed_panels();
        self.areas.note_focused_row(window, cx);
        let browser = self.right_dock == Some(RightDockTab::Browser);
        let split_frame = self.motion.split.frame(
            (self.panel == Panel::Chat && self.open.is_some() && self.split.is_some())
                .then_some(()),
            window,
            cx,
        );
        // Chat-to-chat navigation changes the destination too. Streaming edits
        // and selection changes behind other panels must not replay the fade.
        let chat_id = if self.panel == Panel::Chat {
            self.open.as_ref().map(|open| open.thread.id.clone())
        } else {
            None
        };
        let page_frame = self
            .motion
            .page
            .frame(Some((self.panel, chat_id)), window, cx);
        let model_frame = self.motion.model_picker.frame_if(
            (self.model_menu_open && self.panel == Panel::Chat && self.open.is_some())
                .then_some(()),
            !browser,
            window,
            cx,
        );
        let main = match (&self.open, self.panel) {
            (_, Panel::Settings) => match &self.settings_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Onboarding) => match &self.onboarding {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Prs) => match &self.pr_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Devices) => match &self.device_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Preview) => match &self.preview_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => self.render_welcome(cx),
            },
            (_, Panel::Board) => self.render_board(cx),
            (None, _) => self.render_welcome(cx),
            (Some(_), Panel::Memory) => self.render_memory(cx),
            (Some(open), Panel::Review) => match &self.review {
                Some((review, _)) => review.clone().into_any_element(),
                None => self.render_chat(open, cx),
            },
            (Some(open), Panel::Chat) => match self.render_split(cx) {
                Some(split) => h_resizable("chat-split")
                    .child(
                        resizable_panel()
                            .size_range(px(320.)..px(8000.))
                            .child(self.render_chat(open, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(280.)..px(8000.))
                            .child(split_frame.present(split)),
                    )
                    .into_any_element(),
                None => self.render_chat(open, cx),
            },
        };
        let terminal = self.render_terminal(cx);
        let right_dock = self.render_right_dock(window, cx);
        // A panel that starts hidden comes back at its smallest size, so these
        // two join the layout only when they first open.
        let dock_mounted = right_dock.is_some() || self.columns.read(cx).sizes().len() > 2;
        let terminal_mounted = terminal.is_some() || self.rows.read(cx).sizes().len() > 1;
        let sidebar_w = match self.columns.read(cx).sizes().first() {
            _ if !self.sidebar_open => px(0.),
            Some(width) => *width,
            None => theme::layout::sidebar_w(),
        };
        let dock_max_w = (window.viewport_size().width - sidebar_w - CHAT_MIN_W)
            .max(theme::layout::right_dock_min_w());
        let main_header = self.render_main_header(right_dock.is_none(), window, cx);
        let sidebar = v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(self.render_sidebar_header(window, cx))
            .child(div().flex_1().min_h_0().child(self.render_sidebar(cx)))
            .into_any_element();
        let sidebar_frame = self
            .motion
            .sidebar
            .frame(self.sidebar_open.then_some(()), window, cx);
        let terminal_frame =
            self.motion
                .terminal
                .frame(terminal.is_some().then_some(()), window, cx);
        let dock = self.right_dock.filter(|_| right_dock.is_some());
        // The macOS webview is composited outside GPUI. Don't layer a GPUI
        // dock transition or palette exit underneath an already visible page.
        let dock_frame = self
            .motion
            .dock
            .frame_if(dock.filter(|_| !browser), !browser, window, cx);
        let palette_frame = self.motion.palette.frame_if(
            self.palette.is_some().then_some(()),
            !browser || self.palette.is_some(),
            window,
            cx,
        );
        let notice_frame = self.motion.notice.frame(self.notice.clone(), window, cx);
        // Track permission by request, outside the virtual list. Scrolling a
        // request back into view or receiving stream deltas cannot replay it.
        let permission = self.open.as_ref().and_then(|open| {
            open.permission
                .as_ref()
                .map(|request| (open.thread.id.clone(), request.request_id.clone()))
        });
        self.motion
            .permission
            .frame_if(permission, self.panel == Panel::Chat, window, cx);
        let accent = cx.theme().primary;
        v_flex()
            .id("tempa")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(
                cx.listener(|this, _: &ToggleTerminal, window, cx| {
                    this.toggle_terminal(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &NextTerminal, window, cx| {
                this.cycle_terminal_tab(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousTerminal, window, cx| {
                this.cycle_terminal_tab(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewChat, window, cx| this.new_chat(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleAppearance, window, cx| {
                this.toggle_appearance(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleFileExplorer, window, cx| {
                this.toggle_file_explorer(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleBrowser, window, cx| this.toggle_browser(window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenRootThreadFind, window, cx| {
                if this.idle_focus(window) && this.panel == Panel::Chat && this.palette.is_none() {
                    this.open_thread_find(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenThreadFind, window, cx| {
                this.open_thread_find(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.open_command_palette(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(cx.listener(|this, _: &QuitApp, _, cx| this.quit_pressed(cx)))
            .on_action(cx.listener(|_, _: &MinimizeWindow, window, _| window.minimize_window()))
            .on_action(cx.listener(|_, _: &ZoomWindow, window, _| window.zoom_window()))
            .on_action(cx.listener(|_, _: &CloseWindow, window, _| window.remove_window()))
            .on_action(
                cx.listener(|this, _: &FocusNextArea, window, cx| {
                    this.cycle_area(true, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FocusPreviousArea, window, cx| {
                this.cycle_area(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleSideChat, window, cx| {
                    this.toggle_side_chat(window, cx)
                }),
            )
            .map(|root| self.on_shortcuts(root, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        h_resizable("tempa-layout")
                            .with_state(&self.columns)
                            .child(
                                resizable_panel()
                                    .visible(self.sidebar_open)
                                    .size(theme::layout::sidebar_w())
                                    .fixed()
                                    .size_range(
                                        theme::layout::sidebar_min_w()
                                            ..theme::layout::sidebar_max_w(),
                                    )
                                    .child(sidebar_frame.present(sidebar)),
                            )
                            .child(
                                resizable_panel().size_range(CHAT_MIN_W..px(8000.)).child(
                                    v_flex()
                                        .size_full()
                                        .min_w_0()
                                        .min_h_0()
                                        .overflow_hidden()
                                        .child(main_header)
                                        .when_some(self.notice.clone(), |this, notice| {
                                            this.child(self.render_notice(
                                                notice,
                                                &notice_frame,
                                                cx,
                                            ))
                                        })
                                        .child(
                                            div().flex_1().min_h_0().child(
                                                v_resizable("tempa-terminal-split")
                                                    .with_state(&self.rows)
                                                    .child(
                                                        resizable_panel()
                                                            .size_range(px(160.)..px(8000.))
                                                            .child(
                                                                div()
                                                                    .size_full()
                                                                    .track_focus(
                                                                        &self.areas.conversation,
                                                                    )
                                                                    .child(
                                                                        page_frame.present(main),
                                                                    ),
                                                            ),
                                                    )
                                                    .when(terminal_mounted, |rows| {
                                                        rows.child(
                                                            resizable_panel()
                                                                .visible(terminal.is_some())
                                                                .size(px(280.))
                                                                .size_range(px(140.)..px(560.))
                                                                .children(terminal.map(|body| {
                                                                    div()
                                                                        .size_full()
                                                                        .track_focus(
                                                                            &self.areas.terminal,
                                                                        )
                                                                        .child(
                                                                            terminal_frame
                                                                                .present(body),
                                                                        )
                                                                })),
                                                        )
                                                    }),
                                            ),
                                        ),
                                ),
                            )
                            .when(dock_mounted, |columns| {
                                columns.child(
                                    resizable_panel()
                                        .visible(right_dock.is_some())
                                        .size(theme::layout::right_dock_w().min(dock_max_w))
                                        .fixed()
                                        .size_range(theme::layout::right_dock_min_w()..dock_max_w)
                                        .children(right_dock.map(|body| {
                                            let area =
                                                div().size_full().track_focus(&self.areas.dock);
                                            if browser {
                                                area.child(body)
                                            } else {
                                                area.child(dock_frame.present(body))
                                            }
                                        })),
                                )
                            }),
                    )
                    .children(sidebar_frame.seam(Edge::Right, accent))
                    .children(terminal_frame.seam(Edge::Top, accent))
                    .children(dock_frame.seam(Edge::Left, accent))
                    .children(split_frame.seam(Edge::Left, accent))
                    .children(notice_frame.seam(Edge::Top, accent))
                    .children(model_frame.seam(Edge::Bottom, accent))
                    .children(self.render_undo(cx))
                    .children(self.render_palette_overlay(palette_frame, cx)),
            )
    }
}

/// The icon beside the permission picker: the looser the mode, the more open the shield.
pub(super) fn permission_icon(mode: RuntimeMode) -> IconName {
    match mode {
        RuntimeMode::ApprovalRequired => IconName::ShieldCheck,
        RuntimeMode::AutoAcceptEdits => IconName::ShieldHalf,
        RuntimeMode::Auto => IconName::Shield,
        RuntimeMode::FullAccess => IconName::ShieldOff,
    }
}

#[cfg(test)]
mod motion_tests {
    use super::*;
    use gpui_kit::{
        TestAppContext, base::Root, component::WindowExt as _, size, test::TestWindowExt as _,
    };

    #[gpui_kit::test]
    fn empty_composer_opens_providers_without_rebinding_history(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Disconnected", Isolation::ProjectRoot)
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |view, cx| {
                // A deterministic empty chooser, independent of installed CLIs.
                view.composer_scopes.clear();
                view.blocked_named_scope = Some("codex@test-profile".into());
                cx.notify();
            });
            window.render_frame(app);
            assert!(window.try_find("agent-picker").is_none());
            window.click("connect-provider", app);
            window.render_frame(app);
            assert!(owner.read(app).panel == Panel::Settings);
            assert!(window.try_find("guided-add-account").is_some());
            assert_eq!(
                owner.read(app).blocked_named_scope.as_deref(),
                Some("codex@test-profile")
            );
            assert_eq!(owner.read(app).open.as_ref().unwrap().thread.id, thread.id);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn workspace_dismissal_does_not_leave_an_interceptor(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let threads = ["Motion fixture", "Motion split fixture"].map(|name| {
            engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
        });
        // Keep the test independent of any agents installed on the runner.
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut ws = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            ws = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let ws = ws.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.click("toggle-explorer", app);
            assert!(window.try_find("dock-close").is_some());
            window.click("dock-close", app);
            assert!(
                window.try_find("dock-close").is_none(),
                "the exit must not keep controls live"
            );
            // The fake clock doesn't move here: these clicks are mid-transition.
            window.click("toggle-sidebar", app);
            assert!(!ws.read(app).sidebar_open);
            window.click("toggle-sidebar", app);
            assert!(ws.read(app).sidebar_open);

            ws.update(app, |view, cx| {
                let current = &view.open.as_ref().unwrap().thread.id;
                let other = threads.iter().find(|thread| thread.id != *current).unwrap();
                view.open_split(&other.id, cx);
            });
            window.click("split-close", app);
            assert!(window.try_find("split-close").is_none());

            let previous = ws.read(app).focus_handle.clone();
            previous.focus(window, app);
            let open_palette = if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            };
            window.press(open_palette, app);
            assert!(window.try_find("palette-overlay").is_some());
            assert!(
                !previous.is_focused(window),
                "palette focuses its search field"
            );
            window.press("escape", app);
        })
        .unwrap();
        // Palette and Settings emit entity events. Let subscriptions run
        // without advancing the clock, so the exit still has visible alpha.
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("palette-overlay").is_none());
            assert!(
                ws.read(app).focus_handle.is_focused(window),
                "Escape restores the focus before opening"
            );
            window.click("open-settings", app);
            assert!(
                ws.read(app).panel == Panel::Settings,
                "the exit scrim must not eat this click"
            );

            app.set_reduce_motion(true);
            window.click("settings-back", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            assert!(ws.read(app).panel == Panel::Chat);
            app.set_reduce_motion(false);
            window.click("model-picker-button", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("model-picker-surface").is_some());
            window.input("motion fixture", app);
            assert!(
                ws.read(app)
                    .model_search
                    .read(app)
                    .value()
                    .contains("motion fixture")
            );
            window.press("escape", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("model-picker-surface").is_none());

            ws.update(app, |this, cx| {
                this.notice = Some("Motion notice fixture".into());
                cx.notify();
            });
            window.render_frame(app);
            let brand = window.find("notice-brand");
            assert!(brand.visible());
            assert_eq!(brand.bounds().size, size(px(20.), px(20.)));
            window.click("dismiss-notice", app);
            assert!(window.try_find("notice-brand").is_none());
            assert!(window.try_find("dismiss-notice").is_none());
            assert!(ws.read(app).notice.is_none());

            crate::motion::alert(window, app, |alert, _, _| {
                alert.title("Motion confirmation fixture").confirm()
            });
            window.render_frame(app);
            assert!(window.has_active_dialog(app));
            window.press("escape", app);
            assert!(
                !window.has_active_dialog(app),
                "exit must not keep a dialog active"
            );
        })
        .unwrap();
    }
}
