//! PR watch: sends failing CI logs to the thread that owns the branch
//! (opt-in auto-fix, or "Fix with agent" by hand), and new review comments
//! with auto-send on, and starts threads from issues picked in the pull
//! request panel.

use perihelion_engine::{Background, CiFix, CiWatch, FeedbackBatch, PullNow, WatchWake};
use perihelion_git::IssueInfo;

use super::*;

/// How often the watch looks at the CI of auto-fix threads.
const CI_WATCH_SECS: u64 = 120;

/// Rounds of the watch between two looks for pull requests that ended.
const PR_END_ROUNDS: u32 = 5;

/// The look for ended pull requests, which nobody asked for, and the watched ones
/// wait while the background activity settings pause. Auto-fix and review sends do
/// not: the user turned them on.
fn sweep(unsettled: Vec<ThreadId>, paused: bool) -> Vec<ThreadId> {
    if paused { Vec::new() } else { unsettled }
}

pub(super) type PrOfThread =
    fn(&Engine, &ThreadId) -> perihelion_engine::Result<Option<perihelion_git::PullRequestInfo>>;

/// The provider and model of a thread's active session.
pub(super) type SessionHint = Option<(String, String)>;

/// The pull request that may settle `thread_id` now; asks the host, so it is
/// blocking.
fn ended_pr(
    engine: &Engine,
    thread_id: &ThreadId,
    current_pr: PrOfThread,
) -> perihelion_engine::Result<Option<PullNow>> {
    let own_branch = engine
        .store()
        .get_thread(thread_id)?
        .is_some_and(|thread| thread.worktree_path.is_some());
    // Read first: it links the branch's pull request.
    let branch = if own_branch {
        current_pr(engine, thread_id)?
    } else {
        None
    };
    let branch = branch.as_ref().map(PullNow::from);
    engine.ended_pull_request(thread_id, branch.as_ref())
}

impl Workspace {
    /// Starts the background loop that watches the CI of every thread with
    /// auto-fix on. It runs while the window lives.
    pub(super) fn start_ci_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut round = 0u32;
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(CI_WATCH_SECS))
                    .await;
                round = round.wrapping_add(1);
                let Ok((candidates, unsettled, watched)) = this.update(cx, |this, _| {
                    let unsettled = if round.is_multiple_of(PR_END_ROUNDS) {
                        this.pr_end_candidates()
                    } else {
                        Vec::new()
                    };
                    let candidates = this.ci_watch_candidates();
                    this.ci_waiting.retain(|id| candidates.contains(id));
                    (candidates, unsettled, this.watch_candidates())
                }) else {
                    break;
                };
                if candidates.is_empty() && unsettled.is_empty() && watched.is_empty() {
                    continue;
                }
                let engine = engine.clone();
                let Ok((background, host_power, current_pr)) = this.update(cx, |this, _| {
                    (
                        Background::of(&this.settings),
                        this.host_power,
                        this.current_pr,
                    )
                }) else {
                    break;
                };
                let paused = !(unsettled.is_empty() && watched.is_empty())
                    && !cx
                        .background_spawn(async move { background.allows(host_power()) })
                        .await;
                let unsettled = sweep(unsettled, paused);
                let watched = sweep(watched, paused);
                let found = cx
                    .background_spawn(async move {
                        let mut found: Vec<(ThreadId, Found, SessionHint)> = Vec::new();
                        // Watches first: one that tells of a failed check tells it once.
                        for thread_id in watched {
                            if let Some(wake) = engine.poll_watches(&thread_id) {
                                let hint = session_hint(&engine, &thread_id);
                                found.push((thread_id, Found::Watch(wake), hint));
                            }
                        }
                        let mut checks: Vec<(ThreadId, bool)> = Vec::new();
                        for thread_id in candidates {
                            match engine.watch_ci(&thread_id) {
                                Ok(CiWatch::Fix(fix)) => {
                                    let hint = session_hint(&engine, &thread_id);
                                    checks.push((thread_id.clone(), false));
                                    found.push((thread_id, Found::Fix(fix), hint));
                                    // Failing checks first; the comments wait a round.
                                    continue;
                                }
                                Ok(watch) => {
                                    checks.push((thread_id.clone(), watch == CiWatch::Running))
                                }
                                // Offline, `gh` signed out: try again next round.
                                // Nothing is watched, so nothing stays awake.
                                Err(error) => {
                                    log::debug!("CI watch of {thread_id}: {error}");
                                    checks.push((thread_id.clone(), false));
                                }
                            }
                            match engine.watch_review(&thread_id) {
                                Ok(Some(batch)) => {
                                    let hint = session_hint(&engine, &thread_id);
                                    found.push((thread_id, Found::Review(batch), hint));
                                }
                                Ok(None) => {}
                                Err(error) => log::debug!("review watch of {thread_id}: {error}"),
                            }
                        }
                        // In the same task as the rest: one forge CLI at a time.
                        for thread_id in unsettled {
                            match ended_pr(&engine, &thread_id, current_pr) {
                                Ok(Some(pull)) => {
                                    found.push((thread_id, Found::Ended(pull), None));
                                }
                                Ok(None) => {}
                                Err(error) => log::debug!("PR check of {thread_id}: {error}"),
                            }
                        }
                        (found, checks)
                    })
                    .await;
                let (found, checks) = found;
                let delivered = this.update_in(cx, |this, window, cx| {
                    for (thread_id, running) in checks {
                        if running {
                            this.ci_waiting.insert(thread_id);
                        } else {
                            this.ci_waiting.remove(&thread_id);
                        }
                    }
                    for (thread_id, found, hint) in found {
                        match found {
                            Found::Fix(fix) => {
                                this.deliver_ci_fix(&thread_id, fix, hint, window, cx)
                            }
                            Found::Review(batch) => {
                                this.deliver_review(&thread_id, batch, hint, window, cx)
                            }
                            Found::Watch(wake) => this.deliver_wake(wake, hint, window, cx),
                            Found::Ended(pull) => this.settle_ended_pr(&thread_id, &pull),
                        }
                    }
                    cx.notify();
                });
                if delivered.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Idle threads with a worktree of their own; the engine skips those
    /// with auto-fix off.
    fn ci_watch_candidates(&self) -> Vec<ThreadId> {
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .filter(|thread| thread.worktree_path.is_some())
            .filter(|thread| !self.thread_busy(&thread.id))
            .map(|thread| thread.id.clone())
            .collect()
    }

    /// Whether the user is reading `thread_id`, alone or in the split.
    pub(super) fn on_screen(&self, thread_id: &ThreadId) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id)
            || self
                .split
                .as_ref()
                .is_some_and(|split| split.thread.id == *thread_id)
            || self.popouts.contains_key(thread_id)
    }

    /// Unsettled chats whose pull request may have ended unseen. A chat on
    /// screen is left to its own refresh, so it never moves while being read.
    fn pr_end_candidates(&self) -> Vec<ThreadId> {
        // Without a worktree, a chat counts once a pull request is linked there.
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .filter(|thread| !self.thread_busy(&thread.id))
            .filter(|thread| {
                thread.worktree_path.is_some() || self.engine.has_pull_request(&thread.id)
            })
            .map(|thread| thread.id.clone())
            .filter(|id| !self.on_screen(id))
            .filter(|id| !self.settings.settled_prs.contains_key(id.as_str()))
            .filter(|id| !self.engine.watched_threads().contains(id))
            .filter(|id| {
                self.projects
                    .iter()
                    .flat_map(|entry| &entry.threads)
                    .find(|thread| thread.id == *id)
                    .map(|thread| self.thread_flags(thread))
                    .is_some_and(|flags| !flags.settled && !flags.keep_active)
            })
            .collect()
    }

    /// Settles a chat found with an ended pull request, unless the user has
    /// opened it since the check began.
    fn settle_ended_pr(&mut self, thread_id: &ThreadId, pull: &PullNow) {
        if !self.on_screen(thread_id) {
            self.settle_for_pr(thread_id, pull);
        }
    }

    /// Whether a turn is running or being planned on `thread_id`.
    pub(super) fn thread_busy(&self, thread_id: &ThreadId) -> bool {
        self.preparing.contains(thread_id)
            || self
                .live
                .values()
                .any(|live| live.thread_id == *thread_id && live.recorder.is_some())
    }

    /// Starts a turn with `fix` on `thread_id` with the agent it last used,
    /// unless a turn started there in the meantime (the next round retries).
    fn deliver_ci_fix(
        &mut self,
        thread_id: &ThreadId,
        fix: CiFix,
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
        let Some((choice, model)) = self.agent_for(&thread.project_id, hint) else {
            return;
        };
        let target = TurnTarget {
            thread_id: thread_id.clone(),
            workdir,
            model,
            options: Vec::new(),
        };
        if !self.launch_turn(target, choice, fix.prompt.clone(), Vec::new(), window, cx) {
            return;
        }
        if let Err(error) = self.engine.record_ci_fix_sent(thread_id, &fix.signature) {
            log::warn!("couldn't record the CI fix for {thread_id}: {error}");
        }
        self.notify_thread(
            thread_id,
            NoticeKind::Failed,
            "had failing CI; Perihelion sent the log to the agent",
            cx,
        );
        self.notice = Some(
            format!(
                "CI failed on PR #{} ({}). Sent the failing log to \u{201c}{}\u{201d}.",
                fix.pr_number,
                fix.failed.join(", "),
                thread.title
            )
            .into(),
        );
    }

    /// The agent a session of `hint` ran on, with its model; otherwise the
    /// agent picked in the composer.
    pub(super) fn agent_for(
        &self,
        project: &ProjectId,
        hint: SessionHint,
    ) -> Option<(AgentChoice, Option<String>)> {
        // The chat need not be the open one: ask for its own project.
        let off = self.engine.providers_off(project).ok()?;
        let usable = |agent: &&AgentChoice| {
            agent.available && !agent.needs_account && !off.contains(&agent.provider)
        };
        let agents = self.agents_for(project);
        if let Some((provider, model)) = hint {
            // An account-scoped hint is binding; never send its work to the
            // current composer selection if that account is missing.
            let agent = agents
                .iter()
                .filter(usable)
                .find(|agent| agent.provider_scope() == provider)?;
            let model = (!model.is_empty()).then_some(model);
            return Some((agent.clone(), model));
        }
        if !self.active_project_default_is_available() {
            return None;
        }
        let picked = self.agents.get(self.agent_ix)?.provider_scope();
        agents
            .iter()
            .find(|agent| agent.provider_scope() == picked)
            .filter(usable)
            .map(|agent| (agent.clone(), None))
    }

    /// The auto-fix switch of the PR panel: `None` hides it, for a thread
    /// that shares the project checkout.
    pub(super) fn auto_fix_state(&self) -> Option<bool> {
        let open = self.open.as_ref()?;
        open.thread.worktree_path.as_ref()?;
        Some(
            self.engine
                .ci_autofix_enabled(&open.thread.id)
                .unwrap_or(false),
        )
    }

    /// Turns auto-fix on or off for the open thread.
    pub(super) fn set_auto_fix(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let result = self.engine.set_ci_autofix(&open.thread.id, enabled);
        let shown = self.auto_fix_state();
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.set_auto_fix(shown, cx);
                match &result {
                    Ok(()) if enabled => view.set_status(
                        false,
                        "Auto-fix is on. Perihelion checks this PR every 2 minutes while the app is open.",
                        cx,
                    ),
                    Ok(()) => view.set_status(false, "Auto-fix is off.", cx),
                    Err(error) => {
                        view.set_status(true, format!("Couldn't change auto-fix: {error}"), cx)
                    }
                }
            });
        }
        cx.notify();
    }

    /// "Fix with agent": sends the failing checks of the open thread's PR to
    /// its agent now, or queues them behind the running turn.
    pub(super) fn fix_checks_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let engine = self.engine.clone();
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.set_status(false, "Reading the failing logs\u{2026}", cx)
            });
        }
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx
                .background_spawn(async move { engine.ci_fix_now(&id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let still_open = this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread_id);
                let message = match result {
                    Ok(Some(fix)) if still_open => {
                        let running = this.open.as_ref().is_some_and(|o| o.running.is_some());
                        let sent = if running || this.preparing.contains(&thread_id) {
                            this.queue.push(thread_id.clone(), fix.prompt.clone());
                            true
                        } else {
                            this.start_turn(fix.prompt.clone(), Vec::new(), window, cx)
                        };
                        if sent {
                            let _ = this.engine.record_ci_fix_sent(&thread_id, &fix.signature);
                            this.panel = Panel::Chat;
                            None
                        } else {
                            Some((
                                true,
                                "No agent could take the fix. Pick one in the composer."
                                    .to_string(),
                            ))
                        }
                    }
                    Ok(Some(_)) => None,
                    Ok(None) => Some((
                        false,
                        "No failed checks to fix right now (they may still be running)."
                            .to_string(),
                    )),
                    Err(error) => Some((true, format!("Couldn't read the checks: {error}"))),
                };
                if let (Some((is_error, text)), Some((view, _))) = (message, &this.pr_view) {
                    view.update(cx, |view, cx| view.set_status(is_error, text, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a thread for `issue` in the open project and sends it the
    /// issue as its first message.
    pub(super) fn start_from_issue(
        &mut self,
        issue: IssueInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project_id) = self.open.as_ref().map(|open| open.project.id.clone()) else {
            return;
        };
        let engine = self.engine.clone();
        self.start_with_prompt(
            move || engine.start_issue_thread(&project_id, &issue),
            window,
            cx,
        );
    }

    /// The same for a Linear or Jira issue, which is read first.
    pub(super) fn start_from_tracker_issue(
        &mut self,
        account: String,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project_id) = self.open.as_ref().map(|open| open.project.id.clone()) else {
            return;
        };
        let engine = self.engine.clone();
        self.start_with_prompt(
            move || engine.start_tracker_thread(&project_id, &account, &key),
            window,
            cx,
        );
    }

    pub(super) fn start_with_prompt(
        &mut self,
        start: impl FnOnce() -> perihelion_engine::Result<(Thread, String)> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { start() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match result {
                    Ok((thread, prompt)) => {
                        this.open_thread(&thread.id, window, cx);
                        this.composer
                            .update(cx, |state, cx| state.set_value(prompt, window, cx));
                        this.send(window, cx);
                    }
                    Err(error) => this.fail("Couldn't start a thread from the issue", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// What a round of the PR watch found for one thread.
enum Found {
    Fix(CiFix),
    Review(FeedbackBatch),
    Watch(WatchWake),
    /// A `MERGED` or `CLOSED` pull request that may settle the chat.
    Ended(PullNow),
}

/// Provider and model of the thread's active session, if it has one.
pub(super) fn session_hint(engine: &Engine, thread_id: &ThreadId) -> SessionHint {
    let thread = engine.store().get_thread(thread_id).ok()??;
    let session = engine
        .store()
        .get_session(thread.active_session_id.as_ref()?)
        .ok()??;
    Some((session.provider_scope(), session.model))
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::TestAppContext;
    use perihelion_engine::PullNow;

    #[test]
    fn a_pause_holds_back_the_sweep_alone() {
        let ids = vec![perihelion_core::ThreadId::generate()];
        assert!(super::sweep(ids.clone(), true).is_empty());
        assert_eq!(super::sweep(ids.clone(), false), ids);
    }

    #[gpui_kit::test]
    fn a_locked_screen_holds_the_loop_s_sweep_and_not_its_auto_fix(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["Open", "Fixing"]);
        cx.run_until_parked();
        cx.update(|app| {
            owner.update(app, |view, _| {
                let mut thread = view.engine.store().get_thread(&ids[1]).unwrap().unwrap();
                let dir = view.engine.workdir(&thread).unwrap();
                thread.worktree_path = Some(dir.display().to_string());
                view.engine.store().update_thread(&thread).unwrap();
                view.engine.set_ci_autofix(&ids[1], true).unwrap();
                view.reload_projects();
                view.ci_waiting.insert(ids[1].clone());
                view.host_power = || perihelion_engine::HostPower {
                    locked: true,
                    ..Default::default()
                };
                view.current_pr = |_, _| {
                    Ok(Some(perihelion_git::PullRequestInfo {
                        host: perihelion_git::PrHost::GitHub,
                        number: 7,
                        url: "https://example.invalid/pr/7".into(),
                        title: "Done".into(),
                        state: "MERGED".into(),
                        is_draft: false,
                        head_branch: "work".into(),
                        base_branch: "main".into(),
                        head_sha: "0123".into(),
                        ended_at: "2099-01-01T00:00:00Z".into(),
                    }))
                };
            });
        });
        let rounds = |cx: &mut TestAppContext| {
            for _ in 0..super::PR_END_ROUNDS {
                cx.executor()
                    .advance_clock(std::time::Duration::from_secs(super::CI_WATCH_SECS));
                cx.run_until_parked();
            }
        };
        let settled = |cx: &mut TestAppContext| {
            owner.read_with(cx, |view, _| {
                view.settings.settle_marks.contains_key(ids[1].as_str())
            })
        };

        rounds(cx);
        // Auto-fix looked: nothing runs there, so it waits for nothing.
        owner.read_with(cx, |view, _| assert!(view.ci_waiting.is_empty()));
        assert!(!settled(cx), "the sweep waits");

        cx.update(|app| {
            owner.update(app, |view, _| view.host_power = Default::default);
        });
        rounds(cx);
        assert!(settled(cx), "the sweep runs again");
    }

    /// A pull request that ended just now.
    fn ended(number: u64, state: &str) -> PullNow {
        PullNow {
            url: format!("https://github.com/o/r/pull/{number}"),
            number,
            state: state.into(),
            ended_at: perihelion_core::now_ms() + 1000,
        }
    }

    #[gpui_kit::test]
    fn ended_pull_requests_are_looked_for_off_screen_only(cx: &mut TestAppContext) {
        let titles = ["Open", "Waiting", "Never", "Ended", "Settled", "Shared"];
        let (owner, _window, ids, dirs) = window_with_chats(cx, &titles);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                for id in &ids[..5] {
                    let mut thread = view.engine.store().get_thread(id).unwrap().unwrap();
                    thread.worktree_path = Some(dirs[1].path().display().to_string());
                    view.engine.store().update_thread(&thread).unwrap();
                }
                view.reload_projects();
                view.set_auto_settle(&ids[2], false, cx);
                view.settle_for_pr(&ids[3], &ended(1, "MERGED"));
                view.settle_thread(&ids[3], false, cx);
                view.settle_thread(&ids[4], true, cx);
                assert_eq!(view.open.as_ref().unwrap().thread.id, ids[0]);
                assert_eq!(view.pr_end_candidates(), [ids[1].clone()]);
                // Opened since the check began: it stays where it is.
                view.settle_ended_pr(&ids[0], &ended(2, "MERGED"));
                assert!(!view.settings.settle_marks.contains_key(ids[0].as_str()));
                view.settle_ended_pr(&ids[1], &ended(2, "CLOSED"));
                assert!(view.settings.settle_marks[ids[1].as_str()].settled);
            });
        });
    }

    #[gpui_kit::test]
    fn a_terminal_at_work_in_the_chats_worktree_holds_it_back(cx: &mut TestAppContext) {
        let (owner, _window, ids, dirs) = window_with_chats(cx, &["Open", "Quiet"]);
        cx.update(|app| {
            owner.update(app, |view, _| {
                let mut thread = view.engine.store().get_thread(&ids[1]).unwrap().unwrap();
                thread.worktree_path = Some(dirs[1].path().display().to_string());
                thread.updated_at -= 30 * 86_400_000;
                view.engine.store().update_thread(&thread).unwrap();
                view.reload_projects();
                assert!(view.thread_flags(&thread).settled);
                view.busy_terminals
                    .borrow_mut()
                    .insert(dirs[1].path().to_path_buf(), 1);
                assert!(!view.thread_flags(&thread).settled);
                view.settle_for_pr(&ids[1], &ended(4, "MERGED"));
                assert!(!view.settings.settle_marks.contains_key(ids[1].as_str()));
                // Settled by hand, it stays so.
                view.settings = view
                    .engine
                    .settle_threads(&[ids[1].as_str()], true)
                    .unwrap();
                assert!(view.thread_flags(&thread).settled);
            });
        });
    }
}
