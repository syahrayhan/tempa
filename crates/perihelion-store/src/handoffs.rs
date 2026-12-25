//! Recorded context handoffs.

use crate::convert::{parse_enum, parse_id_list, u64_to_sql};
use crate::error::expect_changed;
use crate::{Result, Store};
use perihelion_core::{
    DeliveryStatus, HandoffId, HandoffRecord, HandoffStrategy, ItemId, ProviderSessionId, ThreadId,
};
use rusqlite::{Row, params};
use std::collections::HashSet;

const HANDOFF_COLS: &str = "id, thread_id, to_session_id, native_session_id, strategy, \
     covered_run_from, covered_run_to, item_ids, omitted_item_ids, status, bytes, \
     elapsed_micros, created_at";

fn handoff_from_row(row: &Row<'_>) -> rusqlite::Result<HandoffRecord> {
    Ok(HandoffRecord {
        id: row.get::<_, String>(0)?.into(),
        thread_id: row.get::<_, String>(1)?.into(),
        to_session_id: row.get::<_, String>(2)?.into(),
        native_session_id: row.get(3)?,
        strategy: parse_enum(4, &row.get::<_, String>(4)?, HandoffStrategy::parse)?,
        covered_run_from: row.get(5)?,
        covered_run_to: row.get(6)?,
        item_ids: parse_id_list(7, &row.get::<_, String>(7)?)?,
        omitted_item_ids: parse_id_list(8, &row.get::<_, String>(8)?)?,
        status: parse_enum(9, &row.get::<_, String>(9)?, DeliveryStatus::parse)?,
        bytes: row.get(10)?,
        elapsed_micros: u64::try_from(row.get::<_, i64>(11)?).unwrap_or(0),
        created_at: row.get(12)?,
    })
}

impl Store {
    /// Records a handoff. The thread and target session must exist. Item id
    /// lists are stored as JSON arrays; the ids are not checked against the
    /// items table, so they survive item deletion.
    pub fn insert_handoff(&self, handoff: &HandoffRecord) -> Result<()> {
        let item_ids = serde_json::to_string(&handoff.item_ids)?;
        let omitted = serde_json::to_string(&handoff.omitted_item_ids)?;
        self.with_conn(|conn| {
            conn.execute(
                &format!(
                    "INSERT INTO handoffs ({HANDOFF_COLS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
                ),
                params![
                    handoff.id.as_str(),
                    handoff.thread_id.as_str(),
                    handoff.to_session_id.as_str(),
                    handoff.native_session_id,
                    handoff.strategy.as_str(),
                    handoff.covered_run_from,
                    handoff.covered_run_to,
                    item_ids,
                    omitted,
                    handoff.status.as_str(),
                    handoff.bytes,
                    u64_to_sql(handoff.elapsed_micros),
                    handoff.created_at,
                ],
            )?;
            Ok(())
        })
    }

    /// Updates the delivery status of a handoff (for example `Pending` to
    /// `Injected` once the provider acknowledged it). Fails with `NotFound`
    /// if the handoff does not exist.
    pub fn update_handoff_status(&self, id: &HandoffId, status: DeliveryStatus) -> Result<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE handoffs SET status = ?2 WHERE id = ?1",
                params![id.as_str(), status.as_str()],
            )?;
            expect_changed(changed, "handoff", id.as_str())
        })
    }

    /// Handoffs of a thread, oldest first.
    pub fn list_handoffs(&self, thread_id: &ThreadId) -> Result<Vec<HandoffRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {HANDOFF_COLS} FROM handoffs WHERE thread_id = ?1
                 ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([thread_id.as_str()], handoff_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Ids of every item already delivered, or deliberately omitted, by a
    /// handoff to `to_session_id` into the native session
    /// `native_session_id`. Handoffs still `Pending` are not counted: their
    /// outcome is unknown, so their items may be offered again.
    pub fn covered_item_ids(
        &self,
        to_session_id: &ProviderSessionId,
        native_session_id: &str,
    ) -> Result<HashSet<ItemId>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT item_ids, omitted_item_ids FROM handoffs
                 WHERE to_session_id = ?1 AND native_session_id = ?2 AND status != 'pending'",
            )?;
            let rows =
                stmt.query_map(params![to_session_id.as_str(), native_session_id], |row| {
                    Ok((
                        parse_id_list(0, &row.get::<_, String>(0)?)?,
                        parse_id_list(1, &row.get::<_, String>(1)?)?,
                    ))
                })?;
            let mut covered = HashSet::new();
            for row in rows {
                let (delivered, omitted) = row?;
                covered.extend(delivered);
                covered.extend(omitted);
            }
            Ok(covered)
        })
    }
}
