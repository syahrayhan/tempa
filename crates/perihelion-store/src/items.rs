//! Items: the ordered history of a thread.

use crate::convert::{decode_error, parse_enum};
use crate::error::expect_changed;
use crate::html_renders::copy_page_row;
use crate::{Result, Store, StoreError};
use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, RunId, RunStatus, SentAttachments, ThreadId, TimestampMs,
    now_ms,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashMap;

/// Item columns, in the order [`item_from_row`] reads them. `run_status` is
/// not stored on the item: it comes from the joined run.
pub(crate) const ITEM_COLS: &str = "i.id, i.thread_id, i.run_id, i.run_ordinal, i.session_id, \
     i.kind, i.text, i.detail, i.status, r.status, i.created_at";

/// Table expression matching [`ITEM_COLS`].
pub(crate) const ITEM_FROM: &str = "items i LEFT JOIN runs r ON r.id = i.run_id";

/// Chronological order: creation time, then insertion order.
const ITEM_ORDER: &str = "ORDER BY i.created_at, i.seq";

/// Kinds that are replayed to another provider during a handoff.
const HANDOFF_KINDS: &str = "('user_message', 'assistant_message', 'command_execution', \
     'error', 'run_interrupt_result', 'file_change', 'proposed_plan')";

pub(crate) fn item_from_row(row: &Row<'_>) -> rusqlite::Result<Item> {
    let detail = row
        .get::<_, Option<String>>(7)?
        .map(|json| serde_json::from_str(&json).map_err(|err| decode_error(7, err)))
        .transpose()?;
    let run_status = row
        .get::<_, Option<String>>(9)?
        .map(|value| parse_enum(9, &value, RunStatus::parse))
        .transpose()?;
    Ok(Item {
        id: row.get::<_, String>(0)?.into(),
        thread_id: row.get::<_, String>(1)?.into(),
        run_id: row.get::<_, Option<String>>(2)?.map(Into::into),
        run_ordinal: row.get(3)?,
        session_id: row.get::<_, Option<String>>(4)?.map(Into::into),
        kind: parse_enum(5, &row.get::<_, String>(5)?, ItemKind::parse)?,
        text: row.get(6)?,
        detail,
        status: parse_enum(8, &row.get::<_, String>(8)?, ItemStatus::parse)?,
        run_status,
        created_at: row.get(10)?,
    })
}

pub(crate) fn insert_item_row(conn: &Connection, item: &Item) -> Result<()> {
    let detail = item
        .detail
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    conn.execute(
        "INSERT INTO items (id, thread_id, run_id, run_ordinal, session_id, kind, text, detail,
                            status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            item.id.as_str(),
            item.thread_id.as_str(),
            item.run_id.as_ref().map(|id| id.as_str()),
            item.run_ordinal,
            item.session_id.as_ref().map(|id| id.as_str()),
            item.kind.as_str(),
            item.text,
            detail,
            item.status.as_str(),
            item.created_at,
        ],
    )?;
    Ok(())
}

impl Store {
    /// Navigation metadata only. Pick the newest explicit error from the
    /// latest run of each failed thread, never a stderr line or an older failure.
    pub fn board_failure_targets(&self) -> Result<HashMap<ThreadId, (RunId, ItemId)>> {
        self.with_conn(|conn| {
            let mut stmt=conn.prepare(
                "SELECT t.id,r.id,i.id FROM threads t
                 JOIN runs r ON r.id=(SELECT id FROM runs WHERE thread_id=t.id ORDER BY ordinal DESC LIMIT 1)
                 JOIN items i ON i.seq=(SELECT seq FROM items WHERE thread_id=t.id AND run_id=r.id
                     AND kind='error' AND status='failed' ORDER BY created_at DESC,seq DESC LIMIT 1)
                 WHERE t.status='failed' AND r.status='failed'")?;
            let rows=stmt.query_map([],|row|Ok((row.get::<_,String>(0)?.into(),(row.get::<_,String>(1)?.into(),row.get::<_,String>(2)?.into()))))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Appends an item to a thread. `item.run_status` is ignored: it is
    /// derived from the run the item belongs to when read back.
    pub fn insert_item(&self, item: &Item) -> Result<()> {
        self.with_conn(|conn| insert_item_row(conn, item))
    }

    /// Adds a [`ItemKind::HandoffMarker`] line to the latest run of
    /// `thread_id`, if `wanted` says so for that run.
    pub fn insert_run_marker(
        &self,
        thread_id: &ThreadId,
        text: &str,
        detail: serde_json::Value,
        wanted: impl FnOnce(&str) -> bool,
    ) -> Result<Option<Item>> {
        self.with_tx(|tx| {
            let run = tx
                .query_row(
                    "SELECT id, ordinal, session_id, status FROM runs
                     WHERE thread_id = ?1 ORDER BY ordinal DESC LIMIT 1",
                    [thread_id.as_str()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, u32>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?;
            let Some((run_id, run_ordinal, session_id)) = run else {
                return Ok(None);
            };
            if !wanted(&run_id) {
                return Ok(None);
            }
            let item = Item {
                id: ItemId::generate(),
                thread_id: thread_id.clone(),
                run_id: Some(run_id.into()),
                run_ordinal,
                session_id: Some(session_id.into()),
                kind: ItemKind::HandoffMarker,
                text: text.to_owned(),
                detail: Some(detail),
                status: ItemStatus::Completed,
                run_status: None,
                created_at: now_ms(),
            };
            insert_item_row(tx, &item)?;
            Ok(Some(item))
        })
    }

    /// Replaces the text and status of an item (for example when a streamed
    /// message completes). Fails with `NotFound` if the item does not exist.
    pub fn update_item_text_status(
        &self,
        item_id: &ItemId,
        text: &str,
        status: ItemStatus,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE items SET text = ?2, status = ?3 WHERE id = ?1",
                params![item_id.as_str(), text, status.as_str()],
            )?;
            expect_changed(changed, "item", item_id.as_str())
        })
    }

    /// Replaces the structured `detail` of an item; `None` clears it. Fails
    /// with `NotFound` if the item does not exist.
    pub fn update_item_detail(
        &self,
        item_id: &ItemId,
        detail: Option<&serde_json::Value>,
    ) -> Result<()> {
        let detail = detail.map(serde_json::to_string).transpose()?;
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE items SET detail = ?2 WHERE id = ?1",
                params![item_id.as_str(), detail],
            )?;
            expect_changed(changed, "item", item_id.as_str())
        })
    }

    /// Appends `chunk` to the text of an item, for streaming output. The
    /// search index is re-written with the full text on every call, so
    /// prefer chunks of reasonable size. Fails with `NotFound` if the item
    /// does not exist.
    pub fn append_item_text(&self, item_id: &ItemId, chunk: &str) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE items SET text = text || ?2 WHERE id = ?1",
                params![item_id.as_str(), chunk],
            )?;
            expect_changed(changed, "item", item_id.as_str())
        })
    }

    /// All items of a thread in chronological order (creation time, then
    /// insertion order).
    pub fn list_items(&self, thread_id: &ThreadId) -> Result<Vec<Item>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ITEM_COLS} FROM {ITEM_FROM} WHERE i.thread_id = ?1 {ITEM_ORDER}"
            ))?;
            let rows = stmt.query_map([thread_id.as_str()], item_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// When the newest message of the user in `thread_id` was sent.
    pub fn last_user_message_at(&self, thread_id: &ThreadId) -> Result<Option<TimestampMs>> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT MAX(created_at) FROM items WHERE thread_id = ?1 AND kind = 'user_message'",
                [thread_id.as_str()],
                |row| row.get(0),
            )?)
        })
    }

    /// Bounded, completed conversation text only. No details, tool output,
    /// reasoning, approvals or rolled-back history.
    pub fn recent_reference_messages(
        &self,
        thread_id: &ThreadId,
        max_messages: i64,
        max_chars: i64,
    ) -> Result<Vec<(ItemKind, String, bool)>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT i.kind, substr(i.text, 1, ?2), length(i.text) > ?2
                 FROM {ITEM_FROM}
                 WHERE i.thread_id = ?1 AND i.kind IN ('user_message', 'assistant_message')
                   AND i.status = 'completed'
                   AND (r.status IS NULL OR r.status NOT IN ('running', 'rolled_back'))
                   AND length(trim(i.text)) > 0
                 ORDER BY i.created_at DESC, i.seq DESC LIMIT ?3"
            ))?;
            let rows = stmt.query_map(
                params![
                    thread_id.as_str(),
                    max_chars.clamp(0, 2_000),
                    max_messages.clamp(0, 20)
                ],
                |row| {
                    Ok((
                        parse_enum(0, &row.get::<_, String>(0)?, ItemKind::parse)?,
                        row.get(1)?,
                        row.get(2)?,
                    ))
                },
            )?;
            let mut messages = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            messages.reverse();
            Ok(messages)
        })
    }

    /// Flips the bookmark on an item and returns whether it is now
    /// bookmarked. `at` is the creation time of a new bookmark. Fails with
    /// `NotFound` if the item does not exist.
    pub fn toggle_item_bookmark(&self, item_id: &ItemId, at: i64) -> Result<bool> {
        self.with_tx(|tx| {
            let removed = tx.execute(
                "DELETE FROM item_bookmarks WHERE item_id = ?1",
                [item_id.as_str()],
            )?;
            if removed > 0 {
                return Ok(false);
            }
            let added = tx.execute(
                "INSERT INTO item_bookmarks (item_id, created_at)
                 SELECT id, ?2 FROM items WHERE id = ?1",
                params![item_id.as_str(), at],
            )?;
            if added == 0 {
                return Err(StoreError::NotFound {
                    entity: "item",
                    id: item_id.as_str().to_owned(),
                });
            }
            Ok(true)
        })
    }

    /// Ids of the bookmarked items of a thread, chronological.
    pub fn list_bookmarked_items_for_thread(&self, thread_id: &ThreadId) -> Result<Vec<ItemId>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT b.item_id FROM item_bookmarks b JOIN items i ON i.id = b.item_id
                 WHERE i.thread_id = ?1 {ITEM_ORDER}"
            ))?;
            let rows = stmt.query_map([thread_id.as_str()], |row| {
                row.get::<_, String>(0).map(ItemId::from)
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The item with this id, if any.
    pub fn get_item(&self, item_id: &ItemId) -> Result<Option<Item>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!("SELECT {ITEM_COLS} FROM {ITEM_FROM} WHERE i.id = ?1"),
                    [item_id.as_str()],
                    item_from_row,
                )
                .optional()?)
        })
    }

    /// Items eligible for a handoff: runs `from_ordinal..=to_ordinal`, only
    /// the kinds `user_message`, `assistant_message`, `command_execution`,
    /// `error`, `run_interrupt_result`, `file_change` and `proposed_plan`,
    /// and never items of a run that was rolled back. Chronological order.
    pub fn handoff_items(
        &self,
        thread_id: &ThreadId,
        from_ordinal: u32,
        to_ordinal: u32,
    ) -> Result<Vec<Item>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ITEM_COLS} FROM {ITEM_FROM}
                 WHERE i.thread_id = ?1
                   AND i.run_ordinal BETWEEN ?2 AND ?3
                   AND i.kind IN {HANDOFF_KINDS}
                   AND NOT (i.kind = 'assistant_message' AND i.text = ''
                            AND json_type(i.detail, '$.assistant_image') IS NOT NULL)
                   AND (r.status IS NULL OR r.status != 'rolled_back')
                 {ITEM_ORDER}"
            ))?;
            let rows = stmt.query_map(
                params![thread_id.as_str(), from_ordinal, to_ordinal],
                item_from_row,
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Copies the history of `parent_thread` up to and including
    /// `up_to_item_id` into `child_thread` (which must already exist) and
    /// returns the new items.
    ///
    /// Copies get fresh ids and keep their kind, text, detail, status,
    /// session, `run_ordinal` and `created_at`. They are detached from the
    /// parent's runs (`run_id` is `None`, since runs belong to one thread),
    /// so items of a run that was rolled back are left out rather than
    /// copied without their rollback marker. Fails with `NotFound` if
    /// `up_to_item_id` is not an item of `parent_thread`. All or nothing.
    pub fn copy_items_for_fork(
        &self,
        parent_thread: &ThreadId,
        up_to_item_id: &ItemId,
        child_thread: &ThreadId,
    ) -> Result<Vec<Item>> {
        self.with_tx(|tx| {
            let (created_at, seq): (i64, i64) = tx
                .query_row(
                    "SELECT created_at, seq FROM items WHERE id = ?1 AND thread_id = ?2",
                    [up_to_item_id.as_str(), parent_thread.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| StoreError::NotFound {
                    entity: "item",
                    id: up_to_item_id.to_string(),
                })?;

            let originals = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {ITEM_COLS} FROM {ITEM_FROM}
                     WHERE i.thread_id = ?1
                       AND (i.created_at < ?2 OR (i.created_at = ?2 AND i.seq <= ?3))
                       AND (r.status IS NULL OR r.status != 'rolled_back')
                     {ITEM_ORDER}"
                ))?;
                let rows = stmt.query_map(
                    params![parent_thread.as_str(), created_at, seq],
                    item_from_row,
                )?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut copies = Vec::with_capacity(originals.len());
            for mut original in originals {
                let source = original.id.clone();
                // A copy never shows its files, so it keeps no window's text either.
                if let Some(detail) = &mut original.detail {
                    SentAttachments::forget_sources(detail);
                }
                let copy = Item {
                    id: ItemId::generate(),
                    thread_id: child_thread.clone(),
                    run_id: None,
                    run_status: None,
                    ..original
                };
                insert_item_row(tx, &copy)?;
                copy_page_row(tx, &source, &copy.id)?;
                copies.push(copy);
            }
            Ok(copies)
        })
    }
}
