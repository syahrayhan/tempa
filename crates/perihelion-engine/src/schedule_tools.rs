//! `schedule_task` and its siblings, after T3 Code's, on the scheduled tasks
//! the user already has. A task an agent makes runs in the caller's permission
//! mode with the caller's agent, and no agent touches one that runs in a mode
//! looser than its own. No webhooks.

use perihelion_core::{ProjectId, ThreadId};
use serde_json::{Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::delegation::{ENDED, call_lock, stop_lock};
use crate::engine::Engine;
use crate::schedule::Schedule;
use crate::scheduled_tasks::{
    ScheduledTask, TaskAgent, TaskDelivery, TaskDestination, TaskWorkspace,
};
use crate::settings::RuntimeMode;

/// The largest prompt a task takes, as T3 Code's.
const MAX_PROMPT: usize = 120_000;
const GONE: &str = "The scheduled task was not found.";

/// The chat whose agent made or last changed a task, or asked for one run.
fn author_key(task_or_run: &str) -> String {
    format!("task_author:{task_or_run}")
}

fn error(error: crate::Error) -> String {
    error.to_string()
}

/// `value` as a schedule. Some providers send the object as JSON text.
fn schedule_of(value: &Value) -> Result<Schedule, String> {
    let parsed;
    let value = match value.as_str() {
        Some(text) => {
            parsed =
                serde_json::from_str(text).map_err(|_| "schedule is not an object.".to_owned())?;
            &parsed
        }
        None => value,
    };
    match value["type"].as_str() {
        Some("interval") => {
            let every = value["everyMs"].as_u64().unwrap_or(0);
            if every < 60_000 {
                return Err("everyMs is at least 60000.".into());
            }
            let minutes =
                u32::try_from(every.div_ceil(60_000)).map_err(|_| "everyMs is too big.")?;
            Ok(Schedule::Every { minutes })
        }
        Some("fixed_time") => {
            let bad = || "timeOfDay is HH:MM.".to_owned();
            let (hour, minute) = value["timeOfDay"]
                .as_str()
                .and_then(|time| time.split_once(':'))
                .ok_or_else(bad)?;
            let weekdays = match &value["weekdays"] {
                Value::Null => Vec::new(),
                days => serde_json::from_value(days.clone())
                    .map_err(|_| "weekdays are numbers from 0 (Sunday) to 6.")?,
            };
            Ok(Schedule::At {
                hour: hour.parse().map_err(|_| bad())?,
                minute: minute.parse().map_err(|_| bad())?,
                weekdays,
            })
        }
        Some("once") => {
            let at = value["runAt"]
                .as_str()
                .and_then(|at| at.parse::<jiff::Timestamp>().ok())
                .ok_or("runAt is an ISO date and time with an offset.")?;
            Ok(Schedule::Once {
                at: at.as_millisecond(),
            })
        }
        Some("webhook") => Err("Perihelion has no webhook schedules.".into()),
        _ => Err("schedule.type is interval, fixed_time or once.".into()),
    }
}

fn iso(at: i64) -> Option<String> {
    jiff::Timestamp::from_millisecond(at)
        .ok()
        .map(|at| at.to_string())
}

fn shown(task: &ScheduledTask, with_prompt: bool) -> Value {
    let schedule = match &task.schedule {
        Schedule::Every { minutes } => {
            json!({"type": "interval", "everyMs": u64::from(*minutes) * 60_000})
        }
        Schedule::At {
            hour,
            minute,
            weekdays,
        } => json!({
            "type": "fixed_time",
            "timeOfDay": format!("{hour:02}:{minute:02}"),
            "weekdays": weekdays,
        }),
        Schedule::Once { at } => json!({"type": "once", "runAt": iso(*at)}),
    };
    let last = match task.runs.first() {
        None => "never",
        Some(run) if run.state.is_open() => "running",
        Some(run) if run.state == crate::RunState::Succeeded => "succeeded",
        Some(_) => "failed",
    };
    let mut out = json!({
        "scheduledTaskId": task.id,
        "title": task.name,
        "enabled": task.enabled,
        "projectId": task.project_id.as_ref().map(ToString::to_string),
        "boundThreadId": task.thread_id.as_ref().map(ToString::to_string),
        "freshSession": task.destination == TaskDestination::FreshSession,
        "sendMode": if task.delivery == TaskDelivery::Steer { "auto" } else { "queue" },
        "schedule": schedule,
        "nextRunAt": task.next_run_at.and_then(iso),
        "lastRunStatus": last,
        "runtimeMode": task.runtime_mode.id(),
    });
    if with_prompt {
        out["prompt"] = json!(task.prompt);
    }
    out
}

impl Engine {
    pub(crate) fn schedule_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        if tool != "list_scheduled_tasks"
            && let Some(refusal) = self.plan_refusal(Some(caller), None)
        {
            return Err(refusal);
        }
        let id = args["scheduledTaskId"].as_str().filter(|id| !id.is_empty());
        match tool {
            "schedule_task" => match id {
                Some(id) => self.update_schedule(caller, id, args),
                None => self.new_schedule(caller, args),
            },
            "list_scheduled_tasks" => {
                let project = match args["projectId"].as_str() {
                    Some(project) => ProjectId::from(project.to_owned()),
                    None => self.thread_view(caller).map_err(error)?.project.id,
                };
                let reached = self.reaches(caller, Some(&project))?;
                let tasks: Vec<Value> = self
                    .scheduled_tasks()
                    .map_err(error)?
                    .iter()
                    .filter(|task| match id {
                        Some(id) => task.id == id && self.reaches_task(caller, task),
                        None => reached && task.project_id.as_ref() == Some(&project),
                    })
                    .map(|task| shown(task, id.is_some()))
                    .collect();
                Ok(AgentAnswer::said(json!({"tasks": tasks})))
            }
            "delete_scheduled_task" => {
                let task = self.own_limit_task(caller, id, "delete")?;
                self.delete_scheduled_task(&task.id).map_err(error)?;
                Ok(AgentAnswer::with(
                    json!({"scheduledTaskId": task.id, "deleted": true}),
                    vec![AgentEffect::Reload],
                ))
            }
            "run_scheduled_task_now" => {
                let task = self.own_limit_task(caller, id, "run")?;
                let dispatch = self
                    .run_scheduled_task_now(&task.id, &crate::local_now())
                    .map_err(error)?;
                // The run is this agent's doing, whoever made the task.
                let run = self.scheduled_task(&task.id).map_err(error)?;
                if let Some(run) = run.as_ref().and_then(|task| task.runs.first()) {
                    self.note_task_author(&run.id, caller)?;
                }
                let queued = dispatch.is_none();
                let reply = json!({
                    "scheduledTaskId": task.id,
                    "threadId": task.thread_id.as_ref().map(ToString::to_string),
                    "lastRunStatus": "running",
                    "lastRunQueued": queued,
                });
                let effects = dispatch
                    .map(|dispatch| AgentEffect::RunTask(Box::new(dispatch)))
                    .into_iter()
                    .collect();
                Ok(AgentAnswer::with(reply, effects))
            }
            other => Err(format!("unknown tool: {other}")),
        }
    }

    /// The agent and model the chat's turn runs on.
    fn task_agent_of(&self, chat: &ThreadId) -> Result<Option<TaskAgent>, String> {
        let session = self.thread_view(chat).map_err(error)?.active_session;
        Ok(session.map(|session| TaskAgent {
            scope: session.provider_scope(),
            model: Some(session.model).filter(|model| !model.is_empty()),
        }))
    }

    fn note_task_author(&self, task_or_run: &str, chat: &ThreadId) -> Result<(), String> {
        self.store()
            .set_setting(&author_key(task_or_run), chat.as_str())
            .map_err(|e| e.to_string())
    }

    /// Forgets that an agent wrote `task`: the user saved it.
    pub(crate) fn forget_task_author(&self, task: &str) -> crate::Result<()> {
        self.store().delete_setting(&author_key(task))?;
        Ok(())
    }

    /// The chat whose agent asked for the run `run`, or wrote `task`.
    pub(crate) fn task_author(&self, task: &str, run: &str) -> crate::Result<Option<String>> {
        Ok(match self.store().get_setting(&author_key(run))? {
            Some(author) => Some(author),
            None => self.store().get_setting(&author_key(task))?,
        })
    }

    /// Why the run `run` of `task` may not start on `provider` in `chat`.
    pub(crate) fn task_turn_refusal(
        &self,
        (task, run): (&str, &str),
        chat: &ThreadId,
        provider: &str,
    ) -> crate::Result<Option<String>> {
        let author = self.task_author(task, run)?;
        Ok(author.and_then(|author| self.agent_turn_refusal(Some(&author.into()), chat, provider)))
    }

    fn reaches_task(&self, caller: &ThreadId, task: &ScheduledTask) -> bool {
        let bound = || {
            let chat = self.store().get_thread(task.thread_id.as_ref()?);
            chat.ok()?.map(|chat| chat.project_id)
        };
        let project = task.project_id.clone().or_else(bound);
        self.reaches(caller, project.as_ref()).unwrap_or(false)
    }

    /// The task `id`, unless it runs in a mode looser than the caller's.
    fn own_limit_task(
        &self,
        caller: &ThreadId,
        id: Option<&str>,
        change: &str,
    ) -> Result<ScheduledTask, String> {
        let id = id.ok_or("scheduledTaskId is required.")?;
        let task = self
            .scheduled_task(id)
            .map_err(error)?
            .filter(|task| self.reaches_task(caller, task))
            .ok_or(GONE)?;
        if task.runtime_mode > self.chat_runtime_mode(caller) {
            return Err(format!(
                "That scheduled task runs in {}, which allows more than this chat, so Perihelion \
                 did not {change} it.",
                task.runtime_mode.label()
            ));
        }
        Ok(task)
    }

    fn new_schedule(&self, caller: &ThreadId, args: &Value) -> Result<AgentAnswer, String> {
        let _calls = call_lock();
        // Waiting for that lock can take a while: Stop may have come since.
        let _stops = stop_lock();
        if self.live_run(caller)?.is_none() {
            return Err(ENDED.into());
        }
        let retry = args["clientRequestId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| format!("agent_call:{caller}:schedule_task:{id}"));
        if let Some(key) = &retry
            && let Some(made) = self.store().get_setting(key).map_err(|e| e.to_string())?
        {
            let task = self.scheduled_task(&made).map_err(error)?.ok_or(GONE)?;
            return Ok(AgentAnswer::said(shown(&task, false)));
        }
        let prompt = args["prompt"].as_str().map(str::trim).unwrap_or("");
        if prompt.is_empty() || args["schedule"].is_null() {
            return Err("A new scheduled task needs `prompt` and `schedule`.".into());
        }
        if prompt.chars().count() > MAX_PROMPT {
            return Err(format!("prompt is at most {MAX_PROMPT} characters."));
        }
        let view = self.thread_view(caller).map_err(error)?;
        let project = match args["projectId"].as_str() {
            Some(project) => ProjectId::from(project.to_owned()),
            None => view.project.id.clone(),
        };
        let known = self.projects().map_err(error)?;
        if !self.reaches(caller, Some(&project))? || !known.iter().any(|p| p.id == project) {
            return Err("The project was not found.".into());
        }
        let here = project == view.project.id;
        let fresh = args["freshSession"] == true;
        let bind = args["bindToCurrentThread"].as_bool().unwrap_or(here);
        if bind && !here {
            return Err(
                "bindToCurrentThread binds to this chat, which belongs to a different \
                        project."
                    .into(),
            );
        }
        let title = args["title"].as_str().map(str::trim).unwrap_or("");
        let task = ScheduledTask {
            name: crate::compare::short_title(if title.is_empty() { prompt } else { title }),
            prompt: prompt.to_owned(),
            project_id: Some(project),
            agent: self.task_agent_of(caller)?,
            workspace: if bind {
                TaskWorkspace::Project
            } else {
                TaskWorkspace::Worktree
            },
            runtime_mode: self.chat_runtime_mode(caller),
            schedule: schedule_of(&args["schedule"])?,
            destination: match (fresh, bind) {
                (true, _) => TaskDestination::FreshSession,
                (false, true) => TaskDestination::Continue,
                (false, false) => TaskDestination::NewThread,
            },
            thread_id: bind.then(|| caller.clone()),
            delivery: if args["sendMode"] == "auto" {
                TaskDelivery::Steer
            } else {
                TaskDelivery::Queue
            },
            enabled: args["enabled"].as_bool().unwrap_or(true),
            ..ScheduledTask::default()
        };
        let mut task = task;
        // Auto allows everything for an agent that reviews nothing, so only
        // the chat that runs it may carry it on that way.
        let reviews = view
            .active_session
            .as_ref()
            .is_none_or(|session| self.reviews_own_permissions(&session.provider));
        if task.runtime_mode == RuntimeMode::Auto && !bind && !reviews {
            task.runtime_mode = RuntimeMode::AutoAcceptEdits;
        }
        let task = self
            .save_scheduled_task(task, &crate::local_now())
            .map_err(error)?;
        self.note_task_author(&task.id, caller)?;
        if let Some(key) = retry {
            self.store()
                .set_setting(&key, &task.id)
                .map_err(|e| e.to_string())?;
        }
        Ok(AgentAnswer::with(
            shown(&task, false),
            vec![AgentEffect::Reload],
        ))
    }

    /// Changes only what was given.
    fn update_schedule(
        &self,
        caller: &ThreadId,
        id: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        let mut task = self.own_limit_task(caller, Some(id), "change")?;
        if let Some(prompt) = args["prompt"].as_str() {
            if prompt.chars().count() > MAX_PROMPT {
                return Err(format!("prompt is at most {MAX_PROMPT} characters."));
            }
            task.prompt = prompt.to_owned();
            // New words go in the mode of who wrote them.
            let mode = self.chat_runtime_mode(caller);
            task.runtime_mode = task.runtime_mode.min(mode);
            // Auto allows everything for an agent that reviews nothing, so
            // the task takes the writer's agent.
            if mode != RuntimeMode::FullAccess && task.runtime_mode == RuntimeMode::Auto {
                task.agent = self.task_agent_of(caller)?;
            }
        }
        if let Some(title) = args["title"].as_str() {
            task.name = crate::compare::short_title(title);
        }
        if !args["schedule"].is_null() {
            task.schedule = schedule_of(&args["schedule"])?;
        }
        if let Some(enabled) = args["enabled"].as_bool() {
            task.enabled = enabled;
        }
        match args["bindToCurrentThread"].as_bool() {
            Some(true) => {
                let own = self.thread_view(caller).map_err(error)?.project.id;
                if task.project_id.as_ref() != Some(&own) {
                    return Err(
                        "bindToCurrentThread binds to this chat, which belongs to a \
                                different project."
                            .into(),
                    );
                }
                task.thread_id = Some(caller.clone());
                if task.destination == TaskDestination::NewThread {
                    task.destination = TaskDestination::Continue;
                }
            }
            Some(false) => {
                task.thread_id = None;
                task.destination = TaskDestination::NewThread;
            }
            None => {}
        }
        match args["freshSession"].as_bool() {
            Some(true) => task.destination = TaskDestination::FreshSession,
            Some(false) if task.destination == TaskDestination::FreshSession => {
                task.destination = if task.thread_id.is_some() {
                    TaskDestination::Continue
                } else {
                    TaskDestination::NewThread
                };
            }
            _ => {}
        }
        if let Some(mode) = args["sendMode"].as_str() {
            task.delivery = if mode == "auto" {
                TaskDelivery::Steer
            } else {
                TaskDelivery::Queue
            };
        }
        let task = self
            .save_scheduled_task(task, &crate::local_now())
            .map_err(error)?;
        self.note_task_author(&task.id, caller)?;
        Ok(AgentAnswer::with(
            shown(&task, false),
            vec![AgentEffect::Reload],
        ))
    }
}
