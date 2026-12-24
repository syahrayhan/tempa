//! Rendering of the workspace and its parts.

mod child_threads;
mod composer_controls;
#[cfg(test)]
mod compound_rows_test;
pub(super) mod context_menu;
mod transcript_actions;

use super::*;
use crate::motion::{FadeIn as _, Row};
use composer_controls::{Controls, Primary};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ThemeStyled as _, text::TextViewState};
use gpui_kit::{Animation, AnimationExt as _, relative};

/// The widest a user's message bubble grows, as a share of the chat column.
const USER_BUBBLE_MAX_WIDTH: f32 = 0.85;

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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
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
        let element_id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));

        match item.kind {
            ItemKind::UserMessage => {
                // User turns sit on the right with an accent-tinted bubble; assistant
                // replies sit on the left on a neutral surface so the two read apart
                // immediately.
                let bubble = div()
                    .max_w(relative(USER_BUBBLE_MAX_WIDTH))
                    .min_w_0()
                    .px_4()
                    .py_2p5()
                    .rounded(px(14.))
                    .border_1()
                    .border_color(palette.accent.opacity(0.35))
                    .bg(palette.accent_surface)
                    .shadow_xs()
                    .text_sm()
                    .children(self.render_sent_reply(item, open, cx))
                    .child(item.text.clone())
                    .children(self.render_sent_attachments(item, open, cx));
                // Rewind and edit sit under the bubble while it is hovered.
                let hover_key = SharedString::from(format!("user-{}", item.id));
                let on_hover = cx.listener({
                    let key = hover_key.clone();
                    move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_row = Some(key.clone());
                        } else if this.hovered_row.as_ref() == Some(&key) {
                            this.hovered_row = None;
                        } else {
                            return;
                        }
                        cx.notify();
                    }
                });
                let rewindable = item.run_id.is_some()
                    && open.running.is_none()
                    && !self.preparing.contains(&open.thread.id);
                let actions =
                    (rewindable && self.hovered_row.as_ref() == Some(&hover_key)).then(|| {
                        let owner = cx.entity().downgrade();
                        let drops_later = Self::rewind_drops_later_turns(open, &item.id);
                        let edit_id = item.id.clone();
                        let edit_owner = owner.clone();
                        let files_id = item.id.clone();
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(element_id("edit-from-here"))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Pencil)
                                    .accessibility_label("Edit from here")
                                    .tooltip(
                                        "Take this message and everything after it out of the \
                                         thread and edit it. Files stay as they are.",
                                    )
                                    .on_click(move |_, window, cx| {
                                        Self::ask_rewind(
                                            &edit_owner,
                                            edit_id.clone(),
                                            false,
                                            drops_later,
                                            window,
                                            cx,
                                        )
                                    }),
                            )
                            .child(
                                Button::new(element_id("rewind-files"))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Undo2)
                                    .accessibility_label("Rewind chat and files")
                                    .tooltip(
                                        "Rewind the thread and put the files back to before \
                                         this message",
                                    )
                                    .on_click(move |_, window, cx| {
                                        Self::ask_rewind(
                                            &owner,
                                            files_id.clone(),
                                            true,
                                            drops_later,
                                            window,
                                            cx,
                                        )
                                    }),
                            )
                            .into_any_element()
                    });
                let retry = self.retry_prompt_button(item, cx);
                let reply = self.reply_action(item, cx);
                let used = memories_used(item);
                if used.is_empty() {
                    return v_flex()
                        .id(element_id("user-turn"))
                        .w_full()
                        .items_end()
                        .gap_1()
                        .on_hover(on_hover)
                        .child(bubble)
                        // Fixed-height action slot prevents layout shift on hover.
                        .child(
                            h_flex()
                                .h(px(24.))
                                .items_center()
                                .justify_end()
                                .children(reply)
                                .children(retry)
                                .children(actions),
                        )
                        .into_any_element();
                }
                let muted = cx.theme().muted_foreground;
                let label = match used.len() {
                    1 => "Used 1 project memory".to_string(),
                    n => format!("Used {n} project memories"),
                };
                let pill = transcript_actions::disclosure(
                    element_id("memories-used"),
                    label.clone(),
                    expanded,
                )
                .label(label)
                .text_color(muted)
                .on_click(toggle);
                let card = expanded.then(|| {
                    let rows = used.iter().map(|mem| {
                        let forgettable = self.memories.iter().any(|m| m.id == mem.id);
                        let forget_id = mem.id.clone();
                        h_flex()
                            .items_start()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(div().text_xs().child(mem.text.clone()))
                                    .when(mem.anchor_path.is_some() || mem.stale, |this| {
                                        this.child(
                                            h_flex()
                                                .gap_2()
                                                .text_xs()
                                                .text_color(muted)
                                                .when_some(mem.anchor_path.clone(), |this, path| {
                                                    this.child(
                                                        div().font_family(mono.clone()).child(path),
                                                    )
                                                })
                                                .when(mem.stale, |this| {
                                                    this.child(div().child("code changed"))
                                                }),
                                        )
                                    }),
                            )
                            .when(forgettable, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "used-forget-{}-{}",
                                        item.id, mem.id
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Forget memory")
                                    .tooltip("Forget memory")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.forget_memory(&forget_id, cx)
                                    })),
                                )
                            })
                    });
                    v_flex()
                        .w(relative(USER_BUBBLE_MAX_WIDTH))
                        .px_3()
                        .py_2()
                        .gap_2()
                        .rounded(cx.theme().radius)
                        .bg(palette.surface)
                        .border_1()
                        .border_color(cx.theme().border)
                        .children(rows)
                });
                // The memory label and its card belong to the user's turn, so they
                // follow the bubble to the right edge.
                v_flex()
                    .id(element_id("user-turn"))
                    .w_full()
                    .items_end()
                    .gap_1()
                    .on_hover(on_hover)
                    .child(bubble)
                    .child(
                        h_flex()
                            .h(px(24.))
                            .items_center()
                            .px_1()
                            .gap_2()
                            .child(pill)
                            .children(reply)
                            .children(retry)
                            .children(actions),
                    )
                    .children(card)
                    .into_any_element()
            }
            ItemKind::AssistantMessage => {
                let streaming = open.running.is_some() && item.status == ItemStatus::InProgress;
                let text = if streaming {
                    streamed_text(self.settings.streaming_mode, &item.text)
                } else {
                    &item.text
                };
                let text = SharedString::from(text.to_owned());
                v_flex()
                    .gap_1()
                    .w_full()
                    .px_4()
                    .py_3()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette.surface)
                    .text_sm()
                    .children(self.render_assistant_image(item, open, window, cx))
                    .when(!text.is_empty(), |this| {
                        // Large replacements parse after the first layout. Keep
                        // their placeholder height provisional so a cold message
                        // can't make the outer list move the reading anchor.
                        let state = open.transcript.wheel_markdown(&item.id).unwrap_or_else(|| {
                            window.use_keyed_state(
                                element_id("transcript-markdown"),
                                cx,
                                |_, cx| TextViewState::markdown(&text, cx),
                            )
                        });
                        state.update(cx, |state, cx| state.set_text(&text, cx));
                        open.transcript.note_markdown(row, &state, cx);
                        this.child(inline_media::assistant_markdown(&state))
                    })
                    .when(!streaming && !text.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .justify_end()
                                .gap_1()
                                .children(self.reply_action(item, cx))
                                .child(
                                    gpui_kit::component::clipboard::Clipboard::new(element_id(
                                        "copy-reply",
                                    ))
                                    .label("Copy")
                                    .accessibility_label("Copy reply")
                                    .tooltip("Copy the original reply as Markdown")
                                    .value(text),
                                ),
                        )
                    })
                    .into_any_element()
            }
            ItemKind::Reasoning => transcript_actions::TraceLine {
                verb: "Thought",
                subject: None,
                failed: false,
            }
            .disclosure(
                element_id("thought"),
                expanded.then(|| item.text.clone().into()),
                toggle,
                cx,
            ),
            ItemKind::CommandExecution => {
                let title = item.text.lines().next().unwrap_or_default();
                // Agents title these "Run `cmd`"; the row's verb already says that.
                let command = title
                    .strip_prefix("Run ")
                    .unwrap_or(title)
                    .trim_matches('`');
                let output = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("output"))
                    .and_then(|output| output.as_str())
                    .map(str::to_owned);
                let label = if item.status == ItemStatus::InProgress {
                    "Running"
                } else {
                    "Ran"
                };
                transcript_actions::TraceLine {
                    verb: label,
                    subject: Some(command.to_owned().into()),
                    failed: item.status == ItemStatus::Failed,
                }
                .disclosure(
                    element_id("command"),
                    expanded.then(|| {
                        output
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "No output".into())
                            .into()
                    }),
                    toggle,
                    cx,
                )
            }
            ItemKind::ToolCall => transcript_actions::TraceLine {
                verb: "Used",
                subject: Some(
                    item.text
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                        .into(),
                ),
                failed: item.status == ItemStatus::Failed,
            }
            .caption(cx),
            ItemKind::FileChange => {
                let path = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("path"))
                    .and_then(|path| path.as_str())
                    .unwrap_or(&item.text)
                    .to_string();
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(palette.text_secondary)
                    .child(
                        Icon::new(IconName::FileText)
                            .small()
                            .text_color(palette.file),
                    )
                    .child(match item.status {
                        ItemStatus::Completed => "Edited",
                        ItemStatus::Failed => "Didn't edit",
                        _ => "Editing",
                    })
                    .child(div().font_family(mono).text_xs().child(path))
                    .into_any_element()
            }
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

    /// The summary row of a folded run of trace steps; a click opens or folds it.
    fn render_trace_header(
        &self,
        steps: &[Item],
        folded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let first = steps[0].id.clone();
        let failures = trace_failures(steps);
        let summary = trace_summary(steps);
        let caption = h_flex()
            .min_w_0()
            .gap_1()
            .text_color(palette.text_secondary)
            .child(div().min_w_0().truncate().child(summary.clone()))
            .when(failures > 0, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_color(palette.removed)
                        .child(format!("· {failures} failed")),
                )
            });
        transcript_actions::activity_disclosure(
            SharedString::from(format!("trace-run-{first}")),
            if failures == 0 {
                summary
            } else {
                format!("{summary} · {failures} failed")
            },
            !folded,
            caption,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(open) = &mut this.open {
                if let Some(i) = open.items.iter().position(|item| item.id == first) {
                    open.transcript.changed(i);
                }
                if !open.expanded_runs.remove(&first) {
                    open.expanded_runs.insert(first.clone());
                }
                cx.notify();
            }
        }))
        .into_any_element()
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

    pub(super) fn render_changes_card(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let count = open.changes.len();
        let (total_add, total_del) = open.changes.iter().fold((0u64, 0u64), |(a, d), c| {
            (a + u64::from(c.additions), d + u64::from(c.deletions))
        });
        let shown = 6;
        let expanded = open.changes_expanded;
        v_flex()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(palette.surface)
            .shadow_xs()
            .child(
                h_flex()
                    .h(px(34.))
                    .pl_3()
                    .pr_1p5()
                    .gap_2()
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child(
                        Icon::new(IconName::FileText)
                            .xsmall()
                            .text_color(palette.file),
                    )
                    .child(div().flex_1().child(format!(
                        "{count} {} changed",
                        if count == 1 { "file" } else { "files" }
                    )))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1p5()
                            .font_family(mono.clone())
                            .when(total_add > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(palette.added)
                                        .child(format!("+{total_add}")),
                                )
                            })
                            .when(total_del > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(palette.removed)
                                        .child(format!("\u{2212}{total_del}")),
                                )
                            }),
                    )
                    .child(
                        Button::new("toggle-changes-card")
                            .ghost()
                            .xsmall()
                            .label(if expanded { "Hide" } else { "Show" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(open) = &mut this.open {
                                    open.changes_expanded = !open.changes_expanded;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("review-changes")
                            .ghost()
                            .xsmall()
                            .label("Review")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_review(window, cx)),
                            ),
                    ),
            )
            .when(expanded, |card| {
                card.children(open.changes.iter().take(shown).map(|change| {
                    h_flex()
                        .h(px(30.))
                        .px_3()
                        .gap_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Icon::new(IconName::FileText)
                                .xsmall()
                                .text_color(palette.file),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(mono.clone())
                                .child(change.path.clone()),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_2()
                                .text_xs()
                                .font_family(mono.clone())
                                .when(change.additions > 0, |this| {
                                    this.child(
                                        div()
                                            .text_color(palette.added)
                                            .child(format!("+{}", change.additions)),
                                    )
                                })
                                .when(change.deletions > 0, |this| {
                                    this.child(
                                        div()
                                            .text_color(palette.removed)
                                            .child(format!("\u{2212}{}", change.deletions)),
                                    )
                                }),
                        )
                }))
                .when(count > shown, |this| {
                    this.child(
                        div()
                            .h(px(28.))
                            .px_3()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("and {} more", count - shown)),
                    )
                })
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
    pub(super) fn selector(
        id: impl Into<SharedString>,
        face: PickerFace,
        choices: Vec<MenuChoice>,
        disabled: bool,
        cx: &mut Context<Self>,
        on_select: impl Fn(&mut Self, String, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let on_select = Rc::new(on_select);
        let mut button = Button::new(id.into())
            .ghost()
            .small()
            .label(face.label)
            .dropdown_caret(true)
            .disabled(disabled)
            .tooltip(face.tooltip);
        if let Some(icon) = face.icon {
            button = button.icon(icon);
        }
        button
            .dropdown_menu(move |mut menu, _, _| {
                for choice in &choices {
                    let owner = owner.clone();
                    let on_select = on_select.clone();
                    let value = choice.value.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.label.clone())
                            .checked(choice.checked)
                            .disabled(choice.disabled)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    owner.update(cx, |this, cx| on_select(this, value.clone(), cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// The model picker: a menu with a search box, since some agents (OpenCode)
    /// offer dozens of models.
    fn model_picker(
        &self,
        label: String,
        choices: Vec<MenuChoice>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = cx.theme().accent;
        let muted = cx.theme().muted_foreground;
        let rows: Vec<AnyElement> = choices
            .into_iter()
            .filter(|choice| {
                choice.value == TOGGLE_FAVORITE
                    || matches_search(&self.model_query, &[&choice.label, &choice.value])
            })
            .map(|choice| {
                let value = choice.value.clone();
                let row_id = if value == TOGGLE_FAVORITE {
                    SharedString::from("model-toggle-favorite")
                } else {
                    SharedString::from(format!("model-choice-{value}"))
                };
                Row::new(h_flex(), row_id, accent.opacity(0.), accent)
                    .disabled(choice.disabled)
                    .w_full()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .when(choice.disabled, |row| row.opacity(0.5))
                    .when(!choice.disabled, |row| {
                        row.cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.model_menu_open = false;
                                this.model_search
                                    .update(cx, |state, cx| state.set_value("", window, cx));
                                if value == TOGGLE_FAVORITE {
                                    this.toggle_favorite_model(cx);
                                } else {
                                    this.select_model(value.clone(), cx);
                                    this.remember_pick();
                                }
                            }))
                    })
                    .child(div().w_4().flex_none().when(choice.checked, |cell| {
                        cell.child(Icon::new(IconName::Check).xsmall())
                    }))
                    .child(div().min_w_0().truncate().child(choice.label))
                    .into_any_element()
            })
            .collect();
        // Only the pin row left: nothing matched the search.
        let empty = rows.len() <= 1 && !self.model_query.is_empty();
        let label = if label.is_empty() {
            "Model".into()
        } else {
            label
        };
        let frame = self.motion.model_picker.current_frame();
        Popover::new("model-picker")
            // Grows upward from the button, so filtering never moves it.
            .anchor(gpui_kit::Anchor::BottomLeft)
            .open(self.model_menu_open && !disabled)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.model_menu_open = *open;
                cx.notify();
            }))
            .track_focus(&self.model_search.focus_handle(cx))
            .trigger(
                Button::new("model-picker-button")
                    .ghost()
                    .small()
                    .accessibility_label(format!("Choose model: {label}"))
                    .label(label)
                    .dropdown_caret(true)
                    .disabled(disabled)
                    .tooltip("Choose a model for this chat"),
            )
            .appearance(false)
            .child(
                v_flex()
                    .id("model-picker-surface")
                    .test_support()
                    .relative()
                    .opacity(frame.opacity())
                    .popover_style(cx)
                    .p_2()
                    .gap_2()
                    .w(px(340.))
                    .child(Input::new(&self.model_search).cleanable(true).px_3())
                    .child(
                        v_flex()
                            .id("model-choices")
                            .mt_1()
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .children(rows)
                            .when(empty, |list| {
                                list.child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .text_sm()
                                        .text_color(muted)
                                        .child("No models match"),
                                )
                            }),
                    )
                    .child(frame.capture()),
            )
            .into_any_element()
    }

    /// The branch indicator: a menu of branches and push when the thread has git.
    pub(super) fn render_branch(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let location = match &open.thread.branch {
            Some(branch) => branch.clone(),
            None => "project folder".to_string(),
        };
        if open.branches.is_empty() {
            return h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(IconName::GitBranch).xsmall())
                .child(div().min_w_0().truncate().font_family(mono).child(location))
                .into_any_element();
        }
        let branches: Vec<(String, SharedString, bool)> = open
            .branches
            .iter()
            .map(|branch| {
                let mut label = branch.name.clone();
                if branch.ahead > 0 {
                    label.push_str(&format!("  \u{2191}{}", branch.ahead));
                }
                if branch.behind > 0 {
                    label.push_str(&format!("  \u{2193}{}", branch.behind));
                }
                (branch.name.clone(), label.into(), branch.is_current)
            })
            .collect();
        let running = open.running.is_some() || self.preparing_open();
        let owner = cx.entity().downgrade();
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                Button::new("branch-picker")
                    .ghost()
                    .xsmall()
                    .icon(IconName::GitBranch)
                    .label(location)
                    .dropdown_caret(true)
                    .disabled(running)
                    .tooltip("Switch branch or push")
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu.max_h(px(320.)).scrollable(true);
                        for (name, label, current) in &branches {
                            let owner = owner.clone();
                            let name = name.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label.clone())
                                    .checked(*current)
                                    .disabled(*current)
                                    .on_click(move |_, _, cx| {
                                        let _ = owner
                                            .update(cx, |this, cx| this.checkout(name.clone(), cx));
                                    }),
                            );
                        }
                        let (new_owner, fetch_owner, push_owner, pr_owner) =
                            (owner.clone(), owner.clone(), owner.clone(), owner.clone());
                        menu.separator()
                            .item(PopupMenuItem::new("New branch…").on_click(
                                move |_, window, cx| {
                                    let _ = new_owner
                                        .update(cx, |this, cx| this.toggle_branch_bar(window, cx));
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Fetch origin").on_click(move |_, _, cx| {
                                    let _ =
                                        fetch_owner.update(cx, |this, cx| this.fetch_origin(cx));
                                }),
                            )
                            .item(PopupMenuItem::new("Push branch").on_click(move |_, _, cx| {
                                let _ = push_owner.update(cx, |this, cx| this.push_branch(cx));
                            }))
                            .item(PopupMenuItem::new("Create PR").on_click(move |_, _, cx| {
                                let _ = pr_owner.update(cx, |this, cx| this.create_pr(cx));
                            }))
                    }),
            )
            .when_some(open.current_pr.clone(), |this, pr| {
                this.child(
                    Button::new("current-pr")
                        .ghost()
                        .xsmall()
                        .label(pr_badge(pr.number, &open.pr_checks))
                        .tooltip(pr.title.clone())
                        .on_click(move |_, _, cx| cx.open_url(&pr.url)),
                )
            })
            .when_some(merged::merged_archive_button(open, cx), |this, button| {
                this.child(button)
            })
            .when_some(spotlight::spotlight_buttons(open, cx), |this, buttons| {
                this.child(buttons)
            })
            .into_any_element()
    }

    pub(super) fn render_composer(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let controls = Controls::new(
            self.preparing_open(),
            open.running.is_some(),
            self.settings.queue_follow_ups,
            self.composer.read(cx).text().chars(),
        );
        let busy = controls.primary != Primary::Send;
        let account_missing = self.blocked_named_scope.is_some();
        let choice = (!account_missing)
            .then(|| self.agents.get(self.agent_ix))
            .flatten();
        let agent_choices: Vec<MenuChoice> = self
            .agents
            .iter()
            .enumerate()
            .filter_map(|(ix, agent)| {
                let scope = agent.provider_scope();
                if !self.composer_scopes.contains(&scope) {
                    return None;
                }
                Some(MenuChoice {
                    value: scope,
                    label: agent.label.clone().into(),
                    checked: !account_missing && ix == self.agent_ix,
                    disabled: false,
                })
            })
            .collect();
        let usage = choice.and_then(|choice| {
            open.sessions
                .iter()
                .find(|session| {
                    session.provider == choice.provider
                        && session.account_id.as_deref() == choice.account_id()
                        && session.model == choice.model
                })
                .and_then(|session| Some((session.used_tokens?, session.context_window?)))
        });

        let active_model = self.active_model().unwrap_or_default();
        let provider = choice
            .map(|choice| choice.provider.clone())
            .unwrap_or_default();
        let models = arrange_models(
            self.model_choices(),
            &self.settings.favorite_models,
            &provider,
        );
        let model_label = models
            .iter()
            .find(|(id, _, _)| *id == active_model)
            .map(|(_, label, _)| label.clone())
            .unwrap_or_else(|| model_label(&active_model));
        let active_is_favorite = self
            .settings
            .favorite_models
            .contains(&favorite_key(&provider, &active_model));
        let mut model_choices: Vec<MenuChoice> = models
            .into_iter()
            .map(|(id, label, favorite)| MenuChoice {
                checked: id == active_model,
                value: id,
                label: if favorite {
                    format!("\u{2605} {label}")
                } else {
                    label
                }
                .into(),
                disabled: false,
            })
            .collect();
        model_choices.push(MenuChoice {
            value: TOGGLE_FAVORITE.to_string(),
            label: if active_is_favorite {
                "\u{2605} Unpin current model"
            } else {
                "\u{2605} Pin current model"
            }
            .into(),
            checked: false,
            disabled: active_model.is_empty(),
        });

        let options = if account_missing {
            Vec::new()
        } else {
            self.option_specs()
        };
        let runtime_choices: Vec<MenuChoice> = RuntimeMode::ALL
            .iter()
            .map(|mode| MenuChoice {
                value: mode.id().to_string(),
                label: format!("{}: {}", mode.label(), mode.description()).into(),
                checked: *mode == self.runtime_mode,
                disabled: false,
            })
            .collect();

        let agent_picker = if agent_choices.is_empty() {
            Button::new("connect-provider")
                .small()
                .outline()
                .label(if account_missing {
                    "Reconnect provider"
                } else {
                    "Connect provider"
                })
                .tooltip("Open Settings → Providers")
                .on_click(cx.listener(|this, _, window, cx| this.open_provider_setup(window, cx)))
                .into_any_element()
        } else {
            Self::selector(
                "agent-picker",
                PickerFace::new(
                    choice
                        .map(|choice| choice.label.clone())
                        .unwrap_or_else(|| {
                            if account_missing {
                                "Account disconnected".into()
                            } else {
                                "No agent".into()
                            }
                        }),
                    "Agent. Switching agents hands the thread's history over",
                ),
                agent_choices,
                busy,
                cx,
                |this, value, cx| {
                    // Menus can outlive a settings refresh; never resolve an old
                    // row index to a different account after a reorder or removal.
                    if let Some(ix) = this.agents.iter().position(|agent| {
                        agent.provider_scope() == value
                            && composer_pick_allowed(&this.engine, agent)
                    }) {
                        this.select_agent(ix, cx);
                        this.remember_pick();
                    } else {
                        this.composer_scopes.remove(&value);
                        cx.notify();
                    }
                },
            )
        };

        // The left group says who answers and how: agent, model and its tuning.
        // On a narrow chat column, the toolbar wraps cleanly into two horizontal rows
        // instead of crushing the pickers into a narrow vertical stack.
        let mut pickers = h_flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                Button::new("attach")
                    .ghost()
                    .small()
                    .icon(IconName::Paperclip)
                    .label("Attach")
                    .accessibility_label("Attach files")
                    .tooltip("Choose files, or paste a file or image into the message")
                    .on_click(cx.listener(|this, _, window, cx| this.attach_files(window, cx))),
            )
            .child(agent_picker)
            .child(self.model_picker(model_label, model_choices, busy || account_missing, cx));
        for spec in options {
            let id = spec.id.clone();
            let choices = spec
                .values
                .iter()
                .map(|(value, label)| MenuChoice {
                    value: value.clone(),
                    label: label.clone().into(),
                    checked: *value == spec.current,
                    disabled: false,
                })
                .collect();
            let current = spec
                .values
                .iter()
                .find(|(value, _)| *value == spec.current)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| spec.current.clone());
            // The value alone keeps the row short; a gauge marks it as tuning and the
            // option's own name is the tooltip.
            pickers = pickers.child(Self::selector(
                format!("option-{}", spec.id),
                PickerFace::new(current, spec.label.clone()).icon(IconName::Gauge),
                choices,
                busy,
                cx,
                move |this, value, cx| this.select_option(id.clone(), value, cx),
            ));
        }

        let planning = self.interaction_mode == InteractionMode::Plan;
        let stop_requested = open
            .running
            .as_ref()
            .and_then(|key| self.live.get(key))
            .is_some_and(|live| live.stop_requested);
        let actions = h_flex()
            .max_w_full()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_1p5()
            .child(
                Button::new("plan-toggle")
                    .ghost()
                    .small()
                    .icon(IconName::ListTodo)
                    .label(if planning { "Plan on" } else { "Plan" })
                    .selected(planning)
                    .toggled(planning)
                    // An outline on top of the selected fill, so "on" reads at a glance.
                    .when(planning, |this| this.outline())
                    .tooltip(if planning {
                        "Plan mode is on: the agent plans before it edits"
                    } else {
                        "Ask the agent for a plan before it edits"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_interaction_mode(
                            if planning {
                                InteractionMode::Default
                            } else {
                                InteractionMode::Plan
                            },
                            cx,
                        )
                    })),
            )
            .child(Self::selector(
                "runtime-mode",
                PickerFace::new(
                    self.runtime_mode.label(),
                    "Permission mode: choose which actions need approval",
                )
                .icon(permission_icon(self.runtime_mode)),
                runtime_choices,
                false,
                cx,
                |this, value, cx| this.set_runtime_mode(RuntimeMode::from_id(&value), cx),
            ))
            .when(controls.show_follow_ups, |this| {
                this.child(
                    Button::new("queue")
                        .outline()
                        .small()
                        .label("Queue")
                        .disabled(!controls.has_draft)
                        .tooltip("Send this when the agent finishes")
                        .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                )
                .child(
                    Button::new("steer")
                        .outline()
                        .small()
                        .label("Steer")
                        .disabled(!controls.has_draft)
                        .tooltip("Stop the agent and send this now")
                        .on_click(cx.listener(|this, _, window, cx| this.steer(window, cx))),
                )
            })
            .child(crate::motion::ChangeFade::new(
                SharedString::from(format!("primary-action-{}", open.thread.id)),
                (controls.primary, stop_requested),
                match controls.primary {
                    Primary::Stop => Button::new("stop")
                        .outline()
                        .small()
                        .icon(IconName::Square)
                        .label(if stop_requested {
                            "Stop requested"
                        } else {
                            "Stop"
                        })
                        .tooltip(if stop_requested {
                            "Waiting for the agent to stop. Click to request again."
                        } else {
                            "Stop the current turn and hold queued messages"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    Primary::Starting => Button::new("starting-turn")
                        .small()
                        .loading(true)
                        .disabled(true)
                        .label("Starting…"),
                    Primary::Send => Button::new("send")
                        .primary()
                        .small()
                        .icon(IconName::ArrowUp)
                        .label("Send")
                        .disabled(!controls.has_draft)
                        .tooltip("Send message")
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                },
            ));

        let input = v_flex()
            .px_4()
            .pt_3p5()
            .pb_3()
            .gap_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().input)
            .bg(palette.surface)
            .shadow_xs()
            .when_some(self.render_pending_attachments(cx), |this, attachments| {
                this.child(attachments)
            })
            .children(self.render_reply_draft(cx))
            .when_some(self.render_chat_references(cx), |this, panel| {
                this.child(panel)
            })
            .child(Textarea::new(&self.composer).appearance(false).on_paste({
                let workspace = cx.entity().downgrade();
                move |item, _, cx| {
                    let mut images = Vec::new();
                    let mut paths = Vec::new();
                    for entry in item.entries() {
                        match entry {
                            gpui_kit::ClipboardEntry::Image(image) => {
                                images.push((image.format.extension(), image.bytes.clone()))
                            }
                            gpui_kit::ClipboardEntry::ExternalPaths(external) => {
                                paths.extend(external.paths().iter().cloned())
                            }
                            _ => {}
                        }
                    }
                    if images.is_empty() && paths.is_empty() {
                        return item.text().is_some_and(|text| {
                            workspace
                                .update(cx, |this, cx| this.paste_chat_reference(&text, cx))
                                .unwrap_or(false)
                        });
                    }
                    workspace
                        .update(cx, |this, cx| this.paste_attachments(images, paths, cx))
                        .unwrap_or(false)
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(pickers)
                    .child(actions.ml_auto()),
            );

        // Where the turn runs and how full the context is: quiet facts, so they
        // sit in a small grey line under the box rather than among the controls.
        let status = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .px_1p5()
            .pt_0p5()
            .gap_x_3()
            .gap_y_1()
            .items_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(self.render_branch(open, cx))
            .children(self.render_live_quota(cx))
            .when_some(usage, |this, (used, window_size)| {
                let percent = (used as f64 / window_size.max(1) as f64 * 100.).round();
                let tight = percent >= 80.;
                this.child(
                    div()
                        .id("context-meter")
                        .flex_none()
                        .font_family(mono.clone())
                        .when(tight, |this| this.text_color(theme::palette(cx).warning))
                        .tooltip({
                            let text = format!(
                                "{} of {} tokens in this agent's context{}",
                                compact(used as u64),
                                compact(window_size as u64),
                                if tight {
                                    ". It will start forgetting soon; a fork or a new thread starts fresh."
                                } else {
                                    ""
                                }
                            );
                            move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(text.clone())
                                    .build(window, cx)
                            }
                        })
                        .child(format!("{percent:.0}% context")),
                )
            })
            .when_some(thread_cost(&open.sessions), |this, (micros, currency)| {
                this.child(
                    div()
                        .id("cost-meter")
                        .flex_none()
                        .font_family(mono.clone())
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(
                                "What this thread's agents have reported spending so far",
                            )
                            .build(window, cx)
                        })
                        .child(format_cost(micros, &currency)),
                )
            })
            .child(div().ml_auto().child(controls.hint(
                !self.attached_files.is_empty(),
                self.settings.send_shortcut == SendShortcut::Enter,
                cfg!(target_os = "macos"),
            )));

        v_flex()
            .gap_1()
            .child(input)
            .child(status)
            .children(self.render_live_quota_details(cx))
            .into_any_element()
    }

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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use transcript::Row;
        let width = self.chat_max_width();
        let gap = px(theme::layout::TRANSCRIPT_GAP_PX);
        let column = |el: AnyElement| v_flex().w_full().max_w(width).mx_auto().px_6().child(el);
        let indented = |el| div().pl(px(18.)).child(el).into_any_element();
        if let Some(row) = rows.entries.get(ix) {
            let el = match *row {
                Row::Item(i) => self.render_item(open, &open.items[i], ix, window, cx),
                Row::Indented(i) => {
                    indented(self.render_item(open, &open.items[i], ix, window, cx))
                }
                Row::Header { start, end, folded } => {
                    let steps = &open.items[start..end];
                    v_flex()
                        .gap_3()
                        .child(self.render_trace_header(steps, folded, cx))
                        .when(!folded, |header| {
                            header
                                .child(indented(self.render_item(open, &steps[0], ix, window, cx)))
                        })
                        .into_any_element()
                }
            };
            return div()
                .w_full()
                .when(ix != 0, |row| row.pt(gap))
                .child(column(el).when(
                    self.is_find_selection(&open.thread.id, &open.items[row.item()].id),
                    |row| row.bg(theme::palette(cx).accent_surface),
                ))
                .into_any_element();
        }

        let preparing = self.preparing_open();
        let row = |el: AnyElement| div().w_full().child(column(el));
        let mut rows: Vec<AnyElement> = Vec::new();
        if preparing && open.running.is_none() {
            let label = self
                .agents
                .get(self.agent_ix)
                .map(|a| format!("Starting {}…", a.label))
                .unwrap_or_else(|| "Starting agent…".to_owned());
            rows.push(row(transcript_actions::pending_status(label, cx)).into_any_element());
        }
        if open.running.is_some() && open.permission.is_none() {
            rows.push(row(transcript_actions::pending_status("Working", cx)).into_any_element());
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
        let max_width = self.chat_max_width();
        let column = || v_flex().w_full().max_w(max_width).mx_auto();
        let empty = open.items.is_empty() && !self.preparing_open();
        let rows = open.transcript.sync(open, &self.transcript_scroll);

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
            .child(if empty {
                self.render_start_screen(open, cx)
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
                let scroll = gpui_kit::list(
                    self.transcript_scroll.clone(),
                    cx.processor(move |this, ix, window, cx| {
                        let Some(open) = this.open.as_ref().filter(|open| open.thread.id == thread)
                        else {
                            return div().into_any_element();
                        };
                        this.render_transcript_row(open, &rows, ix, window, cx)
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
                column()
                    .px_6()
                    .pb_5()
                    .gap_2p5()
                    .children(self.render_composer_extras(open, cx))
                    .child(self.render_composer(open, cx)),
            )
            .into_any_element()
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
            (self.model_menu_open
                && self.panel == Panel::Chat
                && !self.preparing_open()
                && self
                    .open
                    .as_ref()
                    .is_some_and(|open| open.running.is_none()))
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
                                resizable_panel().size_range(px(300.)..px(8000.)).child(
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
                                                    .child(
                                                        resizable_panel()
                                                            .visible(terminal.is_some())
                                                            .size(px(240.))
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
                                                    ),
                                            ),
                                        ),
                                ),
                            )
                            .child(
                                resizable_panel()
                                    .visible(right_dock.is_some())
                                    .size(theme::layout::right_dock_w())
                                    .fixed()
                                    .size_range(
                                        theme::layout::right_dock_min_w()
                                            ..theme::layout::right_dock_max_w(),
                                    )
                                    .children(right_dock.map(|body| {
                                        let area = div().size_full().track_focus(&self.areas.dock);
                                        if browser {
                                            area.child(body)
                                        } else {
                                            area.child(dock_frame.present(body))
                                        }
                                    })),
                            ),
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

/// What a composer picker shows: its label, an optional leading icon and its tooltip.
pub(super) struct PickerFace {
    label: SharedString,
    icon: Option<IconName>,
    tooltip: SharedString,
}

impl PickerFace {
    fn new(label: impl Into<SharedString>, tooltip: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            tooltip: tooltip.into(),
        }
    }

    fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// The icon beside the permission picker: the looser the mode, the more open the shield.
fn permission_icon(mode: RuntimeMode) -> IconName {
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
