//! Opt-in editor recovery. Keep this outside history/search and the agent API.

use crate::{Result, Store};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tempa_core::{ReplyContext, ThreadId};

pub(crate) const DRAFT_PREFIX: &str = "composer_draft:v1:";

/// Only the editable text and a same-thread reply may cross a process restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedComposerDraft {
    pub text: String,
    pub reply: Option<ReplyContext>,
}

impl Store {
    pub fn saved_composer_draft(&self, thread: &ThreadId) -> Result<Option<SavedComposerDraft>> {
        let key = format!("{DRAFT_PREFIX}{thread}");
        let raw: Option<String> = self.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT value FROM kv WHERE key = ?1", [&key], |row| {
                    row.get(0)
                })
                .optional()?)
        })?;
        Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub fn save_composer_draft(&self, thread: &ThreadId, draft: &SavedComposerDraft) -> Result<()> {
        let key = format!("{DRAFT_PREFIX}{thread}");
        if draft.text.is_empty() && draft.reply.is_none() {
            self.delete_setting(&key)?;
            return Ok(());
        }

        let value = serde_json::to_string(draft)?;
        self.with_conn(|conn| {
            // A window can finish handling an event after the thread was removed.
            // It must not recreate a draft with no owner.
            conn.execute(
                "INSERT INTO kv (key, value) SELECT ?1, ?2 WHERE EXISTS (
                    SELECT 1 FROM threads WHERE id = ?3
                ) AND EXISTS (
                    SELECT 1 FROM kv WHERE key = 'app_settings'
                    AND json_extract(CASE WHEN json_valid(value) THEN value END,
                                     '$.recover_composer_drafts') = 1
                ) ON CONFLICT(key) DO UPDATE SET value = excluded.value WHERE value != excluded.value",
                params![key, value, thread.as_str()],
            )?;
            Ok(())
        })
    }

    /// Update the app setting and clear recovery data in the same transaction.
    /// A failed cleanup must not leave the user seeing recovery as disabled.
    pub fn set_setting_and_clear_composer_drafts(&self, key: &str, value: &str) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM kv WHERE substr(key, 1, length(?1)) = ?1",
                [DRAFT_PREFIX],
            )?;
            tx.execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }
}
