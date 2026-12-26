//! An agent's own subagents. Each is a chat under its parent, recorded as the
//! agent reports it and only ever read; this table says which chats those are.

use std::collections::HashMap;

use perihelion_core::{ProjectId, Thread, ThreadId, TimestampMs};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::threads::{THREAD_COLS, thread_from_row};
use crate::{Result, Store};

/// How a subagent stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    /// It waits for the user.
    Waiting,
    Completed,
    Failed,
    /// Stopped with its parent.
    Stopped,
    /// Its parent's turn ended without a word on how it went.
    Ended,
}

impl SubagentStatus {
    /// Whether it may still do something.
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Ended => "ended",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "stopped" => Self::Stopped,
            _ => Self::Ended,
        }
    }
}

/// What is kept of a subagent beside its chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subagent {
    pub thread_id: ThreadId,
    /// The id the agent gave its session.
    pub agent_session: String,
    pub description: Option<String>,
    /// The model it says it runs, when it says.
    pub model: Option<String>,
    pub status: SubagentStatus,
    pub started_at: TimestampMs,
    pub ended_at: Option<TimestampMs>,
}

const COLS: &str = "s.thread_id, s.agent_session, s.description, s.model, s.status, \
                    s.started_at, s.ended_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<Subagent> {
    Ok(Subagent {
        thread_id: ThreadId(row.get("thread_id")?),
        agent_session: row.get("agent_session")?,
        description: row.get("description")?,
        model: row.get("model")?,
        status: SubagentStatus::parse(&row.get::<_, String>("status")?),
        started_at: row.get("started_at")?,
        ended_at: row.get("ended_at")?,
    })
}

impl Store {
    /// Inserts or updates what is kept of a subagent.
    pub fn save_subagent(&self, subagent: &Subagent) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO subagents (thread_id, agent_session, description, model, status, \
                 started_at, ended_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT (thread_id) DO UPDATE SET description = ?3, model = ?4, \
                 status = ?5, ended_at = ?7",
                params![
                    subagent.thread_id.as_str(),
                    subagent.agent_session,
                    subagent.description,
                    subagent.model,
                    subagent.status.as_str(),
                    subagent.started_at,
                    subagent.ended_at,
                ],
            )?;
            Ok(())
        })
    }

    /// What is kept of the chat `id`, when it is a subagent.
    pub fn subagent(&self, id: &ThreadId) -> Result<Option<Subagent>> {
        self.with_conn(|conn| {
            Ok(conn
                .prepare_cached(&format!(
                    "SELECT {COLS} FROM subagents s WHERE s.thread_id = ?1"
                ))?
                .query_row([id.as_str()], from_row)
                .optional()?)
        })
    }

    /// The subagent of `parent` whose session the agent calls `agent_session`.
    pub fn subagent_of_session(
        &self,
        parent: &ThreadId,
        agent_session: &str,
    ) -> Result<Option<Subagent>> {
        self.with_conn(|conn| {
            Ok(conn
                .prepare_cached(&format!(
                    "SELECT {COLS} FROM subagents s JOIN threads t ON t.id = s.thread_id \
                     WHERE t.parent_thread_id = ?1 AND s.agent_session = ?2"
                ))?
                .query_row([parent.as_str(), agent_session], from_row)
                .optional()?)
        })
    }

    /// The subagents of the chat `parent`, oldest first.
    pub fn subagents_of(&self, parent: &ThreadId) -> Result<Vec<Subagent>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {COLS} FROM subagents s JOIN threads t ON t.id = s.thread_id \
                 WHERE t.parent_thread_id = ?1 ORDER BY s.started_at, s.thread_id"
            ))?;
            let rows = statement.query_map([parent.as_str()], from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// [`Self::subagents_of`] without those whose every row in the parent's
    /// history is in a rewound turn. A row names its subagent's chat in its
    /// detail, under `key`.
    pub fn shown_subagents_of(&self, parent: &ThreadId, key: &str) -> Result<Vec<Subagent>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "WITH named(child, gone) AS (
                     SELECT json_extract(i.detail, '$.' || ?2), r.status IS 'rolled_back'
                     FROM items i LEFT JOIN runs r ON r.id = i.run_id
                     WHERE i.thread_id = ?1 AND i.kind = 'tool_call')
                 SELECT {COLS} FROM subagents s JOIN threads t ON t.id = s.thread_id
                 WHERE t.parent_thread_id = ?1 AND s.thread_id NOT IN (
                     SELECT child FROM named WHERE child IS NOT NULL
                     GROUP BY child HAVING min(gone) = 1)
                 ORDER BY s.started_at, s.thread_id"
            ))?;
            let rows = statement.query_map([parent.as_str(), key], from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// How many subagents of each chat are at work.
    pub fn running_subagents(&self) -> Result<HashMap<ThreadId, usize>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT t.parent_thread_id, COUNT(*) FROM subagents s \
                 JOIN threads t ON t.id = s.thread_id \
                 WHERE s.status IN ('running', 'waiting') AND t.parent_thread_id IS NOT NULL \
                 GROUP BY t.parent_thread_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((ThreadId(row.get(0)?), row.get::<_, i64>(1)? as usize))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The chats of a project that are not subagents.
    pub fn list_chat_threads(&self, project_id: &ProjectId) -> Result<Vec<Thread>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 \
                 AND id NOT IN (SELECT thread_id FROM subagents) \
                 ORDER BY updated_at DESC, created_at DESC, id DESC"
            ))?;
            let rows = statement.query_map([project_id.as_str()], thread_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Ends every subagent still marked as at work: no agent process outlives
    /// the app.
    pub fn end_open_subagents(&self, now: TimestampMs) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE subagents SET status = 'ended', ended_at = ?1 \
                 WHERE status IN ('running', 'waiting')",
                [now],
            )?;
            Ok(())
        })
    }
}
