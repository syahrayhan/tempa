//! Plan approval: once an agent answers a Plan-mode turn, the user can build
//! the plan here, build it in a fresh thread, hand it to several agents, or
//! keep planning.

use super::*;

/// The plan the last turn proposed, when that turn asked for a plan: the id
/// of the user's message and the plan's text. The agent's structured plan
/// wins; otherwise its replies in that turn are the plan.
pub(super) fn pending_plan(items: &[Item]) -> Option<(ItemId, String)> {
    let (ix, user) = items
        .iter()
        .enumerate()
        .rev()
        .find(|(_, item)| item.kind == ItemKind::UserMessage)?;
    if !user.text.starts_with(PLAN_PREFIX) {
        return None;
    }
    let after = &items[ix + 1..];
    let structured = after
        .iter()
        .rev()
        .find(|item| item.kind == ItemKind::ProposedPlan && !item.text.trim().is_empty())
        .map(|item| item.text.trim().to_string());
    let plan = structured.unwrap_or_else(|| {
        after
            .iter()
            .filter(|item| item.kind == ItemKind::AssistantMessage)
            // The words of a published page are not a plan.
            .filter(|item| perihelion_engine::html_render_of(item).is_none())
            .map(|item| item.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    });
    (!plan.is_empty()).then(|| (user.id.clone(), plan))
}

/// The message that tells an agent with the plan in its history to build it,
/// with the user's notes when there are any.
pub(super) fn build_prompt(notes: &str) -> String {
    let notes = notes.trim();
    if notes.is_empty() {
        "Go ahead and implement the plan.".to_string()
    } else {
        format!("Go ahead and implement the plan, with these changes:\n\n{notes}")
    }
}

/// The task for agents that start without the planning thread's history.
pub(super) fn standalone_prompt(plan: &str, notes: &str) -> String {
    let notes = notes.trim();
    let mut prompt = format!("Implement this plan:\n\n{}", plan.trim());
    if !notes.is_empty() {
        prompt.push_str(&format!("\n\nWith these changes:\n\n{notes}"));
    }
    prompt
}

impl Workspace {
    /// The plan waiting for a decision in the open thread, if the card shows.
    pub(super) fn plan_to_approve(&self, open: &OpenThread) -> Option<(ItemId, String)> {
        if self.interaction_mode != InteractionMode::Plan
            || open.running.is_some()
            || self.preparing.contains(&open.thread.id)
        {
            return None;
        }
        pending_plan(&open.items).filter(|(id, _)| !self.plans_dismissed.contains(id))
    }

    /// The composer's text, taken out as notes for the plan.
    fn take_plan_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) -> String {
        let notes = self.composer.read(cx).value().trim().to_string();
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        notes
    }

    /// Leaves Plan mode and asks the same agent to build the plan.
    pub(super) fn approve_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation_refuses_prompt(cx) {
            return;
        }
        let notes = self.take_plan_notes(window, cx);
        self.set_interaction_mode(InteractionMode::Default, cx);
        self.composer.update(cx, |state, cx| {
            state.set_value(build_prompt(&notes), window, cx)
        });
        self.send(window, cx);
    }

    /// Forks the planning thread and builds the plan in the fork, so the
    /// planning thread stays as it is.
    pub(super) fn approve_plan_in_new_thread(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dictation_refuses_prompt(cx) {
            return;
        }
        let Some(open) = &self.open else { return };
        let title = format!("{} (build)", open.thread.title);
        let parent = open.thread.id.clone();
        let notes = self.take_plan_notes(window, cx);
        let cites = self.take_cites(&notes);
        match self.engine.fork_thread(&parent, None, &title) {
            Ok(child) => {
                self.set_interaction_mode(InteractionMode::Default, cx);
                self.reload_projects();
                self.open_thread(&child.id, window, cx);
                self.write_with_cites(build_prompt(&notes), cites, window, cx);
                self.send(window, cx);
            }
            Err(error) => {
                self.write_with_cites(notes, cites, window, cx);
                self.fail("Couldn't start the build thread", error);
            }
        }
        cx.notify();
    }

    /// Opens the compare bar with the plan as the task, so several agents
    /// build it side by side.
    pub(super) fn compare_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation_refuses_prompt(cx) {
            return;
        }
        let Some(open) = &self.open else { return };
        let Some((_, plan)) = pending_plan(&open.items) else {
            return;
        };
        let notes = self.take_plan_notes(window, cx);
        self.set_interaction_mode(InteractionMode::Default, cx);
        self.open_compare_bar(&standalone_prompt(&plan, &notes), window, cx);
    }

    /// Hides the card for this plan; the next plan brings it back.
    pub(super) fn keep_planning(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.open
            && let Some((id, _)) = pending_plan(&open.items)
        {
            self.plans_dismissed.insert(id);
        }
        cx.notify();
    }

    /// The card above the composer that asks what to do with a fresh plan.
    pub(super) fn render_plan_approval(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.plan_to_approve(open)?;
        let palette = theme::palette(cx);
        let has_notes = !self.composer.read(cx).value().trim().is_empty();
        let hint = if has_notes {
            "Your text in the box goes along as notes."
        } else {
            "Type notes in the box first to change the plan as it's built."
        };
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
                        .child(Icon::new(IconName::CircleCheck).xsmall())
                        .child(
                            div()
                                .flex_1()
                                .font_medium()
                                .text_color(palette.text_secondary)
                                .child("The agent proposed a plan"),
                        )
                        .child(div().text_color(cx.theme().muted_foreground).child(hint)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(
                            Button::new("plan-build")
                                .primary()
                                .xsmall()
                                .label("Build it")
                                .tooltip("Leave Plan mode and have this agent build the plan")
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.approve_plan(window, cx)
                                    }),
                                ),
                        )
                        .child(
                            Button::new("plan-build-fork")
                                .outline()
                                .xsmall()
                                .label("Build in a new thread")
                                .tooltip("Fork this thread and build the plan there")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.approve_plan_in_new_thread(window, cx)
                                })),
                        )
                        .child(
                            Button::new("plan-compare")
                                .outline()
                                .xsmall()
                                .label("Compare agents")
                                .tooltip("Have several agents build the plan side by side")
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.compare_plan(window, cx)
                                    }),
                                ),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("plan-keep")
                                .ghost()
                                .xsmall()
                                .label("Keep planning")
                                .on_click(cx.listener(|this, _, _, cx| this.keep_planning(cx))),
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

    #[test]
    fn a_plan_turn_yields_its_plan() {
        let ask = item(ItemKind::UserMessage, &format!("{PLAN_PREFIX}add login"));
        let reply = item(ItemKind::AssistantMessage, "1. Add a form\n2. Check it");
        let items = vec![ask.clone(), reply];
        assert_eq!(
            pending_plan(&items),
            Some((ask.id.clone(), "1. Add a form\n2. Check it".to_string()))
        );

        // The structured plan wins over the prose around it.
        let mut with_plan = items.clone();
        with_plan.push(item(ItemKind::ProposedPlan, "Add a form\nCheck it"));
        assert_eq!(pending_plan(&with_plan).unwrap().1, "Add a form\nCheck it");
    }

    #[test]
    fn no_plan_without_a_plan_request_or_a_reply() {
        let plain = vec![
            item(ItemKind::UserMessage, "add login"),
            item(ItemKind::AssistantMessage, "Done."),
        ];
        assert_eq!(pending_plan(&plain), None);
        let unanswered = vec![item(
            ItemKind::UserMessage,
            &format!("{PLAN_PREFIX}add login"),
        )];
        assert_eq!(pending_plan(&unanswered), None);
        // Only the newest request counts.
        let mut later = vec![
            item(ItemKind::UserMessage, &format!("{PLAN_PREFIX}plan it")),
            item(ItemKind::AssistantMessage, "1. Step"),
        ];
        later.extend(plain);
        assert_eq!(pending_plan(&later), None);
    }

    #[test]
    fn prompts_carry_the_notes() {
        assert_eq!(build_prompt("  "), "Go ahead and implement the plan.");
        assert!(build_prompt("skip tests").ends_with("with these changes:\n\nskip tests"));
        let standalone = standalone_prompt(" 1. Step ", "");
        assert_eq!(standalone, "Implement this plan:\n\n1. Step");
        assert!(standalone_prompt("1. Step", "use sqlite").ends_with("use sqlite"));
    }

    #[test]
    fn a_published_page_is_not_the_plan() {
        let mut page = item(ItemKind::AssistantMessage, "Visual: Chart\n1. Step");
        page.detail = Some(serde_json::json!({"html_render": {"title": "Chart", "height": 200}}));
        let asked = item(ItemKind::UserMessage, &format!("{PLAN_PREFIX}plan it"));
        assert_eq!(pending_plan(&[asked, page]), None);
    }
}
