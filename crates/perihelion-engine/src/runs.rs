//! The list of what workflows and scheduled tasks have run, with those waiting
//! for an answer first.

use std::collections::HashMap;

use perihelion_core::{RunStatus, ThreadId, ThreadStatus, TimestampMs, now_ms};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::Result;
use crate::scheduled_tasks::RunState;

/// How many runs are listed, as T3 lists of its workflow runs.
pub const RUNS_LISTED: usize = 500;
const WORKFLOW_RUNS: &str = "workflow_runs";
const NEEDS_APPROVAL: &str = "Needs approval";

#[derive(Serialize, Deserialize)]
struct WorkflowRun {
    name: String,
    thread_id: ThreadId,
    started_at: TimestampMs,
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedRun {
    pub name: String,
    /// Started by a workflow, else by a scheduled task.
    pub workflow: bool,
    pub thread_id: Option<ThreadId>,
    pub started_at: TimestampMs,
    pub state: &'static str,
    pub error: Option<String>,
    pub needs_you: bool,
}

impl Engine {
    fn workflow_runs(&self) -> Result<Vec<WorkflowRun>> {
        Ok(self
            .store()
            .get_setting(WORKFLOW_RUNS)?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
    }

    /// Notes that the workflow `name` was run in `thread_id`.
    pub fn record_workflow_run(&self, name: &str, thread_id: &ThreadId) -> Result<()> {
        // shortcut: two windows that start a workflow in the same instant can
        // lose one line of the list; a table of its own would not.
        let mut runs = self.workflow_runs()?;
        runs.insert(
            0,
            WorkflowRun {
                name: name.to_owned(),
                thread_id: thread_id.clone(),
                started_at: now_ms(),
            },
        );
        runs.truncate(RUNS_LISTED);
        let json = serde_json::to_string(&runs)
            .map_err(|error| crate::Error::Invalid(format!("couldn't save the run: {error}")))?;
        Ok(self.store().set_setting(WORKFLOW_RUNS, &json)?)
    }

    /// Those that need an answer first, then the newest.
    pub fn listed_runs(&self) -> Result<Vec<ListedRun>> {
        let chats: HashMap<_, _> = self
            .store()
            .thread_states()?
            .into_iter()
            .map(|(id, status, run)| (id, (status, run)))
            .collect();
        let mut listed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for run in self.workflow_runs()? {
            // A deleted chat takes its runs with it.
            let Some(&(status, last)) = chats.get(&run.thread_id) else {
                continue;
            };
            // Only the newest run of a chat speaks for what it does now.
            let newest = seen.insert(run.thread_id.clone());
            let needs_you = newest && status == ThreadStatus::NeedsApproval;
            let state = match status {
                ThreadStatus::NeedsApproval if newest => NEEDS_APPROVAL,
                ThreadStatus::Running if newest => "Running",
                _ if !newest => "Done",
                _ => match last {
                    Some(RunStatus::Failed | RunStatus::Interrupted) => "Failed",
                    Some(_) => "Succeeded",
                    None => "Not sent",
                },
            };
            listed.push(ListedRun {
                name: run.name,
                workflow: true,
                thread_id: Some(run.thread_id),
                started_at: run.started_at,
                state,
                error: None,
                needs_you,
            });
        }
        for task in self.scheduled_tasks()? {
            for run in task.runs {
                let needs_you = run.state == RunState::Running
                    && run.thread_id.as_ref().is_some_and(|id| {
                        chats
                            .get(id)
                            .is_some_and(|(status, _)| *status == ThreadStatus::NeedsApproval)
                    });
                listed.push(ListedRun {
                    name: task.name.clone(),
                    workflow: false,
                    thread_id: run.thread_id,
                    started_at: run.started_at,
                    state: if needs_you {
                        NEEDS_APPROVAL
                    } else {
                        run.state.label()
                    },
                    error: run.error,
                    needs_you,
                });
            }
        }
        listed.sort_by_key(|run| (!run.needs_you, std::cmp::Reverse(run.started_at)));
        listed.truncate(RUNS_LISTED);
        Ok(listed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduled_tasks::tests::{at, fixture, task};
    use crate::threads::Isolation;

    #[test]
    fn what_needs_an_answer_comes_first() {
        let f = fixture();
        let chat = |name: &str| {
            f.engine
                .create_thread(&f.project, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let waiting = chat("Waiting");
        f.engine.record_workflow_run("Review", &waiting).unwrap();
        f.engine
            .store()
            .modify_thread(&waiting, |t| t.status = ThreadStatus::NeedsApproval)
            .unwrap();
        let gone = chat("Gone");
        f.engine.record_workflow_run("Old", &gone).unwrap();
        f.engine.store().delete_thread(&gone).unwrap();
        let mut nightly = task(&f.project);
        nightly.id = String::new();
        let saved = f.engine.save_scheduled_task(nightly, &at(8, 0)).unwrap();
        f.engine
            .run_scheduled_task_now(&saved.id, &at(9, 0))
            .unwrap();

        let listed = f.engine.listed_runs().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "Review");
        assert!(listed[0].needs_you);
        assert_eq!(listed[0].state, NEEDS_APPROVAL);
        assert!(!listed[1].workflow && !listed[1].needs_you);
    }
}
