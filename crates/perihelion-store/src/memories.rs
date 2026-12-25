//! Memories: durable notes about a project, optionally anchored to code.

use crate::convert::parse_enum;
use crate::error::expect_changed;
use crate::{Result, Store};
use perihelion_core::{
    CodeAnchor, Memory, MemoryFreshness, MemoryId, MemoryScope, ProjectId, TimestampMs,
};
use rusqlite::{Row, params};

/// Memory columns (table alias `m`), in the order [`memory_from_row`] reads
/// them.
pub(crate) const MEMORY_COLS: &str = "m.id, m.project_id, m.scope, m.branch, m.text, \
     m.anchor_path, m.anchor_symbol, m.anchor_ast_hash, m.freshness, m.supersedes, \
     m.source_thread_id, m.created_at, m.verified_at";

/// Excludes memories that another memory supersedes.
pub(crate) const NOT_SUPERSEDED: &str =
    "NOT EXISTS (SELECT 1 FROM memories newer WHERE newer.supersedes = m.id)";

pub(crate) fn memory_from_row(row: &Row<'_>) -> rusqlite::Result<Memory> {
    let anchor = match (
        row.get::<_, Option<String>>(5)?,
        row.get::<_, Option<String>>(7)?,
    ) {
        (Some(path), Some(ast_hash)) => Some(CodeAnchor {
            path,
            symbol: row.get(6)?,
            ast_hash,
        }),
        _ => None,
    };
    Ok(Memory {
        id: row.get::<_, String>(0)?.into(),
        project_id: row.get::<_, Option<String>>(1)?.map(Into::into),
        scope: parse_enum(2, &row.get::<_, String>(2)?, MemoryScope::parse)?,
        branch: row.get(3)?,
        text: row.get(4)?,
        anchor,
        freshness: parse_enum(8, &row.get::<_, String>(8)?, MemoryFreshness::parse)?,
        supersedes: row.get::<_, Option<String>>(9)?.map(Into::into),
        source_thread_id: row.get::<_, Option<String>>(10)?.map(Into::into),
        created_at: row.get(11)?,
        verified_at: row.get(12)?,
    })
}

impl Store {
    /// Inserts a memory. A referenced project, superseded memory or source
    /// thread must already exist.
    pub fn insert_memory(&self, memory: &Memory) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memories (id, project_id, scope, branch, text, anchor_path,
                                       anchor_symbol, anchor_ast_hash, freshness, supersedes,
                                       source_thread_id, created_at, verified_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    memory.id.as_str(),
                    memory.project_id.as_ref().map(|id| id.as_str()),
                    memory.scope.as_str(),
                    memory.branch,
                    memory.text,
                    memory.anchor.as_ref().map(|a| a.path.as_str()),
                    memory.anchor.as_ref().and_then(|a| a.symbol.as_deref()),
                    memory.anchor.as_ref().map(|a| a.ast_hash.as_str()),
                    memory.freshness.as_str(),
                    memory.supersedes.as_ref().map(|id| id.as_str()),
                    memory.source_thread_id.as_ref().map(|id| id.as_str()),
                    memory.created_at,
                    memory.verified_at,
                ],
            )?;
            Ok(())
        })
    }

    /// Rewrites the text, anchor, freshness and verification time of a memory
    /// (the search index follows through its trigger). `anchor: None` clears
    /// the anchor. Fails with `NotFound` if the memory does not exist.
    pub fn update_memory(
        &self,
        id: &MemoryId,
        text: &str,
        anchor: Option<&CodeAnchor>,
        freshness: MemoryFreshness,
        verified_at: TimestampMs,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE memories SET text = ?2, anchor_path = ?3, anchor_symbol = ?4,
                                     anchor_ast_hash = ?5, freshness = ?6, verified_at = ?7
                 WHERE id = ?1",
                params![
                    id.as_str(),
                    text,
                    anchor.map(|a| a.path.as_str()),
                    anchor.and_then(|a| a.symbol.as_deref()),
                    anchor.map(|a| a.ast_hash.as_str()),
                    freshness.as_str(),
                    verified_at,
                ],
            )?;
            expect_changed(changed, "memory", id.as_str())
        })
    }

    /// Sets the freshness of a memory. `verified_at` and `new_ast_hash`
    /// leave the stored value untouched when `None`; `new_ast_hash` is also
    /// ignored for memories without an anchor. Fails with `NotFound` if the
    /// memory does not exist.
    pub fn update_memory_freshness(
        &self,
        id: &MemoryId,
        freshness: MemoryFreshness,
        verified_at: Option<TimestampMs>,
        new_ast_hash: Option<&str>,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE memories SET
                     freshness = ?2,
                     verified_at = COALESCE(?3, verified_at),
                     anchor_ast_hash = CASE WHEN anchor_path IS NULL THEN anchor_ast_hash
                                            ELSE COALESCE(?4, anchor_ast_hash) END
                 WHERE id = ?1",
                params![id.as_str(), freshness.as_str(), verified_at, new_ast_hash],
            )?;
            expect_changed(changed, "memory", id.as_str())
        })
    }

    /// Current memories, newest first, leaving out any that another memory
    /// supersedes. With `Some(project)`, the result is that project's
    /// memories plus the project-less ones (user scope applies everywhere);
    /// with `None` it is every memory.
    pub fn list_memories(&self, project_id: Option<&ProjectId>) -> Result<Vec<Memory>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {MEMORY_COLS} FROM memories m
                 WHERE (?1 IS NULL OR m.project_id IS NULL OR m.project_id = ?1)
                   AND {NOT_SUPERSEDED}
                 ORDER BY m.created_at DESC, m.seq DESC"
            ))?;
            let rows = stmt.query_map([project_id.map(|id| id.as_str())], memory_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Deletes a memory. A memory that superseded it simply loses the link.
    /// Returns whether a memory was deleted.
    pub fn delete_memory(&self, id: &MemoryId) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute("DELETE FROM memories WHERE id = ?1", [id.as_str()])?;
            Ok(changed > 0)
        })
    }
}
