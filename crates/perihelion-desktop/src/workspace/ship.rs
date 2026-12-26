//! Ship it: takes a worktree chat from "done" to "merged". Perihelion commits
//! and pushes, opens the pull request, sends failing checks back to the
//! chat's agent, and review comments from the repository's team, and
//! squash-merges once they pass (see
//! [`perihelion_engine::ShipStep`]). Started from `/ship` or the pull request
//! panel; `/ship stop` ends it.

use perihelion_engine::ShipStep;

use super::ci::session_hint;
use super::*;

/// How often shipping chats are looked at.
const SHIP_WATCH_SECS: u64 = 20;

impl Workspace {
    /// Starts the background loop that moves every shipping chat along. It
    /// runs while the window lives.
    pub(super) fn start_ship_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(SHIP_WATCH_SECS))
                    .await;
                let Ok(candidates) = this.update(cx, |this, _| {
                    let candidates = this.ship_candidates();
                    this.ship_waiting.retain(|id| candidates.contains(id));
                    candidates
                }) else {
                    break;
                };
                if candidates.is_empty() {
                    continue;
                }
                if this
                    .update_in(cx, |this, window, cx| {
                        for thread_id in candidates {
                            this.ship_step(thread_id, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Idle chats with a worktree of their own; the engine skips those that
    /// aren't shipping.
    fn ship_candidates(&self) -> Vec<ThreadId> {
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .filter(|thread| thread.worktree_path.is_some())
            .filter(|thread| !self.thread_busy(&thread.id))
            .filter(|thread| self.engine.shipping(&thread.id).unwrap_or(false))
            .map(|thread| thread.id.clone())
            .collect()
    }

    /// Asks before shipping the open chat, since shipping ends in a merge.
    pub(super) fn confirm_ship(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            self.notice = Some("Open a chat to ship it.".into());
            return;
        };
        if open.thread.worktree_path.is_none() {
            self.notice = Some(
                "Ship it needs a chat with its own worktree. Start one with New chat (Worktree)."
                    .into(),
            );
            return;
        }
        let thread_id = open.thread.id.clone();
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let thread_id = thread_id.clone();
            alert
                .title("Ship this chat?")
                .description(
                    "Perihelion commits what the agent left, pushes the branch and opens a pull \
                     request. Failing checks go back to the agent, at most 3 times, and so do \
                     review comments from the repository's team and merge conflicts with the \
                     base branch. When the checks pass and no review blocks it, Perihelion \
                     squash-merges the pull request.",
                )
                .confirm()
                .ok_text("Ship it")
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.start_shipping(thread_id.clone(), window, cx)
                    });
                    true
                })
        });
    }

    /// Starts shipping `thread_id` and takes the first step now.
    fn start_shipping(&mut self, thread_id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.engine.start_ship(&thread_id) {
            self.fail("Couldn't ship", error);
            cx.notify();
            return;
        }
        self.notice =
            Some("Shipping. Perihelion checks this chat's pull request every 20 seconds.".into());
        self.refresh_ship_status(cx);
        if !self.thread_busy(&thread_id) {
            self.ship_step(thread_id, window, cx);
        }
        cx.notify();
    }

    /// Stops shipping the open chat.
    pub(super) fn stop_shipping(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        match self.engine.stop_ship(&open.thread.id) {
            Ok(()) => self.notice = Some("Stopped shipping. The pull request stays open.".into()),
            Err(error) => self.fail("Couldn't stop shipping", error),
        }
        self.refresh_ship_status(cx);
        cx.notify();
    }

    /// `/ship` starts, `/ship stop` stops.
    pub(super) fn slash_ship(&mut self, args: &str, window: &mut Window, cx: &mut Context<Self>) {
        match args.trim().to_lowercase().as_str() {
            "" => self.confirm_ship(window, cx),
            "stop" | "off" | "cancel" => self.stop_shipping(cx),
            _ => self.notice = Some("Use /ship to ship this chat, or /ship stop.".into()),
        }
    }

    /// Takes one step for `thread_id` off the UI thread and acts on it.
    fn ship_step(&mut self, thread_id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let found = cx
                .background_spawn(async move {
                    let step = engine.ship_step(&id);
                    let hint = session_hint(&engine, &id);
                    (step, hint)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match found {
                    (Ok(step), hint) => this.apply_ship_step(&thread_id, step, hint, window, cx),
                    (Err(error), _) => log::debug!("ship step of {thread_id}: {error}"),
                }
                this.refresh_ship_status(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_ship_step(
        &mut self,
        thread_id: &ThreadId,
        step: ShipStep,
        hint: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.thread_title(thread_id);
        if matches!(&step, ShipStep::Waiting(note) if perihelion_engine::waits_on_checks(note)) {
            self.ship_waiting.insert(thread_id.clone());
        } else {
            self.ship_waiting.remove(thread_id);
        }
        match step {
            ShipStep::Off | ShipStep::Waiting(_) => {}
            ShipStep::Progress(note) => {
                self.notice = Some(format!("Shipping \u{201c}{title}\u{201d}: {note}").into());
            }
            ShipStep::Fix {
                pr_number,
                signature,
                prompt,
            } => {
                if self.send_ship_fix(thread_id, prompt, hint, window, cx) {
                    if let Err(error) = self.engine.record_ship_fix_sent(thread_id, &signature) {
                        log::warn!("couldn't record the ship fix for {thread_id}: {error}");
                    }
                    self.notice = Some(
                        format!(
                            "Checks failed on PR #{pr_number}. Sent the failing log to \
                             \u{201c}{title}\u{201d}."
                        )
                        .into(),
                    );
                }
            }
            ShipStep::Feedback {
                pr_number,
                ids,
                prompt,
            } => {
                if self.send_ship_fix(thread_id, prompt, hint, window, cx) {
                    if let Err(error) = self.engine.record_ship_feedback_sent(thread_id, &ids) {
                        log::warn!("couldn't record the review comments for {thread_id}: {error}");
                    }
                    self.notice = Some(
                        format!(
                            "New review comments on PR #{pr_number}. Sent them to \
                             \u{201c}{title}\u{201d}."
                        )
                        .into(),
                    );
                }
            }
            ShipStep::Conflicts { pr_number, prompt } => {
                if self.send_ship_fix(thread_id, prompt, hint, window, cx) {
                    if let Err(error) = self.engine.record_ship_conflicts_sent(thread_id) {
                        log::warn!("couldn't record the ship conflicts for {thread_id}: {error}");
                    }
                    self.notice = Some(
                        format!(
                            "PR #{pr_number} conflicts with its base branch. Sent the conflicts \
                             to \u{201c}{title}\u{201d}."
                        )
                        .into(),
                    );
                }
            }
            ShipStep::Merged { pr_number, .. } => {
                self.notify_thread(
                    thread_id,
                    NoticeKind::Completed,
                    &format!("shipped: PR #{pr_number} merged"),
                    cx,
                );
                self.notice = Some(
                    format!("Shipped \u{201c}{title}\u{201d}: PR #{pr_number} merged.").into(),
                );
                self.reload_projects();
            }
            ShipStep::Stopped(why) => {
                self.notify_thread(
                    thread_id,
                    NoticeKind::Failed,
                    "stopped shipping and needs you",
                    cx,
                );
                self.notice =
                    Some(format!("Stopped shipping \u{201c}{title}\u{201d}: {why}").into());
            }
        }
    }

    /// Starts a turn with `prompt` on `thread_id` with the agent it last
    /// used. False when a turn started there meanwhile or no agent can take it.
    fn send_ship_fix(
        &mut self,
        thread_id: &ThreadId,
        prompt: String,
        hint: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
            return false;
        };
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return false;
        };
        let Some((choice, model)) = self.agent_for(&thread.project_id, hint) else {
            return false;
        };
        let target = TurnTarget {
            thread_id: thread_id.clone(),
            workdir,
            model,
            options: Vec::new(),
        };
        self.launch_turn(target, choice, prompt, Vec::new(), window, cx)
    }

    pub(super) fn thread_title(&self, thread_id: &ThreadId) -> String {
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == *thread_id)
            .map(|thread| thread.title.clone())
            .unwrap_or_else(|| UNTITLED.to_owned())
    }

    /// Shows the open chat's shipping state in the pull request panel.
    pub(super) fn refresh_ship_status(&self, cx: &mut Context<Self>) {
        let Some((view, _)) = &self.pr_view else {
            return;
        };
        let state = self.ship_status();
        view.update(cx, |view, cx| view.set_ship(state, cx));
    }

    /// `(shipping, note)` for the open chat; `None` hides the Ship it button
    /// (no worktree of its own).
    pub(super) fn ship_status(&self) -> Option<(bool, SharedString)> {
        let open = self.open.as_ref()?;
        open.thread.worktree_path.as_ref()?;
        let state = self.engine.ship_state(&open.thread.id).ok().flatten();
        Some(match state {
            Some(state) => (state.active, state.note.into()),
            None => (false, SharedString::default()),
        })
    }
}
