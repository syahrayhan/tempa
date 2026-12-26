//! Removing what old tool calls carried, and old reasoning. Messages, answers,
//! file changes, failed steps, bookmarks and each step's one line stay.

use crate::{HTML_RENDER_DETAIL, Result, Store};
use perihelion_core::{ThreadId, TimestampMs};
use rusqlite::{Transaction, params};

/// Tool calls whose input and output can go: finished, not drawn in the chat
/// and not bookmarked.
const PRUNABLE: &str = "thread_id = ?1 AND kind IN ('command_execution', 'tool_call')
    AND status = 'completed' AND id NOT IN (SELECT item_id FROM item_bookmarks)";
/// Long enough to be worth dropping from a chat that is still in use.
const LONG_DETAIL: i64 = 4 * 1024;
/// The recorder writes "title\noutput" in the text, which search indexes.
const TEXT_LINE: &str = "substr(text, 1, instr(text || char(10), char(10)) - 1)";
/// A command is input too, and can carry a whole script.
const COMMAND_LINE: &str = "substr(json_extract(detail, '$.command'), 1,
    instr(json_extract(detail, '$.command') || char(10), char(10)) - 1)";

/// A chat as pruning sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct PruneChat {
    pub id: ThreadId,
    pub subagent: bool,
}

/// What was removed from a chat.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pruned {
    pub tool_calls: u64,
    pub reasoning: u64,
}

impl Store {
    /// The size of the database without the pages it has already freed.
    pub fn used_bytes(&self) -> Result<u64> {
        self.with_conn(|conn| {
            let read = |name: &str| {
                conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, i64>(0))
            };
            let pages = read("page_count")?.saturating_sub(read("freelist_count")?);
            Ok(pages.saturating_mul(read("page_size")?).max(0) as u64)
        })
    }

    pub fn prune_chats(&self) -> Result<Vec<PruneChat>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, parent_thread_id IS NOT NULL AND forked_from_item_id IS NULL
                 FROM threads",
            )?;
            let chats = stmt.query_map([], |row| {
                Ok(PruneChat {
                    id: row.get::<_, String>(0)?.into(),
                    subagent: row.get(1)?,
                })
            })?;
            Ok(chats.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// One transaction for one chat, which does nothing while the chat has a
    /// run. Unchanged since `idle_since`, it loses every old tool call's input
    /// and output, keeping its first line, and its reasoning. Else it loses only long input and output
    /// from before a `/compact` that completed by `compacted_by`.
    pub fn prune_chat(
        &self,
        thread: &ThreadId,
        idle_since: TimestampMs,
        compacted_by: TimestampMs,
    ) -> Result<Pruned> {
        self.with_tx(|tx| {
            let idle: Option<bool> = tx
                .prepare(
                    "SELECT updated_at <= ?2 FROM threads
                     WHERE id = ?1 AND status NOT IN ('running', 'needs_approval')
                       AND NOT EXISTS (SELECT 1 FROM runs
                                       WHERE thread_id = ?1 AND status = 'running')",
                )?
                .query_map(params![thread.as_str(), idle_since], |row| row.get(0))?
                .next()
                .transpose()?;
            match idle {
                None => Ok(Pruned::default()),
                Some(true) => {
                    let reasoning = tx.execute(
                        "DELETE FROM items WHERE thread_id = ?1 AND kind = 'reasoning'
                           AND status = 'completed'
                           AND id NOT IN (SELECT item_id FROM item_bookmarks)",
                        [thread.as_str()],
                    )? as u64;
                    let tool_calls = strip(tx, thread, "1", &[])?;
                    Ok(Pruned {
                        tool_calls,
                        reasoning,
                    })
                }
                Some(false) => {
                    // An agent compacts only its own session.
                    // Without input and output, an earlier pass left only the text.
                    let before = "(length(detail) + length(text) > ?2
                        OR json_type(detail, '$.output') IS NULL
                           AND json_type(detail, '$.raw_input') IS NULL)
                        AND EXISTS (
                        SELECT 1 FROM items c JOIN runs r ON r.id = c.run_id
                        WHERE c.thread_id = ?1 AND c.session_id = items.session_id
                          AND c.kind = 'user_message' AND lower(trim(c.text)) = '/compact'
                          AND r.status = 'completed' AND r.finished_at <= ?3
                          AND items.run_ordinal < c.run_ordinal)";
                    let tool_calls = strip(tx, thread, before, &[LONG_DETAIL, compacted_by])?;
                    Ok(Pruned {
                        tool_calls,
                        reasoning: 0,
                    })
                }
            }
        })
    }
}

/// Removes input, output (in the detail and in the text) and pictures of the
/// chat's prunable calls that also match `rule`, whose parameters start at `?2`.
fn strip(tx: &Transaction<'_>, thread: &ThreadId, rule: &str, args: &[i64]) -> Result<u64> {
    // Pages and apps drawn in the chat are read from the detail.
    let matching = format!(
        "{PRUNABLE} AND json_valid(detail)
         AND json_type(detail, '$.{HTML_RENDER_DETAIL}') IS NULL
         AND json_type(detail, '$.mcp_app') IS NULL
         AND (json_type(detail, '$.output') IS NOT NULL
              OR json_type(detail, '$.raw_input') IS NOT NULL
              OR instr(text, char(10)) > 0
              OR instr(json_extract(detail, '$.command'), char(10)) > 0
              OR EXISTS (SELECT 1 FROM tool_images t WHERE t.item_id = items.id))
         AND {rule}"
    );
    let mut values: Vec<rusqlite::types::Value> = vec![thread.as_str().to_owned().into()];
    values.extend(args.iter().map(|arg| (*arg).into()));
    let values = rusqlite::params_from_iter(values);
    tx.execute(
        &format!(
            "DELETE FROM tool_images WHERE item_id IN (SELECT id FROM items WHERE {matching})"
        ),
        values.clone(),
    )?;
    // The pictures are gone by now, so their name in the detail selects too.
    let matching = matching.replace(
        "EXISTS (SELECT 1 FROM tool_images t WHERE t.item_id = items.id)",
        "json_type(detail, '$.tool_images') IS NOT NULL",
    );
    let stripped = tx.execute(
        &format!(
            "UPDATE items SET text = {TEXT_LINE}, detail = json_replace(
                 json_remove(detail, '$.output', '$.raw_input', '$.tool_images'),
                 '$.command', {COMMAND_LINE})
             WHERE {matching}"
        ),
        values,
    )?;
    Ok(stripped as u64)
}
