//! Carrying on by itself after a usage or rate limit stopped a turn.

use super::*;
use perihelion_core::TimestampMs;
use perihelion_engine::resume_at;

/// The message sent once the limit lifts.
pub(super) const RESUME_PROMPT: &str =
    "Continue where you left off. The usage limit that stopped you has reset.";

/// A chat stopped on a limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingResume {
    /// When Perihelion sends the message; `None` while it waits for the user.
    pub at: Option<TimestampMs>,
    /// When the provider said the limit lifts, if it said.
    pub resets_at: Option<TimestampMs>,
    /// The retry wait used so far, when the provider gave no reset time.
    pub retry: usize,
    /// Stops that followed each other with no finished turn between them.
    pub tries: usize,
    /// What the agent said, for the card.
    pub message: String,
    /// The message went into the queue; the card hides.
    pub fired: bool,
}

/// Tries in a row before Perihelion leaves it to the user: a provider that keeps
/// naming a short wait would otherwise be asked for ever.
const MAX_TRIES: usize = 6;

/// The longest the timer sleeps before it looks at the wall clock again, which
/// runs on while the machine sleeps.
const CLOCK_CHECK_MS: u64 = 30_000;

/// How long the timer sleeps next: never past a look at the wall clock, and
/// not at all once the time has come.
fn next_step(left: u64, now: TimestampMs, at: TimestampMs) -> Option<u64> {
    (left > 0 && now < at).then(|| left.min(CLOCK_CHECK_MS))
}

/// The retry wait a new stop starts from: the next one when the try Perihelion
/// just made came back without a reset time, else the first.
fn next_retry(previous: Option<&PendingResume>) -> usize {
    previous
        .filter(|previous| previous.fired && previous.resets_at.is_none())
        .map_or(0, |previous| previous.retry + 1)
}

/// "in 3 minutes", "in about 2 hours", for the card.
pub(super) fn wait_label(ms: i64) -> String {
    let minutes = (ms.max(0) + 59_999) / 60_000;
    match minutes {
        0 | 1 => "in a minute".to_string(),
        2..=89 => format!("in {minutes} minutes"),
        _ => format!("in about {} hours", (minutes + 30) / 60),
    }
}

impl Workspace {
    /// After a turn ends: notes a stop on a limit, and plans the resume when
    /// the setting asks for it. Returns whether it did stop on one, so the
    /// after-turn check can skip it.
    pub(super) fn handle_usage_limit(
        &mut self,
        thread_id: &ThreadId,
        scheduled: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let hit = match self.engine.usage_limit_hit(thread_id) {
            Ok(hit) => hit,
            Err(error) => {
                log::warn!("couldn't read the turn for a usage limit: {error}");
                None
            }
        };
        self.note_provider_limit(thread_id, hit.as_ref());
        let Some(hit) = hit else {
            // A try that failed before it could work is offered again.
            let failed = matches!(
                self.engine.store().latest_run(thread_id),
                Ok(Some(run)) if run.status == perihelion_core::RunStatus::Failed
            );
            if failed && self.resume_failed(thread_id, cx) {
                return true;
            }
            // A turn that got through ends the retries. A scheduled run is not
            // the turn the user waits to see continued.
            if !(scheduled && self.resumes.get(thread_id).is_some_and(|r| !r.fired)) {
                self.resumes.remove(thread_id);
            }
            return false;
        };
        // Waiting follow-ups would only hit the same limit.
        self.queue.pause(thread_id.clone());
        let now = now_ms();
        let resets_at = hit.resets_at.filter(|at| *at > now);
        let retry = next_retry(self.resumes.get(thread_id));
        let tries = self
            .resumes
            .get(thread_id)
            .filter(|previous| previous.fired)
            .map_or(0, |previous| previous.tries + 1);
        let at = (self.settings.resume_after_limit && tries < MAX_TRIES)
            .then(|| resume_at(resets_at, now, retry))
            .flatten();
        self.resumes.insert(
            thread_id.clone(),
            PendingResume {
                at: None,
                resets_at,
                retry,
                tries,
                message: hit.message,
                fired: false,
            },
        );
        if self.settings.snooze_until_limit_reset
            && let Some(resets_at) = resets_at
        {
            match self
                .engine
                .snooze_thread(thread_id.as_str(), Some(resets_at))
            {
                Ok(settings) => self.settings = settings,
                Err(error) => self.fail("Couldn't snooze the thread", error),
            }
        }
        let said = match at {
            Some(at) => {
                self.schedule_resume(thread_id, at, cx);
                format!(
                    "hit a usage limit; Perihelion continues {}",
                    wait_label(at - now)
                )
            }
            None => "stopped on a usage limit".to_owned(),
        };
        self.notify_thread(thread_id, NoticeKind::Failed, &said, cx);
        cx.notify();
        true
    }

    /// Plans the resume of a stopped chat at `at`.
    pub(super) fn schedule_resume(
        &mut self,
        thread_id: &ThreadId,
        at: TimestampMs,
        cx: &mut Context<Self>,
    ) {
        let Some(resume) = self.resumes.get_mut(thread_id) else {
            return;
        };
        resume.at = Some(at);
        self.engine.set_continuing(thread_id, true);
        let delay = (at - now_ms()).max(0) as u64;
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let mut left = delay;
            while let Some(step) = next_step(left, now_ms(), at) {
                cx.background_executor()
                    .timer(Duration::from_millis(step))
                    .await;
                left -= step;
            }
            let _ = this.update(cx, |this, cx| this.resume_after_limit(&id, Some(at), cx));
        })
        .detach();
        cx.notify();
    }

    /// Sends the resume message now, or when `planned` is given, only if
    /// that plan still stands (not cancelled or replaced).
    pub(super) fn resume_after_limit(
        &mut self,
        thread_id: &ThreadId,
        planned: Option<TimestampMs>,
        cx: &mut Context<Self>,
    ) {
        let Some(resume) = self.resumes.get_mut(thread_id) else {
            return;
        };
        let by_itself = planned.is_some();
        if resume.fired || planned.is_some_and(|at| resume.at != Some(at)) {
            return;
        }
        resume.fired = true;
        // Starting a turn needs the window, which a timer does not have.
        let handle = self.window_handle;
        let this = cx.entity();
        let id = thread_id.clone();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| this.send_resume(&id, by_itself, window, cx))
            });
        });
        cx.notify();
    }

    /// Starts the resume turn with the chat's own agent, account, model and
    /// modes, on screen or not.
    fn send_resume(
        &mut self,
        thread_id: &ThreadId,
        by_itself: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A turn of the user's own got there first.
        if self.thread_busy(thread_id) {
            return;
        }
        let started = self.resume_turn(thread_id).is_some_and(|(target, choice)| {
            let prompt = RESUME_PROMPT.to_owned();
            let prompt = if by_itself {
                TurnMessage::CarryOn(prompt)
            } else {
                TurnMessage::Text(prompt)
            };
            self.launch_turn(target, choice, prompt, Vec::new(), window, cx)
        });
        if started {
            // Follow-ups held by the limit go after this turn.
            self.queue.resume(thread_id);
        } else {
            self.resume_failed(thread_id, cx);
        }
        cx.notify();
    }

    /// The try that was on its way did not start: the card comes back with
    /// "Resume now" and what waits behind it keeps waiting. False when none was.
    pub(super) fn resume_failed(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) -> bool {
        let Some(resume) = self.resumes.get_mut(thread_id).filter(|r| r.fired) else {
            return false;
        };
        resume.fired = false;
        resume.at = None;
        self.engine.set_continuing(thread_id, false);
        self.queue.pause(thread_id.clone());
        self.notify_thread(
            thread_id,
            NoticeKind::Failed,
            "couldn't continue after its usage limit",
            cx,
        );
        cx.notify();
        true
    }

    /// Where the resume turn runs and with what; `None` when the chat or the
    /// agent it ran on is not there to use.
    fn resume_turn(&self, thread_id: &ThreadId) -> Option<(TurnTarget, AgentChoice)> {
        let run = self.last_runs.get(thread_id)?;
        let thread = self.engine.store().get_thread(thread_id).ok()??;
        let workdir = self.engine.workdir(&thread).ok()?;
        let off = self.engine.providers_off(&thread.project_id).ok()?;
        let agents = self.agents_for(&thread.project_id);
        let choice = agents.iter().find(|agent| {
            agent.provider_scope() == run.scope
                && composer_pick_allowed(&self.engine, agent)
                && !off.contains(&agent.provider)
        })?;
        // Effort and the like may have been changed since the stop.
        let options = self
            .saved_chat_pick(thread_id)
            .filter(|pick| pick.agent_id == run.scope)
            .map_or_else(
                || run.options.clone(),
                |pick| pick.options.into_iter().collect(),
            );
        let target = TurnTarget {
            thread_id: thread_id.clone(),
            workdir,
            model: run.model.clone(),
            options,
        };
        Some((target, choice.clone()))
    }

    /// Another agent, account or model was picked for the open chat: its
    /// planned resume is not what the user wants any more.
    pub(super) fn drop_resume(&mut self) {
        if let Some(open) = &self.open {
            self.engine.set_continuing(&open.thread.id, false);
            self.resumes.remove(&open.thread.id);
        }
    }

    /// Drops the planned resume of a chat; "Resume now" stays.
    pub(super) fn cancel_resume(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if let Some(resume) = self.resumes.get_mut(thread_id) {
            resume.at = None;
        }
        self.engine.set_continuing(thread_id, false);
        cx.notify();
    }

    /// The card above the composer while the open chat is stopped on a limit.
    pub(super) fn render_resume(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let resume = self.resumes.get(&open.thread.id)?;
        if resume.fired || open.running.is_some() {
            return None;
        }
        let palette = theme::palette(cx);
        let now = now_ms();
        let resets_at = resume.resets_at.filter(|at| *at > now);
        let text = match (resume.at, resets_at, resume.resets_at) {
            (None, _, _) if resume.tries >= MAX_TRIES => {
                format!("Perihelion tried {MAX_TRIES} times; resume it yourself")
            }
            (Some(at), _, Some(_)) => format!("Resumes {}", wait_label(at - now)),
            (Some(at), _, None) => format!("Retries {}", wait_label(at - now)),
            (None, Some(reset), _) => format!("Resets {}", wait_label(reset - now)),
            (None, None, Some(_)) => "The limit has reset".to_owned(),
            (None, None, None) => "Reset time unavailable; retry manually".to_owned(),
        };
        let id = open.thread.id.clone();
        let button = |name: &'static str, label: &'static str| {
            Button::new(name).ghost().xsmall().label(label)
        };
        let mut actions = vec![button("resume-now", "Resume now").on_click(cx.listener({
            let id = id.clone();
            move |this, _, _, cx| this.resume_after_limit(&id, None, cx)
        }))];
        if resume.at.is_some() {
            actions.push(
                button("resume-cancel", "Cancel auto-resume").on_click(cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.cancel_resume(&id, cx)
                })),
            );
        } else if let Some(reset) = resets_at {
            actions.push(
                button("resume-at-reset", "Resume at reset").on_click(cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| {
                        if let Some(at) = resume_at(Some(reset), now_ms(), 0) {
                            this.schedule_resume(&id, at, cx);
                        }
                    }
                })),
            );
        }
        if let Some(reset) = resets_at {
            let snoozed = self
                .settings
                .snooze_marks
                .get(id.as_str())
                .is_some_and(|mark| mark.until == Some(reset));
            actions.push(if snoozed {
                button("resume-wake", "Wake now")
                    .on_click(cx.listener(move |this, _, _, cx| this.wake_thread(&id, cx)))
            } else {
                button("resume-snooze", "Snooze until reset").on_click(
                    cx.listener(move |this, _, _, cx| this.snooze_thread(&id, Some(reset), cx)),
                )
            });
        }
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .flex_wrap()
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
                        .min_w(px(200.))
                        .child(
                            div()
                                .truncate()
                                .child(format!("Usage limit reached. {text}.")),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_color(palette.text_secondary)
                                .child(resume.message.clone()),
                        ),
                )
                .children(actions)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_try_that_came_back_without_a_reset_time_moves_to_the_next_wait() {
        let mut pending = PendingResume {
            at: None,
            resets_at: None,
            retry: 1,
            tries: 0,
            message: String::new(),
            fired: true,
        };
        assert_eq!(next_retry(None), 0);
        assert_eq!(next_retry(Some(&pending)), 2);
        pending.resets_at = Some(1);
        assert_eq!(next_retry(Some(&pending)), 0);
        pending.resets_at = None;
        pending.fired = false;
        assert_eq!(next_retry(Some(&pending)), 0);
    }

    #[test]
    fn the_timer_fires_once_the_wall_clock_is_there_whatever_it_had_left() {
        assert_eq!(next_step(600_000, 0, 600_000), Some(CLOCK_CHECK_MS));
        assert_eq!(next_step(5_000, 0, 5_000), Some(5_000));
        // The machine slept past it.
        assert_eq!(next_step(600_000, 600_000, 600_000), None);
        assert_eq!(next_step(0, 0, 600_000), None);
    }

    #[test]
    fn waits_read_plainly() {
        assert_eq!(wait_label(0), "in a minute");
        assert_eq!(wait_label(61_000), "in 2 minutes");
        assert_eq!(wait_label(45 * 60_000), "in 45 minutes");
        assert_eq!(wait_label(2 * 3_600_000), "in about 2 hours");
    }

    #[gpui_kit::test]
    fn a_planned_resume_counts_as_still_working(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::AppContext as _;
        use perihelion_engine::ChatProgress;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["Child"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let chat = &ids[0];
                let engine = this.engine.clone();
                let working = || engine.chat_progress(chat).unwrap() == ChatProgress::Working;
                this.resumes.insert(
                    chat.clone(),
                    PendingResume {
                        at: None,
                        resets_at: None,
                        retry: 0,
                        tries: 0,
                        message: String::new(),
                        fired: false,
                    },
                );
                assert!(!working(), "it waits for the user");
                this.schedule_resume(chat, now_ms() + 60_000, cx);
                assert!(working());
                this.cancel_resume(chat, cx);
                assert!(!working());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_message_of_the_users_own_ends_the_planned_resume_at_once(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::memory_window;
        use gpui_kit::AppContext as _;
        use perihelion_engine::ChatProgress;

        let (owner, window, ids, _dirs) = memory_window(cx, &["Child"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let chat = ids[0].clone();
                this.resumes.insert(
                    chat.clone(),
                    PendingResume {
                        at: None,
                        resets_at: None,
                        retry: 0,
                        tries: 0,
                        message: String::new(),
                        fired: false,
                    },
                );
                this.schedule_resume(&chat, now_ms() + 60_000, cx);
                let mut choice = this.agents[0].clone();
                (choice.enabled, choice.available, choice.needs_account) = (true, true, false);
                let target = TurnTarget {
                    thread_id: chat.clone(),
                    workdir: this
                        .engine
                        .workdir(&this.engine.thread_view(&chat).unwrap().thread)
                        .unwrap(),
                    model: None,
                    options: Vec::new(),
                };
                // Checked before the turn begins, which may still fail.
                assert!(this.launch_turn(
                    target,
                    choice,
                    TurnMessage::Typed("go".into()),
                    Vec::new(),
                    window,
                    cx
                ));
                assert!(!this.resumes.contains_key(&chat));
                assert_ne!(
                    this.engine.chat_progress(&chat).unwrap(),
                    ChatProgress::Working
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_stopped_chat_is_not_carried_on_by_the_app(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::AppContext as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["Child", "Other"]);
        // One chat is on screen, one is not.
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                for chat in ids.clone() {
                    this.resumes.insert(
                        chat.clone(),
                        PendingResume {
                            at: None,
                            resets_at: None,
                            retry: 0,
                            tries: 0,
                            message: String::new(),
                            fired: false,
                        },
                    );
                    this.schedule_resume(&chat, now_ms() + 60_000, cx);
                    this.interrupted.insert(
                        chat.clone(),
                        perihelion_engine::InterruptedTurn {
                            thread_id: chat.clone(),
                            run_id: perihelion_core::RunId::generate(),
                            request: "work".into(),
                            provider: "claude".into(),
                            model: String::new(),
                            interrupted_at: 1,
                            recoveries: 0,
                            awaiting_approval: false,
                        },
                    );
                    this.stop_chat_turn(&chat, cx);
                    assert!(!this.interrupted.contains_key(&chat));
                    // "Resume now" stays.
                    assert!(this.resumes[&chat].at.is_none());
                }
            });
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_secs(600));
        cx.run_until_parked();
        cx.update(|app| {
            let resumes = &owner.read(app).resumes;
            assert!(ids.iter().all(|chat| !resumes[chat].fired));
        });
    }
}
