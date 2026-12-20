//! Error type for the store.

/// Everything that can go wrong while talking to the database.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite reported an error (constraint violation, I/O, locked database,
    /// or a stored value that could not be decoded into a domain type).
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A value could not be serialized to JSON.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// An update or lookup targeted a row that does not exist.
    #[error("{entity} not found: {id}")]
    NotFound {
        /// Kind of row, for example `"thread"`.
        entity: &'static str,
        /// The id that was looked up.
        id: String,
    },
    /// An image did not match the original message, run and session.
    #[error("invalid assistant image ownership or dimensions")]
    InvalidAssistantImage,
    /// The database was written by a newer version of the application.
    #[error("database schema version {found} is newer than the supported version {supported}")]
    SchemaTooNew {
        /// `PRAGMA user_version` found in the file.
        found: i64,
        /// Highest version this build understands.
        supported: i64,
    },
}

/// Result alias used by every store method.
pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Turns "zero rows changed" into [`StoreError::NotFound`].
pub(crate) fn expect_changed(changed: usize, entity: &'static str, id: &str) -> Result<()> {
    if changed == 0 {
        Err(StoreError::NotFound {
            entity,
            id: id.to_owned(),
        })
    } else {
        Ok(())
    }
}
