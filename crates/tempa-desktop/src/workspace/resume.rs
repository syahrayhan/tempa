//! Carrying on by itself after a usage or rate limit stopped a turn.

use super::*;
use tempa_core::TimestampMs;
use tempa_engine::resume_at;

/// The message sent once the limit lifts.
pub(super) const RESUME_PROMPT: &str =
    "Continue where you left off. The usage limit that stopped you has reset.";

/// A chat stopped on a limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingResume {
    /// When Tempa sends the message; `None` while it waits for the user.
    pub at: Option<TimestampMs>,
    /// When the provider said the limit lifts, if it said.
    pub resets_at: Option<TimestampMs>,
    /// The retry wait used so far, when the provider gave no reset time.
    pub retry: usize,
    /// What the agent said, for the card.
    pub message: String,
    /// The message went into the queue; the card hides.
    pub fired: bool,
}

/// The retry wait a new stop starts from: the next one when the try Tempa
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
        cx: &mut Context<Self>,
    ) -> bool {
        let hit = match self.engine.usage_limit_hit(thread_id) {
            Ok(hit) => hit,
            Err(error) => {
                log::warn!("couldn't read the turn for a usage limit: {error}");
                None
            }
        };
        let Some(hit) = hit else {
            // A turn that got through ends the retries.
            self.resumes.remove(thread_id);
            return false;
        };
        // Waiting follow-ups would only hit the same limit.
        self.queue.pause(thread_id.clone());
        let now = now_ms();
        let resets_at = hit.resets_at.filter(|at| *at > now);
        let retry = next_retry(self.resumes.get(thread_id));
        let at = self
            .settings
            .resume_after_limit
            .then(|| resume_at(resets_at, now, retry))
            .flatten();
        self.resumes.insert(
            thread_id.clone(),
            PendingResume {
                at: None,
                resets_at,
                retry,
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
                    "hit a usage limit; Tempa continues {}",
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
        let delay = (at - now_ms()).max(0) as u64;
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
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
        if resume.fired || planned.is_some_and(|at| resume.at != Some(at)) {
            return;
        }
        resume.fired = true;
        let id = self
            .queue
            .push(thread_id.clone(), RESUME_PROMPT.to_string());
        self.queue.move_to_front(id);
        self.queue.resume(thread_id);
        let on_screen = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id);
        if on_screen {
            self.dispatch_queued_soon(cx);
        } else {
            self.notify_thread(
                thread_id,
                NoticeKind::Other,
                "can continue: its usage limit has reset",
                cx,
            );
        }
        cx.notify();
    }

    /// Drops the planned resume of a chat; "Resume now" stays.
    pub(super) fn cancel_resume(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if let Some(resume) = self.resumes.get_mut(thread_id) {
            resume.at = None;
        }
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
    fn waits_read_plainly() {
        assert_eq!(wait_label(0), "in a minute");
        assert_eq!(wait_label(61_000), "in 2 minutes");
        assert_eq!(wait_label(45 * 60_000), "in 45 minutes");
        assert_eq!(wait_label(2 * 3_600_000), "in about 2 hours");
    }
}
