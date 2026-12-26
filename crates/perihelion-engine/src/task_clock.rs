//! When scheduled tasks run. Every due time comes from the stored task, so a
//! restart neither repeats nor forgets a run, and a run is claimed by writing
//! the task's next revision, so two windows cannot both start it.
//!
//! As T3 Code: an interval keeps its cadence, a time of day missed by more
//! than ten minutes is skipped, a late one-time task still runs, and a task
//! has one run waiting at most.

use jiff::ZonedDateTime;
use perihelion_core::{Thread, ThreadId, ThreadStatus, TimestampMs};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::schedule::Schedule;
use crate::scheduled_tasks::{
    CHOOSE_PROJECT, RunState, ScheduledTask, TaskDestination, TaskRun, TaskWorkspace, encode,
};
use crate::settings::{RuntimeMode, WorkflowConfig};
use crate::threads::Isolation;
use crate::turn::{TurnPlan, UserMessageContext};
use crate::worktree_setup::WorktreeScripts;

/// How many runs of one task are kept, as T3 keeps of a task's deliveries.
pub const RUNS_KEPT: usize = 50;
/// How long a claim lasts when its process can't be asked whether it lives.
const CLAIM_TIMEOUT_MS: i64 = 10 * 60_000;

const MISSED_RUN: &str = "Missed a scheduled run because Perihelion was not open at that time.";
/// Runs of all tasks that may be open at once. T3 names no limit.
const MAX_OPEN_RUNS: usize = 5;
const STILL_RUNNING: &str = "Skipped: the run before it had not finished.";
const TOO_MANY_OPEN: &str = "Skipped: five scheduled runs were already open.";
const CLAIM_LOST: &str = "This run is no longer waiting to be sent.";
const ARCHIVED_CHAT: &str = "Its chat is archived.";
const CHAT_CLOSED: &str = "Its chat was closed before this run was sent.";
const WAITING_FOR_ROOM: &str = "Waiting: five scheduled runs are already open.";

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

impl TaskDispatch {
    fn run(&self) -> Option<&TaskRun> {
        self.task.runs.iter().find(|run| run.id == self.run_id)
    }

    /// Tells this claim from a later one of the same run.
    fn claimed_at(&self) -> Option<TimestampMs> {
        self.run().map(|run| run.started_at)
    }
}

fn millis(now: &ZonedDateTime) -> TimestampMs {
    now.timestamp().as_millisecond()
}

fn new_run(
    now: &ZonedDateTime,
    state: RunState,
    manual: bool,
    slot: Option<TimestampMs>,
) -> TaskRun {
    TaskRun {
        id: perihelion_core::ItemId::generate().0,
        started_at: millis(now),
        state,
        manual,
        thread_id: None,
        error: None,
        sent_at: None,
        owner: None,
        turn: None,
        slot,
        date: slot
            .and_then(|slot| crate::schedule::zoned(slot, now))
            .map(|slot| slot.date().to_string()),
    }
}

impl ScheduledTask {
    fn push_run(&mut self, run: TaskRun) {
        self.runs.insert(0, run);
        // An open run is never forgotten.
        let mut kept = 0;
        self.runs.retain(|run| {
            kept += 1;
            kept <= RUNS_KEPT || run.state.is_open()
        });
    }

    fn has_run(&self, state: RunState) -> bool {
        self.runs.iter().any(|run| run.state == state)
    }

    /// Whether a run of it is claimed or with its agent.
    fn is_going(&self) -> bool {
        self.has_run(RunState::Starting) || self.has_run(RunState::Running)
    }

    /// Notes a slot that passes unused, once until a run starts again.
    fn skip(&mut self, now: &ZonedDateTime, slot: TimestampMs, why: &str) {
        let noted = self
            .runs
            .first()
            .is_some_and(|run| run.state == RunState::Skipped);
        if !noted {
            let mut run = new_run(now, RunState::Skipped, false, Some(slot));
            run.error = Some(why.into());
            self.push_run(run);
        }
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
        crate::scheduled_tasks::drop_unsent(self);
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

    fn task_owners(&self) -> std::path::PathBuf {
        self.inner.data_dir.join("task-owners")
    }

    /// The name this process claims under, holding its file locked.
    fn task_owner(&self) -> Option<String> {
        let owner = self.inner.task_owner.get_or_init(|| {
            let dir = self.task_owners();
            let name = perihelion_core::ItemId::generate().0;
            let made = std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::File::create(dir.join(&name)))
                .and_then(|file| file.lock().map(|()| file));
            match made {
                Ok(file) => Some((name, file)),
                Err(error) => {
                    log::warn!("claims will only expire by time: {error}");
                    None
                }
            }
        });
        owner.as_ref().map(|(name, _)| name.clone())
    }

    /// Whether the process that claimed under `owner` has ended.
    fn owner_gone(&self, owner: &str) -> bool {
        match std::fs::File::open(self.task_owners().join(owner)) {
            Ok(file) => {
                let gone = file.try_lock().is_ok();
                if gone {
                    // A missing file says the same.
                    let _ = std::fs::remove_file(self.task_owners().join(owner));
                }
                gone
            }
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    fn open_runs(&self) -> Result<usize> {
        Ok(self
            .scheduled_tasks()?
            .iter()
            .flat_map(|task| &task.runs)
            .filter(|run| matches!(run.state, RunState::Starting | RunState::Running))
            .count())
    }

    fn tick_task(&self, seen: &ScheduledTask, now: &ZonedDateTime) -> Result<Option<TaskDispatch>> {
        let id = seen.id.as_str();
        let at = millis(now);
        // A run stuck before its turn holds its task until its chat is closed.
        let closed = |run: &TaskRun| {
            run.state == RunState::Starting
                && run
                    .thread_id
                    .as_ref()
                    .is_some_and(|chat| match self.store().get_thread(chat) {
                        Ok(Some(thread)) => thread.status == ThreadStatus::Archived,
                        Ok(None) => true,
                        Err(_) => false,
                    })
        };
        if seen.runs.iter().any(closed) {
            self.change_task(id, |task| {
                let Some(run) = task.runs.iter_mut().find(|run| closed(run)) else {
                    return false;
                };
                run.state = RunState::Failed;
                run.error = Some(CHAT_CLOSED.into());
                true
            })?;
        }
        // A claim whose process ended waits to be taken again. One that lives,
        // however long it takes, may still send.
        let stale = |run: &TaskRun| {
            run.state == RunState::Starting
                && match &run.owner {
                    Some(owner) => self.owner_gone(owner),
                    None => at - run.started_at > CLAIM_TIMEOUT_MS,
                }
        };
        if seen.runs.iter().any(stale) {
            self.change_task(id, |task| {
                let Some(run) = task.runs.iter_mut().find(|run| stale(run)) else {
                    return false;
                };
                run.state = RunState::Queued;
                run.owner = None;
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
        let last = task.runs.iter().find(|run| run.slot.is_some());
        let ran_on = last.and_then(|run| run.date.as_deref()?.parse().ok());
        let last = last.and_then(|run| run.slot);
        if task.enabled
            && let Some(slot) = self.scheduled_task(id)?.and_then(|t| t.next_run_at)
            && let Some(back) = task.schedule.brought_back(slot, last, ran_on, now)
        {
            self.change_task(id, |task| {
                let same = task.next_run_at == Some(slot);
                if same {
                    task.next_run_at = Some(back);
                }
                same
            })?;
        }
        let due = task.enabled && task.next_run_at.is_some_and(|due| due <= at);
        if !due && !task.has_run(RunState::Queued) {
            return Ok(None);
        }
        let full = self.open_runs()? >= MAX_OPEN_RUNS;
        if !full
            && task.has_run(RunState::Queued)
            && let Some(dispatch) = self.claim_queued(id, at)?
        {
            return Ok(Some(dispatch));
        }
        self.claim_due(id, now, full)
    }

    fn claim_queued(&self, id: &str, at: TimestampMs) -> Result<Option<TaskDispatch>> {
        let owner = self.task_owner();
        let mut claimed = None;
        let task = self.change_task(id, |task| {
            claimed = None;
            if task.is_going() {
                return false;
            }
            // Without a chat of its own yet there is nothing to wait for.
            let chat = task.bound_thread().cloned();
            let archived = chat.as_ref().is_some_and(|chat| {
                matches!(
                    self.store().get_thread(chat),
                    Ok(Some(thread)) if thread.status == ThreadStatus::Archived
                )
            });
            if !archived && chat.is_some_and(|chat| self.chat_is_busy(&chat)) {
                return false;
            }
            // The oldest one waiting.
            let Some(run) = task
                .runs
                .iter_mut()
                .rev()
                .find(|r| r.state == RunState::Queued)
            else {
                return false;
            };
            if archived {
                run.state = RunState::Failed;
                run.error = Some(ARCHIVED_CHAT.into());
            } else {
                run.state = RunState::Starting;
                run.started_at = at;
                run.owner = owner.clone();
                run.error = None;
                claimed = Some(run.id.clone());
            }
            true
        })?;
        Ok(task
            .zip(claimed)
            .map(|(task, run_id)| TaskDispatch { task, run_id }))
    }

    fn claim_due(&self, id: &str, now: &ZonedDateTime, full: bool) -> Result<Option<TaskDispatch>> {
        let at = millis(now);
        let owner = self.task_owner();
        let mut claimed = None;
        let task = self.change_task(id, |task| {
            claimed = None;
            let Some(due) = task.next_run_at.filter(|due| task.enabled && *due <= at) else {
                return false;
            };
            let once = matches!(task.schedule, Schedule::Once { .. });
            let open = task.runs.iter().any(|run| run.state.is_open());
            if open || full {
                // A one-time task has no other slot: it waits, and says so.
                if once {
                    if open {
                        return false;
                    }
                    let mut waiting = new_run(now, RunState::Queued, false, Some(due));
                    waiting.error = Some(WAITING_FOR_ROOM.into());
                    task.run_count += 1;
                    task.push_run(waiting);
                    task.next_run_at = None;
                    return true;
                }
                // A waiting run stands for the slot, and already shows.
                if task.is_going() {
                    task.skip(now, due, STILL_RUNNING);
                } else if !open {
                    task.skip(now, due, TOO_MANY_OPEN);
                }
                task.next_run_at = task.schedule.next_run(now, Some(due));
                return true;
            }
            let next = task.schedule.next_run(now, Some(due));
            let Some(slot) = task.schedule.slot_to_run(due, now) else {
                let mut missed = new_run(now, RunState::Failed, false, Some(due));
                missed.error = Some(MISSED_RUN.into());
                task.push_run(missed);
                task.next_run_at = next;
                return true;
            };
            task.next_run_at = next;
            let queued = task
                .bound_thread()
                .is_some_and(|thread| self.chat_is_busy(thread));
            let state = if queued {
                RunState::Queued
            } else {
                RunState::Starting
            };
            let mut run = new_run(now, state, false, Some(slot));
            if !queued {
                run.owner = owner.clone();
                claimed = Some(run.id.clone());
            }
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
        let Some(seen) = self.scheduled_task(id)? else {
            return Err(Error::not_found("scheduled task", id));
        };
        if seen.needs_project() {
            return Err(Error::Invalid(CHOOSE_PROJECT.into()));
        }
        if let Some(reason) = self.task_target_problem(&seen)? {
            return Err(Error::Invalid(reason));
        }
        if self.open_runs()? >= MAX_OPEN_RUNS {
            return Err(Error::Invalid(
                "Five scheduled runs are open. Try again when one ends.".into(),
            ));
        }
        let owner = self.task_owner();
        let mut claimed = None;
        let task = self.change_task(id, |task| {
            claimed = None;
            if task.runs.iter().any(|run| run.state.is_open()) {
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
            let mut run = new_run(now, state, true, None);
            if !queued {
                run.owner = owner.clone();
                claimed = Some(run.id.clone());
            }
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

    /// Whether the stored run is still the one this dispatch claimed, unsent.
    pub fn claim_holds(&self, dispatch: &TaskDispatch) -> Result<bool> {
        Ok(self.scheduled_task(&dispatch.task.id)?.is_some_and(|task| {
            task.runs.iter().any(|run| {
                run.id == dispatch.run_id
                    && run.state == RunState::Starting
                    && Some(run.started_at) == dispatch.claimed_at()
            })
        }))
    }

    /// Refuses to send a run that was released, paused, edited or deleted
    /// since it was claimed, and removes the chat made for it.
    fn check_task_claim(&self, dispatch: &TaskDispatch, chat: &ThreadId) -> Result<()> {
        if self.claim_holds(dispatch)? {
            if self.thread_of(chat)?.status == ThreadStatus::Archived {
                return Err(Error::Invalid(ARCHIVED_CHAT.into()));
            }
            return Ok(());
        }
        self.discard_task_chat(dispatch, chat)?;
        Err(Error::Invalid(CLAIM_LOST.into()))
    }

    /// Removes a chat a run made and never used, unless the task still needs it.
    fn discard_task_chat(&self, dispatch: &TaskDispatch, chat: &ThreadId) -> Result<()> {
        if dispatch.task.bound_thread().is_some() || !self.store().list_items(chat)?.is_empty() {
            return Ok(());
        }
        let wanted = self.scheduled_task(&dispatch.task.id)?.is_some_and(|task| {
            task.bound_thread() == Some(chat)
                || task
                    .runs
                    .iter()
                    .any(|run| run.state.is_open() && run.thread_id.as_ref() == Some(chat))
        });
        if !wanted {
            log::info!("removing the unused chat of a scheduled run");
            self.delete_thread(chat, true)?;
        }
        Ok(())
    }

    /// Makes or finds the chat of a claimed run and records it on the run.
    pub fn prepare_task_run(&self, dispatch: &TaskDispatch) -> Result<PreparedRun> {
        if !self.claim_holds(dispatch)? {
            return Err(Error::Invalid(CLAIM_LOST.into()));
        }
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
                (thread, false)
            }
            None => (self.task_chat(dispatch)?, true),
        };
        let written = self.change_task(&task.id, |stored| {
            let claimed = dispatch.claimed_at();
            let Some(run) = stored.runs.iter_mut().find(|r| {
                r.id == dispatch.run_id
                    && r.state == RunState::Starting
                    && Some(r.started_at) == claimed
            }) else {
                return false;
            };
            run.thread_id = Some(thread.id.clone());
            if stored.destination != TaskDestination::NewThread && stored.thread_id.is_none() {
                stored.thread_id = Some(thread.id.clone());
            }
            true
        })?;
        if written.is_none() {
            self.discard_task_chat(dispatch, &thread.id)?;
            return Err(Error::Invalid(CLAIM_LOST.into()));
        }
        let scripts = (created && thread.worktree_path.is_some())
            .then(|| self.worktree_scripts(&thread).ok())
            .flatten();
        Ok(PreparedRun { thread, scripts })
    }

    /// The chat a released claim of this run left unused, else a new one.
    fn task_chat(&self, dispatch: &TaskDispatch) -> Result<Thread> {
        if let Some(id) = dispatch.run().and_then(|run| run.thread_id.as_ref())
            && let Some(thread) = self.store().get_thread(id)?
            && self.store().list_items(id)?.is_empty()
        {
            return Ok(thread);
        }
        let thread = self.make_task_chat(&dispatch.task)?;
        // An agent never writes a task looser than its own chat, so one in Full
        // access comes from a chat in Full access.
        if let Some(path) = &thread.worktree_path
            && dispatch.task.runtime_mode != RuntimeMode::FullAccess
            && self
                .task_author(&dispatch.task.id, &dispatch.run_id)?
                .is_some()
        {
            self.note_new_worktree(path, true)?;
        }
        Ok(thread)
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

    /// Begins the turn that carries a claimed run and records it on the run
    /// right away, so nothing slow lies between. A run taken back meanwhile is
    /// not sent.
    pub fn begin_task_turn(
        &self,
        dispatch: &TaskDispatch,
        thread_id: &ThreadId,
        choice: &AgentChoice,
        user_text: &str,
        native_alive: bool,
        context: UserMessageContext,
    ) -> Result<TurnPlan> {
        self.check_task_claim(dispatch, thread_id)?;
        let run = (dispatch.task.id.as_str(), dispatch.run_id.as_str());
        if let Some(refusal) = self.task_turn_refusal(run, thread_id, &choice.provider)? {
            return Err(Error::Invalid(refusal));
        }
        let plan =
            self.begin_turn_with_context(thread_id, choice, user_text, native_alive, context)?;
        self.record_task_turn(dispatch, &plan)?;
        Ok(plan)
    }

    /// Records `plan` as the run's turn, or ends it unsent when the claim is gone.
    pub(crate) fn record_task_turn(&self, dispatch: &TaskDispatch, plan: &TurnPlan) -> Result<()> {
        self.task_run_sent(dispatch, plan.run.ordinal, perihelion_core::now_ms())
            .inspect_err(|_| self.recorder(plan).finish_if_needed())
    }

    /// The run's prompt goes to its agent, as turn `turn` of its chat.
    fn task_run_sent(&self, dispatch: &TaskDispatch, turn: u32, now: TimestampMs) -> Result<()> {
        let claimed = dispatch.claimed_at();
        let written = self.change_task(&dispatch.task.id, |task| {
            let Some(run) = task.runs.iter_mut().find(|run| {
                run.id == dispatch.run_id
                    && run.state == RunState::Starting
                    && Some(run.started_at) == claimed
            }) else {
                return false;
            };
            run.state = RunState::Running;
            run.sent_at = Some(now);
            run.turn = Some(turn);
            true
        })?;
        match written {
            Some(_) => Ok(()),
            None => Err(Error::Invalid(CLAIM_LOST.into())),
        }
    }

    /// Puts a claimed run back to wait for its chat.
    pub fn requeue_task_run(&self, dispatch: &TaskDispatch) -> Result<()> {
        self.change_claimed(dispatch, |run| {
            run.state = RunState::Queued;
            run.owner = None;
        })?;
        Ok(())
    }

    /// False when the run is no longer this dispatch's to fail.
    pub fn fail_task_run(&self, dispatch: &TaskDispatch, error: &str) -> Result<bool> {
        self.change_claimed(dispatch, |run| {
            run.state = RunState::Failed;
            run.error = Some(error.to_owned());
        })
    }

    fn change_claimed(
        &self,
        dispatch: &TaskDispatch,
        change: impl Fn(&mut TaskRun),
    ) -> Result<bool> {
        let claimed = dispatch.claimed_at();
        let written = self.change_task(&dispatch.task.id, |task| {
            let Some(run) = task.runs.iter_mut().find(|run| {
                run.id == dispatch.run_id
                    && matches!(run.state, RunState::Starting | RunState::Running)
                    && Some(run.started_at) == claimed
            }) else {
                return false;
            };
            change(run);
            true
        })?;
        Ok(written.is_some())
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
            let task = self.task_of_workflow(workflow, old.into(), now)?;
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
        now: &ZonedDateTime,
    ) -> Result<ScheduledTask> {
        let project = workflow.project_id.clone();
        let worktree = (project.as_ref())
            .and_then(|id| self.new_worktree(id).ok())
            .is_none_or(|new| new.value);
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
        if task.project_id.is_none() {
            task.pause(CHOOSE_PROJECT.into());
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

    /// Ends the window `other`, and waits until the system knows. A program that
    /// another test starts right now holds a copy of the lock until it runs.
    fn end(other: Engine) {
        let lock = other.task_owners().join(other.task_owner().unwrap());
        drop(other);
        let lock = std::fs::File::open(lock).unwrap();
        for _ in 0..1000 {
            if lock.try_lock().is_ok() {
                // Not by closing it: that can be copied in the same way.
                lock.unlock().unwrap();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the lock of a window that ended is still held");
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
        // Its process lives: it may only be slow.
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(9, 41))
                .unwrap()
                .is_empty()
        );
        // With no process to ask, time decides.
        f.engine
            .change_task(&id, |task| {
                task.runs[0].owner = None;
                true
            })
            .unwrap();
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
            .task_run_sent(&due[0], 1, millis(&at(9, 30)))
            .unwrap();
        let task = read(&f, &task.id);
        assert_eq!(task.thread_id, None);
        assert_eq!(task.runs[0].thread_id.as_ref(), Some(&run.thread.id));
        assert_eq!(states(&task), [RunState::Running]);
    }

    #[test]
    fn one_chat_is_made_once_and_then_kept() {
        let f = fixture();
        saved(
            &f,
            ScheduledTask {
                destination: TaskDestination::Continue,
                ..task(&f.project)
            },
        );
        let due = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        let first = f.engine.prepare_task_run(&due[0]).unwrap().thread.id;
        f.engine
            .task_run_sent(&due[0], 1, millis(&at(9, 30)))
            .unwrap();
        // The run has ended, so the next slot is free.
        f.engine.fail_task_run(&due[0], "done").unwrap();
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
        f.engine
            .task_run_sent(&due[0], 1, millis(&at(14, 0)))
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
        assert!(!b.enabled && b.needs_project());
        // Resuming it as it is would run it in no project.
        let refused = f
            .engine
            .set_scheduled_task_enabled("workflow-b", true, &at(8, 0))
            .unwrap_err();
        assert!(refused.to_string().contains(CHOOSE_PROJECT), "{refused}");
        assert!(
            f.engine
                .run_scheduled_task_now("workflow-b", &at(8, 0))
                .is_err()
        );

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

    fn chats(f: &Fixture) -> usize {
        f.engine.threads(&f.project).unwrap().len()
    }

    #[test]
    fn a_run_taken_back_is_not_prepared_and_leaves_no_chat() {
        let f = fixture();
        let claim = |f: &Fixture| {
            let task = saved(f, task(&f.project));
            f.engine
                .run_scheduled_task_now(&task.id, &at(9, 0))
                .unwrap()
                .unwrap()
        };

        let deleted = claim(&f);
        f.engine.delete_scheduled_task(&deleted.task.id).unwrap();
        assert!(f.engine.prepare_task_run(&deleted).is_err());

        let edited = claim(&f);
        let stored = read(&f, &edited.task.id);
        saved(
            &f,
            ScheduledTask {
                prompt: "Something else.".into(),
                ..stored
            },
        );
        assert!(f.engine.prepare_task_run(&edited).is_err());

        let task = saved(&f, task(&f.project));
        let other = Engine::open(&f.dir.path().join("data")).unwrap();
        let released = other
            .run_scheduled_task_now(&task.id, &at(9, 0))
            .unwrap()
            .unwrap();
        end(other);
        f.engine.tick_scheduled_tasks(&at(9, 11)).unwrap();
        assert!(f.engine.prepare_task_run(&released).is_err());
        assert_eq!(chats(&f), 0);

        // Paused after its chat was made, on its own schedule.
        let task = saved(&f, crate::scheduled_tasks::tests::task(&f.project));
        let due = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        let due = due.iter().find(|due| due.task.id == task.id).unwrap();
        let chat = f.engine.prepare_task_run(due).unwrap().thread.id;
        f.engine
            .set_scheduled_task_enabled(&task.id, false, &at(9, 30))
            .unwrap();
        assert!(f.engine.check_task_claim(due, &chat).is_err());
        assert!(f.engine.store().get_thread(&chat).unwrap().is_none());
        assert!(!f.engine.fail_task_run(due, "late").unwrap());
    }

    #[test]
    fn a_slot_passes_while_a_run_is_open_and_says_so_once() {
        let f = fixture();
        let id = saved(&f, task(&f.project)).id;
        let due = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        f.engine
            .task_run_sent(&due[0], 1, millis(&at(9, 30)))
            .unwrap();
        for hour in [10, 11] {
            assert!(
                f.engine
                    .tick_scheduled_tasks(&at(hour, 0))
                    .unwrap()
                    .is_empty()
            );
        }
        let task = read(&f, &id);
        assert_eq!(states(&task), [RunState::Skipped, RunState::Running]);
        assert_eq!(task.runs[0].error.as_deref(), Some(STILL_RUNNING));
        assert_eq!(task.next_run_at, Some(millis(&at(11, 30))));
        assert!(f.engine.run_scheduled_task_now(&id, &at(11, 1)).is_err());
    }

    #[test]
    fn five_runs_may_be_open_at_once() {
        let f = fixture();
        let ids: Vec<_> = (0..6).map(|_| saved(&f, task(&f.project)).id).collect();
        assert_eq!(f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap().len(), 5);
        let left: Vec<_> = ids
            .iter()
            .map(|id| read(&f, id))
            .filter(|task| states(task) == [RunState::Skipped])
            .collect();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].runs[0].error.as_deref(), Some(TOO_MANY_OPEN));
        assert!(
            f.engine
                .run_scheduled_task_now(&left[0].id, &at(9, 31))
                .is_err()
        );
    }

    #[test]
    fn an_open_run_is_never_forgotten() {
        let mut task = ScheduledTask::default();
        task.push_run(new_run(&at(9, 0), RunState::Running, false, None));
        for _ in 1..60 {
            task.push_run(new_run(&at(9, 0), RunState::Failed, false, None));
        }
        assert_eq!(task.runs.len(), RUNS_KEPT + 1);
        assert_eq!(task.runs.last().unwrap().state, RunState::Running);
    }

    #[test]
    fn a_claim_of_a_window_that_ended_is_taken_at_once() {
        let f = fixture();
        let id = saved(&f, task(&f.project)).id;
        let other = Engine::open(&f.dir.path().join("data")).unwrap();
        assert_eq!(other.tick_scheduled_tasks(&at(9, 30)).unwrap().len(), 1);
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(9, 30))
                .unwrap()
                .is_empty()
        );
        end(other);
        assert_eq!(f.engine.tick_scheduled_tasks(&at(9, 31)).unwrap().len(), 1);
        assert_eq!(states(&read(&f, &id)), [RunState::Starting]);
    }

    #[test]
    fn a_released_claim_of_a_daily_run_is_not_called_missed() {
        let f = fixture();
        let daily = ScheduledTask {
            schedule: Schedule::At {
                hour: 10,
                minute: 0,
                weekdays: Vec::new(),
            },
            ..task(&f.project)
        };
        let id = saved(&f, daily).id;
        let other = Engine::open(&f.dir.path().join("data")).unwrap();
        other.tick_scheduled_tasks(&at(10, 0)).unwrap();
        end(other);
        assert_eq!(f.engine.tick_scheduled_tasks(&at(10, 15)).unwrap().len(), 1);
        let task = read(&f, &id);
        assert_eq!(states(&task), [RunState::Starting]);
        assert_eq!(task.run_count, 1);
    }

    #[test]
    fn a_clock_that_was_ahead_does_not_stop_the_task() {
        let f = fixture();
        // Saved while the clock said 14:00.
        let id = f
            .engine
            .save_scheduled_task(task(&f.project), &at(14, 0))
            .unwrap()
            .id;
        f.engine.tick_scheduled_tasks(&at(9, 0)).unwrap();
        assert_eq!(read(&f, &id).next_run_at, Some(millis(&at(9, 30))));
    }

    /// Claims "Run now" of a task and makes its chat.
    fn prepared(f: &Fixture, task: ScheduledTask) -> (TaskDispatch, ThreadId) {
        let task = saved(f, task);
        let due = f
            .engine
            .run_scheduled_task_now(&task.id, &at(9, 0))
            .unwrap()
            .unwrap();
        let chat = f.engine.prepare_task_run(&due).unwrap().thread.id;
        (due, chat)
    }

    fn offline(f: &Fixture) -> AgentChoice {
        f.engine.agents().into_iter().find(|a| a.offline).unwrap()
    }

    fn turn_status(f: &Fixture, chat: &ThreadId) -> perihelion_core::RunStatus {
        f.engine.store().latest_run(chat).unwrap().unwrap().status
    }

    #[test]
    fn a_turn_is_recorded_on_its_run_as_it_begins() {
        let f = fixture();
        let (due, chat) = prepared(&f, task(&f.project));
        let context = UserMessageContext::default();
        f.engine
            .begin_task_turn(&due, &chat, &offline(&f), "go", false, context)
            .unwrap();
        let run = read(&f, &due.task.id).runs.remove(0);
        assert_eq!((run.state, run.turn), (RunState::Running, Some(1)));
    }

    #[test]
    fn a_turn_whose_run_was_taken_back_ends_unsent() {
        let f = fixture();
        let (due, chat) = prepared(&f, task(&f.project));
        let plan = f
            .engine
            .begin_turn(&chat, &offline(&f), "go", false)
            .unwrap();
        // Paused while the turn was made ready, a run by hand too.
        f.engine
            .set_scheduled_task_enabled(&due.task.id, false, &at(9, 1))
            .unwrap();
        assert!(f.engine.record_task_turn(&due, &plan).is_err());
        assert_ne!(turn_status(&f, &chat), perihelion_core::RunStatus::Running);
        assert_eq!(states(&read(&f, &due.task.id)), [RunState::Failed]);
    }

    #[test]
    fn closing_the_chat_ends_a_run_stuck_before_its_turn() {
        let f = fixture();
        let (due, chat) = prepared(&f, task(&f.project));
        set_status(&f, &chat, ThreadStatus::Archived);
        f.engine.tick_scheduled_tasks(&at(9, 1)).unwrap();
        let run = read(&f, &due.task.id).runs.remove(0);
        assert_eq!(run.error.as_deref(), Some(CHAT_CLOSED));
    }

    #[test]
    fn a_task_moved_to_another_chat_does_not_send_to_the_old_one() {
        let f = fixture();
        let (task, old) = bound(&f);
        let due = f
            .engine
            .run_scheduled_task_now(&task.id, &at(9, 0))
            .unwrap()
            .unwrap();
        let new = f
            .engine
            .create_thread(&f.project, "Other", Isolation::ProjectRoot)
            .unwrap()
            .id;
        saved(
            &f,
            ScheduledTask {
                thread_id: Some(new),
                ..read(&f, &task.id)
            },
        );
        let context = UserMessageContext::default();
        assert!(
            f.engine
                .begin_task_turn(&due, &old, &offline(&f), "go", false, context)
                .is_err()
        );
        assert!(f.engine.store().list_items(&old).unwrap().is_empty());
    }

    #[test]
    fn a_daily_run_is_not_repeated_by_a_clock_that_steps_back() {
        let f = fixture();
        let daily = ScheduledTask {
            schedule: Schedule::At {
                hour: 10,
                minute: 0,
                weekdays: Vec::new(),
            },
            ..task(&f.project)
        };
        let id = saved(&f, daily).id;
        let due = f.engine.tick_scheduled_tasks(&at(10, 0)).unwrap();
        f.engine.fail_task_run(&due[0], "done").unwrap();
        let tomorrow = read(&f, &id).next_run_at;
        f.engine.tick_scheduled_tasks(&at(9, 59)).unwrap();
        assert_eq!(read(&f, &id).next_run_at, tomorrow);
    }

    #[test]
    fn a_waiting_one_time_task_moved_to_a_later_time_runs_then_only() {
        let f = fixture();
        for _ in 0..5 {
            saved(&f, task(&f.project));
        }
        let going = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        let once = |at_| Schedule::Once { at: millis(&at_) };
        let id = saved(
            &f,
            ScheduledTask {
                schedule: once(at(9, 40)),
                ..task(&f.project)
            },
        )
        .id;
        f.engine.tick_scheduled_tasks(&at(9, 40)).unwrap();
        assert_eq!(states(&read(&f, &id)), [RunState::Queued]);
        let later = ScheduledTask {
            schedule: once(at(18, 0)),
            ..read(&f, &id)
        };
        f.engine.save_scheduled_task(later, &at(9, 41)).unwrap();
        for run in &going {
            f.engine.delete_scheduled_task(&run.task.id).unwrap();
        }
        let sent = |now| {
            let due = f.engine.tick_scheduled_tasks(&now).unwrap();
            due.iter().filter(|run| run.task.id == id).count()
        };
        assert_eq!(sent(at(9, 42)), 0);
        assert_eq!(sent(at(18, 0)), 1);
    }

    #[test]
    fn a_one_time_task_with_no_room_waits_and_says_so() {
        let f = fixture();
        for _ in 0..5 {
            saved(&f, task(&f.project));
        }
        let once = saved(
            &f,
            ScheduledTask {
                schedule: Schedule::Once {
                    at: millis(&at(9, 40)),
                },
                ..task(&f.project)
            },
        );
        let going = f.engine.tick_scheduled_tasks(&at(9, 30)).unwrap();
        assert!(
            f.engine
                .tick_scheduled_tasks(&at(9, 40))
                .unwrap()
                .is_empty()
        );
        let run = read(&f, &once.id).runs.remove(0);
        assert_eq!(run.state, RunState::Queued);
        assert_eq!(run.error.as_deref(), Some(WAITING_FOR_ROOM));
        f.engine.fail_task_run(&going[0], "done").unwrap();
        let due = f.engine.tick_scheduled_tasks(&at(9, 41)).unwrap();
        assert!(due.iter().any(|due| due.task.id == once.id));
        assert_eq!(read(&f, &once.id).runs[0].error, None);
    }
}
