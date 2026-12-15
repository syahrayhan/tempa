//! The project's check after a turn, and goal mode (`/goal`): the agent keeps
//! getting the check's failures back until it passes or the rounds run out.

use super::*;
use tempa_engine::CheckOutcome;

/// Automatic fix rounds goal mode allows before it gives up.
pub(super) const GOAL_ROUNDS: u32 = 5;

/// Where a thread's check stands.
#[derive(Clone, Debug)]
pub(super) enum CheckView {
    Running,
    Done(CheckOutcome),
}

/// A goal the open thread works toward until its check passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Goal {
    pub(super) text: String,
    /// Fix rounds sent so far.
    pub(super) round: u32,
}

/// What goal mode does with a finished check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GoalStep {
    /// The check passed: the goal is reached.
    Reached,
    /// Send the failures back for fix round `n`.
    Retry(u32),
    /// Out of rounds: stop and leave it to the user.
    GiveUp,
}

/// The next step of a goal after a check, with the rounds used so far.
pub(super) fn goal_step(passed: bool, rounds_used: u32) -> GoalStep {
    if passed {
        GoalStep::Reached
    } else if rounds_used < GOAL_ROUNDS {
        GoalStep::Retry(rounds_used + 1)
    } else {
        GoalStep::GiveUp
    }
}

/// The first message of a goal.
pub(super) fn goal_prompt(goal: &str, check: &str) -> String {
    format!(
        "{}\n\nKeep working until the project's check (`{check}`) passes. I'll run it after \
         each of your turns and send you what fails.",
        goal.trim()
    )
}

impl Workspace {
    /// Starts goal mode on the open thread with `text`, or stops it when
    /// `text` is empty.
    pub(super) fn start_goal(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let text = text.trim();
        if text.is_empty() {
            if self.goals.remove(&thread_id).is_some() {
                self.notice = Some("Goal mode stopped.".into());
            } else {
                self.notice = Some(
                    "Type the goal after /goal, for example /goal make the tests pass.".into(),
                );
            }
            cx.notify();
            return;
        }
        let Some(check) = open.scripts.as_ref().and_then(|s| s.check.clone()) else {
            self.notice = Some(
                format!(
                    "Goal mode needs a \"check\" script in {}, for example \"cargo test\".",
                    tempa_engine::PROJECT_CONFIG_FILE
                )
                .into(),
            );
            cx.notify();
            return;
        };
        self.goals.insert(
            thread_id.clone(),
            Goal {
                text: text.to_string(),
                round: 0,
            },
        );
        self.checks.remove(&thread_id);
        self.composer.update(cx, |state, cx| {
            state.set_value(goal_prompt(text, &check), window, cx)
        });
        self.send(window, cx);
        cx.notify();
    }

    /// Stops goal mode on `thread_id`.
    pub(super) fn stop_goal(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if self.goals.remove(thread_id).is_some() {
            cx.notify();
        }
    }

    /// After a finished turn: runs the check when goal mode or the setting
    /// asks for it, then acts on the result.
    pub(super) fn after_turn(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        let goal = self.goals.contains_key(thread_id);
        if !goal && !self.settings.check_after_turn {
            return;
        }
        if matches!(self.checks.get(thread_id), Some(CheckView::Running)) {
            return;
        }
        self.checks.insert(thread_id.clone(), CheckView::Running);
        cx.notify();
        let engine = self.engine.clone();
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = id.clone();
                    async move { engine.check_after_turn(&id, goal) }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.check_finished(&id, result, cx));
        })
        .detach();
    }

    /// Re-runs the open thread's check by hand.
    pub(super) fn run_check_again(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        self.checks.insert(thread_id.clone(), CheckView::Running);
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = thread_id.clone();
                    async move { engine.check_after_turn(&id, true) }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.check_finished(&thread_id, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn check_finished(
        &mut self,
        thread_id: &ThreadId,
        result: tempa_engine::Result<Option<CheckOutcome>>,
        cx: &mut Context<Self>,
    ) {
        let outcome = match result {
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                self.checks.remove(thread_id);
                cx.notify();
                return;
            }
            Err(error) => {
                self.checks.remove(thread_id);
                self.fail("Couldn't run the check", error);
                cx.notify();
                return;
            }
        };
        self.checks
            .insert(thread_id.clone(), CheckView::Done(outcome.clone()));
        if let Some(goal) = self.goals.get_mut(thread_id) {
            match goal_step(outcome.passed, goal.round) {
                GoalStep::Reached => {
                    self.goals.remove(thread_id);
                    self.notify_thread(thread_id, "reached its goal", cx);
                }
                GoalStep::Retry(round) => {
                    goal.round = round;
                    self.queue.push(thread_id.clone(), outcome.failure_prompt());
                    self.queue.resume(thread_id);
                    self.dispatch_queued_soon(cx);
                }
                GoalStep::GiveUp => {
                    self.goals.remove(thread_id);
                    self.notify_thread(thread_id, "stopped its goal: the check still fails", cx);
                    self.notice = Some(
                        format!("Goal mode stopped after {GOAL_ROUNDS} fix rounds; the check still fails.")
                            .into(),
                    );
                }
            }
        } else if !outcome.passed {
            self.notify_thread(thread_id, "finished, but its check fails", cx);
        }
        cx.notify();
    }

    /// Sends the open thread's failed check to its agent.
    pub(super) fn send_check_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let Some(CheckView::Done(outcome)) = self.checks.get(&open.thread.id) else {
            return;
        };
        let prompt = outcome.failure_prompt();
        self.checks.remove(&open.thread.id.clone());
        self.composer
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        self.send(window, cx);
    }

    /// The check and goal card above the composer.
    pub(super) fn render_check(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let thread_id = &open.thread.id;
        let goal = self.goals.get(thread_id);
        let check = self.checks.get(thread_id);
        if goal.is_none() && check.is_none() {
            return None;
        }
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let mut card = v_flex()
            .px_3()
            .py_1p5()
            .gap_1()
            .rounded(cx.theme().radius)
            .bg(palette.inset)
            .text_xs();
        if let Some(goal) = goal {
            card = card.child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::Play).xsmall())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(format!("Goal: {}", goal.text)),
                    )
                    .child(
                        div()
                            .text_color(muted)
                            .child(format!("fix round {} of {GOAL_ROUNDS}", goal.round)),
                    )
                    .child(
                        Button::new("goal-stop")
                            .ghost()
                            .xsmall()
                            .label("Stop goal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(open) = &this.open {
                                    let id = open.thread.id.clone();
                                    this.stop_goal(&id, cx);
                                }
                            })),
                    ),
            );
        }
        match check {
            Some(CheckView::Running) => {
                card = card.child(div().text_color(muted).child("Running the check…"));
            }
            Some(CheckView::Done(outcome)) => {
                let seconds = outcome.duration.as_secs();
                let title = if outcome.passed {
                    format!("Check passed in {seconds}s")
                } else if outcome.timed_out {
                    "Check timed out".to_string()
                } else {
                    match outcome.exit_code {
                        Some(code) => format!("Check failed (exit {code}) after {seconds}s"),
                        None => "Check couldn't run".to_string(),
                    }
                };
                let failed = !outcome.passed;
                let idle = open.running.is_none();
                card = card
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Icon::new(if failed {
                                    IconName::CircleX
                                } else {
                                    IconName::CircleCheck
                                })
                                .xsmall(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_medium()
                                    .text_color(palette.text_secondary)
                                    .child(format!("{title}  ·  {}", outcome.command)),
                            )
                            .when(failed && idle && goal.is_none(), |this| {
                                this.child(
                                    Button::new("check-send")
                                        .primary()
                                        .xsmall()
                                        .label("Send to agent")
                                        .tooltip("Send the failure to the agent to fix")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_check_failure(window, cx)
                                        })),
                                )
                            })
                            .when(idle, |this| {
                                this.child(
                                    Button::new("check-again")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::RefreshCw)
                                        .accessibility_label("Run the check again")
                                        .tooltip("Run the check again")
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.run_check_again(cx)),
                                        ),
                                )
                            })
                            .child(
                                Button::new("check-dismiss")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(open) = &this.open {
                                            let id = open.thread.id.clone();
                                            this.checks.remove(&id);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(failed, |this| {
                        this.child(
                            div()
                                .font_family(mono)
                                .text_color(muted)
                                .child(outcome.tail(6)),
                        )
                    });
            }
            None => {}
        }
        Some(card.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_steps_until_the_rounds_run_out() {
        assert_eq!(goal_step(true, 0), GoalStep::Reached);
        assert_eq!(goal_step(true, GOAL_ROUNDS), GoalStep::Reached);
        assert_eq!(goal_step(false, 0), GoalStep::Retry(1));
        assert_eq!(
            goal_step(false, GOAL_ROUNDS - 1),
            GoalStep::Retry(GOAL_ROUNDS)
        );
        assert_eq!(goal_step(false, GOAL_ROUNDS), GoalStep::GiveUp);
    }

    #[test]
    fn goal_prompt_names_the_check() {
        let prompt = goal_prompt(" make login work ", "npm test");
        assert!(prompt.starts_with("make login work\n\n"));
        assert!(prompt.contains("`npm test`"));
    }
}
