//! Projects and the key/value settings table.

use crate::{Result, Store};
use perihelion_core::{Project, ProjectId};
use rusqlite::{Connection, OptionalExtension, Row, params};

fn project_from_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get::<_, String>(0)?.into(),
        name: row.get(1)?,
        root_path: row.get(2)?,
        created_at: row.get(3)?,
    })
}

impl Store {
    /// Inserts a project, or updates the name and root path of the project
    /// with the same id. `created_at` of an existing row is kept.
    pub fn upsert_project(&self, project: &Project) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO projects (id, name, root_path, created_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, root_path = excluded.root_path",
                params![
                    project.id.as_str(),
                    project.name,
                    project.root_path,
                    project.created_at
                ],
            )?;
            Ok(())
        })
    }

    /// All projects, oldest first.
    pub fn list_projects(&self) -> Result<Vec<Project>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, root_path, created_at FROM projects ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], project_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The project of `project.root_path`: the one there, else `project`,
    /// inserted. `true` says it was inserted. One transaction, so two callers
    /// cannot make two projects of one folder.
    pub fn find_or_insert_project(&self, project: &Project) -> Result<(Project, bool)> {
        self.with_tx(|tx| {
            let there = tx
                .query_row(
                    "SELECT id, name, root_path, created_at FROM projects WHERE root_path = ?1
                     ORDER BY created_at, id LIMIT 1",
                    [&project.root_path],
                    project_from_row,
                )
                .optional()?;
            if let Some(there) = there {
                return Ok((there, false));
            }
            tx.execute(
                "INSERT INTO projects (id, name, root_path, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![
                    project.id.as_str(),
                    project.name,
                    project.root_path,
                    project.created_at
                ],
            )?;
            Ok((project.clone(), true))
        })
    }

    /// The project with this id, if any.
    pub fn get_project(&self, id: &ProjectId) -> Result<Option<Project>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT id, name, root_path, created_at FROM projects WHERE id = ?1",
                    [id.as_str()],
                    project_from_row,
                )
                .optional()?)
        })
    }

    /// Deletes a project row; its threads, items and memories go with it
    /// (`ON DELETE CASCADE`). Returns whether a row existed. Files on disk
    /// are not touched.
    pub fn delete_project(&self, id: &ProjectId) -> Result<bool> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM kv WHERE key IN (SELECT ?1 || id FROM threads WHERE project_id = ?2)",
                params![crate::drafts::DRAFT_PREFIX, id.as_str()],
            )?;
            tx.execute(
                "DELETE FROM kv WHERE key IN (SELECT ?1 || id FROM threads WHERE project_id = ?2)",
                params![crate::drafts::SPARES_PREFIX, id.as_str()],
            )?;
            tx.execute(
                "DELETE FROM kv WHERE key IN (SELECT ?1 || id FROM threads WHERE project_id = ?2)",
                params!["thread_folder.", id.as_str()],
            )?;
            tx.execute(
                "DELETE FROM kv WHERE key IN (SELECT ?1 || id FROM threads WHERE project_id = ?2)",
                params!["thread_moved.", id.as_str()],
            )?;
            tx.execute(
                "DELETE FROM kv WHERE key IN (SELECT ?1 || id FROM threads WHERE project_id = ?2)",
                params!["thread_unread.", id.as_str()],
            )?;
            let changed = tx.execute("DELETE FROM projects WHERE id = ?1", [id.as_str()])?;
            Ok(changed > 0)
        })
    }

    /// The value stored under `key`, if any.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT value FROM kv WHERE key = ?1", [key], |row| {
                    row.get(0)
                })
                .optional()?)
        })
    }

    /// Every `(key, value)` whose key starts with `prefix`, ordered by key.
    pub fn settings_with_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare(
                "SELECT key, value FROM kv WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
            )?;
            let rows = statement
                .query_map([prefix], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<std::result::Result<Vec<(String, String)>, _>>()?;
            Ok(rows)
        })
    }

    /// Removes `key`. Returns whether it existed, so two processes that race
    /// to take the same key can tell which one got it.
    pub fn delete_setting(&self, key: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute("DELETE FROM kv WHERE key = ?1", [key])?;
            Ok(changed > 0)
        })
    }

    /// Stores `value` under `key`, replacing any previous value.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.with_conn(|conn| set_setting_row(conn, key, value))
    }
}

pub(crate) fn set_setting_row(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}
