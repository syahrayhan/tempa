//! Sends the scheduled tasks that the engine's clock says are due. A run
//! starts without changing what is on screen; nothing runs while Tempa is
//! closed.

use std::time::Duration;

use tempa_core::{ThreadId, now_ms};
use tempa_engine::{PreparedRun, ScheduledTask, TaskDestination, TaskDispatch, local_now};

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
                let (settled, due) = cx
                    .background_spawn(async move {
                        // Results first: a spent task must not be read as due.
                        let settled = clock.finish_scheduled_runs();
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
        match self.engine.run_scheduled_task_now(id, &local_now()) {
            Ok(Some(dispatch)) => self.send_task_run(dispatch, window, cx),
            Ok(None) => self.notice = Some("Queued until its thread is free.".into()),
            Err(error) => self.notice = Some(error.to_string().into()),
        }
        self.redraw_task_page(cx);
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

    /// The open page shows what the tasks did since it was drawn.
    fn redraw_task_page(&self, cx: &mut Context<Self>) {
        if let Some((view, _)) = &self.settings_view {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Records the end of a turn. True when it was a scheduled run that found
    /// nothing, which settles its chat without an alert.
    pub(super) fn end_task_turn(&mut self, thread_id: &ThreadId, turn: u32) -> bool {
        match self.engine.finish_task_turn(thread_id, turn) {
            Ok(quiet) => {
                let quiet = quiet && !self.queue.has(thread_id);
                if quiet && let Ok(settings) = self.engine.settings() {
                    self.settings = settings;
                }
                quiet
            }
            Err(error) => {
                log::warn!("recording a scheduled run: {error}");
                false
            }
        }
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
        if let Some(thread) = bound {
            if let Some(saved) = self.saved_chat_pick(thread) {
                let hint = (saved.agent_id, saved.model.unwrap_or_default());
                let (agent, model) = self.agent_for(Some(hint))?;
                return Some((agent, model, saved.options.into_iter().collect()));
            }
            if let Some(hint) = session_hint(&self.engine, thread) {
                let (agent, model) = self.agent_for(Some(hint))?;
                return Some((agent, model, Vec::new()));
            }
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
        let (agent, model) = self.agent_for(hint)?;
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
            let result = self.engine.requeue_task_run(&task.id, &dispatch.run_id);
            self.log_task_error(result);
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
        if task.destination == TaskDestination::FreshSession {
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
            self.start_setup_off_screen(&thread, workdir.clone(), scripts, window, cx);
        }
        let target = TurnTarget {
            thread_id: thread.clone(),
            workdir,
            model,
            options,
        };
        let prompt = TurnMessage::Typed(task.prompt.clone());
        if !self.launch_turn(target, agent, prompt, Vec::new(), window, cx) {
            let reason = self.notice.clone();
            let reason = reason
                .as_deref()
                .unwrap_or("Tempa couldn't start the turn.");
            self.task_run_failed(&dispatch, reason, cx);
            return;
        }
        let result = self
            .engine
            .task_run_sent(&task.id, &dispatch.run_id, now_ms());
        self.log_task_error(result);
        if task
            .runs
            .iter()
            .any(|run| run.id == dispatch.run_id && !run.manual)
        {
            self.notify_thread(&thread, NoticeKind::Other, "started on its schedule", cx);
        }
    }

    fn task_run_failed(&mut self, dispatch: &TaskDispatch, reason: &str, cx: &mut Context<Self>) {
        let result = self
            .engine
            .fail_task_run(&dispatch.task.id, &dispatch.run_id, reason);
        self.log_task_error(result);
        self.notice = Some(
            format!(
                "Scheduled task \u{201c}{}\u{201d} didn't run: {reason}",
                dispatch.task.name
            )
            .into(),
        );
        cx.notify();
    }

    fn log_task_error(&self, result: tempa_engine::Result<()>) {
        if let Err(error) = result {
            log::warn!("saving a scheduled run: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use tempa_engine::{RunState, ScheduledTask, TaskAgent, TaskWorkspace, local_now};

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
