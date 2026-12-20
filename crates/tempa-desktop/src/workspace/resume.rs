//! Carrying on by itself after a usage or rate limit stopped a turn.

use super::*;
use tempa_core::TimestampMs;

/// The message sent once the limit lifts.
pub(super) const RESUME_PROMPT: &str =
    "Continue where you left off. The usage limit that stopped you has reset.";
/// Wait when the provider gave no reset time; doubles on each retry.
const FIRST_WAIT_MS: i64 = 15 * 60_000;
/// Longest wait between tries.
const MAX_WAIT_MS: i64 = 2 * 60 * 60_000;
/// Margin after a stated reset time, for clocks that disagree a little.
const RESET_MARGIN_MS: i64 = 60_000;
/// Tries before Tempa leaves it to the user.
pub(super) const MAX_RESUMES: u32 = 6;

/// A thread waiting to continue after a limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingResume {
    /// When Tempa sends the message.
    pub at: TimestampMs,
    /// Tries so far, from 0.
    pub attempt: u32,
    /// What the agent said, for the card.
    pub message: String,
    /// The message went into the queue; the card hides.
    pub fired: bool,
}

/// How long to wait before try number `attempt` (from 0).
pub(super) fn resume_delay(resets_at: Option<TimestampMs>, now: TimestampMs, attempt: u32) -> i64 {
    match resets_at {
        Some(at) => (at - now).max(0) + RESET_MARGIN_MS,
        None => FIRST_WAIT_MS
            .saturating_mul(1_i64 << attempt.min(16))
            .min(MAX_WAIT_MS),
    }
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
    /// After a turn ends: plans a resume when it stopped on a limit. Returns
    /// whether it did stop on one, so the after-turn check can skip it.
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
        if !self.settings.resume_after_limit {
            self.notify_thread(
                thread_id,
                NoticeKind::Failed,
                "stopped on a usage limit",
                cx,
            );
            return true;
        }
        let attempt = self
            .resumes
            .get(thread_id)
            .map_or(0, |previous| previous.attempt + 1);
        if attempt >= MAX_RESUMES {
            self.resumes.remove(thread_id);
            self.notify_thread(
                thread_id,
                NoticeKind::Failed,
                "is still stopped on a usage limit",
                cx,
            );
            self.notice = Some(
                format!(
                    "Tempa tried to continue {MAX_RESUMES} times; the limit hasn't lifted yet."
                )
                .into(),
            );
            cx.notify();
            return true;
        }
        let now = now_ms();
        let delay = resume_delay(hit.resets_at, now, attempt);
        let at = now + delay;
        self.resumes.insert(
            thread_id.clone(),
            PendingResume {
                at,
                attempt,
                message: hit.message,
                fired: false,
            },
        );
        self.notify_thread(
            thread_id,
            NoticeKind::Other,
            &format!("hit a usage limit; Tempa continues {}", wait_label(delay)),
            cx,
        );
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay as u64))
                .await;
            let _ = this.update(cx, |this, cx| this.resume_after_limit(&id, Some(at), cx));
        })
        .detach();
        cx.notify();
        true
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
        if resume.fired || planned.is_some_and(|at| at != resume.at) {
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

    /// Drops the planned resume for the open thread.
    pub(super) fn cancel_resume(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            self.resumes.remove(&open.thread.id);
        }
        cx.notify();
    }

    /// The card above the composer while the open thread waits on a limit.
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
        let when = wait_label(resume.at - now_ms());
        let text = format!("Stopped on a usage limit. Tempa continues {when}.");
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
                        .child(div().truncate().child(text))
                        .child(
                            div()
                                .truncate()
                                .text_color(palette.text_secondary)
                                .child(resume.message.clone()),
                        ),
                )
                .child(
                    Button::new("resume-now")
                        .ghost()
                        .xsmall()
                        .label("Continue now")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(id) = this.open.as_ref().map(|open| open.thread.id.clone())
                            {
                                this.resume_after_limit(&id, None, cx);
                            }
                        })),
                )
                .child(
                    Button::new("resume-cancel")
                        .ghost()
                        .xsmall()
                        .label("Don't continue")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_resume(cx))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_follow_the_reset_time_or_back_off() {
        let now = 1_000_000;
        assert_eq!(resume_delay(Some(now + 600_000), now, 0), 660_000);
        assert_eq!(resume_delay(Some(now - 5), now, 3), RESET_MARGIN_MS);
        assert_eq!(resume_delay(None, now, 0), FIRST_WAIT_MS);
        assert_eq!(resume_delay(None, now, 1), 2 * FIRST_WAIT_MS);
        assert_eq!(resume_delay(None, now, 5), MAX_WAIT_MS);
        assert_eq!(resume_delay(None, now, 60), MAX_WAIT_MS);
    }

    #[test]
    fn waits_read_plainly() {
        assert_eq!(wait_label(0), "in a minute");
        assert_eq!(wait_label(61_000), "in 2 minutes");
        assert_eq!(wait_label(45 * 60_000), "in 45 minutes");
        assert_eq!(wait_label(2 * 3_600_000), "in about 2 hours");
    }
}
