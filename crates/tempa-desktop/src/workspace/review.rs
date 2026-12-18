//! Review comments: brings the comments people leave on a chat's pull
//! request back to the chat's agent, by hand ("Send to agent" in the pull
//! request panel) or on its own with auto-send on (see
//! [`tempa_engine::Engine::watch_review`]). Ship it sends them itself.

use tempa_engine::FeedbackBatch;

use super::ci::SessionHint;
use super::*;

impl Workspace {
    /// The auto-send switch of the pull request panel: `None` hides it, for
    /// a chat that shares the project checkout.
    pub(super) fn auto_send_state(&self) -> Option<bool> {
        let open = self.open.as_ref()?;
        open.thread.worktree_path.as_ref()?;
        Some(
            self.engine
                .review_autosend_enabled(&open.thread.id)
                .unwrap_or(false),
        )
    }

    /// Turns auto-send of review comments on or off for the open chat.
    pub(super) fn set_auto_send(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let result = self.engine.set_review_autosend(&open.thread.id, enabled);
        let shown = self.auto_send_state();
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.set_auto_send(shown, cx);
                match &result {
                    Ok(()) if enabled => view.set_status(
                        false,
                        "Auto-send is on. Tempa looks for new review comments every 2 minutes \
                         while the app is open.",
                        cx,
                    ),
                    Ok(()) => view.set_status(false, "Auto-send is off.", cx),
                    Err(error) => {
                        view.set_status(true, format!("Couldn't change auto-send: {error}"), cx)
                    }
                }
            });
        }
        cx.notify();
    }

    /// "Send to agent": sends the review comments of the open chat's pull
    /// request that weren't sent yet, now or behind the running turn.
    pub(super) fn send_review_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let engine = self.engine.clone();
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.set_status(false, "Reading the review comments\u{2026}", cx)
            });
        }
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx
                .background_spawn(async move { engine.review_feedback_now(&id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let still_open = this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread_id);
                let message = match result {
                    Ok(Some(batch)) if still_open => {
                        let running = this.open.as_ref().is_some_and(|o| o.running.is_some());
                        let sent = if running || this.preparing.contains(&thread_id) {
                            this.queue_follow_up(
                                thread_id.clone(),
                                batch.prompt.clone(),
                                window,
                                cx,
                            );
                            true
                        } else {
                            this.start_turn(batch.prompt.clone(), Vec::new(), window, cx)
                        };
                        if sent {
                            if let Err(error) =
                                this.engine.record_feedback_sent(&thread_id, &batch.ids)
                            {
                                log::warn!("couldn't record the review comments sent: {error}");
                            }
                            this.panel = Panel::Chat;
                            None
                        } else {
                            Some((
                                true,
                                "No agent could take the comments. Pick one in the composer."
                                    .to_string(),
                            ))
                        }
                    }
                    Ok(Some(_)) => None,
                    Ok(None) => Some((
                        false,
                        "Every review comment was already sent to the agent.".to_string(),
                    )),
                    Err(error) => Some((true, format!("Couldn't read the comments: {error}"))),
                };
                if let (Some((is_error, text)), Some((view, _))) = (message, &this.pr_view) {
                    view.update(cx, |view, cx| view.set_status(is_error, text, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a turn with the new review comments of `batch` on `thread_id`,
    /// unless a turn started there in the meantime (the next round retries).
    pub(super) fn deliver_review(
        &mut self,
        thread_id: &ThreadId,
        batch: FeedbackBatch,
        hint: SessionHint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.thread_busy(thread_id) {
            return;
        }
        let Some(thread) = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == *thread_id)
            .cloned()
        else {
            return;
        };
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return;
        };
        let Some((choice, model)) = self.agent_for(hint) else {
            return;
        };
        let target = TurnTarget {
            thread_id: thread_id.clone(),
            workdir,
            model,
            options: Vec::new(),
        };
        if !self.launch_turn(target, choice, batch.prompt.clone(), Vec::new(), window, cx) {
            return;
        }
        if let Err(error) = self.engine.record_feedback_sent(thread_id, &batch.ids) {
            log::warn!("couldn't record the review comments sent to {thread_id}: {error}");
        }
        self.notify_thread(
            thread_id,
            "got review comments; Tempa sent them to the agent",
            cx,
        );
        self.notice = Some(
            format!(
                "New review comments on PR #{}. Sent them to \u{201c}{}\u{201d}.",
                batch.pr_number, thread.title
            )
            .into(),
        );
    }
}
