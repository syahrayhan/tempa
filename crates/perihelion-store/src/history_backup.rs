//! Explicit, local export of completed chat text. The schema is deliberately
//! separate from Store serialization or copying a live SQLite database.
use crate::{Store, StoreError, items::insert_item_row};
use perihelion_core::{Item, ItemId, ItemKind, ItemStatus, ProjectId, Role, ThreadId};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

const FORMAT: &str = "perihelion-chat-history";
/// What a backup made when the app was called Tempa says.
const OLD_FORMAT: &str = "tempa-chat-history";
const VERSION: u32 = 1;
const FILE_LIMIT: usize = 16 * 1024 * 1024;
const MESSAGE_LIMIT: usize = 256 * 1024;
const TITLE_LIMIT: usize = 2_048;
const MESSAGE_COUNT: usize = 25_000;
const CHAT_COUNT: usize = 2_000;
const PROJECT_COUNT: usize = 400;
// Upper bound that still fits the app's calendar and relative-time UI.
const LATEST_TIMESTAMP: i64 = 253_402_300_799_999;

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("the history backup is not a valid Perihelion chat history document")]
    Invalid,
    #[error("this Perihelion version does not support the backup's version")]
    Unsupported,
    #[error("the history exceeds a backup safety limit; no history was truncated")]
    TooLarge,
    #[error("backup input must be a regular file")]
    NotFile,
    #[error("local backup file operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not read the chat history database: {0}")]
    Query(#[from] rusqlite::Error),
    #[error("could not write the new history profile: {0}")]
    Restore(#[from] StoreError),
}

type Result<T> = std::result::Result<T, HistoryError>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HistoryCounts {
    pub projects: usize,
    pub chats: usize,
    pub messages: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    format: String,
    version: u32,
    projects: Vec<Project>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    name: String,
    chats: Vec<Chat>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chat {
    title: String,
    messages: Vec<Message>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: Role,
    text: String,
    created_at: i64,
}

impl History {
    fn validate(&self) -> Result<HistoryCounts> {
        if ![FORMAT, OLD_FORMAT].contains(&self.format.as_str()) {
            return Err(HistoryError::Invalid);
        }
        if self.version != VERSION {
            return Err(HistoryError::Unsupported);
        }
        let mut count = HistoryCounts::default();
        for project in &self.projects {
            count.projects += 1;
            if count.projects > PROJECT_COUNT || project.name.len() > TITLE_LIMIT {
                return Err(HistoryError::TooLarge);
            }
            if project.chats.is_empty() {
                return Err(HistoryError::Invalid);
            }
            for chat in &project.chats {
                count.chats += 1;
                if count.chats > CHAT_COUNT || chat.title.len() > TITLE_LIMIT {
                    return Err(HistoryError::TooLarge);
                }
                if chat.messages.is_empty() {
                    return Err(HistoryError::Invalid);
                }
                for message in &chat.messages {
                    count.messages += 1;
                    if count.messages > MESSAGE_COUNT || message.text.len() > MESSAGE_LIMIT {
                        return Err(HistoryError::TooLarge);
                    }
                    if !(0..=LATEST_TIMESTAMP).contains(&message.created_at) {
                        return Err(HistoryError::Invalid);
                    }
                }
            }
        }
        Ok(count)
    }
}

fn regular_file(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_file() {
        Ok(())
    } else {
        Err(HistoryError::NotFile)
    }
}

fn read_history(path: &Path) -> Result<(History, HistoryCounts)> {
    regular_file(path)?;
    let mut document = Vec::new();
    File::open(path)?
        .take((FILE_LIMIT + 1) as u64)
        .read_to_end(&mut document)?;
    if document.len() > FILE_LIMIT {
        return Err(HistoryError::TooLarge);
    }
    let history: History = serde_json::from_slice(&document).map_err(|_| HistoryError::Invalid)?;
    let counts = history.validate()?;
    Ok((history, counts))
}

/// Read only completed user/assistant text and its display hierarchy. No detail,
/// provider identity or source/project filesystem path is queried. SQLite's
/// single read snapshot includes committed WAL content; it is not a live file copy.
fn snapshot(path: &Path) -> Result<History> {
    // macOS uses symlinked aliases such as /var for the fixture directory.
    // Resolve only the parent; keep rejecting a symlink at the database itself.
    let path = resolved_parent_path(path)?;
    regular_file(&path)?;
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    connection.busy_timeout(super::BUSY_TIMEOUT)?;
    connection.pragma_update(None, "query_only", true)?;
    connection.pragma_update(None, "trusted_schema", false)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    // An agent's subagents are left out: each would count as a chat of its own
    // and come back as one. A profile from before them has no table to ask.
    let subagents: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'subagents')",
        [],
        |row| row.get(0),
    )?;
    let chats_only = if subagents {
        "AND t.id NOT IN (SELECT thread_id FROM subagents)"
    } else {
        ""
    };
    let mut statement = transaction.prepare(&format!(
        "SELECT p.id, t.id,
                CASE WHEN length(CAST(p.name AS BLOB)) <= ?1 THEN p.name END,
                CASE WHEN length(CAST(t.title AS BLOB)) <= ?1 THEN t.title END,
                i.kind,
                CASE WHEN length(CAST(i.text AS BLOB)) <= ?2 THEN i.text END,
                i.created_at
         FROM items i
         JOIN threads t ON i.thread_id = t.id
         JOIN projects p ON t.project_id = p.id
         LEFT JOIN runs r ON i.run_id = r.id
         WHERE i.kind IN ('user_message', 'assistant_message')
           AND i.status = 'completed'
           AND (i.run_id IS NULL OR r.status = 'completed')
           {chats_only}
         ORDER BY p.created_at, p.id, t.created_at, t.id, i.created_at, i.seq
         LIMIT ?3"
    ))?;
    let mut rows = statement.query(params![
        TITLE_LIMIT as i64,
        MESSAGE_LIMIT as i64,
        MESSAGE_COUNT as i64 + 1
    ])?;
    let mut history = History {
        format: FORMAT.into(),
        version: VERSION,
        projects: Vec::new(),
    };
    let (mut last_project, mut last_chat): (Option<String>, Option<String>) = (None, None);
    let (mut total, mut chats, mut bytes) = (0, 0, 0);
    while let Some(row) = rows.next()? {
        total += 1;
        let text: String = row
            .get::<_, Option<String>>(5)?
            .ok_or(HistoryError::TooLarge)?;
        bytes += text.len();
        if total > MESSAGE_COUNT || bytes > FILE_LIMIT {
            return Err(HistoryError::TooLarge);
        }
        let project: String = row.get(0)?;
        let chat: String = row.get(1)?;
        if last_project.as_ref() != Some(&project) {
            last_project = Some(project);
            last_chat = None;
            if history.projects.len() == PROJECT_COUNT {
                return Err(HistoryError::TooLarge);
            }
            history.projects.push(Project {
                name: row
                    .get::<_, Option<String>>(2)?
                    .ok_or(HistoryError::TooLarge)?,
                chats: Vec::new(),
            });
        }
        let project = history.projects.last_mut().ok_or(HistoryError::Invalid)?;
        if last_chat.as_ref() != Some(&chat) {
            last_chat = Some(chat);
            chats += 1;
            if chats > CHAT_COUNT {
                return Err(HistoryError::TooLarge);
            }
            project.chats.push(Chat {
                title: row
                    .get::<_, Option<String>>(3)?
                    .ok_or(HistoryError::TooLarge)?,
                messages: Vec::new(),
            });
        }
        let chat = project.chats.last_mut().ok_or(HistoryError::Invalid)?;
        chat.messages.push(Message {
            role: match row.get::<_, String>(4)?.as_str() {
                "user_message" => Role::User,
                "assistant_message" => Role::Assistant,
                _ => return Err(HistoryError::Invalid),
            },
            text,
            created_at: row.get(6)?,
        });
    }
    Ok(history)
}

struct BoundedDocument(Vec<u8>);
impl Write for BoundedDocument {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + data.len() > FILE_LIMIT {
            return Err(std::io::Error::other("history size limit"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Creates a new local archive. It is not encrypted; callers must explicitly
/// obtain consent for including free-form text that might contain secrets.
pub fn export(database: &Path, destination: &Path) -> Result<HistoryCounts> {
    let history = snapshot(database)?;
    let counts = history.validate()?;
    let mut document = BoundedDocument(Vec::new());
    serde_json::to_writer(&mut document, &history).map_err(|_| HistoryError::TooLarge)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(destination)?;
    file.write_all(&document.0)?;
    file.sync_all()?;
    Ok(counts)
}

/// Validates a backup and returns counts only. Does not print or execute text.
pub fn inspect(backup: &Path) -> Result<HistoryCounts> {
    Ok(read_history(backup)?.1)
}

fn resolved_parent_path(path: &Path) -> Result<std::path::PathBuf> {
    let name = path.file_name().ok_or(HistoryError::Invalid)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize()?.join(name))
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut directory = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        directory.mode(0o700);
    }
    directory.create(path)
}

/// Restores validated text in a completely new profile. Project paths are
/// regenerated below that profile and point to empty directories, never to a
/// checkout from the backup. No app, helper, provider or project is launched.
pub fn restore(backup: &Path, destination: &Path) -> Result<HistoryCounts> {
    let (history, counts) = read_history(backup)?;
    let profile = resolved_parent_path(destination)?;
    if profile.to_str().is_none() {
        return Err(HistoryError::Invalid);
    }
    private_dir(&profile)?;
    let projects_dir = profile.join("archive-projects");
    private_dir(&projects_dir)?;

    // These are only fresh directories. The names are generated IDs, not user text.
    let project_ids: Vec<_> = history
        .projects
        .iter()
        .map(|_| ProjectId::generate())
        .collect();
    for id in &project_ids {
        private_dir(&projects_dir.join(id.as_str()))?;
    }
    let database = profile.join("perihelion.db");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&database)?;
    let store = Store::open(database)?;
    store.with_tx(|transaction| {
        for (project, id) in history.projects.into_iter().zip(project_ids) {
            let root = projects_dir.join(id.as_str());
            transaction.execute(
                "INSERT INTO projects(id,name,root_path,created_at) VALUES (?1,?2,?3,0)",
                params![id.as_str(), project.name, root.to_string_lossy()],
            )?;
            for chat in project.chats {
                let thread_id = ThreadId::generate();
                let times = chat.messages.iter().map(|message| message.created_at);
                let created = times.clone().min().unwrap_or_default();
                let updated = times.max().unwrap_or_default();
                transaction.execute(
                    "INSERT INTO threads(id,project_id,title,status,created_at,updated_at)
                     VALUES (?1,?2,?3,'archived',?4,?5)",
                    params![
                        thread_id.as_str(),
                        id.as_str(),
                        chat.title,
                        created,
                        updated
                    ],
                )?;
                for message in chat.messages {
                    insert_item_row(
                        transaction,
                        &Item {
                            id: ItemId::generate(),
                            thread_id: thread_id.clone(),
                            run_id: None,
                            run_ordinal: 0,
                            session_id: None,
                            kind: match message.role {
                                Role::User => ItemKind::UserMessage,
                                Role::Assistant => ItemKind::AssistantMessage,
                            },
                            text: message.text,
                            detail: None,
                            status: ItemStatus::Completed,
                            run_status: None,
                            created_at: message.created_at,
                        },
                    )?;
                }
            }
        }
        Ok(())
    })?;
    Ok(counts)
}

#[cfg(test)]
mod tests;
