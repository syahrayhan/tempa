//! Threads, provider sessions and runs.

use crate::convert::{parse_enum, parse_thread_status, thread_status_str};
use crate::error::{StoreError, expect_changed};
use crate::{Result, Store};
use perihelion_core::{
    Item, ProjectId, ProviderSession, ProviderSessionId, Run, RunId, RunStatus, Thread, ThreadId,
    ThreadStatus, TimestampMs,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashSet;

pub(crate) const THREAD_COLS: &str = "id, project_id, title, worktree_path, branch, parent_thread_id, \
     forked_from_item_id, active_session_id, status, created_at, updated_at";

pub(crate) fn thread_from_row(row: &Row<'_>) -> rusqlite::Result<Thread> {
    Ok(Thread {
        id: row.get::<_, String>(0)?.into(),
        project_id: row.get::<_, String>(1)?.into(),
        title: row.get(2)?,
        worktree_path: row.get(3)?,
        branch: row.get(4)?,
        parent_thread_id: row.get::<_, Option<String>>(5)?.map(Into::into),
        forked_from_item_id: row.get::<_, Option<String>>(6)?.map(Into::into),
        active_session_id: row.get::<_, Option<String>>(7)?.map(Into::into),
        status: parse_enum(8, &row.get::<_, String>(8)?, parse_thread_status)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

const SESSION_COLS: &str = "id, thread_id, provider, model, native_session_id, \
     last_completed_run_ordinal, context_window, used_tokens, created_at, cost_micros, \
     native_cost_micros, cost_currency, account_id";

fn session_from_row(row: &Row<'_>) -> rusqlite::Result<ProviderSession> {
    Ok(ProviderSession {
        id: row.get::<_, String>(0)?.into(),
        thread_id: row.get::<_, String>(1)?.into(),
        provider: row.get(2)?,
        model: row.get(3)?,
        native_session_id: row.get(4)?,
        last_completed_run_ordinal: row.get(5)?,
        context_window: row.get(6)?,
        used_tokens: row.get(7)?,
        created_at: row.get(8)?,
        cost_micros: row.get(9)?,
        native_cost_micros: row.get(10)?,
        cost_currency: row.get(11)?,
        account_id: row.get(12)?,
    })
}

const RUN_COLS: &str = "id, thread_id, ordinal, session_id, status, started_at, finished_at";

fn run_from_row(row: &Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get::<_, String>(0)?.into(),
        thread_id: row.get::<_, String>(1)?.into(),
        ordinal: row.get(2)?,
        session_id: row.get::<_, String>(3)?.into(),
        status: parse_enum(4, &row.get::<_, String>(4)?, RunStatus::parse)?,
        started_at: row.get(5)?,
        finished_at: row.get(6)?,
    })
}

fn read_thread(conn: &Connection, id: &ThreadId) -> Result<Option<Thread>> {
    Ok(conn
        .query_row(
            &format!("SELECT {THREAD_COLS} FROM threads WHERE id = ?1"),
            [id.as_str()],
            thread_from_row,
        )
        .optional()?)
}

fn insert_thread_row(conn: &Connection, thread: &Thread) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO threads ({THREAD_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
        ),
        params![
            thread.id.as_str(),
            thread.project_id.as_str(),
            thread.title,
            thread.worktree_path,
            thread.branch,
            thread.parent_thread_id.as_ref().map(|id| id.as_str()),
            thread.forked_from_item_id.as_ref().map(|id| id.as_str()),
            thread.active_session_id.as_ref().map(|id| id.as_str()),
            thread_status_str(thread.status),
            thread.created_at,
            thread.updated_at,
        ],
    )?;
    Ok(())
}

fn upsert_session_row(conn: &Connection, session: &ProviderSession) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO provider_sessions ({SESSION_COLS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET
                 provider = excluded.provider,
                 model = excluded.model,
                 native_session_id = excluded.native_session_id,
                 last_completed_run_ordinal = excluded.last_completed_run_ordinal,
                 context_window = excluded.context_window,
                 used_tokens = excluded.used_tokens,
                 cost_micros = excluded.cost_micros,
                 native_cost_micros = excluded.native_cost_micros,
                 cost_currency = excluded.cost_currency,
                 account_id = excluded.account_id"
        ),
        params![
            session.id.as_str(),
            session.thread_id.as_str(),
            session.provider,
            session.model,
            session.native_session_id,
            session.last_completed_run_ordinal,
            session.context_window,
            session.used_tokens,
            session.created_at,
            session.cost_micros,
            session.native_cost_micros,
            session.cost_currency,
            session.account_id,
        ],
    )?;
    Ok(())
}

fn write_thread(conn: &Connection, thread: &Thread) -> Result<()> {
    let changed = conn.execute(
        "UPDATE threads SET title = ?2, status = ?3, active_session_id = ?4,
             worktree_path = ?5, branch = ?6, updated_at = ?7
         WHERE id = ?1",
        params![
            thread.id.as_str(),
            thread.title,
            thread_status_str(thread.status),
            thread.active_session_id.as_ref().map(|id| id.as_str()),
            thread.worktree_path,
            thread.branch,
            thread.updated_at,
        ],
    )?;
    expect_changed(changed, "thread", thread.id.as_str())
}

impl Store {
    // ---- threads ---------------------------------------------------------

    /// Inserts a new thread. Fails if the id exists or the project does not.
    pub fn insert_thread(&self, thread: &Thread) -> Result<()> {
        self.with_conn(|conn| insert_thread_row(conn, thread))
    }

    /// Writes a chat brought in from another tool's history, all of it or
    /// nothing. Fails if the thread id exists, so a second import adds nothing.
    pub fn insert_imported_thread(
        &self,
        thread: &Thread,
        session: Option<&ProviderSession>,
        items: &[Item],
        setting: (&str, &str),
    ) -> Result<()> {
        self.with_tx(|tx| {
            crate::projects::set_setting_row(tx, setting.0, setting.1)?;
            insert_thread_row(tx, thread)?;
            if let Some(session) = session {
                upsert_session_row(tx, session)?;
            }
            items
                .iter()
                .try_for_each(|item| crate::items::insert_item_row(tx, item))
        })
    }

    /// Writes the mutable fields of `thread` (title, status, active session,
    /// worktree path, branch, `updated_at`). Identity, project, fork lineage
    /// and `created_at` never change. Fails with `NotFound` if the thread
    /// does not exist. A caller that holds the row for a while uses
    /// [`Self::modify_thread`].
    pub fn update_thread(&self, thread: &Thread) -> Result<()> {
        self.with_conn(|conn| write_thread(conn, thread))
    }

    /// Changes a thread's row as it is now, in one transaction, so a title or
    /// branch written meanwhile is not put back. Returns the new row.
    pub fn modify_thread(&self, id: &ThreadId, change: impl FnOnce(&mut Thread)) -> Result<Thread> {
        self.with_tx(|tx| {
            let mut thread = read_thread(tx, id)?.ok_or_else(|| StoreError::NotFound {
                entity: "thread",
                id: id.as_str().to_owned(),
            })?;
            change(&mut thread);
            write_thread(tx, &thread)?;
            Ok(thread)
        })
    }

    /// Names a thread `title` only while it is called `expected` and is not
    /// archived; says whether it did.
    pub fn replace_thread_title(&self, id: &ThreadId, expected: &str, title: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE threads SET title = ?3
                 WHERE id = ?1 AND title = ?2 AND status != ?4",
                params![
                    id.as_str(),
                    expected,
                    title,
                    thread_status_str(ThreadStatus::Archived)
                ],
            )?;
            Ok(changed > 0)
        })
    }

    /// Stores the thread's branch and nothing else of it.
    pub fn set_thread_branch(&self, id: &ThreadId, branch: &str) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE threads SET branch = ?2 WHERE id = ?1",
                params![id.as_str(), branch],
            )?;
            expect_changed(changed, "thread", id.as_str())
        })
    }

    /// Puts the thread, with its agent's own subagents, in another project, at
    /// that project's root.
    pub fn move_thread(&self, id: &ThreadId, project_id: &ProjectId) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "WITH RECURSIVE moved(id) AS (
                     SELECT ?1
                     UNION
                     SELECT s.thread_id FROM subagents s
                     JOIN threads t ON t.id = s.thread_id
                     JOIN moved ON t.parent_thread_id = moved.id)
                 UPDATE threads SET project_id = ?2, worktree_path = NULL, branch = NULL
                 WHERE id IN (SELECT id FROM moved)",
                params![id.as_str(), project_id.as_str()],
            )?;
            expect_changed(changed, "thread", id.as_str())
        })
    }

    /// The thread with this id, if any.
    pub fn get_thread(&self, id: &ThreadId) -> Result<Option<Thread>> {
        self.with_conn(|conn| read_thread(conn, id))
    }

    /// Threads of a project, most recently updated first.
    pub fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<Thread>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1
                 ORDER BY updated_at DESC, created_at DESC, id DESC"
            ))?;
            let rows = stmt.query_map([project_id.as_str()], thread_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The chats nothing was sent in, which still have the title `untitled`.
    /// One with a worktree of its own, or made from another chat, is not empty.
    pub fn unsent_threads(&self, untitled: &str) -> Result<HashSet<ThreadId>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM threads
                 WHERE title = ?1 AND worktree_path IS NULL AND parent_thread_id IS NULL
                   AND NOT EXISTS (SELECT 1 FROM items WHERE thread_id = threads.id)
                   AND NOT EXISTS (SELECT 1 FROM runs WHERE thread_id = threads.id)",
            )?;
            let ids = stmt.query_map([untitled], |row| Ok(row.get::<_, String>(0)?.into()))?;
            Ok(ids.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Threads forked from `parent`, oldest first.
    pub fn list_child_threads(&self, parent: &ThreadId) -> Result<Vec<Thread>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {THREAD_COLS} FROM threads WHERE parent_thread_id = ?1
                 ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([parent.as_str()], thread_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Deletes a thread together with its provider sessions, runs, items and
    /// handoffs. Forks of the thread survive; their `parent_thread_id`
    /// becomes `None`. Returns whether a thread was deleted.
    pub fn delete_thread(&self, id: &ThreadId) -> Result<bool> {
        self.with_tx(|tx| delete_rows(tx, id))
    }

    /// [`Self::delete_thread`] for many, in one transaction.
    pub fn delete_threads(&self, ids: &[ThreadId]) -> Result<()> {
        self.with_tx(|tx| {
            for id in ids {
                delete_rows(tx, id)?;
            }
            Ok(())
        })
    }

    // ---- provider sessions -----------------------------------------------

    /// Inserts a provider session, or updates the mutable fields (provider,
    /// model, native session id, last completed run ordinal, context window,
    /// used tokens, cost) of the one with the same id.
    pub fn upsert_session(&self, session: &ProviderSession) -> Result<()> {
        self.with_conn(|conn| upsert_session_row(conn, session))
    }

    /// The provider session with this id, if any.
    pub fn get_session(&self, id: &ProviderSessionId) -> Result<Option<ProviderSession>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!("SELECT {SESSION_COLS} FROM provider_sessions WHERE id = ?1"),
                    [id.as_str()],
                    session_from_row,
                )
                .optional()?)
        })
    }

    /// Provider sessions of a thread, oldest first.
    pub fn list_sessions(&self, thread_id: &ThreadId) -> Result<Vec<ProviderSession>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {SESSION_COLS} FROM provider_sessions WHERE thread_id = ?1
                 ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([thread_id.as_str()], session_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The newest session of a thread for this exact provider, model and account.
    pub fn find_session(
        &self,
        thread_id: &ThreadId,
        provider: &str,
        model: &str,
        account_id: Option<&str>,
    ) -> Result<Option<ProviderSession>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "SELECT {SESSION_COLS} FROM provider_sessions
                         WHERE thread_id = ?1 AND provider = ?2 AND model = ?3 AND account_id IS ?4
                         ORDER BY created_at DESC, id DESC LIMIT 1"
                    ),
                    params![thread_id.as_str(), provider, model, account_id],
                    session_from_row,
                )
                .optional()?)
        })
    }

    // ---- runs --------------------------------------------------------------

    /// Inserts a run. `(thread_id, ordinal)` must be unique and the session
    /// must exist.
    pub fn insert_run(&self, run: &Run) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                &format!("INSERT INTO runs ({RUN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"),
                params![
                    run.id.as_str(),
                    run.thread_id.as_str(),
                    run.ordinal,
                    run.session_id.as_str(),
                    run.status.as_str(),
                    run.started_at,
                    run.finished_at,
                ],
            )?;
            Ok(())
        })
    }

    /// Sets the final status and finish time of a run. Fails with `NotFound`
    /// if the run does not exist.
    pub fn finish_run(
        &self,
        run_id: &RunId,
        status: RunStatus,
        finished_at: TimestampMs,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE runs SET status = ?2, finished_at = ?3 WHERE id = ?1",
                params![run_id.as_str(), status.as_str(), finished_at],
            )?;
            expect_changed(changed, "run", run_id.as_str())
        })
    }

    /// Whether a running turn is bound to this isolated provider account.
    pub fn provider_account_has_running_turn(
        &self,
        provider: &str,
        account_id: &str,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM runs r JOIN provider_sessions s ON r.session_id = s.id
                    WHERE r.status = ?1 AND s.provider = ?2 AND s.account_id = ?3)",
                params![RunStatus::Running.as_str(), provider, account_id],
                |row| row.get::<_, bool>(0),
            )?)
        })
    }

    /// Runs of a thread in ordinal order.
    pub fn list_runs(&self, thread_id: &ThreadId) -> Result<Vec<Run>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {RUN_COLS} FROM runs WHERE thread_id = ?1 ORDER BY ordinal"
            ))?;
            let rows = stmt.query_map([thread_id.as_str()], run_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The ordinal the next run of this thread should use (1 for a thread
    /// without runs). Two writers racing on the same thread can get the same
    /// value; the unique index makes the second `insert_run` fail rather than
    /// duplicate.
    pub fn next_run_ordinal(&self, thread_id: &ThreadId) -> Result<u32> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM runs WHERE thread_id = ?1",
                [thread_id.as_str()],
                |row| row.get(0),
            )?)
        })
    }

    /// Every chat's status, with how its newest turn stands.
    pub fn thread_states(&self) -> Result<Vec<(ThreadId, ThreadStatus, Option<RunStatus>)>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT t.id, t.status, r.status FROM threads t LEFT JOIN runs r \
                 ON r.thread_id = t.id AND r.ordinal = \
                 (SELECT MAX(ordinal) FROM runs WHERE thread_id = t.id)",
            )?;
            let rows = statement.query_map([], |row| {
                let run: Option<String> = row.get(2)?;
                Ok((
                    ThreadId(row.get(0)?),
                    parse_enum(1, &row.get::<_, String>(1)?, parse_thread_status)?,
                    run.map(|run| parse_enum(2, &run, RunStatus::parse))
                        .transpose()?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The run with the highest ordinal in a thread, if any.
    pub fn latest_run(&self, thread_id: &ThreadId) -> Result<Option<Run>> {
        self.latest_run_where(thread_id, "?2 IS NULL", None)
    }

    /// The newest run whose user message has nothing under `detail`.
    pub fn latest_run_without(&self, thread_id: &ThreadId, detail: &str) -> Result<Option<Run>> {
        let bare = "NOT EXISTS (SELECT 1 FROM items WHERE run_id = runs.id
             AND kind = 'user_message' AND json_extract(detail, '$.' || ?2) IS NOT NULL)";
        self.latest_run_where(thread_id, bare, Some(detail))
    }

    fn latest_run_where(
        &self,
        thread_id: &ThreadId,
        condition: &str,
        detail: Option<&str>,
    ) -> Result<Option<Run>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "SELECT {RUN_COLS} FROM runs WHERE thread_id = ?1 AND {condition}
                         ORDER BY ordinal DESC LIMIT 1"
                    ),
                    params![thread_id.as_str(), detail],
                    run_from_row,
                )
                .optional()?)
        })
    }
}

fn delete_rows(tx: &rusqlite::Transaction<'_>, id: &ThreadId) -> Result<bool> {
    let key = format!("{}{id}", crate::drafts::DRAFT_PREFIX);
    tx.execute("DELETE FROM kv WHERE key = ?1", [&key])?;
    tx.execute(
        "DELETE FROM kv WHERE key = ?1",
        [format!("{}{id}", crate::drafts::SPARES_PREFIX)],
    )?;
    tx.execute(
        "DELETE FROM kv WHERE key = ?1",
        [format!("thread_folder.{id}")],
    )?;
    tx.execute(
        "DELETE FROM kv WHERE key = ?1",
        [format!("thread_moved.{id}")],
    )?;
    tx.execute(
        "DELETE FROM kv WHERE key = ?1",
        [format!("thread_unread.{id}")],
    )?;
    // The chat's permission and plan mode: nothing may run under them now.
    tx.execute(
        "DELETE FROM kv WHERE key IN (?1, ?2, ?3, ?4)",
        [
            format!("chat_mode:{id}"),
            format!("chat_interaction:{id}"),
            format!("context_from:{id}"),
            format!("fresh_armed:{id}"),
        ],
    )?;
    let changed = tx.execute("DELETE FROM threads WHERE id = ?1", [id.as_str()])?;
    Ok(changed > 0)
}
