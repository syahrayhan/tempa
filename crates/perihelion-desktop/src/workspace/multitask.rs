//! `/multitask <task>`: the chat's agent splits the task into parts, a card
//! shows the parts, and "Run in parallel" starts one subagent chat per part,
//! each on its own worktree and branch, all at the same time.

use perihelion_engine::{
    MIN_SUBTASKS, Subtask, multitask_goal, multitask_prompt, parse_subtasks, subtask_prompt,
};

use super::*;

/// A split the agent proposed and the user hasn't acted on: the id of the
/// message that asked for it, the task, and the parts.
pub(super) struct PendingSplit {
    pub(super) asked: ItemId,
    pub(super) goal: String,
    pub(super) parts: Vec<Subtask>,
}

/// The split the last turn proposed, when that turn asked for one and the
/// agent answered with at least [`MIN_SUBTASKS`] parts.
pub(super) fn pending_split(items: &[Item]) -> Option<PendingSplit> {
    let (ix, user) = items
        .iter()
        .enumerate()
        .rev()
        .find(|(_, item)| item.kind == ItemKind::UserMessage)?;
    let goal = multitask_goal(&user.text)?;
    let answer = items[ix + 1..]
        .iter()
        .filter(|item| item.kind == ItemKind::AssistantMessage)
        // A published page listing steps is not a split.
        .filter(|item| perihelion_engine::html_render_of(item).is_none())
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let parts = parse_subtasks(&answer);
    (parts.len() >= MIN_SUBTASKS).then(|| PendingSplit {
        asked: user.id.clone(),
        goal,
        parts,
    })
}

impl Workspace {
    /// `/multitask <task>`: asks the open chat's agent to split the task.
    pub(super) fn slash_multitask(
        &mut self,
        task: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = task.trim();
        if self.open.is_none() {
            self.notice = Some("Open a chat to split a task in.".into());
            return;
        }
        if task.is_empty() {
            self.notice = Some(
                "Say what to build: /multitask <task>. The agent splits it and each part runs in parallel."
                    .into(),
            );
            return;
        }
        self.composer.update(cx, |state, cx| {
            state.set_value(multitask_prompt(task), window, cx)
        });
        self.send(window, cx);
    }

    /// The split waiting for a decision in the open chat, if the card shows.
    fn split_to_run(&self, open: &OpenThread) -> Option<PendingSplit> {
        if open.running.is_some() || self.preparing.contains(&open.thread.id) {
            return None;
        }
        let split = pending_split(&open.items)?;
        if self.splits_handled.contains(&split.asked) {
            return None;
        }
        // Subagents already started for this split (also after a restart).
        let asked_at = open
            .items
            .iter()
            .find(|item| item.id == split.asked)
            .map(|item| item.created_at)
            .unwrap_or_default();
        let started = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .any(|thread| {
                thread.parent_thread_id.as_ref() == Some(&open.thread.id)
                    && thread.created_at >= asked_at
            });
        (!started).then_some(split)
    }

    /// Starts one subagent chat per part of the open chat's split, each on a
    /// worktree of its own, with the open chat's agent and model.
    pub(super) fn run_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let Some(split) = self.split_to_run(open) else {
            return;
        };
        let Some(choice) = self.agents.get(self.agent_ix).cloned() else {
            return;
        };
        if let Err(error) = self.engine.check_agent_on(&open.thread.id, &choice) {
            self.fail("Couldn't start the subtasks", error);
            cx.notify();
            return;
        }
        let parent = open.thread.id.clone();
        let model = self.selected_model.clone();
        let options: Vec<(String, String)> = self
            .selected_options
            .iter()
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        self.splits_handled.insert(split.asked.clone());
        let engine = self.engine.clone();
        let parts = split.parts.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let children = engine.start_subtasks(&parent, &parts)?;
                    children
                        .into_iter()
                        .map(|child| {
                            let workdir = engine.workdir(&child)?;
                            Ok((child, workdir))
                        })
                        .collect::<perihelion_engine::Result<Vec<_>>>()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match result {
                    Ok(children) => {
                        let total = children.len();
                        let mut started = 0;
                        for (ix, (child, workdir)) in children.into_iter().enumerate() {
                            let target = TurnTarget {
                                thread_id: child.id.clone(),
                                workdir,
                                model: model.clone(),
                                options: options.clone(),
                            };
                            let prompt = subtask_prompt(&split.goal, &split.parts, ix);
                            if this.launch_turn(
                                target,
                                choice.clone(),
                                prompt,
                                Vec::new(),
                                window,
                                cx,
                            ) {
                                started += 1;
                            }
                        }
                        this.notice = Some(
                            format!(
                                "Started {started} of {total} subagents, each on its own branch. They show above the chat."
                            )
                            .into(),
                        );
                    }
                    Err(error) => {
                        this.splits_handled.remove(&split.asked);
                        this.fail("Couldn't start the subagents", error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Hides the card for this split.
    pub(super) fn dismiss_split(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.open
            && let Some(split) = pending_split(&open.items)
        {
            self.splits_handled.insert(split.asked);
        }
        cx.notify();
    }

    /// The card above the composer that offers to run a fresh split.
    pub(super) fn render_split_card(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let split = self.split_to_run(open)?;
        let palette = theme::palette(cx);
        let count = split.parts.len();
        let agent = self
            .agents
            .get(self.agent_ix)
            .map(|agent| agent.label.clone())
            .unwrap_or_default();
        Some(
            v_flex()
                .px_3()
                .py_2()
                .gap_1p5()
                .rounded(cx.theme().radius)
                .bg(palette.inset)
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .child(Icon::new(IconName::Split).xsmall())
                        .child(
                            div()
                                .flex_1()
                                .font_medium()
                                .text_color(palette.text_secondary)
                                .child(format!("The agent split the task into {count} parts")),
                        ),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .children(split.parts.iter().enumerate().map(|(ix, part)| {
                            div()
                                .truncate()
                                .child(format!("{}. {}", ix + 1, part.title))
                        })),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(
                            Button::new("split-run")
                                .primary()
                                .xsmall()
                                .label(format!("Run {count} in parallel"))
                                .tooltip(format!(
                                    "Start {count} {agent} subagents at once, each on its own worktree and branch"
                                ))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.run_split(window, cx)),
                                ),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("split-dismiss")
                                .ghost()
                                .xsmall()
                                .label("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| this.dismiss_split(cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_core::{ItemStatus, ThreadId};

    fn item(kind: ItemKind, text: &str) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    const ANSWER: &str = "Two parts.\n\n```perihelion-subtasks\n[\"Do a\", \"Do b\"]\n```";

    #[test]
    fn a_split_turn_yields_its_parts() {
        let ask = item(ItemKind::UserMessage, &multitask_prompt("Build it"));
        let items = vec![ask.clone(), item(ItemKind::AssistantMessage, ANSWER)];
        let split = pending_split(&items).unwrap();
        assert_eq!(split.asked, ask.id);
        assert_eq!(split.goal, "Build it");
        assert_eq!(split.parts.len(), 2);
    }

    #[test]
    fn no_split_for_other_turns_or_a_single_part() {
        let plain = vec![
            item(ItemKind::UserMessage, "Build it"),
            item(ItemKind::AssistantMessage, ANSWER),
        ];
        assert!(pending_split(&plain).is_none());
        let single = vec![
            item(ItemKind::UserMessage, &multitask_prompt("Build it")),
            item(
                ItemKind::AssistantMessage,
                "```perihelion-subtasks\n[\"Do it all\"]\n```",
            ),
        ];
        assert!(pending_split(&single).is_none());
    }

    #[test]
    fn a_published_page_splits_nothing() {
        let mut page = item(ItemKind::AssistantMessage, ANSWER);
        page.detail = Some(serde_json::json!({"html_render": {"title": "Chart", "height": 200}}));
        let asked = item(ItemKind::UserMessage, &multitask_prompt("Build it"));
        assert!(pending_split(&[asked, page]).is_none());
    }
}
