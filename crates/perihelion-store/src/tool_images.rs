//! The pictures tool calls returned, kept beside their items so they are
//! copied and deleted with them and never loaded with the history.
use perihelion_core::{ItemId, assistant_image::ToolImage};
use rusqlite::{OptionalExtension as _, params};

use crate::{Result, Store, StoreError};

/// The newest pictures of one chat that are kept.
const THREAD_IMAGES: i64 = 32;

impl Store {
    /// Keeps `images` as the pictures of the tool call `item_id`, in place of
    /// the ones it had.
    pub fn set_tool_images(&self, item_id: &ItemId, images: &[ToolImage]) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM tool_images WHERE item_id = ?1",
                [item_id.as_str()],
            )?;
            for (ix, image) in images.iter().enumerate() {
                tx.execute(
                    "INSERT INTO tool_images (item_id, ix, mime, bytes) VALUES (?1, ?2, ?3, ?4)",
                    params![item_id.as_str(), ix as i64, image.mime, &image.bytes[..]],
                )?;
            }
            tx.execute(
                "DELETE FROM tool_images WHERE rowid IN (
                   SELECT p.rowid FROM tool_images p JOIN items i ON i.id = p.item_id
                   WHERE i.thread_id = (SELECT thread_id FROM items WHERE id = ?1)
                   ORDER BY p.rowid DESC LIMIT -1 OFFSET ?2
                 )",
                params![item_id.as_str(), THREAD_IMAGES],
            )?;
            Ok(())
        })
    }

    /// Picture `ix` of the tool call `item_id`; `None` when it is not kept.
    pub fn tool_image(&self, item_id: &ItemId, ix: usize) -> Result<Option<ToolImage>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT mime, bytes FROM tool_images WHERE item_id = ?1 AND ix = ?2",
                params![item_id.as_str(), ix as i64],
                |row| {
                    Ok(ToolImage {
                        mime: row.get(0)?,
                        bytes: row.get::<_, Vec<u8>>(1)?.into(),
                    })
                },
            )
            .optional()
            .map_err(StoreError::from)
        })
    }
}

/// Gives the copy `to` of an item the pictures of `from`.
pub(crate) fn copy_tool_image_rows(
    conn: &rusqlite::Connection,
    from: &ItemId,
    to: &ItemId,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO tool_images (item_id, ix, mime, bytes)
         SELECT ?2, ix, mime, bytes FROM tool_images WHERE item_id = ?1",
        [from.as_str(), to.as_str()],
    )?;
    Ok(())
}
