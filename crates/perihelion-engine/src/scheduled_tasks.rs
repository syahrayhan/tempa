//! Scheduled tasks, after T3 Code's: a prompt that Perihelion sends on a schedule
//! while it is open. They are kept in the store, one document each with a
//! revision, so two Perihelion processes on one data folder agree on who runs what.
//!
//! The user makes them, and an agent can through `schedule_task` (see
//! `schedule_tools`), never looser than itself.

use std::path::Path;

use jiff::ZonedDateTime;
use perihelion_core::{ProjectId, ThreadId, ThreadStatus, TimestampMs};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::schedule::Schedule;
use crate::settings::RuntimeMode;

/// Where a task's runs go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskDestination {
    #[default]
    NewThread,
    /// One chat, carrying on the conversation.
    Continue,
    /// One chat, with a new agent session each run.
    FreshSession,
}

/// How a run reaches a chat that is busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskDelivery {
    #[default]
    Queue,
    /// Join the running turn when the agent can take it without stopping.
    /// None of Perihelion's can yet, so this waits like [`TaskDelivery::Queue`].
    Steer,
}

/// Where a new chat of a task works.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskWorkspace {
    #[default]
    Worktree,
    Project,
    /// A folder that already exists, such as another worktree.
    Checkout {
        path: String,
    },
}

/// The agent a task's new chats use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAgent {
    /// The agent's provider and account, as `AgentChoice::provider_scope`.
    pub scope: String,
    /// `None` uses the agent's own model.
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Waiting for its chat to be free.
    Queued,
    /// Claimed by a Perihelion window, not yet with the agent.
    Starting,
    Running,
    Succeeded,
    Failed,
    /// Its time came while it could not start.
    Skipped,
}

impl RunState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Starting | Self::Running)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Starting | Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Skipped => "Skipped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRun {
    pub id: String,
    pub started_at: TimestampMs,
    pub state: RunState,
    /// Started by "Run now" rather than by the clock.
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub thread_id: Option<ThreadId>,
    #[serde(default)]
    pub error: Option<String>,
    /// When the prompt went to the agent.
    #[serde(default)]
    pub sent_at: Option<TimestampMs>,
    /// The process that claimed it.
    #[serde(default)]
    pub owner: Option<String>,
    /// The ordinal of the turn that carries it in its chat.
    #[serde(default)]
    pub turn: Option<u32>,
    /// The scheduled time this run was for.
    #[serde(default)]
    pub slot: Option<TimestampMs>,
    /// The date of `slot` in the time zone it was claimed in, `2026-12-14`.
    #[serde(default)]
    pub date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduledTask {
    pub id: String,
    pub name: String,
    pub prompt: String,
    /// `None` runs in a chat without a project.
    pub project_id: Option<ProjectId>,
    /// `None` uses the agent new chats of the project use.
    pub agent: Option<TaskAgent>,
    pub workspace: TaskWorkspace,
    /// The permission mode of its runs. Set when the user saves the task.
    pub runtime_mode: RuntimeMode,
    pub schedule: Schedule,
    pub destination: TaskDestination,
    /// The one chat of the other destinations; the first run makes it.
    pub thread_id: Option<ThreadId>,
    pub delivery: TaskDelivery,
    /// A run that ends without a reply settles its chat without an alert.
    pub settle_quiet: bool,
    pub enabled: bool,
    /// Why Perihelion paused it, shown to the user.
    pub pause_reason: Option<String>,
    pub next_run_at: Option<TimestampMs>,
    pub created_at: TimestampMs,
    /// Newest first.
    pub runs: Vec<TaskRun>,
    pub run_count: u32,
}

impl Default for ScheduledTask {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            prompt: String::new(),
            project_id: None,
            agent: None,
            workspace: TaskWorkspace::default(),
            runtime_mode: RuntimeMode::default(),
            // T3's draft: weekdays at 09:00.
            schedule: Schedule::At {
                hour: 9,
                minute: 0,
                weekdays: vec![1, 2, 3, 4, 5],
            },
            destination: TaskDestination::default(),
            thread_id: None,
            delivery: TaskDelivery::default(),
            settle_quiet: true,
            enabled: true,
            pause_reason: None,
            next_run_at: None,
            created_at: 0,
            runs: Vec::new(),
            run_count: 0,
        }
    }
}

pub(crate) const PAST_RUN_TIME: &str = "The run time has passed. Pick a time in the future.";
pub(crate) const PAUSED_BEFORE_SENT: &str = "The task was paused before this run was sent.";
const CHANGED_BEFORE_SENT: &str = "The task was changed before this run was sent.";
/// Why an old workflow schedule that named no project stays paused until the
/// user saves the task.
pub(crate) const CHOOSE_PROJECT: &str = "Choose its project: the old schedule named none.";

fn millis(now: &ZonedDateTime) -> TimestampMs {
    now.timestamp().as_millisecond()
}

fn parse(data: &str) -> Option<ScheduledTask> {
    serde_json::from_str(data)
        .inspect_err(|error| log::warn!("skipping a scheduled task: {error}"))
        .ok()
}

pub(crate) fn encode(task: &ScheduledTask) -> Result<String> {
    serde_json::to_string(task).map_err(|error| Error::Invalid(error.to_string()))
}

impl ScheduledTask {
    /// Resuming it would run it where nobody chose.
    pub fn needs_project(&self) -> bool {
        self.project_id.is_none() && self.pause_reason.as_deref() == Some(CHOOSE_PROJECT)
    }
}

impl Engine {
    /// The tasks with a run in `thread_id`, without reading the others.
    pub(crate) fn tasks_of_thread(&self, thread_id: &ThreadId) -> Result<Vec<ScheduledTask>> {
        Ok(self
            .store()
            .scheduled_tasks_with_thread(&thread_id.0)?
            .iter()
            .filter_map(|data| parse(data))
            .collect())
    }

    /// Every task, newest first, so rows do not move when one runs.
    pub fn scheduled_tasks(&self) -> Result<Vec<ScheduledTask>> {
        let mut tasks: Vec<ScheduledTask> = self
            .store()
            .scheduled_tasks()?
            .iter()
            .filter_map(|(data, _)| parse(data))
            .collect();
        tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        Ok(tasks)
    }

    pub fn scheduled_task(&self, id: &str) -> Result<Option<ScheduledTask>> {
        Ok(self
            .store()
            .scheduled_task(id)?
            .and_then(|(data, _)| parse(&data)))
    }

    /// Reads the task, lets `change` edit it and writes it back, again if
    /// another writer got there first. `None` when the task is gone or
    /// `change` declines.
    pub(crate) fn change_task(
        &self,
        id: &str,
        mut change: impl FnMut(&mut ScheduledTask) -> bool,
    ) -> Result<Option<ScheduledTask>> {
        for _ in 0..16 {
            let Some((data, revision)) = self.store().scheduled_task(id)? else {
                return Ok(None);
            };
            let Some(mut task) = parse(&data) else {
                return Ok(None);
            };
            if !change(&mut task) {
                return Ok(None);
            }
            if self
                .store()
                .replace_scheduled_task(id, revision, &encode(&task)?)?
            {
                return Ok(Some(task));
            }
        }
        Err(Error::Invalid(
            "The scheduled task is being changed elsewhere. Try again.".into(),
        ))
    }

    /// Makes the task (an empty id) or saves the user's edit of it.
    pub fn save_scheduled_task(
        &self,
        mut task: ScheduledTask,
        now: &ZonedDateTime,
    ) -> Result<ScheduledTask> {
        let invalid = |message: &str| Err(Error::Invalid(message.to_owned()));
        task.name = task.name.trim().to_owned();
        task.prompt = task.prompt.trim().to_owned();
        if task.name.is_empty() || task.prompt.is_empty() {
            return invalid("Add a name and a prompt.");
        }
        match &mut task.schedule {
            Schedule::Every { minutes: 0 } => {
                return invalid("Enter an interval of at least one minute.");
            }
            Schedule::At {
                hour,
                minute,
                weekdays,
            } => {
                if *hour > 23 || *minute > 59 || weekdays.iter().any(|day| *day > 6) {
                    return invalid("Enter a time like 09:00.");
                }
                weekdays.sort_unstable();
                weekdays.dedup();
                if weekdays.len() == 7 {
                    weekdays.clear();
                }
            }
            Schedule::Once { at } if task.enabled && *at <= millis(now) => {
                return invalid(PAST_RUN_TIME);
            }
            Schedule::Every { .. } | Schedule::Once { .. } => {}
        }
        if task.destination == TaskDestination::NewThread {
            task.thread_id = None;
        }
        if let Some(reason) = self.task_target_problem(&task)? {
            return Err(Error::Invalid(reason));
        }
        task.pause_reason = None;
        let next = |task: &ScheduledTask| {
            task.enabled
                .then(|| task.schedule.next_run(now, None))
                .flatten()
        };
        if task.id.is_empty() {
            task.id = perihelion_core::ItemId::generate().0;
            task.created_at = millis(now);
            task.runs.clear();
            task.run_count = 0;
            task.next_run_at = next(&task);
            self.store()
                .insert_scheduled_task(&task.id, &encode(&task)?)?;
            return Ok(task);
        }
        let id = task.id.clone();
        let saved = self.change_task(&id, |stored| {
            let same_slot = stored.schedule == task.schedule
                && stored.enabled == task.enabled
                && stored.next_run_at.is_some();
            let mut edited = task.clone();
            edited.created_at = stored.created_at;
            edited.run_count = stored.run_count;
            edited.runs = std::mem::take(&mut stored.runs);
            edited.next_run_at = if same_slot {
                stored.next_run_at
            } else {
                next(&edited)
            };
            // A first run may have made the chat since the form was opened.
            if edited.thread_id.is_none() && edited.destination == stored.destination {
                edited.thread_id = stored.thread_id.clone();
            }
            if stored.enabled && !edited.enabled {
                drop_unsent(&mut edited);
            }
            // A run claimed for what the task was must not go as what it was.
            let goes = |t: &ScheduledTask| {
                (
                    t.prompt.clone(),
                    t.project_id.clone(),
                    t.agent.clone(),
                    t.workspace.clone(),
                    t.runtime_mode,
                    t.destination,
                    t.thread_id.clone(),
                )
            };
            let changed = goes(stored) != goes(&edited);
            // One that waits for the old time would go besides the new one.
            let moved = stored.schedule != edited.schedule;
            for run in &mut edited.runs {
                let unsent = matches!(run.state, RunState::Starting | RunState::Queued);
                if (changed && run.state == RunState::Starting) || (moved && unsent && !run.manual)
                {
                    run.state = RunState::Failed;
                    run.error = Some(CHANGED_BEFORE_SENT.into());
                }
            }
            *stored = edited;
            true
        })?;
        let saved =
            saved.ok_or_else(|| Error::Invalid("This scheduled task no longer exists.".into()))?;
        // Saved again, so it is the user's words, unless an agent's tool says so.
        self.forget_task_author(&id)?;
        Ok(saved)
    }

    /// Pauses or resumes a task.
    pub fn set_scheduled_task_enabled(
        &self,
        id: &str,
        enabled: bool,
        now: &ZonedDateTime,
    ) -> Result<()> {
        let Some(task) = self.scheduled_task(id)? else {
            return Err(Error::not_found("scheduled task", id));
        };
        if enabled {
            if task.needs_project() {
                return Err(Error::Invalid(CHOOSE_PROJECT.into()));
            }
            if matches!(task.schedule, Schedule::Once { at } if at <= millis(now)) {
                return Err(Error::Invalid(PAST_RUN_TIME.into()));
            }
            if let Some(reason) = self.task_target_problem(&task)? {
                return Err(Error::Invalid(reason));
            }
        }
        self.change_task(id, |task| {
            if task.enabled == enabled {
                return false;
            }
            task.enabled = enabled;
            task.pause_reason = None;
            task.next_run_at = enabled.then(|| task.schedule.next_run(now, None)).flatten();
            if !enabled {
                drop_unsent(task);
            }
            true
        })?;
        Ok(())
    }

    pub fn delete_scheduled_task(&self, id: &str) -> Result<()> {
        self.store().delete_scheduled_task(id)?;
        Ok(())
    }

    /// Why the task can't run where it is set to, or `None`. Nothing is put in
    /// place of what is gone: the user picks again.
    pub(crate) fn task_target_problem(&self, task: &ScheduledTask) -> Result<Option<String>> {
        if let Some(id) = &task.project_id
            && self.store().get_project(id)?.is_none()
        {
            return Ok(Some("Its project was removed.".into()));
        }
        if let TaskWorkspace::Checkout { path } = &task.workspace
            && task.thread_id.is_none()
            && !(Path::new(path).is_absolute() && Path::new(path).is_dir())
        {
            return Ok(Some(format!("The checkout {path} is not a folder.")));
        }
        let Some(thread_id) = &task.thread_id else {
            return Ok(None);
        };
        let Some(thread) = self.store().get_thread(thread_id)? else {
            return Ok(Some("Its chat was deleted.".into()));
        };
        // An archived chat fails its runs instead, as in T3.
        if thread.status != ThreadStatus::Archived && !self.workdir(&thread)?.is_dir() {
            return Ok(Some("The folder its chat works in is gone.".into()));
        }
        let mode = self.chat_runtime_mode(thread_id);
        Ok((mode > task.runtime_mode).then(|| {
            format!(
                "Its chat now runs in {}, which allows more than the task's {}. Edit the task to \
                 allow it, or change the chat.",
                mode.label(),
                task.runtime_mode.label()
            )
        }))
    }
}

/// A pause or edit that turns a task off drops the runs not sent yet. A run by
/// hand keeps waiting for its chat, but one stuck on its way ends too.
pub(crate) fn drop_unsent(task: &mut ScheduledTask) {
    for run in &mut task.runs {
        if run.state == RunState::Starting || (run.state == RunState::Queued && !run.manual) {
            run.state = RunState::Failed;
            run.error = Some(PAUSED_BEFORE_SENT.into());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::threads::Isolation;
    use jiff::civil::date;
    use jiff::tz::TimeZone;

    pub(crate) fn at(h: i8, mi: i8) -> ZonedDateTime {
        date(2026, 12, 15)
            .at(h, mi, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap()
    }

    pub(crate) struct Fixture {
        pub dir: tempfile::TempDir,
        pub engine: Engine,
        pub project: ProjectId,
    }

    pub(crate) fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let project = engine.add_project(&root).unwrap().id;
        Fixture {
            dir,
            engine,
            project,
        }
    }

    pub(crate) fn task(project: &ProjectId) -> ScheduledTask {
        ScheduledTask {
            name: "Check".into(),
            prompt: "Check the build.".into(),
            project_id: Some(project.clone()),
            workspace: TaskWorkspace::Project,
            schedule: Schedule::Every { minutes: 30 },
            ..ScheduledTask::default()
        }
    }

    #[test]
    fn a_task_is_saved_with_its_next_run_and_keeps_it_over_an_edit() {
        let f = fixture();
        let saved = f
            .engine
            .save_scheduled_task(task(&f.project), &at(9, 0))
            .unwrap();
        assert_eq!(saved.next_run_at, Some(millis(&at(9, 30))));
        let renamed = ScheduledTask {
            name: "Check again".into(),
            ..saved.clone()
        };
        let renamed = f.engine.save_scheduled_task(renamed, &at(9, 10)).unwrap();
        assert_eq!(renamed.next_run_at, saved.next_run_at);
        assert_eq!(
            f.engine.scheduled_tasks().unwrap(),
            std::slice::from_ref(&renamed)
        );

        f.engine
            .set_scheduled_task_enabled(&saved.id, false, &at(9, 15))
            .unwrap();
        let paused = f.engine.scheduled_task(&saved.id).unwrap().unwrap();
        assert!(!paused.enabled && paused.next_run_at.is_none());
        f.engine.delete_scheduled_task(&saved.id).unwrap();
        assert!(f.engine.scheduled_tasks().unwrap().is_empty());
        assert!(f.engine.save_scheduled_task(renamed, &at(9, 20)).is_err());
    }

    #[test]
    fn a_task_that_cannot_run_is_not_saved() {
        let f = fixture();
        let save = |task| f.engine.save_scheduled_task(task, &at(9, 0));
        let past = ScheduledTask {
            schedule: Schedule::Once {
                at: millis(&at(8, 0)),
            },
            ..task(&f.project)
        };
        assert!(save(past).is_err());
        let gone = ScheduledTask {
            project_id: Some("gone".to_string().into()),
            ..task(&f.project)
        };
        assert!(save(gone).is_err());
        let nameless = ScheduledTask {
            name: " ".into(),
            ..task(&f.project)
        };
        assert!(save(nameless).is_err());
    }

    #[test]
    fn a_chat_looser_than_the_task_is_a_problem() {
        let f = fixture();
        let thread = f
            .engine
            .create_thread(&f.project, "Watch", Isolation::ProjectRoot)
            .unwrap();
        let bound = ScheduledTask {
            destination: TaskDestination::Continue,
            thread_id: Some(thread.id.clone()),
            ..task(&f.project)
        };
        assert_eq!(f.engine.task_target_problem(&bound).unwrap(), None);
        f.engine
            .set_chat_runtime_mode(&thread.id, RuntimeMode::FullAccess)
            .unwrap();
        let problem = f.engine.task_target_problem(&bound).unwrap().unwrap();
        assert!(problem.contains("Full access"), "{problem}");
        // A stricter chat is fine.
        let loose = ScheduledTask {
            runtime_mode: RuntimeMode::FullAccess,
            ..bound
        };
        f.engine
            .set_chat_runtime_mode(&thread.id, RuntimeMode::ApprovalRequired)
            .unwrap();
        assert_eq!(f.engine.task_target_problem(&loose).unwrap(), None);
        assert!(f.dir.path().exists());
    }
}
