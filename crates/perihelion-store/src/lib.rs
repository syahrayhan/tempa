//! Local-first persistence for Perihelion: one SQLite database (WAL mode, FTS5
//! search) holding projects, threads, provider sessions, runs, items,
//! handoffs, memories, item bookmarks and app settings.
//!
//! The API is synchronous. [`Store`] wraps a single connection in a mutex, so
//! it is `Send + Sync` and is meant to be shared behind an `Arc` by the UI
//! thread and background agent threads. Every method takes the lock for the
//! duration of one statement or one transaction.
//!
//! Domain types come from `perihelion-core` and are persisted as-is. Item ids,
//! timestamps and run ordinals are supplied by the caller.

mod assistant_images;
mod convert;
mod drafts;
mod error;
mod handoffs;
pub mod history_backup;
mod html_renders;
mod items;
mod memories;
mod projects;
mod prune;
mod scheduled_tasks;
mod schema;
mod search;
mod subagents;
mod thread_groups;
mod threads;
mod tool_images;

#[cfg(test)]
mod tests;

pub use drafts::{SavedComposerDraft, SavedFile};
pub use error::{Result, StoreError};
pub use html_renders::HTML_RENDER_DETAIL;
pub use prune::{PruneChat, Pruned};
pub use search::SearchHit;
pub use subagents::{Subagent, SubagentStatus};
pub use thread_groups::ThreadGroup;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long a statement waits on a lock held by another connection or
/// process before failing with `SQLITE_BUSY`.
const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);
/// How long clearing the log waits for a reader.
const CHECKPOINT_TIMEOUT: Duration = Duration::from_millis(50);

/// Handle to the Perihelion database. Cheap to share: wrap it in an `Arc`.
#[derive(Debug)]
pub struct Store {
    conn: Mutex<Connection>,
    /// Drafts are kept whatever the saved settings say: a managed policy decides.
    pub drafts_by_policy: std::sync::atomic::AtomicBool,
}

/// Whether something is at `path`. A link to a disk that is away counts, and so does what may
/// not be read: taken for nothing, it would stay hidden behind what is made in its place.
pub fn is_there(path: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    !matches!(std::fs::symlink_metadata(path), Err(e) if matches!(e.kind(), NotFound | NotADirectory))
}

/// The database in the data folder `dir`. One from when the app was called Tempa keeps its name.
pub fn database_path(dir: &Path) -> PathBuf {
    let [now, old] = ["perihelion.db", "tempa.db"].map(|name| dir.join(name));
    if !is_there(&now) && is_there(&old) {
        old
    } else {
        now
    }
}

impl Store {
    /// Opens (creating if needed) the database file at `path`, enables WAL
    /// mode and foreign keys, and applies any pending schema migrations.
    ///
    /// The parent directory must already exist.
    pub fn open(path: impl AsRef<Path>) -> Result<Store> {
        Self::init(Connection::open(path)?)
    }

    /// What `perihelion doctor` reports: the result of SQLite's quick check, and
    /// the bytes [`Store::reclaim`] would give back.
    pub fn health(&self) -> Result<(String, u64)> {
        health_of(&self.lock())
    }

    /// Gives the room of deleted rows back to the disk.
    pub fn reclaim(&self) -> Result<()> {
        self.lock().execute_batch("VACUUM")?;
        Ok(())
    }

    /// Opens a private in-memory database. Intended for tests and previews.
    pub fn open_in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Store> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // `journal_mode` returns a row ("wal", or "memory" for in-memory
        // databases), so it cannot go through `pragma_update`.
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // Freed pages are zeroed: a value later marked sensitive must not stay
        // readable in the file.
        conn.pragma_update_and_check(None, "secure_delete", true, |_| Ok(()))?;
        migrate(&mut conn)?;
        Ok(Store {
            conn: Mutex::new(conn),
            drafts_by_policy: false.into(),
        })
    }

    /// Locks the connection. A panic in another thread cannot leave a
    /// half-applied transaction behind (it is rolled back on drop), so a
    /// poisoned mutex is safe to keep using.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Moves the write-ahead log into the database and empties it, so replaced
    /// values don't linger there. `false` when another process is reading it:
    /// the log then stays until a later call.
    pub fn truncate_wal(&self) -> Result<bool> {
        self.with_conn(|conn| {
            // Waiting for a reader would hold the connection from everyone else.
            conn.busy_timeout(CHECKPOINT_TIMEOUT)?;
            let busy = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            });
            conn.busy_timeout(BUSY_TIMEOUT)?;
            let done = busy? == 0;
            if !done {
                log::warn!("perihelion-store: the database log is in use and was not cleared");
            }
            Ok(done)
        })
    }

    /// A number that changes when another process, or another store in this one, wrote to
    /// the database. This store's own writes do not change it.
    pub fn changes_elsewhere(&self) -> Result<i64> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached("PRAGMA data_version")?;
            Ok(statement.query_row([], |row| row.get(0))?)
        })
    }

    /// Runs `f` with the connection locked.
    pub(crate) fn with_conn<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        f(&self.lock())
    }

    /// Runs `f` inside a write transaction that commits when `f` returns
    /// `Ok` and rolls back otherwise.
    pub(crate) fn with_tx<R>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<R>) -> Result<R> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

fn health_of(conn: &Connection) -> Result<(String, u64)> {
    let check = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    let pages: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    Ok((check, pages.saturating_mul(size).max(0) as u64))
}

/// [`Store::health`] of the database at `path`, opened read-only: nothing is
/// migrated or written, as `perihelion doctor --dry-run` promises.
pub fn health_read_only(path: &Path) -> Result<(String, u64)> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    health_of(&conn)
}

/// Applies every migration newer than `PRAGMA user_version`, each in its own
/// transaction. Safe to run repeatedly and from several processes at once.
fn migrate(conn: &mut Connection) -> Result<()> {
    let supported = schema::MIGRATIONS.len() as i64;
    for (index, sql) in schema::MIGRATIONS.iter().enumerate() {
        let target = index as i64 + 1;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Re-read inside the write lock: another process may have migrated
        // between our check and our lock.
        let current: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if current > supported {
            return Err(StoreError::SchemaTooNew {
                found: current,
                supported,
            });
        }
        if current >= target {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()?;
        log::info!("perihelion-store: migrated schema to version {target}");
    }
    Ok(())
}
