//! Turns cut off because Perihelion closed mid-run. The engine remembers the
//! latest one of each chat at startup (see
//! [`perihelion_engine::Engine::interrupted_turns`]); the chat shows a card to
//! continue it with the same agent, `/continue` does the same, and with
//! "Continue interrupted turns" on, Perihelion continues them by itself at launch.

use perihelion_engine::{InterruptedTurn, continue_prompt};

use super::*;

/// Most chats continued by themselves at launch, so a crash during a large
/// batch doesn't start them all at once.
const AUTO_CONTINUE_MAX: usize = 5;
/// Wait after launch before continuing, so the window and agents are ready.
const AUTO_CONTINUE_DELAY: Duration = Duration::from_secs(2);

impl Workspace {
    /// Reads the interrupted turns and, when the user asked for it,
    /// continues them shortly after launch.
    pub(super) fn start_interrupted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.engine.interrupted_turns() {
            Ok(turns) => {
                self.interrupted = turns
                    .into_iter()
                    .map(|turn| (turn.thread_id.clone(), turn))
                    .collect();
            }
            Err(error) => log::warn!("couldn't read the interrupted turns: {error}"),
        }
        if self.interrupted.is_empty() || !self.settings.continue_interrupted_turns {
            return;
        }
        for turn in self.continued_by_itself() {
            self.engine.set_continuing(&turn.thread_id, true);
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(AUTO_CONTINUE_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.continue_all_interrupted(window, cx);
            });
        })
        .detach();
    }

    /// The turns continued at launch; the others keep their Continue card.
    fn continued_by_itself(&self) -> Vec<InterruptedTurn> {
        let mut turns: Vec<InterruptedTurn> = self.interrupted.values().cloned().collect();
        // The most recent first.
        turns.sort_by_key(|turn| std::cmp::Reverse(turn.interrupted_at));
        turns.retain(|turn| self.engine.resumes_by_itself(turn));
        turns.truncate(AUTO_CONTINUE_MAX);
        turns
    }

    fn continue_all_interrupted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut continued = 0;
        for turn in self.continued_by_itself() {
            if self.continue_interrupted(&turn.thread_id, true, window, cx) {
                continued += 1;
            } else {
                self.engine.set_continuing(&turn.thread_id, false);
            }
        }
        let left = self.interrupted.len().saturating_sub(continued);
        if continued > 0 {
            let mut text = match continued {
                1 => "Continued 1 chat that was cut off when Perihelion closed.".to_string(),
                n => format!("Continued {n} chats that were cut off when Perihelion closed."),
            };
            if left > 0 {
                text.push_str(&format!(" {left} more wait for Continue in their chat."));
            }
            self.notice = Some(text.into());
        }
        cx.notify();
    }

    /// Continues `thread_id`'s interrupted turn with the agent that ran it.
    /// Returns whether the turn started.
    pub(super) fn continue_interrupted(
        &mut self,
        thread_id: &ThreadId,
        by_itself: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(turn) = self.interrupted.get(thread_id).cloned() else {
            return false;
        };
        if self.thread_busy(thread_id) {
            return false;
        }
        let Some(thread) = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == *thread_id)
            .cloned()
        else {
            self.interrupted.remove(thread_id);
            return false;
        };
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return false;
        };
        // Old interruption records contain only a provider name. Trust the
        // originating run's session, never guess terminal or the active login.
        let store = self.engine.store();
        let hint = store
            .list_runs(thread_id)
            .ok()
            .and_then(|runs| runs.into_iter().find(|run| run.id == turn.run_id))
            .and_then(|run| store.get_session(&run.session_id).ok().flatten())
            .map(|session| (session.provider_scope(), session.model));
        let Some((choice, model)) =
            hint.and_then(|hint| self.agent_for(&thread.project_id, Some(hint)))
        else {
            self.notice =
                Some("No agent is available to continue. Pick one in the composer.".into());
            cx.notify();
            return false;
        };
        let target = TurnTarget {
            thread_id: thread_id.clone(),
            workdir,
            model,
            options: Vec::new(),
        };
        let prompt = continue_prompt(&turn);
        let prompt = if by_itself {
            TurnMessage::CarryOn(prompt)
        } else {
            TurnMessage::Text(prompt)
        };
        let started = self.launch_turn(target, choice, prompt, Vec::new(), window, cx);
        if started {
            self.interrupted.remove(thread_id);
        }
        started
    }

    /// `/continue`: continues the open chat's interrupted turn.
    pub(super) fn slash_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        if !self.interrupted.contains_key(&id) {
            self.notice =
                Some("This chat has no turn that was cut off when Perihelion closed.".into());
            return;
        }
        self.continue_interrupted(&id, false, window, cx);
    }

    /// Forgets the open chat's interrupted turn.
    fn dismiss_interrupted(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        self.interrupted.remove(&id);
        if let Err(error) = self.engine.forget_interrupted_turn(&id) {
            log::warn!("couldn't forget the interrupted turn of {id}: {error}");
        }
        cx.notify();
    }

    /// The card above the composer while the open chat has a turn that
    /// Perihelion's closing cut off.
    pub(super) fn render_interrupted(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let turn = self.interrupted.get(&open.thread.id)?;
        if open.running.is_some() || self.preparing.contains(&open.thread.id) {
            return None;
        }
        let palette = theme::palette(cx);
        let request = turn
            .request
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string();
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_xs()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(palette.warning.opacity(0.35))
                .bg(palette.warning_surface)
                .child(
                    Icon::new(IconName::Clock)
                        .xsmall()
                        .text_color(palette.warning),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .child("The last turn stopped when Perihelion closed."),
                        )
                        .when(!request.is_empty(), |el| {
                            el.child(
                                div()
                                    .truncate()
                                    .text_color(palette.text_secondary)
                                    .child(request),
                            )
                        }),
                )
                .child(
                    Button::new("interrupted-continue")
                        .ghost()
                        .xsmall()
                        .label("Continue")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(id) = this.open.as_ref().map(|open| open.thread.id.clone())
                            {
                                this.continue_interrupted(&id, false, window, cx);
                            }
                        })),
                )
                .child(
                    Button::new("interrupted-dismiss")
                        .ghost()
                        .xsmall()
                        .label("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| this.dismiss_interrupted(cx))),
                )
                .into_any_element(),
        )
    }
}
