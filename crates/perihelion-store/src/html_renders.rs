//! Pages agents publish into a chat: an assistant item that holds the page's
//! visible text, and the page itself in a side table, so it is copied, deleted
//! and moved with its chat and never loaded with the history.
use perihelion_core::{Item, ItemId, ItemKind, ItemStatus, RunId, RunStatus, ThreadId, now_ms};
use rusqlite::{OptionalExtension as _, params};
use serde_json::Value;

use crate::{
    Result, Store, StoreError,
    items::{ITEM_COLS, ITEM_FROM, insert_item_row, item_from_row},
};

/// The key of `Item::detail` that marks a published page.
pub const HTML_RENDER_DETAIL: &str = "html_render";

impl Store {
    /// Adds a page to the chat's running turn. `None` when no turn is running.
    pub fn insert_html_render(
        &self,
        thread_id: &ThreadId,
        text: &str,
        detail: Value,
        page: &str,
    ) -> Result<Option<Item>> {
        self.insert_page(thread_id, ItemKind::AssistantMessage, text, detail, page)
    }

    /// Adds a message the agent sends while it works. It takes an empty page,
    /// which is what brings it into the running transcript.
    pub fn insert_agent_message(&self, thread_id: &ThreadId, text: &str) -> Result<Option<Item>> {
        let detail = serde_json::json!({"sent_to_user": true});
        self.insert_page(thread_id, ItemKind::AssistantMessage, text, detail, "")
    }

    /// Adds the page of an MCP app to the chat's running turn: a line of the
    /// turn's work, not one of the agent's replies.
    pub fn insert_app_page(
        &self,
        thread_id: &ThreadId,
        text: &str,
        detail: Value,
        page: &str,
    ) -> Result<Option<Item>> {
        self.insert_page(thread_id, ItemKind::HandoffMarker, text, detail, page)
    }

    fn insert_page(
        &self,
        thread_id: &ThreadId,
        kind: ItemKind,
        text: &str,
        detail: Value,
        page: &str,
    ) -> Result<Option<Item>> {
        self.with_tx(|tx| {
            let run = tx
                .query_row(
                    "SELECT id, ordinal, session_id FROM runs
                     WHERE thread_id = ?1 AND status = 'running'
                     ORDER BY ordinal DESC LIMIT 1",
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
            let item = Item {
                id: ItemId::generate(),
                thread_id: thread_id.clone(),
                run_id: Some(run_id.into()),
                run_ordinal,
                session_id: Some(session_id.into()),
                kind,
                text: text.to_owned(),
                detail: Some(detail),
                status: ItemStatus::Completed,
                run_status: Some(RunStatus::Running),
                created_at: now_ms(),
            };
            insert_item_row(tx, &item)?;
            tx.execute(
                "INSERT INTO html_pages (item_id, html) VALUES (?1, ?2)",
                params![item.id.as_str(), page],
            )?;
            Ok(Some(item))
        })
    }

    /// The pages published during `run_id`, oldest first.
    pub fn html_render_items(&self, run_id: &RunId) -> Result<Vec<Item>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ITEM_COLS} FROM {ITEM_FROM}
                 JOIN html_pages p ON p.item_id = i.id
                 WHERE i.run_id = ?1 ORDER BY i.created_at, i.seq"
            ))?;
            let rows = stmt.query_map([run_id.as_str()], item_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn html_page(&self, item_id: &ItemId) -> Result<Option<String>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT html FROM html_pages WHERE item_id = ?1",
                    [item_id.as_str()],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }

    /// Gives a copy of an item what is kept beside the original: its page or
    /// its tool call's pictures. Does nothing for an item with neither.
    pub fn copy_html_page(&self, from: &ItemId, to: &ItemId) -> Result<()> {
        self.with_conn(|conn| copy_page_row(conn, from, to).map_err(StoreError::from))
    }
}

pub(crate) fn copy_page_row(
    conn: &rusqlite::Connection,
    from: &ItemId,
    to: &ItemId,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO html_pages (item_id, html)
         SELECT ?2, html FROM html_pages WHERE item_id = ?1",
        [from.as_str(), to.as_str()],
    )?;
    crate::tool_images::copy_tool_image_rows(conn, from, to)
}
