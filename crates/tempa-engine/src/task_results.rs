//! How scheduled runs end, read from the turns the store keeps, so a run that
//! ended while no window was watching is recorded too.
//!
//! As T3 Code: a successful run with no reply settles its chat without an
//! alert, unless something keeps the chat in the list, and a one-time task is
//! removed once it has succeeded.

use tempa_core::{ItemKind, RunStatus, ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::Result;
use crate::schedule::Schedule;
use crate::scheduled_tasks::{RunState, ScheduledTask};

const RUN_FAILED: &str = "The run failed.";
const RUN_STOPPED: &str = "The run was stopped.";

/// `None` while the turn runs, else how it ended.
type TurnEnd = Option<std::result::Result<(), &'static str>>;

impl Engine {
    /// Records every run whose turn has ended. True when a chat was settled.
    pub fn finish_scheduled_runs(&self) -> Result<bool> {
        let mut settled = false;
        for task in self.scheduled_tasks()? {
            match self.finish_runs_of(&task) {
                Ok(one) => settled |= one,
                // One broken task must not stop the others.
                Err(error) => log::warn!("scheduled task {}: {error}", task.id),
            }
        }
        Ok(settled)
    }

    /// Records the end of turn `turn` of `thread_id`. True when it was a
    /// scheduled run that needs no alert.
    pub fn finish_task_turn(&self, thread_id: &ThreadId, turn: u32) -> Result<bool> {
        let ours = self.scheduled_tasks()?.into_iter().find(|task| {
            task.runs
                .iter()
                .any(|run| run.turn == Some(turn) && run.thread_id.as_ref() == Some(thread_id))
        });
        let Some(task) = ours else {
            return Ok(false);
        };
        self.finish_runs_of(&task)?;
        Ok(task.settle_quiet
            && self.turn_end(thread_id, turn)? == Some(Ok(()))
            && self.may_settle_quietly(thread_id, turn)?)
    }

    fn finish_runs_of(&self, seen: &ScheduledTask) -> Result<bool> {
        let mut settled = false;
        for run in seen.runs.iter().filter(|r| r.state == RunState::Running) {
            let turn = run.thread_id.as_ref().zip(run.turn);
            let end = match turn {
                Some((thread, turn)) => self.turn_end(thread, turn)?,
                None => Some(Err(RUN_FAILED)),
            };
            let Some(end) = end else {
                continue;
            };
            // Only the window that writes the result acts on it.
            let written = self.change_task(&seen.id, |task| {
                let Some(stored) = task
                    .runs
                    .iter_mut()
                    .find(|r| r.id == run.id && r.state == RunState::Running)
                else {
                    return false;
                };
                match end {
                    Ok(()) => stored.state = RunState::Succeeded,
                    Err(why) => {
                        stored.state = RunState::Failed;
                        stored.error = Some(why.into());
                    }
                }
                true
            })?;
            let Some(task) = written.filter(|_| end.is_ok()) else {
                continue;
            };
            if let Some((thread, turn)) = turn
                && task.settle_quiet
                && self.may_settle_quietly(thread, turn)?
            {
                self.settle_threads(&[&thread.to_string()], true)?;
                settled = true;
            }
            if matches!(task.schedule, Schedule::Once { at } if run.started_at >= at) {
                self.delete_scheduled_task(&task.id)?;
            }
        }
        Ok(settled)
    }

    fn turn_end(&self, thread_id: &ThreadId, turn: u32) -> Result<TurnEnd> {
        let runs = self.store().list_runs(thread_id)?;
        Ok(match runs.iter().find(|run| run.ordinal == turn) {
            None => Some(Err(RUN_FAILED)),
            Some(run) => match run.status {
                RunStatus::Running => None,
                RunStatus::Completed | RunStatus::RolledBack => Some(Ok(())),
                RunStatus::Failed => Some(Err(RUN_FAILED)),
                RunStatus::Interrupted => Some(Err(RUN_STOPPED)),
            },
        })
    }

    /// The turn said nothing and nothing else keeps the chat in the list.
    fn may_settle_quietly(&self, thread_id: &ThreadId, turn: u32) -> Result<bool> {
        let replied = self.store().list_items(thread_id)?.iter().any(|item| {
            item.run_ordinal == turn
                && matches!(
                    item.kind,
                    ItemKind::AssistantMessage | ItemKind::ProposedPlan
                )
                && !item.text.trim().is_empty()
        });
        if replied {
            return Ok(false);
        }
        let waits = self.store().get_thread(thread_id)?.is_none_or(|thread| {
            matches!(
                thread.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            )
        });
        let id = thread_id.to_string();
        let settings = self.settings()?;
        let kept = [
            &settings.pinned_threads,
            &settings.snoozed_threads,
            &settings.keep_active,
        ]
        .iter()
        .any(|list| list.contains(&id));
        Ok(!waits && !kept && !self.ci_autofix_enabled(thread_id)?)
    }
}

#[cfg(test)]
mod tests {
    use tempa_core::{Item, ItemId, ItemStatus, Run, RunId, now_ms};

    use super::*;
    use crate::scheduled_tasks::TaskDestination;
    use crate::scheduled_tasks::tests::{Fixture, at, fixture, task};

    /// Claims and sends one run, with its turn in the store.
    fn started(f: &Fixture, saved: ScheduledTask) -> (ScheduledTask, ThreadId, RunId) {
        let dispatch = f
            .engine
            .run_scheduled_task_now(&saved.id, &at(9, 0))
            .unwrap()
            .unwrap();
        let thread = f.engine.prepare_task_run(&dispatch).unwrap().thread.id;
        let agent = f.engine.agents().into_iter().find(|a| a.offline).unwrap();
        let plan = f.engine.begin_turn(&thread, &agent, "go", false).unwrap();
        f.engine
            .task_run_sent(&saved.id, &dispatch.run_id, now_ms())
            .unwrap();
        (saved, thread, plan.run.id)
    }

    fn finish(f: &Fixture, thread: &ThreadId, run: &RunId, status: RunStatus) {
        f.engine.store().finish_run(run, status, now_ms()).unwrap();
        f.engine
            .store()
            .modify_thread(thread, |t| t.status = ThreadStatus::Idle)
            .unwrap();
    }

    fn reply(f: &Fixture, thread: &ThreadId, turn: u32, text: &str) {
        let run: Run = f.engine.store().list_runs(thread).unwrap().remove(0);
        f.engine
            .store()
            .insert_item(&Item {
                id: ItemId::generate(),
                thread_id: thread.clone(),
                run_id: Some(run.id),
                run_ordinal: turn,
                session_id: None,
                kind: ItemKind::AssistantMessage,
                text: text.into(),
                detail: None,
                status: ItemStatus::Completed,
                run_status: None,
                created_at: now_ms(),
            })
            .unwrap();
    }

    fn save(f: &Fixture, mut task: ScheduledTask) -> ScheduledTask {
        task.id = String::new();
        f.engine.save_scheduled_task(task, &at(8, 0)).unwrap()
    }

    fn settled(f: &Fixture, thread: &ThreadId) -> bool {
        let settings = f.engine.settings().unwrap();
        settings
            .settle_marks
            .get(&thread.to_string())
            .is_some_and(|mark| mark.settled)
    }

    #[test]
    fn a_run_ends_as_its_turn_did() {
        let f = fixture();
        let (saved, thread, run) = started(&f, save(&f, task(&f.project)));
        assert!(!f.engine.finish_scheduled_runs().unwrap());
        let state =
            |f: &Fixture| f.engine.scheduled_task(&saved.id).unwrap().unwrap().runs[0].clone();
        assert_eq!(state(&f).state, RunState::Running);
        finish(&f, &thread, &run, RunStatus::Interrupted);
        assert!(!f.engine.finish_task_turn(&thread, 1).unwrap());
        assert_eq!(state(&f).state, RunState::Failed);
        assert_eq!(state(&f).error.as_deref(), Some(RUN_STOPPED));
        assert!(!settled(&f, &thread));
    }

    #[test]
    fn a_run_with_no_reply_settles_its_chat() {
        let f = fixture();
        let (_, thread, run) = started(&f, save(&f, task(&f.project)));
        finish(&f, &thread, &run, RunStatus::Completed);
        assert!(f.engine.finish_task_turn(&thread, 1).unwrap());
        assert!(settled(&f, &thread));
    }

    #[test]
    fn a_reply_or_a_pin_keeps_the_chat() {
        let f = fixture();
        let (_, thread, run) = started(&f, save(&f, task(&f.project)));
        reply(&f, &thread, 1, "Found a failing test.");
        finish(&f, &thread, &run, RunStatus::Completed);
        assert!(!f.engine.finish_task_turn(&thread, 1).unwrap());
        assert!(!settled(&f, &thread));

        let (_, pinned, run) = started(&f, save(&f, task(&f.project)));
        f.engine
            .update_settings(|s| s.pinned_threads.push(pinned.to_string()))
            .unwrap();
        finish(&f, &pinned, &run, RunStatus::Completed);
        assert!(!f.engine.finish_scheduled_runs().unwrap());
        assert!(!settled(&f, &pinned));
    }

    #[test]
    fn a_one_time_task_is_removed_once_it_succeeded() {
        let f = fixture();
        let mut once = task(&f.project);
        once.schedule = Schedule::Once {
            at: at(8, 30).timestamp().as_millisecond(),
        };
        once.destination = TaskDestination::NewThread;
        let (saved, thread, run) = started(&f, save(&f, once));
        finish(&f, &thread, &run, RunStatus::Completed);
        f.engine.finish_scheduled_runs().unwrap();
        assert!(f.engine.scheduled_task(&saved.id).unwrap().is_none());
        assert!(f.engine.store().get_thread(&thread).unwrap().is_some());
    }
}
