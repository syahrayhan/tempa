//! Scheduled tasks, stored as one JSON document each with a revision.

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store};

impl Store {
    /// Every task's document and revision, oldest id first.
    pub fn scheduled_tasks(&self) -> Result<Vec<(String, i64)>> {
        self.with_conn(|conn| {
            let mut statement =
                conn.prepare_cached("SELECT data, revision FROM scheduled_tasks ORDER BY id")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The documents of the tasks with a run in `thread_id`.
    pub fn scheduled_tasks_with_thread(&self, thread_id: &str) -> Result<Vec<String>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT data FROM scheduled_tasks WHERE EXISTS (SELECT 1 FROM \
                 json_each(data, '$.runs') AS run \
                 WHERE json_extract(run.value, '$.thread_id') = ?1)",
            )?;
            let rows = statement.query_map([thread_id], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn scheduled_task(&self, id: &str) -> Result<Option<(String, i64)>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT data, revision FROM scheduled_tasks WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        })
    }

    /// Adds a task; `false` when one with this id already exists.
    pub fn insert_scheduled_task(&self, id: &str, data: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let added = conn.execute(
                "INSERT OR IGNORE INTO scheduled_tasks (id, revision, data) VALUES (?1, 1, ?2)",
                params![id, data],
            )?;
            Ok(added > 0)
        })
    }

    /// Writes a task only if it still has `revision`; `false` when another
    /// writer changed or removed it first.
    pub fn replace_scheduled_task(&self, id: &str, revision: i64, data: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE scheduled_tasks SET data = ?3, revision = revision + 1 \
                 WHERE id = ?1 AND revision = ?2",
                params![id, revision, data],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn delete_scheduled_task(&self, id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            Ok(conn.execute("DELETE FROM scheduled_tasks WHERE id = ?1", [id])? > 0)
        })
    }
}
