//! Conversions between domain types and their column representations.

use perihelion_core::{ItemId, ThreadStatus};
use rusqlite::types::Type;

/// A stored string that does not name a known enum variant.
#[derive(Debug)]
struct UnknownValue(String);

impl std::fmt::Display for UnknownValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown stored value {:?}", self.0)
    }
}

impl std::error::Error for UnknownValue {}

/// Wraps a decode failure in the error type row-mapping closures return.
pub(crate) fn decode_error(
    idx: usize,
    err: impl std::error::Error + Send + Sync + 'static,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(err))
}

/// Parses an enum column with the domain type's own `parse`.
pub(crate) fn parse_enum<T>(
    idx: usize,
    value: &str,
    parse: fn(&str) -> Option<T>,
) -> rusqlite::Result<T> {
    parse(value).ok_or_else(|| decode_error(idx, UnknownValue(value.to_owned())))
}

/// String form of a [`ThreadStatus`] (perihelion-core does not provide one).
pub(crate) fn thread_status_str(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "idle",
        ThreadStatus::Running => "running",
        ThreadStatus::NeedsApproval => "needs_approval",
        ThreadStatus::Failed => "failed",
        ThreadStatus::Archived => "archived",
    }
}

/// Inverse of [`thread_status_str`].
pub(crate) fn parse_thread_status(value: &str) -> Option<ThreadStatus> {
    Some(match value {
        "idle" => ThreadStatus::Idle,
        "running" => ThreadStatus::Running,
        "needs_approval" => ThreadStatus::NeedsApproval,
        "failed" => ThreadStatus::Failed,
        "archived" => ThreadStatus::Archived,
        _ => return None,
    })
}

/// Decodes a JSON array of item ids.
pub(crate) fn parse_id_list(idx: usize, json: &str) -> rusqlite::Result<Vec<ItemId>> {
    serde_json::from_str(json).map_err(|err| decode_error(idx, err))
}

/// Clamps a `u64` into SQLite's signed 64-bit integer range.
pub(crate) fn u64_to_sql(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
