//! When scheduled tasks run. Every due time comes from the stored task, so a
//! restart neither repeats nor forgets a run, and a run is claimed by writing
//! the task's next revision, so two windows cannot both start it.
//!
//! As T3 Code: an interval keeps its cadence, a time of day missed by more
//! than ten minutes is skipped, a late one-time task still runs, and a task
//! has one run waiting at most.

use jiff::ZonedDateTime;
use tempa_core::{Thread, ThreadId, ThreadStatus, TimestampMs};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::schedule::Schedule;
use crate::scheduled_tasks::{
    RunState, ScheduledTask, TaskDestination, TaskRun, TaskWorkspace, encode,
};
use crate::settings::{RuntimeMode, WorkflowConfig};
use crate::threads::Isolation;
use crate::worktree_setup::WorktreeScripts;

/// How many runs of one task are kept, as T3 keeps of a task's deliveries.
pub const RUNS_KEPT: usize = 50;
/// A claimed run that has not reached its agent after this belongs to a window
/// that closed.
const CLAIM_TIMEOUT_MS: i64 = 10 * 60_000;

const MISSED_RUN: &str = "Missed a scheduled run because Tempa was not open at that time.";
const INTERRUPTED_START: &str = "Tempa closed while starting this run.";
const ARCHIVED_CHAT: &str = "Its chat is archived.";

/// A run this window claimed and now has to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDispatch {
    pub task: ScheduledTask,
    pub run_id: String,
}

/// Where a claimed run goes.
#[derive(Debug)]
pub struct PreparedRun {
    pub thread: Thread,
    /// Set for a new worktree, whose setup script has to run.
    pub scripts: Option<WorktreeScripts>,
}

fn millis(now: &ZonedDateTime) -> TimestampMs {
    now.timestamp().as_millisecond()
}

fn new_run(now: TimestampMs, state: RunState, manual: bool, slot: Option<TimestampMs>) -> TaskRun {
    TaskRun {
        id: tempa_core::ItemId::generate().0,
        started_at: now,
        state,
        manual,
        thread_id: None,
        error: None,
        sent_at: None,
        turn: None,
        slot,
    }
}

impl ScheduledTask {
    fn push_run(&mut self, run: TaskRun) {
        self.runs.insert(0, run);
        self.runs.truncate(RUNS_KEPT);
    }

    fn has_run(&self, state: RunState) -> bool {
        self.runs.iter().any(|run| run.state == state)
    }

    /// The chat its runs share, once it has one.
    fn bound_thread(&self) -> Option<&ThreadId> {
        self.thread_id
            .as_ref()
            .filter(|_| self.destination != TaskDestination::NewThread)
    }

    fn pause(&mut self, reason: String) {
        self.enabled = false;
        self.pause_reason = Some(reason);
        self.next_run_at = None;
        crate::scheduled_tasks::drop_queued(self);
    }
}

impl Engine {
    /// Moves the clock to `now` and returns the runs this window must send.
    pub fn tick_scheduled_tasks(&self, now: &ZonedDateTime) -> Result<Vec<TaskDispatch>> {
        let mut due = Vec::new();
        for task in self.scheduled_tasks()? {
            match self.tick_task(&task, now) {
                Ok(Some(dispatch)) => due.push(dispatch),
                Ok(None) => {}
                // One broken task must not stop the others.
                Err(error) => log::warn!("scheduled task {}: {error}", task.id),
            }
        }
        Ok(due)
    }

    /// Whether a turn runs or waits for an answer in `thread_id`, in any window.
    fn chat_is_busy(&self, thread_id: &ThreadId) -> bool {
        matches!(
            self.store().get_thread(thread_id),
            Ok(Some(Thread {
                status: ThreadStatus::Running | ThreadStatus::NeedsApproval,
                ..
            }))
        )
    }

    fn tick_task(&self, seen: &ScheduledTask, now: &ZonedDateTime) -> Result<Option<TaskDispatch>> {
        let id = seen.id.as_str();
        let at = millis(now);
        let stale = |run: &TaskRun| {
            run.state == RunState::Starting && at - run.started_at > CLAIM_TIMEOUT_MS
        };
        if seen.runs.iter().any(stale) {
            self.change_task(id, |task| {
                let Some(ix) = task.runs.iter().position(stale) else {
                    return false;
                };
                // With no chat yet nothing can have been sent: run it again.
                if task.runs[ix].thread_id.is_none() {
                    let run = task.runs.remove(ix);
                    if task.enabled && !run.manual && run.slot.is_some() {
                        task.next_run_at = run.slot;
                    }
                    task.run_count = task.run_count.saturating_sub(1);
                } else {
                    task.runs[ix].state = RunState::Failed;
                    task.runs[ix].error = Some(INTERRUPTED_START.into());
                }
                true
            })?;
        }
        let Some(task) = self.scheduled_task(id)? else {
            return Ok(None);
        };
        if task.enabled
            && let Some(reason) = self.task_target_problem(&task)?
        {
            self.pause_scheduled_task(id, &reason)?;
            return Ok(None);
        }
        // A saved slot is an instant: move it when the time zone changed.
        if task.enabled
            && let Some(slot) = task.next_run_at
            && let Some(moved) = task.schedule.rezoned(slot, now)
        {
            self.change_task(id, |task| {
                let same = task.next_run_at == Some(slot);
                if same {
                    task.next_run_at = Some(moved);
                }
                same
            })?;
        }
        if task.has_run(RunState::Queued) {
            if let Some(dispatch) = self.claim_queued(id, at)? {
                return Ok(Some(dispatch));
            }
        }
        self.claim_due(id, now)
    }

    fn claim_queued(&self, id: &str, at: TimestampMs) -> Result<Option<TaskDispatch>> {
        let mut claimed = None;
        let task = self.change_task(id, |task| {
            claimed = None;
            if task.has_run(RunState::Starting) {
                return false;
            }
            let Some(thread_id) = task.thread_id.clone() else {
                return false;
            };
            let archived = matches!(
                self.store().get_thread(&thread_id),
                Ok(Some(thread)) if thread.status == ThreadStatus::Archived
            );
            if !archived && self.chat_is_busy(&thread_id) {
                return false;
            }
            let Some(run) = task.runs.iter_mut().find(|r| r.state == RunState::Queued) else {
                return false;
            };
            if archived {
                run.state = RunState::Failed;
                run.error = Some(ARCHIVED_CHAT.into());
            } else {
                run.state = RunState::Starting;
                run.started_at = at;
                claimed = Some(run.id.clone());
            }
            true
        })?;
        Ok(task
            .zip(claimed)
            .map(|(task, run_id)| TaskDispatch { task, run_id }))
    }

    fn claim_due(&self, id: &str, now: &ZonedDateTime) -> Result<Option<TaskDispatch>> {
        let at = millis(now);
        let mut claimed = None;
        let task = self.change_task(id, |task| {
            claimed = None;
            let Some(due) = task.next_run_at.filter(|due| task.enabled && *due <= at) else {
                return false;
            };
            if task.has_run(RunState::Starting) {
                return false;
            }
            let next = task.schedule.next_run(now, Some(due));
            let Some(slot) = task.schedule.slot_to_run(due, now) else {
                let mut missed = new_run(at, RunState::Failed, false, Some(due));
                missed.error = Some(MISSED_RUN.into());
                task.push_run(missed);
                task.next_run_at = next;
                return true;
            };
            task.next_run_at = next;
            let once = matches!(task.schedule, Schedule::Once { .. });
            let waits = task.bound_thread().cloned();
            // A chat that stays busy must not collect one copy per slot.
            if !once && waits.is_some() && task.has_run(RunState::Queued) {
                return true;
            }
            let queued = waits.is_some_and(|thread| self.chat_is_busy(&thread));
            let state = if queued {
                RunState::Queued
            } else {
                RunState::Starting
            };
            let run = new_run(at, state, false, Some(slot));
            claimed = (!queued).then(|| run.id.clone());
            task.run_count += 1;
            task.push_run(run);
            true
        })?;
        Ok(task
            .zip(claimed)
            .map(|(task, run_id)| TaskDispatch { task, run_id }))
    }

    /// "Run now". `None` when the run waits for its busy chat.
    pub fn run_scheduled_task_now(
        &self,
        id: &str,
        now: &ZonedDateTime,
    ) -> Result<Option<TaskDispatch>> {
        let at = millis(now);
        let Some(seen) = self.scheduled_task(id)? else {
            return Err(Error::not_found("scheduled task", id));
        };
        if let Some(reason) = self.task_target_problem(&seen)? {
            return Err(Error::Invalid(reason));
        }
        let mut claimed = None;
        let task = self.change_task(id, |task| {
            claimed = None;
            if task.has_run(RunState::Starting) || task.has_run(RunState::Queued) {
                return false;
            }
            let queued = task
                .bound_thread()
                .is_some_and(|thread| self.chat_is_busy(thread));
            let state = if queued {
                RunState::Queued
            } else {
                RunState::Starting
            };
            let run = new_run(at, state, true, None);
            claimed = (!queued).then(|| run.id.clone());
            // A run by hand starts a fresh interval; other schedules stand.
            if task.enabled && matches!(task.schedule, Schedule::Every { .. }) {
                task.next_run_at = task.schedule.next_run(now, None);
            }
            task.run_count += 1;
            task.push_run(run);
            true
        })?;
        match task {
            Some(task) => Ok(claimed.map(|run_id| TaskDispatch { task, run_id })),
            None => Err(Error::Invalid("This task is already running.".into())),
        }
    }

    /// Makes or finds the chat of a claimed run and records it on the run.
    pub fn prepare_task_run(&self, dispatch: &TaskDispatch) -> Result<PreparedRun> {
        let task = &dispatch.task;
        let (thread, created) = match task.bound_thread() {
            Some(id) => {
                let thread = self.thread_of(id)?;
                if thread.status == ThreadStatus::Archived {
                    return Err(Error::Invalid(ARCHIVED_CHAT.into()));
                }
                // Checked again: the chat may have changed since the claim.
                if let Some(reason) = self.task_target_problem(task)? {
                    return Err(Error::Invalid(reason));
                }
                if task.destination == TaskDestination::FreshSession {
                    self.start_fresh_context(id)?;
                }
                (thread, false)
            }
            None => (self.make_task_chat(task)?, true),
        };
        self.change_task(&task.id, |stored| {
            if stored.destination != TaskDestination::NewThread && stored.thread_id.is_none() {
                stored.thread_id = Some(thread.id.clone());
            }
            let Some(run) = stored.runs.iter_mut().find(|r| r.id == dispatch.run_id) else {
                return false;
            };
            run.thread_id = Some(thread.id.clone());
            true
        })?;
        let scripts = (created && thread.worktree_path.is_some())
            .then(|| self.worktree_scripts(&thread).ok())
            .flatten();
        Ok(PreparedRun { thread, scripts })
    }

    fn make_task_chat(&self, task: &ScheduledTask) -> Result<Thread> {
        let project = match &task.project_id {
            Some(id) => self.project_of(id)?,
            None => self.scratch_project()?,
        };
        let isolation = match task.workspace {
            TaskWorkspace::Worktree if task.project_id.is_some() => Isolation::Worktree,
            _ => Isolation::ProjectRoot,
        };
        let thread = self.create_thread(&project.id, &task.name, isolation)?;
        self.set_chat_runtime_mode(&thread.id, task.runtime_mode)?;
        if let TaskWorkspace::Checkout { path } = &task.workspace
            && task.project_id.is_some()
        {
            self.set_thread_folder(&thread.id, Some(std::path::Path::new(path)))?;
        }
        Ok(thread)
    }

    /// The run's prompt is with its agent: its chat's newest turn carries it.
    pub fn task_run_sent(&self, id: &str, run_id: &str, now: TimestampMs) -> Result<()> {
        let chat = self
            .scheduled_task(id)?
            .and_then(|task| task.runs.into_iter().find(|run| run.id == run_id))
            .and_then(|run| run.thread_id);
        let turn = match chat {
            Some(thread) => self.store().latest_run(&thread)?.map(|run| run.ordinal),
            None => None,
        };
        self.change_run(id, run_id, |run| {
            run.state = RunState::Running;
            run.sent_at = Some(now);
            run.turn = turn;
        })
    }

    /// Puts a claimed run back to wait for its chat.
    pub fn requeue_task_run(&self, id: &str, run_id: &str) -> Result<()> {
        self.change_run(id, run_id, |run| run.state = RunState::Queued)
    }

    pub fn fail_task_run(&self, id: &str, run_id: &str, error: &str) -> Result<()> {
        self.change_run(id, run_id, |run| {
            run.state = RunState::Failed;
            run.error = Some(error.to_owned());
        })
    }

    fn change_run(&self, id: &str, run_id: &str, change: impl Fn(&mut TaskRun)) -> Result<()> {
        self.change_task(id, |task| {
            let Some(run) = task.runs.iter_mut().find(|run| run.id == run_id) else {
                return false;
            };
            change(run);
            true
        })?;
        Ok(())
    }

    /// Stops a task until the user looks at it, and says why.
    pub fn pause_scheduled_task(&self, id: &str, reason: &str) -> Result<()> {
        self.change_task(id, |task| {
            if !task.enabled {
                return false;
            }
            task.pause(reason.to_owned());
            true
        })?;
        Ok(())
    }

    /// Once: the schedules that workflows had become scheduled tasks. A
    /// workflow keeps its slash command; one that only had a schedule is gone.
    pub(crate) fn move_workflow_schedules(&self, now: &ZonedDateTime) -> Result<()> {
        const DONE: &str = "workflow_schedules_moved";
        if self.store().get_setting(DONE)?.is_some() {
            return Ok(());
        }
        let settings = self.settings()?;
        for workflow in &settings.workflows {
            let Some(old) = workflow.schedule else {
                continue;
            };
            let task =
                self.task_of_workflow(workflow, old.into(), settings.default_worktree, now)?;
            self.store()
                .insert_scheduled_task(&task.id, &encode(&task)?)?;
        }
        if settings.workflows.iter().any(|w| w.schedule.is_some()) {
            self.update_settings(|s| {
                s.workflows
                    .retain(|w| w.schedule.is_none() || !w.trigger.is_empty());
                s.workflows.iter_mut().for_each(|w| w.schedule = None);
            })?;
        }
        Ok(self.store().set_setting(DONE, "1")?)
    }

    fn task_of_workflow(
        &self,
        workflow: &WorkflowConfig,
        schedule: Schedule,
        worktree: bool,
        now: &ZonedDateTime,
    ) -> Result<ScheduledTask> {
        let project = workflow.project_id.clone();
        let mut task = ScheduledTask {
            id: format!("workflow-{}", workflow.id),
            name: workflow.name.clone(),
            prompt: workflow.prompt.clone(),
            runtime_mode: project
                .as_ref()
                .map_or(RuntimeMode::default(), |id| self.default_runtime_mode(id)),
            project_id: project,
            workspace: if worktree {
                TaskWorkspace::Worktree
            } else {
                TaskWorkspace::Project
            },
            schedule,
            enabled: workflow.enabled,
            created_at: millis(now),
            ..ScheduledTask::default()
        };
        task.next_run_at = task
            .enabled
            .then(|| task.schedule.next_run(now, None))
            .flatten();
        // It ran in whichever project was open: the user has to choose now.
        if task.project_id.is_none() && task.enabled {
            task.pause("Choose its project: the old schedule named none.".into());
        } else if let Some(reason) = self.task_target_problem(&task)? {
            task.pause(reason);
        }
        Ok(task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::WorkflowSchedule;
    use crate::scheduled_tasks::tests::{Fixture, at, fixture, task};

    fn saved(f: &Fixture, task: ScheduledTask) -> ScheduledTask {
        f.engine.save_scheduled_task(task, &at(9, 0)).unwrap()
    }

    fn read(f: &Fixture, id: &str) -> ScheduledTask {
        f.engine.scheduled_task(id).unwrap().unwrap()
    }

    fn states(task: &ScheduledTask) -> Vec<RunState> {
        task.runs.iter().map(|run| run.state).collect()
    }

    fn set_status(f: &Fixture, id: &ThreadId, status: ThreadStatus) {
        f.engine
            .store()
            .modify_thread(id, |thread| thread.status = status)
            .unwrap();
    }

    fn bound(f: &Fixture) -> (ScheduledTask, ThreadId) {
        let thread = f
            .engine
            .create_thread(&f.project, "Watch", Isolation::ProjectRoot)
            .unwrap();
        let task = saved(
            f,
            ScheduledTask {
                destination: TaskDestination::Continue,
                thread_id: Some(thread.id.clone()),
                ..task(&f.project)
            },
        );
        (task, thread.id)
    }

    #[test]
    fn a_due_run_is_claimed_once_by_two_windows_and_after_a_restart() {
        let f = fixture();
        let id = saved(&f, task(&f.project)).id;
        let other = Engine::open(&f.dir.path().join("data")).unwrap();
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(9, 29))
                .unwrap()
                .is_empty()
        );
        assert_eq!(f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap().len(), 1);
        assert!(other.tick_scheduled_tasks(&at(9, 30)).unwrap().is_empty());
        let task = read(&f, &id);
        assert_eq!(states(&task), [RunState::Starting]);
        assert_eq!(task.next_run_at, Some(millis(&at(10, 0))));
        drop(other);
        let reopened = Engine::open(&f.dir.path().join("data")).unwrap();
        assert!(
            reopened
                .tick_scheduled_tasks(&at(9, 31))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_sleep_over_several_slots_runs_once() {
        let f = fixture();
        let id = saved(&f, task(&f.project)).id;
        assert_eq!(f.engine.tick_scheduled_tasks(&at(12, 10)).unwrap().len(), 1);
        let task = read(&f, &id);
        assert_eq!(task.runs.len(), 1);
        assert_eq!(task.next_run_at, Some(millis(&at(12, 30))));
    }

    #[test]
    fn a_missed_time_of_day_is_recorded_and_skipped() {
        let f = fixture();
        let id = saved(
            &f,
            ScheduledTask {
                schedule: Schedule::At {
                    hour: 10,
                    minute: 0,
                    weekdays: Vec::new(),
                },
                ..task(&f.project)
            },
        )
        .id;
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(11, 0))
                .unwrap()
                .is_empty()
        );
        let task = read(&f, &id);
        assert_eq!(task.runs[0].error.as_deref(), Some(MISSED_RUN));
        assert_eq!(task.run_count, 0);
        assert!(task.next_run_at.unwrap() > millis(&at(11, 0)));
    }

    #[test]
    fn a_claim_that_never_started_runs_again() {
        let f = fixture();
        let id = saved(&f, task(&f.project)).id;
        f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        // The window closed before it made a chat.
        let again = f.engine.tick_scheduled_tasks(&at(9, 41)).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(read(&f, &id).runs.len(), 1);
        assert_eq!(read(&f, &id).run_count, 1);
    }

    #[test]
    fn a_new_chat_gets_the_task_s_name_and_permission() {
        let f = fixture();
        let task = saved(
            &f,
            ScheduledTask {
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                ..task(&f.project)
            },
        );
        let due = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        let run = f.engine.prepare_task_run(&due[0]).unwrap();
        assert_eq!(run.thread.title, "Check");
        assert_eq!(
            f.engine.chat_runtime_mode(&run.thread.id),
            RuntimeMode::AutoAcceptEdits
        );
        f.engine
            .task_run_sent(&task.id, &due[0].run_id, millis(&at(9, 30)))
            .unwrap();
        let task = read(&f, &task.id);
        assert_eq!(task.thread_id, None);
        assert_eq!(task.runs[0].thread_id.as_ref(), Some(&run.thread.id));
        assert_eq!(states(&task), [RunState::Running]);
    }

    #[test]
    fn one_chat_is_made_once_and_then_kept() {
        let f = fixture();
        let task = saved(
            &f,
            ScheduledTask {
                destination: TaskDestination::Continue,
                ..task(&f.project)
            },
        );
        let due = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        let first = f.engine.prepare_task_run(&due[0]).unwrap().thread.id;
        f.engine
            .task_run_sent(&task.id, &due[0].run_id, millis(&at(9, 30)))
            .unwrap();
        let due = f.engine.tick_scheduled_tasks(&at(10, 0)).unwrap();
        assert_eq!(f.engine.prepare_task_run(&due[0]).unwrap().thread.id, first);
    }

    #[test]
    fn a_busy_chat_gets_one_waiting_run() {
        let f = fixture();
        let (task, thread) = bound(&f);
        set_status(&f, &thread, ThreadStatus::NeedsApproval);
        for minute in [(9, 30), (10, 0), (10, 30)] {
            assert!(
                f.engine
                    .tick_scheduled_tasks(&at(minute.0, minute.1))
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(states(&read(&f, &task.id)), [RunState::Queued]);
        set_status(&f, &thread, ThreadStatus::Idle);
        let due = f.engine.tick_scheduled_tasks(&at(10, 31)).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(states(&read(&f, &task.id)), [RunState::Starting]);
    }

    #[test]
    fn what_is_gone_pauses_the_task_with_a_reason() {
        let f = fixture();
        let (bound, thread) = bound(&f);
        let plain = saved(&f, task(&f.project));
        f.engine.delete_thread(&thread, false).unwrap();
        f.engine.tick_scheduled_tasks(&at(9, 1)).unwrap();
        let task = read(&f, &bound.id);
        assert!(!task.enabled);
        assert_eq!(task.pause_reason.as_deref(), Some("Its chat was deleted."));
        f.engine.remove_project(&f.project).unwrap();
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(9, 30))
                .unwrap()
                .is_empty()
        );
        let task = read(&f, &plain.id);
        assert_eq!(
            task.pause_reason.as_deref(),
            Some("Its project was removed.")
        );
    }

    #[test]
    fn a_one_time_task_set_in_the_past_by_a_sleep_still_runs_once() {
        let f = fixture();
        saved(
            &f,
            ScheduledTask {
                schedule: Schedule::Once {
                    at: millis(&at(9, 10)),
                },
                ..task(&f.project)
            },
        );
        let due = f.engine.tick_scheduled_tasks(&at(14, 0)).unwrap();
        assert_eq!(due.len(), 1);
        let task = &due[0].task.id;
        f.engine
            .task_run_sent(task, &due[0].run_id, millis(&at(14, 0)))
            .unwrap();
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(15, 0))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn run_now_does_not_use_up_a_one_time_task_and_refuses_a_second() {
        let f = fixture();
        let task = saved(
            &f,
            ScheduledTask {
                schedule: Schedule::Once {
                    at: millis(&at(12, 0)),
                },
                ..task(&f.project)
            },
        );
        assert!(
            f.engine
                .run_scheduled_task_now(&task.id, &at(9, 1))
                .unwrap()
                .is_some()
        );
        assert!(
            f.engine
                .run_scheduled_task_now(&task.id, &at(9, 2))
                .is_err()
        );
        assert_eq!(read(&f, &task.id).next_run_at, Some(millis(&at(12, 0))));
    }

    #[test]
    fn workflow_schedules_move_to_tasks_once() {
        let f = fixture();
        let workflow = |id: &str, trigger: &str, project: bool| WorkflowConfig {
            id: id.into(),
            name: id.into(),
            trigger: trigger.into(),
            prompt: "Do it.".into(),
            enabled: true,
            schedule: Some(WorkflowSchedule::Daily {
                hour: 9,
                minute: 0,
                weekdays_only: true,
            }),
            project_id: project.then(|| f.project.clone()),
        };
        f.engine
            .update_settings(|s| {
                s.workflows = vec![workflow("a", "/a", true), workflow("b", "", false)];
            })
            .unwrap();
        f.engine
            .store()
            .delete_setting("workflow_schedules_moved")
            .unwrap();
        f.engine.move_workflow_schedules(&at(8, 0)).unwrap();

        let kept = f.engine.settings().unwrap().workflows;
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].id.as_str(), kept[0].schedule), ("a", None));
        let a = read(&f, "workflow-a");
        assert_eq!(a.project_id.as_ref(), Some(&f.project));
        assert_eq!(a.next_run_at, Some(millis(&at(9, 0))));
        assert!(matches!(&a.schedule, Schedule::At { weekdays, .. } if weekdays.len() == 5));
        let b = read(&f, "workflow-b");
        assert!(!b.enabled && b.pause_reason.is_some());

        // Deleted, it does not come back.
        f.engine.delete_scheduled_task("workflow-a").unwrap();
        f.engine.move_workflow_schedules(&at(8, 0)).unwrap();
        assert!(f.engine.scheduled_task("workflow-a").unwrap().is_none());
    }

    #[test]
    fn a_fresh_session_is_not_told_what_was_said_before() {
        let f = fixture();
        let chat = f
            .engine
            .create_thread(&f.project, "Watch", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let agent = f.engine.agents().into_iter().find(|a| a.offline).unwrap();
        let turn = |words: &str| {
            let plan = f.engine.begin_turn(&chat, &agent, words, false).unwrap();
            set_status(&f, &chat, ThreadStatus::Idle);
            plan
        };
        turn("Remember the word zebra.");
        // A new session is otherwise handed the chat.
        assert!(turn("Again.").prompt_text.contains("zebra"));
        f.engine.start_fresh_context(&chat).unwrap();
        let fresh = turn("Check the build.");
        assert!(
            !fresh.prompt_text.contains("zebra"),
            "{}",
            fresh.prompt_text
        );
    }
}
