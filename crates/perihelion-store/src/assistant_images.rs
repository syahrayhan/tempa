//! Typed image previews are not item content: only the owning original row
//! can read this local side table, and copies/handoffs never contain pixels.
use crate::{Result, Store, StoreError, items::insert_item_row};
use perihelion_core::{
    Item,
    assistant_image::{OwnedAssistantImage, PreviewPixels},
};
use rusqlite::{OptionalExtension as _, params};

const THREAD_PREVIEWS: i64 = 12;
const TOTAL_PREVIEWS: i64 = 64;

impl Store {
    /// Atomically saves one owned image row and its validated RGB(A) pixels.
    /// A rejected, otherwise eligible image stores only its unavailable state.
    pub fn insert_assistant_image(
        &self,
        item: &Item,
        preview: Option<&PreviewPixels>,
    ) -> Result<()> {
        let owner = OwnedAssistantImage::from_item(item, &item.thread_id)
            .ok_or(StoreError::InvalidAssistantImage)?;
        if owner.dimensions != preview.map(PreviewPixels::dimensions) {
            return Err(StoreError::InvalidAssistantImage);
        }
        self.with_tx(|tx| {
            let authorized: bool = tx.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM runs r JOIN provider_sessions s ON r.session_id = s.id
                     WHERE r.id = ?1 AND r.thread_id = ?2 AND s.id = ?3 AND s.thread_id = ?2
                       AND r.status = 'running'
                 )",
                params![
                    owner.run_id.as_str(),
                    owner.thread_id.as_str(),
                    owner.session_id.as_str()
                ],
                |row| row.get(0),
            )?;
            if !authorized {
                return Err(StoreError::InvalidAssistantImage);
            }
            insert_item_row(tx, item)?;
            if let Some(preview) = preview {
                let d = preview.dimensions();
                tx.execute(
                    "INSERT INTO assistant_image_previews
                     (item_id, thread_id, run_id, session_id, width, height, rgba)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        owner.item_id.as_str(),
                        owner.thread_id.as_str(),
                        owner.run_id.as_str(),
                        owner.session_id.as_str(),
                        d.width,
                        d.height,
                        preview.rgba(),
                    ],
                )?;
                tx.execute(
                    "DELETE FROM assistant_image_previews WHERE thread_id = ?1 AND rowid IN (
                       SELECT rowid FROM assistant_image_previews WHERE thread_id = ?1
                       ORDER BY rowid DESC LIMIT -1 OFFSET ?2
                     )",
                    params![owner.thread_id.as_str(), THREAD_PREVIEWS],
                )?;
                tx.execute(
                    "DELETE FROM assistant_image_previews WHERE rowid IN (
                       SELECT rowid FROM assistant_image_previews
                       ORDER BY rowid DESC LIMIT -1 OFFSET ?1
                     )",
                    [TOTAL_PREVIEWS],
                )?;
            }
            Ok(())
        })
    }

    /// The caller supplies metadata from the currently opened original item.
    /// Scope is enforced again in SQL before fetching the bounded blob.
    pub fn assistant_image(&self, owner: &OwnedAssistantImage) -> Result<Option<Vec<u8>>> {
        let Some(d) = owner.dimensions else {
            return Ok(None);
        };
        let len = d.byte_len().ok_or(StoreError::InvalidAssistantImage)?;
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT p.rgba FROM assistant_image_previews p
                   JOIN items i ON i.id = p.item_id AND i.thread_id = p.thread_id
                     AND i.run_id = p.run_id AND i.session_id = p.session_id
                   JOIN runs r ON r.id = p.run_id AND r.thread_id = p.thread_id
                     AND r.session_id = p.session_id
                   JOIN provider_sessions s ON s.id = p.session_id AND s.thread_id = p.thread_id
                 WHERE p.item_id = ?1 AND p.thread_id = ?2 AND p.run_id = ?3 AND p.session_id = ?4
                   AND p.width = ?5 AND p.height = ?6 AND length(p.rgba) = ?7
                   AND i.kind = 'assistant_message' AND i.status = 'completed' AND i.text = ''
                   AND r.status != 'rolled_back'",
                    params![
                        owner.item_id.as_str(),
                        owner.thread_id.as_str(),
                        owner.run_id.as_str(),
                        owner.session_id.as_str(),
                        d.width,
                        d.height,
                        len as i64,
                    ],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }
}
