//! The chat's timeline: prompts on the right, replies as plain text, and the
//! work in between as quiet lines that fold away once the turn is done.

use super::*;
use crate::change_tree::{Change, change_rows, diff_stat};
use gpui_kit::component::{button::ButtonCustomVariant, shimmer::ShimmerText};
use perihelion_engine::RepoTurnChanges;
use transcript_actions::TraceLine;

/// The widest a user's message bubble grows, as a share of the chat column.
const BUBBLE_MAX_WIDTH: f32 = 0.8;
/// What a prompt's time and actions take beside its bubble.
const FLOATING_ACTIONS_W: f32 = 176.;
/// Padding on each side of the chat column.
const COLUMN_PAD: f32 = 24.;

/// Whether a prompt's actions fit left of the widest bubble, in a chat of
/// `width` whose column grows to `column` and leaves `inset` free at the
/// right. Zero before the first layout, when the common case is a wide chat.
pub(super) fn is_roomy(width: Pixels, column: Pixels, inset: Pixels) -> bool {
    if width == px(0.) {
        return true;
    }
    let column = column.min(width - inset);
    let beside = ((width - column) / 2.).min(width - inset - column);
    let bubble = (column - px(2. * COLUMN_PAD)) * BUBBLE_MAX_WIDTH;
    beside + column - px(COLUMN_PAD) - bubble >= px(FLOATING_ACTIONS_W)
}

/// `12s`, `2m 14s`, `1h 3m 5s`; tenths below ten seconds.
pub(in crate::workspace) fn duration_label(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1_000 {
        return format!("{}ms", ms.max(1));
    }
    if ms < 10_000 {
        let tenths = (ms + 50) / 100;
        return if tenths % 10 == 0 {
            format!("{}s", tenths / 10)
        } else {
            format!("{}.{}s", tenths / 10, tenths % 10)
        };
    }
    let total = (ms + 500) / 1_000;
    let (hours, minutes, seconds) = (total / 3_600, total % 3_600 / 60, total % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || minutes > 0 {
        parts.push(format!("{seconds}s"));
    }
    parts.join(" ")
}

/// Repaints the view that shows it once a second.
struct Tick(#[allow(dead_code)] gpui_kit::Task<()>);

impl Tick {
    fn new(cx: &mut Context<Self>) -> Self {
        Self(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }))
    }
}

/// Text buttons that only change colour under the pointer.
pub(super) fn quiet(cx: &App) -> ButtonCustomVariant {
    let clear = cx.theme().transparent;
    ButtonCustomVariant::new(cx)
        .color(clear)
        .hover(clear)
        .active(clear)
        .foreground(cx.theme().muted_foreground)
        .hover_foreground(cx.theme().foreground)
}

/// The glyph of a tool call, from the first word of its title.
fn tool_icon(title: &str) -> IconName {
    let verb = title.split_whitespace().next().unwrap_or_default();
    match verb.trim_end_matches(':').to_lowercase().as_str() {
        "read" | "view" | "open" => IconName::Eye,
        "search" | "grep" | "glob" | "find" | "list" => IconName::Search,
        "web" | "fetch" | "websearch" | "webfetch" => IconName::Globe,
        "edit" | "write" | "create" | "delete" | "move" => IconName::SquarePen,
        "task" | "agent" | "delegate" => IconName::Bot,
        _ => IconName::Wrench,
    }
}

/// A row of actions that shows while the pointer is over `group`, or while
/// the keyboard is on one of them.
fn revealed(group: SharedString, window: &mut Window, cx: &mut App) -> gpui_kit::Div {
    let focus = window
        .use_keyed_state(group.clone(), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone();
    let focused = focus.contains_focused(window, cx);
    h_flex()
        .track_focus(&focus)
        .flex_none()
        .items_center()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .when(!focused, |actions| {
            actions
                .opacity(0.)
                .group_hover(group, |actions| actions.opacity(1.))
        })
}

impl Workspace {
    /// Space above a row: turns stand apart, steps of the same turn huddle.
    pub(super) fn row_gap(
        &self,
        open: &OpenThread,
        previous: transcript::Row,
        row: transcript::Row,
    ) -> Pixels {
        use transcript::Row;
        let kind = |row: Row| match row {
            Row::Item(i) | Row::Indented(i) => Some(open.items[i].kind),
            _ => None,
        };
        let step = |row: Row| match row {
            Row::Header { .. } => true,
            Row::Fold { .. } | Row::Working { .. } => false,
            row => !matches!(
                kind(row),
                Some(ItemKind::UserMessage | ItemKind::AssistantMessage)
            ),
        };
        let prompt = |row| kind(row) == Some(ItemKind::UserMessage);
        px(if prompt(row) || prompt(previous) {
            32.
        } else if step(row) && step(previous) {
            2.
        } else {
            theme::layout::TRANSCRIPT_GAP_PX
        })
    }

    pub(super) fn render_prompt(
        &self,
        open: &OpenThread,
        item: &Item,
        roomy: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let element_id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));
        let group = element_id("user-turn");
        let expanded = open.expanded.contains(&item.id);
        let rewindable = item.run_id.is_some()
            && open.running.is_none()
            && !self.viewing_subagent(open)
            && !self.preparing.contains(&open.thread.id);
        let actions = {
            let edited = item.id.clone();
            revealed(group.clone(), window, cx)
                .gap_0p5()
                .child(
                    div()
                        .mr_1()
                        .whitespace_nowrap()
                        .child(local_clock(item.created_at)),
                )
                .when(rewindable, |this| {
                    this.child(
                        Button::new(element_id("edit-from-here"))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Pencil)
                            .accessibility_label("Edit from here")
                            .tooltip("Edit from here")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_from_here(edited.clone(), window, cx)
                            })),
                    )
                })
                .children(self.reply_action(item, cx))
                .child(
                    gpui_kit::component::clipboard::Clipboard::new(element_id("copy-prompt"))
                        .accessibility_label("Copy message")
                        .tooltip("Copy message")
                        .value(perihelion_core::plain_citations(&item.text).into_owned()),
                )
        };
        let (beside, below) = if roomy {
            (Some(actions), None)
        } else {
            (None, Some(actions))
        };
        let (prompt, comments) = crate::review_comment::split_comments(&item.text);
        let (prompt, references) = references::split_references(prompt);
        let bubble = div()
            .id(element_id("prompt"))
            .test_support()
            .relative()
            .max_w(relative(BUBBLE_MAX_WIDTH))
            .min_w_0()
            .p_3()
            .rounded(px(16.))
            .bg(theme::palette(cx).message)
            .text_sm()
            .line_height(relative(1.6))
            .children(self.render_sent_reply(item, open, cx))
            .when(!references.is_empty(), |this| {
                let key = item.id.to_string();
                this.child(
                    Self::sent_references(&key, &references, cx)
                        .when(!prompt.is_empty(), |chips| chips.mb_1p5()),
                )
            })
            .when(!prompt.is_empty(), |this| {
                this.child(self.found_text(item, prompt, 0, &mut 0, cx))
            })
            .children(review_comments::sent_comments(&item.id, comments, cx))
            .children(self.render_sent_attachments(item, open, cx))
            .children(beside.map(|actions| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(relative(1.))
                    .mr_2()
                    .flex()
                    .items_center()
                    .child(actions)
            }));
        let used = memories_used(item);
        let retry = self.retry_prompt_button(item, cx);
        let pill = (!used.is_empty()).then(|| {
            let label = match used.len() {
                1 => "Used 1 project memory".to_string(),
                n => format!("Used {n} project memories"),
            };
            transcript_actions::disclosure(element_id("memories-used"), label.clone(), expanded)
                .label(label)
                .text_color(cx.theme().muted_foreground)
                .on_click(toggle)
        });
        v_flex()
            .id(group.clone())
            .group(group)
            .w_full()
            .items_end()
            .gap_1()
            .child(bubble)
            .when(!roomy || pill.is_some() || retry.is_some(), |this| {
                this.child(
                    h_flex()
                        // A fixed height keeps the list still while hovering.
                        .h(px(24.))
                        .gap_1()
                        .children(pill)
                        .children(retry)
                        .children(below),
                )
            })
            .children((expanded && !used.is_empty()).then(|| self.render_memories(item, &used, cx)))
            .into_any_element()
    }

    /// The project memories that went into a prompt.
    fn render_memories(
        &self,
        item: &Item,
        used: &[perihelion_engine::UsedMemory],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> = used
            .iter()
            .map(|mem| {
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
                                            this.child(div().font_family(mono.clone()).child(path))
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
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.forget_memory(&forget_id, cx)
                                }),
                            ),
                        )
                    })
            })
            .collect();
        v_flex()
            .w(relative(BUBBLE_MAX_WIDTH))
            .px_3()
            .py_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .bg(palette.surface)
            .border_1()
            .border_color(cx.theme().border)
            .children(rows)
            .into_any_element()
    }

    pub(super) fn render_reply(
        &self,
        open: &OpenThread,
        item: &Item,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let element_id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));
        let streaming = open.running.is_some() && item.status == ItemStatus::InProgress;
        let text = if streaming {
            streamed_text(self.settings.streaming_mode, &item.text)
        } else {
            &item.text
        };
        let text = SharedString::from(text.to_owned());
        let group = element_id("reply");
        v_flex()
            .id(group.clone())
            .group(group.clone())
            .gap_1()
            .w_full()
            .px_1()
            .text_sm()
            .line_height(relative(1.6))
            .children(self.render_assistant_image(item, open, window, cx))
            .when(!text.is_empty(), |this| {
                // Large replacements parse after the first layout. Keep
                // their placeholder height provisional so a cold message
                // can't make the outer list move the reading anchor.
                let state = open.transcript.wheel_markdown(&item.id).unwrap_or_else(|| {
                    window.use_keyed_state(element_id("transcript-markdown"), cx, |_, cx| {
                        TextViewState::markdown(&crate::math::shown(&text, cx), cx)
                    })
                });
                let shown = crate::math::shown(&text, cx);
                state.update(cx, |state, cx| state.set_text(&shown, cx));
                open.transcript.note_markdown(row, &state, cx);
                self.mark_found(item, &state, cx);
                let view = inline_media::assistant_markdown(&state, cx)
                    .on_link_click(Workspace::link_click(cx));
                let run = (!streaming)
                    .then(|| (text.clone(), Workspace::command_runner(&open.thread.id, cx)));
                this.child(self.read_on_click(item, code_block::with_bar(view, run), cx))
                    .children(self.ask_in_side_chat_action(
                        item,
                        state.read(cx).selected_text(),
                        cx,
                    ))
            })
            .when(!streaming && !text.is_empty(), |this| {
                this.child(
                    revealed(group, window, cx)
                        .h(px(24.))
                        .gap_1()
                        .child(
                            gpui_kit::component::clipboard::Clipboard::new(element_id(
                                "copy-reply",
                            ))
                            .accessibility_label("Copy reply")
                            .tooltip("Copy the original reply as Markdown")
                            .value(text),
                        )
                        .children(self.read_aloud_button(item, cx))
                        .children(self.reply_action(item, cx))
                        .child(self.fork_from_action(item, cx))
                        .child(local_clock(item.created_at)),
                )
            })
            .into_any_element()
    }

    /// One step of the agent's work.
    pub(super) fn render_step(
        &self,
        item: &Item,
        expanded: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let element_id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));
        let title = item.text.lines().next().unwrap_or_default();
        let failed = item.status == ItemStatus::Failed;
        let running = item.status == ItemStatus::InProgress;
        match item.kind {
            ItemKind::Reasoning => TraceLine {
                icon: IconName::Brain,
                verb: if running { "Thinking" } else { "Thought" },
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
                    .filter(|output| !output.trim().is_empty());
                TraceLine {
                    icon: IconName::SquareTerminal,
                    verb: if running { "Running" } else { "Ran" },
                    subject: Some(command.to_owned().into()),
                    failed,
                }
                .disclosure(
                    element_id("command"),
                    expanded.then(|| output.unwrap_or("No output").to_owned().into()),
                    toggle,
                    cx,
                )
            }
            ItemKind::FileChange => {
                let path = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("path"))
                    .and_then(|path| path.as_str())
                    .unwrap_or(&item.text);
                TraceLine {
                    icon: IconName::SquarePen,
                    verb: match item.status {
                        ItemStatus::Completed => "Edited",
                        ItemStatus::Failed => "Didn't edit",
                        _ => "Editing",
                    },
                    subject: Some(path.to_owned().into()),
                    failed,
                }
                .plain(cx)
            }
            _ => {
                let line = TraceLine {
                    icon: tool_icon(title),
                    verb: if running { "Using" } else { "Used" },
                    subject: Some(title.to_owned().into()),
                    failed,
                };
                self.render_tool_step(line, item, expanded, toggle, window, cx)
            }
        }
    }

    /// "Worked for 2m 14s", in place of everything before a turn's last reply.
    pub(super) fn render_turn_fold(
        &self,
        open: &OpenThread,
        start: usize,
        reply: usize,
        folded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let last = &open.items[reply];
        let run = open
            .runs
            .iter()
            .find(|run| Some(&run.id) == last.run_id.as_ref());
        let took = match run.and_then(|run| Some((run.started_at, run.finished_at?))) {
            Some((from, to)) => to - from,
            None => last.created_at - open.items[start].created_at,
        };
        let label = if took > 0 {
            format!("Worked for {}", duration_label(took))
        } else {
            "Worked".to_owned()
        };
        let key = last.id.clone();
        h_flex()
            .w_full()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .child(
                Button::new(SharedString::from(format!("turn-fold-{key}")))
                    .custom(quiet(cx))
                    .small()
                    .px_1()
                    .justify_start()
                    .accessibility_label(label.clone())
                    .aria_expanded(!folded)
                    .child(label)
                    .child(
                        Icon::new(if folded {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(14.)),
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_run(key.clone(), start, cx)),
                    ),
            )
            .into_any_element()
    }

    /// Folds or unfolds the rows kept under `key`, which start at item `first`.
    fn toggle_run(&mut self, key: ItemId, first: usize, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        open.transcript.changed(first);
        if !open.expanded_runs.remove(&key) {
            open.expanded_runs.insert(key);
            // Following the tail would carry the reader past what unfolds.
            self.transcript_scroll.pause_following_tail();
        }
        cx.notify();
    }

    /// "Working for 12s", where the fold will be once the turn is done.
    pub(super) fn render_working(
        &self,
        open: &OpenThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        window.use_keyed_state("working-tick", cx, |_, cx| Tick::new(cx));
        let label = match self.working_since.get(&open.thread.id) {
            Some(since) => {
                let seconds = (now_ms() - since).max(0) / 1_000;
                format!(
                    "Working for {}",
                    duration_label((seconds * 1_000).max(1_000))
                )
            }
            None => "Working…".to_owned(),
        };
        div()
            .id("transcript-working")
            .test_support()
            .w_full()
            .px_1()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(label)
            .into_any_element()
    }

    /// The summary row of a folded run of trace steps; a click opens or folds it.
    pub(super) fn render_trace_header(
        &self,
        steps: &[&Item],
        first: usize,
        folded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = steps[0].id.clone();
        let failures = trace_failures(steps.iter().copied());
        let summary = trace_summary(steps.iter().copied());
        let icon = if steps
            .iter()
            .any(|step| step.kind == ItemKind::CommandExecution)
        {
            IconName::SquareTerminal
        } else {
            IconName::Wrench
        };
        let caption = h_flex()
            .min_w_0()
            .gap_1()
            .child(div().min_w_0().truncate().child(summary.clone()))
            .when(failures > 0, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_color(cx.theme().danger)
                        .child(format!("· {failures} failed")),
                )
            });
        transcript_actions::activity_disclosure(
            SharedString::from(format!("trace-run-{key}")),
            if failures == 0 {
                summary
            } else {
                format!("{summary} · {failures} failed")
            },
            icon,
            !folded,
            caption,
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_run(key.clone(), first, cx)))
        .into_any_element()
    }

    /// The files the chat changed, as a tree with a way into the diff. A chat with
    /// several repositories shows the latest turn's, under each repository's name.
    pub(super) fn render_changes_card(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const SHOWN: usize = 40;
        let palette = theme::palette(cx);
        // Each group's repository, or none for a chat with one, and its files.
        let groups: Vec<(Option<&RepoTurnChanges>, &[perihelion_git::FileChange])> =
            match &open.repo_changes {
                Some(repos) => repos
                    .iter()
                    .map(|repo| (Some(repo), repo.changes.as_slice()))
                    .collect(),
                None => vec![(None, open.changes.as_slice())],
            };
        let files = || groups.iter().flat_map(|(_, changes)| changes.iter());
        let count = files().count();
        let (additions, deletions) = files().fold((0, 0), |(a, d), change| {
            (
                a + u64::from(change.additions),
                d + u64::from(change.deletions),
            )
        });
        let all = open.changes_expanded;
        let mut lines: Vec<AnyElement> = Vec::new();
        let mut hidden = 0;
        for (group, (repo, changes)) in groups.iter().enumerate() {
            let changes: Vec<Change<'_>> = changes
                .iter()
                .map(|change| (change.path.as_str(), change.additions, change.deletions))
                .collect();
            // Folders of one name in two repositories fold apart.
            let key = |path: &str| match repo {
                Some(repo) => format!("{}\n{path}", repo.root.display()),
                None => path.to_owned(),
            };
            let unfolded = |path: &str| all != open.change_folders.contains(&key(path));
            if let Some(repo) = repo {
                let (a, d) = changes.iter().fold((0, 0), |(a, d), change| {
                    (a + u64::from(change.1), d + u64::from(change.2))
                });
                lines.push(
                    h_flex()
                        .id(("change-repository", group))
                        .test_support()
                        .h(px(28.))
                        .w_full()
                        .px_2p5()
                        .gap_2()
                        .text_xs()
                        .font_medium()
                        .child(Icon::new(IconName::FolderGit2).size(px(14.)))
                        .child(div().flex_1().min_w_0().truncate().child(repo.name.clone()))
                        .child(diff_stat(a, d, cx))
                        .into_any_element(),
                );
            }
            let root = repo.map(|repo| repo.root.clone());
            let rows = change_rows(&changes, &unfolded);
            let room = SHOWN.saturating_sub(lines.len());
            hidden += rows.len().saturating_sub(room);
            lines.extend(rows.into_iter().take(room).map(|row| {
                let opened = unfolded(&row.path);
                let (path, folder, root) = (row.path.clone(), row.folder, root.clone());
                let folded = key(&row.path);
                Row::new(
                    h_flex(),
                    SharedString::from(format!("change-{folded}")),
                    palette.surface.opacity(0.),
                    cx.theme().accent,
                )
                .h(px(28.))
                .w_full()
                .pl(px(10. + 16. * row.depth as f32))
                .pr_2p5()
                .gap_2()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !folder {
                        this.open_review(window, cx);
                        if let (Some((review, _)), Some(open)) = (&this.review, &this.open) {
                            review.update(cx, |view, cx| match &root {
                                Some(root) => view.show_turn_change(root, &path, cx),
                                None => view.show_change(&open.workdir, &path, cx),
                            });
                        }
                        return;
                    }
                    if let Some(open) = &mut this.open {
                        if !open.change_folders.remove(&folded) {
                            open.change_folders.insert(folded.clone());
                        }
                        cx.notify();
                    }
                }))
                .child(div().w(px(14.)).flex_none().when(folder, |cell| {
                    cell.child(
                        Icon::new(if opened {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(14.)),
                    )
                }))
                .child(
                    Icon::new(match (folder, opened) {
                        (true, true) => IconName::FolderOpen,
                        (true, false) => IconName::Folder,
                        (false, _) => IconName::FileText,
                    })
                    .size(px(14.)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(row.name),
                )
                .child(diff_stat(row.additions.into(), row.deletions.into(), cx))
                .into_any_element()
            }));
        }
        let by_repository = open.repo_changes.is_some();
        v_flex()
            .id("changes-card")
            .test_support()
            .w_full()
            .p_1()
            .rounded(px(12.))
            .bg(cx.theme().foreground.opacity(0.04))
            .child(
                h_flex()
                    .h(px(36.))
                    .pl_2p5()
                    .pr_1()
                    .gap_2()
                    .text_sm()
                    .child(div().font_medium().child(format!(
                        "{count} changed {}",
                        if count == 1 { "file" } else { "files" }
                    )))
                    .child(diff_stat(additions, deletions, cx))
                    .child(div().flex_1())
                    .child(
                        Button::new("toggle-changes-card")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronsUpDown)
                            .accessibility_label(if all {
                                "Collapse all folders"
                            } else {
                                "Expand all folders"
                            })
                            .tooltip(if all { "Collapse all" } else { "Expand all" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(open) = &mut this.open {
                                    open.changes_expanded = !open.changes_expanded;
                                    open.change_folders.clear();
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("review-changes")
                            .custom(quiet(cx))
                            .small()
                            .icon(IconName::FileDiff)
                            .label("Open diff")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_review(window, cx);
                                if by_repository && let Some((review, _)) = &this.review {
                                    review.update(cx, |view, cx| view.show_all_repositories(cx));
                                }
                            })),
                    ),
            )
            .children(lines)
            .when(hidden > 0, |this| {
                this.child(
                    div()
                        .px_2p5()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("and {hidden} more")),
                )
            })
            .into_any_element()
    }
}

/// What the agent does before its next visible step.
pub(super) fn thinking(cx: &App) -> AnyElement {
    div()
        .id("transcript-pending-status")
        .test_support()
        .w_full()
        .px_1()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(
            div()
                .id("status-label")
                .test_support()
                .w_auto()
                .child(ShimmerText::new("Thinking")),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::gpui::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;

    use super::super::super::shortcuts::tests::window_with_chats;
    use super::*;

    #[gpui_kit::gpui::test]
    fn the_changes_card_groups_files_by_repository(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                let repo = |name: &str| RepoTurnChanges {
                    name: name.into(),
                    root: std::path::PathBuf::from(name),
                    changes: vec![perihelion_git::FileChange {
                        path: "README.md".into(),
                        old_path: None,
                        kind: perihelion_git::ChangeKind::Modified,
                        additions: 1,
                        deletions: 0,
                        binary: false,
                    }],
                };
                let open = view.open.as_mut().unwrap();
                // The card closes a transcript, so there has to be one.
                open.items = vec![Item {
                    id: ItemId::generate(),
                    thread_id: ids[0].clone(),
                    run_id: None,
                    run_ordinal: 1,
                    session_id: None,
                    kind: ItemKind::UserMessage,
                    text: "Change both".into(),
                    detail: None,
                    status: ItemStatus::Completed,
                    run_status: None,
                    created_at: 0,
                }];
                open.repo_changes = Some(vec![repo("app"), repo("web")]);
                cx.notify();
            });
            window.render_frame(app);
            assert!(window.try_find("changes-card").is_some());
            assert!(window.try_find(("change-repository", 0_usize)).is_some());
            assert!(window.try_find(("change-repository", 1_usize)).is_some());
        })
        .unwrap();
    }

    #[test]
    fn durations_read_like_a_stopwatch() {
        for (ms, label) in [
            (0, "1ms"),
            (400, "400ms"),
            (3_000, "3s"),
            (3_240, "3.2s"),
            (59_600, "1m 0s"),
            (134_000, "2m 14s"),
            (3_600_000, "1h"),
            (3_785_000, "1h 3m 5s"),
        ] {
            assert_eq!(duration_label(ms), label, "{ms}");
        }
    }

    #[test]
    fn prompt_actions_float_only_where_they_fit() {
        let roomy = |width, inset| is_roomy(px(width), px(768.), px(inset));
        assert!(roomy(0., 0.));
        assert!(!roomy(592., 0.));
        assert!(roomy(900., 0.));
        // Beside the details card the column has no free side to borrow from.
        assert!(!roomy(1_000., 300.));
        assert!(roomy(1_184., 300.));
    }
}
