//! Sends the scheduled tasks that the engine's clock says are due. A run
//! starts without changing what is on screen; nothing runs while Perihelion is
//! closed.

use std::collections::HashSet;
use std::time::Duration;

use perihelion_core::ThreadId;
use perihelion_engine::{PreparedRun, ScheduledTask, TaskDestination, TaskDispatch, local_now};

use super::ci::session_hint;
use super::*;

/// How often the clock is read.
const TICK: Duration = Duration::from_secs(15);
const NO_TASK_AGENT: &str = "The agent it uses is not available.";

/// The agent, model and session options of a run.
type Pick = (AgentChoice, Option<String>, Vec<(String, String)>);

impl Workspace {
    pub(super) fn start_task_clock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let clock = engine.clone();
                let Ok(keep) = this.update(cx, |this, _| this.chats_in_use()) else {
                    break;
                };
                let (settled, due) = cx
                    .background_spawn(async move {
                        // Results first: a spent task must not be read as due.
                        let settled = clock.finish_scheduled_runs(&keep);
                        (settled, clock.tick_scheduled_tasks(&local_now()))
                    })
                    .await;
                let alive = this.update_in(cx, |this, window, cx| {
                    match settled {
                        Ok(true) => this.show_settled(cx),
                        Ok(false) => {}
                        Err(error) => log::warn!("recording the scheduled runs: {error}"),
                    }
                    match due {
                        Ok(due) => {
                            for dispatch in due {
                                this.send_task_run(dispatch, window, cx);
                            }
                        }
                        Err(error) => log::warn!("reading the scheduled tasks: {error}"),
                    }
                    if this.panel == Panel::Settings {
                        this.redraw_task_page(cx);
                    }
                    // Keep the sidebar's working times moving.
                    if !this.working_since.is_empty() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn run_task_now(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let id = id.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            // The claim looks at the task's folder, which may be slow to answer.
            let claimed = cx
                .background_spawn(async move { engine.run_scheduled_task_now(&id, &local_now()) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match claimed {
                    Ok(Some(dispatch)) => this.send_task_run(dispatch, window, cx),
                    Ok(None) => this.notice = Some("Queued until its thread is free.".into()),
                    Err(error) => this.notice = Some(error.to_string().into()),
                }
                this.redraw_task_page(cx);
            });
        })
        .detach();
    }

    pub(super) fn open_task_thread(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_settings(window, cx);
        self.open_thread(id, window, cx);
    }

    /// The open page reads the tasks again.
    fn redraw_task_page(&self, cx: &mut Context<Self>) {
        if let Some((view, _)) = &self.settings_view {
            view.update(cx, |view, cx| view.reload_tasks(cx));
        }
        cx.notify();
    }

    /// Chats holding something of the user's, which no run may settle away.
    fn chats_in_use(&self) -> HashSet<ThreadId> {
        self.unseen
            .iter()
            .cloned()
            .chain(self.queue.iter().map(|queued| queued.thread_id.clone()))
            .collect()
    }

    pub(super) fn is_task_turn(&self, thread_id: &ThreadId, turn: u32) -> bool {
        self.engine
            .is_task_turn(thread_id, turn)
            .unwrap_or_else(|error| {
                log::warn!("reading the scheduled tasks: {error}");
                false
            })
    }

    /// Records the end of a scheduled run. One that found nothing settles its
    /// chat without an alert; any other alerts like a turn of the user's.
    pub(super) fn end_task_turn(
        &mut self,
        thread_id: ThreadId,
        turn: u32,
        notification: Option<(NoticeKind, &'static str)>,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let keep = self.chats_in_use();
        cx.spawn(async move |this, cx| {
            let (thread_id, result) = cx
                .background_spawn(async move {
                    let result = engine.finish_task_turn(&thread_id, turn, &keep);
                    (thread_id, result)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let quiet = result.unwrap_or_else(|error| {
                    log::warn!("recording a scheduled run: {error}");
                    false
                });
                if quiet && !this.queue.has(&thread_id) {
                    this.show_settled(cx);
                } else {
                    if let Some((kind, what)) = notification {
                        this.notify_thread(&thread_id, kind, what, cx);
                    }
                    this.mark_unseen(&thread_id, cx);
                }
                this.reload_projects();
                this.redraw_task_page(cx);
            });
        })
        .detach();
    }

    /// Takes over the chats the clock settled.
    fn show_settled(&mut self, cx: &mut Context<Self>) {
        match self.engine.settings() {
            Ok(settings) => self.settings = settings,
            Err(error) => log::warn!("reading the settings: {error}"),
        }
        cx.notify();
    }

    /// The agent a run of `task` uses: its chat's, else the task's, else the
    /// one the project's new chats use. `None` when that one can't be used.
    fn task_pick(&self, task: &ScheduledTask, bound: Option<&ThreadId>) -> Option<Pick> {
        // Its agent can be turned off there.
        let project = match (bound, &task.project_id) {
            (Some(thread), _) => self.engine.store().get_thread(thread).ok()??.project_id,
            (None, Some(project)) => project.clone(),
            (None, None) => self.engine.scratch_project().ok()?.id,
        };
        // A chat no agent has worked in yet has no agent of its own: what its
        // composer shows is the app's default, not a choice.
        if let Some(thread) = bound
            && let Some(hint) = session_hint(&self.engine, thread)
        {
            if let Some(saved) = self.saved_chat_pick(thread) {
                let hint = (saved.agent_id, saved.model.unwrap_or_default());
                let (agent, model) = self.agent_for(&project, Some(hint))?;
                return Some((agent, model, saved.options.into_iter().collect()));
            }
            let (agent, model) = self.agent_for(&project, Some(hint))?;
            return Some((agent, model, Vec::new()));
        }
        let project_default = || {
            let id = task.project_id.as_ref()?;
            let chat = self.engine.project_defaults(id).ok()?.chat?;
            Some((chat.scope(), chat.model.unwrap_or_default()))
        };
        let hint = task
            .agent
            .as_ref()
            .map(|agent| (agent.scope.clone(), agent.model.clone().unwrap_or_default()))
            .or_else(project_default);
        let (agent, model) = match hint {
            Some(hint) => self.agent_for(&project, Some(hint))?,
            // What a new chat starts with, whatever the composer shows now.
            None => {
                let off = self.engine.providers_off(&project).ok()?;
                let agent = self
                    .agents
                    .get(default_agent_ix(&self.settings, &self.agents, &off))
                    .filter(|agent| agent.available && !agent.needs_account)
                    .filter(|agent| !off.contains(&agent.provider))?;
                (agent.clone(), None)
            }
        };
        Some((agent, model, Vec::new()))
    }

    /// Sends the run `dispatch` claimed.
    pub(super) fn send_task_run(
        &mut self,
        dispatch: TaskDispatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = &dispatch.task;
        let bound = task
            .thread_id
            .clone()
            .filter(|_| task.destination != TaskDestination::NewThread);
        // The user's own follow-ups go first, and a paused queue stays paused.
        if bound
            .as_ref()
            .is_some_and(|thread| self.thread_busy(thread) || self.queue.has(thread))
        {
            let result = self.engine.requeue_task_run(&dispatch);
            self.log_task_error(result);
            self.redraw_task_page(cx);
            return;
        }
        let Some(pick) = self.task_pick(task, bound.as_ref()) else {
            let reason = if task.agent.is_some() || bound.is_some() {
                let result = self.engine.pause_scheduled_task(&task.id, NO_TASK_AGENT);
                self.log_task_error(result);
                NO_TASK_AGENT
            } else {
                "No agent is available."
            };
            self.task_run_failed(&dispatch, reason, cx);
            return;
        };
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (dispatch, prepared) = cx
                .background_spawn(async move {
                    let prepared = engine.prepare_task_run(&dispatch).and_then(|run| {
                        let workdir = engine.workdir(&run.thread)?;
                        Ok((run, workdir))
                    });
                    (dispatch, prepared)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match prepared {
                    Ok(prepared) => this.launch_task_run(dispatch, pick, prepared, window, cx),
                    Err(error) => this.task_run_failed(&dispatch, &error.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn launch_task_run(
        &mut self,
        dispatch: TaskDispatch,
        (agent, model, options): Pick,
        (run, workdir): (PreparedRun, PathBuf),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = &dispatch.task;
        let thread = run.thread.id;
        // The person may have sent something while the chat was made ready.
        if task.destination != TaskDestination::NewThread
            && (self.thread_busy(&thread) || self.queue.has(&thread))
        {
            let result = self.engine.requeue_task_run(&dispatch);
            self.log_task_error(result);
            self.redraw_task_page(cx);
            return;
        }
        if task.destination == TaskDestination::FreshSession {
            // Only now: nothing else can be sent to the chat before the run. One
            // that was paused meanwhile is not sent, so the chat keeps its context
            // and its process.
            let fresh = match self.engine.claim_holds(&dispatch) {
                Ok(true) => self.engine.start_fresh_context(&thread),
                Ok(false) => return self.redraw_task_page(cx),
                Err(error) => Err(error),
            };
            if let Err(error) = fresh {
                self.task_run_failed(&dispatch, &error.to_string(), cx);
                return;
            }
            // The process still remembers the last run.
            self.live.retain(|_, live| {
                let keep = live.thread_id != thread;
                if !keep {
                    live.connection.shutdown();
                }
                keep
            });
        }
        if let Some(scripts) = &run.scripts {
            self.start_setup_in(&thread, workdir.clone(), scripts, window, cx);
        }
        let target = TurnTarget {
            thread_id: thread,
            workdir,
            model,
            options,
        };
        let prompt = TurnMessage::Task(Box::new(dispatch.clone()));
        if !self.launch_turn(target, agent, prompt, Vec::new(), window, cx) {
            let reason = self.notice.clone();
            let reason = reason
                .as_deref()
                .unwrap_or("Perihelion couldn't start the turn.");
            self.task_run_failed(&dispatch, reason, cx);
        }
    }

    /// The agent has the run's prompt, or could not take it.
    pub(super) fn task_turn_started(
        &mut self,
        dispatch: &TaskDispatch,
        thread_id: &ThreadId,
        started: bool,
        cx: &mut Context<Self>,
    ) {
        if !started {
            let reason = self.notice.clone();
            let reason = reason
                .as_deref()
                .unwrap_or("Perihelion couldn't start the turn.");
            self.task_run_failed(dispatch, reason, cx);
        } else if dispatch
            .task
            .runs
            .iter()
            .any(|run| run.id == dispatch.run_id && !run.manual)
        {
            self.notify_thread(thread_id, NoticeKind::Other, "started on its schedule", cx);
        }
        self.redraw_task_page(cx);
    }

    pub(super) fn task_run_failed(
        &mut self,
        dispatch: &TaskDispatch,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        match self.engine.fail_task_run(dispatch, reason) {
            Ok(true) => {
                self.notice = Some(
                    format!(
                        "Scheduled task \u{201c}{}\u{201d} didn't run: {reason}",
                        dispatch.task.name
                    )
                    .into(),
                );
            }
            // Released, paused, edited or deleted: the task says so itself.
            Ok(false) => log::info!("a scheduled run that was taken back did not start"),
            Err(error) => log::warn!("saving a scheduled run: {error}"),
        }
        self.redraw_task_page(cx);
    }

    fn log_task_error(&self, result: perihelion_engine::Result<()>) {
        if let Err(error) = result {
            log::warn!("saving a scheduled run: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use perihelion_engine::{RunState, ScheduledTask, TaskAgent, TaskWorkspace, local_now};

    use super::super::Workspace;
    use super::super::shortcuts::tests::window_with_chats;

    /// A saved task that runs with a demo agent in the open project.
    fn demo_task(ws: &Entity<Workspace>, cx: &mut TestAppContext) -> ScheduledTask {
        ws.update(cx, |ws, _| {
            let agent = ws.agents.iter().find(|a| a.offline && a.available).unwrap();
            let task = ScheduledTask {
                name: "Check".into(),
                prompt: "Check the build.".into(),
                project_id: Some(ws.projects[0].project.id.clone()),
                agent: Some(TaskAgent {
                    scope: agent.provider_scope(),
                    model: None,
                }),
                workspace: TaskWorkspace::Project,
                ..ScheduledTask::default()
            };
            ws.engine.save_scheduled_task(task, &local_now()).unwrap()
        })
    }

    #[gpui_kit::test]
    fn a_run_gets_its_own_chat_and_leaves_the_open_one(cx: &mut TestAppContext) {
        // The agent answers from its own thread.
        cx.executor().allow_parking();
        let (ws, window, ids, _dirs) = window_with_chats(cx, &["Open"]);
        let task = demo_task(&ws, cx);
        cx.update_window(window, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.open_thread(&ids[0], window, cx);
                let due = ws.engine.run_scheduled_task_now(&task.id, &local_now());
                ws.send_task_run(due.unwrap().unwrap(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.open.as_ref().unwrap().thread.id, ids[0]);
            let task = ws.engine.scheduled_task(&task.id).unwrap().unwrap();
            let run = &task.runs[0];
            assert!(
                matches!(run.state, RunState::Running | RunState::Succeeded),
                "{run:?}"
            );
            let chat = run.thread_id.clone().unwrap();
            let view = ws.engine.thread_view(&chat).unwrap();
            assert_eq!(view.items[0].text, "Check the build.");
        });
    }
}
