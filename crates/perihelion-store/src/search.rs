//! Full-text search over items and memories (FTS5, ranked by bm25).

use crate::items::{ITEM_COLS, item_from_row};
use crate::memories::{MEMORY_COLS, NOT_SUPERSEDED, memory_from_row};
use crate::{Result, Store};
use perihelion_core::{Item, Memory, ProjectId};
use rusqlite::params;

/// One item matching a search query.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// The matching item.
    pub item: Item,
    /// An excerpt of the item text with matches wrapped in `<mark>` and
    /// `</mark>`; long text is cut with `…`.
    pub snippet: String,
}

/// Turns free user input into a safe FTS5 query: every whitespace-separated
/// term becomes a quoted phrase (so operators, `:`, `*`, parentheses and
/// stray quotes are plain text) and all terms must match. Terms without any
/// letter or digit are dropped because they index to nothing. Returns `None`
/// when no usable term is left.
fn fts_query(input: &str) -> Option<String> {
    let terms: Vec<String> = input
        .split_whitespace()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

impl Store {
    /// Full-text search over every thread's items, best match first (bm25).
    /// Items of rolled-back runs are left out, as they are from the thread.
    /// Punctuation in `query` is treated as plain text and never causes a
    /// syntax error; a query with no searchable term returns no hits.
    pub fn search_items(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let Some(fts) = fts_query(query) else {
            return Ok(Vec::new());
        };
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ITEM_COLS}, snippet(items_fts, 0, '<mark>', '</mark>', '…', 16)
                 FROM items_fts
                 JOIN items i ON i.seq = items_fts.rowid
                 LEFT JOIN runs r ON r.id = i.run_id
                 WHERE items_fts MATCH ?1
                   AND (r.status IS NULL OR r.status != 'rolled_back')
                 ORDER BY bm25(items_fts), i.seq
                 LIMIT ?2"
            ))?;
            let rows = stmt.query_map(params![fts, limit_to_sql(limit)], |row| {
                Ok(SearchHit {
                    item: item_from_row(row)?,
                    snippet: row.get(11)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Full-text search over memories, best match first (bm25). Memories
    /// superseded by another are not returned. With a `project_id`, only that
    /// project's memories plus the project-less (user-scope) ones match, as in
    /// [`Store::list_memories`]; with `None` every memory matches. Query
    /// handling is the same as in [`Store::search_items`].
    pub fn search_memories(
        &self,
        query: &str,
        project_id: Option<&ProjectId>,
        limit: usize,
    ) -> Result<Vec<Memory>> {
        let Some(fts) = fts_query(query) else {
            return Ok(Vec::new());
        };
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {MEMORY_COLS}
                 FROM memories_fts
                 JOIN memories m ON m.seq = memories_fts.rowid
                 WHERE memories_fts MATCH ?1 AND {NOT_SUPERSEDED}
                   AND (?3 IS NULL OR m.project_id IS NULL OR m.project_id = ?3)
                 ORDER BY bm25(memories_fts), m.seq
                 LIMIT ?2"
            ))?;
            let rows = stmt.query_map(
                params![fts, limit_to_sql(limit), project_id.map(|id| id.as_str())],
                memory_from_row,
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

fn limit_to_sql(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}
