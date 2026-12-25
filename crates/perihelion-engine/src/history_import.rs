//! Finding projects in the histories Claude Code, Codex and Pi keep, and
//! bringing their recent conversations in as chats. Rules and limits follow
//! T3 Code's `AgentSessionScanner` (MIT).
//!
//! The files are only read, never written. They are untrusted: links inside an
//! agent's folder are not followed, and every size is capped.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, Project, ProjectId, ProviderSession, ProviderSessionId,
    Thread, ThreadId, ThreadStatus, TimestampMs,
};
use serde_json::Value;

use crate::engine::Engine;
use crate::error::Result;
use crate::usage::lines;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const RECENT_MS: i64 = 30 * DAY_MS;
/// A project with fewer conversations is not picked on its own.
const PRESELECT_SESSIONS: usize = 3;
const MAX_FILES_PER_SOURCE: usize = 5000;
const MAX_DIRS: usize = 20_000;
/// How far into a file its working folder is looked for.
const CWD_BYTES: u64 = 1024 * 1024;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_KEPT_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECORDS: usize = 100_000;
const MAX_MESSAGES: usize = 200;
/// One pass over one project.
const MAX_SESSIONS_PER_PASS: usize = 100;
const MAX_BYTES_PER_PASS: u64 = 4 * 1024 * 1024 * 1024;
/// The turn imported messages count as: before the chat's first own turn, and
/// inside what a handoff covers.
const IMPORTED_ORDINAL: u32 = 1;

/// An agent whose history can be imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HistorySource {
    ClaudeCode,
    Codex,
    Pi,
}

impl HistorySource {
    pub const ALL: [Self; 3] = [Self::ClaudeCode, Self::Codex, Self::Pi];

    /// The agent preset this history belongs to.
    pub fn provider(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Pi => "pi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Pi => "Pi",
        }
    }
}

/// Where the histories are. A source that is off has no folder.
#[derive(Clone, Debug, Default)]
pub struct HistoryHomes {
    /// The user's home folder, never offered as a project on its own.
    pub home: PathBuf,
    /// Each source with the folder that holds its history files.
    pub roots: Vec<(HistorySource, PathBuf)>,
}

impl HistoryHomes {
    /// The default folders under `home`, moved by the variables `var` knows.
    pub fn under(
        home: &Path,
        var: &dyn Fn(HistorySource, &str) -> Option<String>,
        on: &dyn Fn(HistorySource) -> bool,
    ) -> Self {
        let expand = |value: String| match value.trim().strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(value.trim()),
        };
        let folder = |source, name: &str, default: &str| {
            var(source, name)
                .filter(|value| !value.trim().is_empty())
                .map_or_else(|| home.join(default), expand)
        };
        let roots = HistorySource::ALL
            .into_iter()
            .filter(|&source| on(source))
            .map(|source| {
                let root = match source {
                    HistorySource::ClaudeCode => {
                        folder(source, "CLAUDE_CONFIG_DIR", ".claude").join("projects")
                    }
                    HistorySource::Codex => folder(source, "CODEX_HOME", ".codex").join("sessions"),
                    HistorySource::Pi => {
                        folder(source, "PI_CODING_AGENT_DIR", ".pi/agent").join("sessions")
                    }
                };
                (source, root)
            })
            .collect();
        Self {
            home: home.to_path_buf(),
            roots,
        }
    }
}

#[derive(Clone, Debug)]
struct Transcript {
    source: HistorySource,
    path: PathBuf,
    modified: TimestampMs,
    size: u64,
}

/// A folder that has conversations in some agent's history.
#[derive(Clone, Debug)]
pub struct FoundProject {
    /// Canonical folder, what [`Engine::add_project`] would store.
    pub path: PathBuf,
    pub name: String,
    pub sources: Vec<HistorySource>,
    /// Conversations found, of any age.
    pub sessions: usize,
    pub last_active: TimestampMs,
    /// Whether the folder is a git repository.
    pub git: bool,
    /// Whether it is a project already.
    pub added: bool,
    /// A new repository with enough recent work to be picked on its own.
    pub preselected: bool,
    transcripts: Vec<Transcript>,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryScan {
    /// Most recently used first.
    pub projects: Vec<FoundProject>,
    /// A scan limit was reached, so something may be missing.
    pub truncated: bool,
}

/// Why a conversation was not imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LeftOut {
    Older,
    OverLimit,
    TooLarge,
    Unreadable,
}

impl LeftOut {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Older => "not used in the last 30 days",
            Self::OverLimit => "over the limit of one import. Import the project again to continue",
            Self::TooLarge => "too large to import",
            Self::Unreadable => "unreadable or with nothing to import",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ImportReport {
    pub projects: usize,
    pub threads: usize,
    /// Conversations that were imported before, or started in Perihelion.
    pub already: usize,
    pub left_out: BTreeMap<LeftOut, usize>,
    /// Imported chats that keep only their first and latest messages.
    pub shortened: usize,
    /// Folders that could not be added, with the reason.
    pub failed: Vec<String>,
}

/// One conversation as read from its file.
struct Session {
    id: String,
    title: String,
    messages: Vec<(ItemKind, String, TimestampMs)>,
    shortened: bool,
}

/// Opens `path` only when it is a plain file itself, not a link to one.
fn open_plain(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits() as i32);
    }
    #[cfg(not(unix))]
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// The history files under `root`, newest first. Links are skipped.
fn transcripts(source: HistorySource, root: &Path, truncated: &mut bool) -> Vec<Transcript> {
    // Claude Code keeps one folder per project, Codex year/month/day, Pi one
    // folder per project or none.
    let depth = match source {
        HistorySource::ClaudeCode | HistorySource::Pi => 1,
        HistorySource::Codex => 3,
    };
    // A `sessions` that links elsewhere leads out of the agent's folder.
    if !std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0)];
    let mut folders = 0;
    while let Some((dir, level)) = pending.pop() {
        folders += 1;
        if folders > MAX_DIRS {
            *truncated = true;
            break;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if level < depth {
                    pending.push((entry.path(), level + 1));
                }
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let wanted = kind.is_file()
                && name.ends_with(".jsonl")
                && match source {
                    HistorySource::ClaudeCode => level == 1,
                    HistorySource::Codex => name.starts_with("rollout-"),
                    HistorySource::Pi => true,
                };
            if !wanted {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta
                .modified()
                .ok()
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |at| at.as_millis() as i64);
            found.push(Transcript {
                source,
                path: entry.path(),
                modified,
                size: meta.len(),
            });
        }
    }
    found.sort_by_key(|file| std::cmp::Reverse(file.modified));
    if found.len() > MAX_FILES_PER_SOURCE {
        found.truncate(MAX_FILES_PER_SOURCE);
        *truncated = true;
    }
    found
}

/// The folder a conversation ran in. `None` for a subagent's own file, which
/// is not a conversation of the user's.
fn working_folder(file: &Transcript) -> Option<String> {
    let reader = BufReader::new(open_plain(&file.path).ok()?.take(CWD_BYTES));
    let mut cwd = None;
    let mut subagent = false;
    lines(reader, |line, _| {
        if cwd.is_some() || subagent {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if record["type"] == "session_meta"
            && record["payload"]["source"]["subagent"] != Value::Null
        {
            subagent = true;
            return;
        }
        cwd = record["cwd"]
            .as_str()
            .or_else(|| record["payload"]["cwd"].as_str())
            .filter(|cwd| !cwd.trim().is_empty())
            .map(str::to_owned);
    })
    .ok()?;
    cwd
}

/// The project a folder counts toward and whether it is a repository: a linked
/// worktree counts toward its main checkout.
fn project_folder(dir: &Path) -> (PathBuf, bool) {
    let dot_git = dir.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return (dir.to_path_buf(), false);
    };
    let small = |path: &Path| {
        let mut text = String::new();
        open_plain(path)
            .ok()?
            .take(4096)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    };
    let main = (|| {
        if !meta.is_file() {
            return None;
        }
        let pointer = small(&dot_git)?;
        let git_dir = dir.join(pointer.trim().strip_prefix("gitdir:")?.trim());
        let common = git_dir.join(small(&git_dir.join("commondir"))?.trim());
        let common = common.canonicalize().ok()?;
        (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf))?
    })();
    (main.unwrap_or_else(|| dir.to_path_buf()), true)
}

/// Folders that are scratch space, not projects, unless the user added them.
fn is_scratch(dir: &Path, home: &Path) -> bool {
    let real = |path: PathBuf| path.canonicalize().unwrap_or(path);
    dir.parent().is_none()
        || [
            home.to_path_buf(),
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
        ]
        .into_iter()
        .any(|scratch| dir == real(scratch))
        || ["Downloads", "Documents/Codex"]
            .into_iter()
            .any(|name| dir.starts_with(real(home.join(name))))
}

fn text_of(content: &Value) -> String {
    let trim = |text: &str| text.trim_matches('\n').trim_end().to_owned();
    match content {
        Value::String(text) => trim(text),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| {
                matches!(
                    block["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|block| block["text"].as_str())
            .map(trim)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The text between `<tag>` and `</tag>`.
fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let rest = &text[text.find(&format!("<{tag}>"))? + tag.len() + 2..];
    Some(rest[..rest.find(&format!("</{tag}>"))?].trim())
}

/// What the user typed, from what Claude Code records as a user turn: its own
/// command output and notices are not the user's words.
fn claude_user_text(text: String) -> String {
    let starts = |prefix: &str| text.starts_with(prefix);
    if starts("<local-command-") || starts("<bash-stdout>") || starts("<bash-stderr>") {
        return String::new();
    }
    if starts("<task-notification>") || starts("[Request interrupted by user") {
        return String::new();
    }
    if starts("<bash-input>") {
        return tagged(&text, "bash-input").map_or(text.clone(), |run| format!("!{run}"));
    }
    if starts("<command-name>") || starts("<command-message>") {
        let name = tagged(&text, "command-name")
            .map(str::to_owned)
            .or_else(|| tagged(&text, "command-message").map(|name| format!("/{name}")));
        if let Some(name) = name {
            return match tagged(&text, "command-args").filter(|args| !args.is_empty()) {
                Some(args) => format!("{name} {args}"),
                None => name,
            };
        }
    }
    text
}

/// The first line of a request, without what the tool put ahead of it.
fn title_of(mut text: &str) -> Option<String> {
    for tag in [
        "system-reminder",
        "ide_opened_file",
        "ide_selection",
        "environment_context",
        "user_instructions",
    ] {
        while text.trim_start().starts_with(&format!("<{tag}>")) {
            let close = format!("</{tag}>");
            let Some(end) = text.find(&close) else { break };
            text = &text[end + close.len()..];
        }
    }
    let line = text.trim().lines().next()?.trim();
    (!line.is_empty()).then(|| line.chars().take(80).collect())
}

fn time_of(record: &Value, fallback: TimestampMs) -> TimestampMs {
    record["timestamp"]
        .as_str()
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .map_or(fallback, |at| at.as_millisecond())
}

/// A session id that is safe to put in a thread id and to hand back to the
/// agent.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The first request and the latest messages of a conversation.
#[derive(Default)]
struct Window {
    first: Option<(ItemKind, String, TimestampMs)>,
    latest: VecDeque<(ItemKind, String, TimestampMs)>,
    bytes: usize,
    total: usize,
}

impl Window {
    fn push(&mut self, kind: ItemKind, text: String, at: TimestampMs) {
        if text.is_empty() {
            return;
        }
        self.total += 1;
        if self.first.is_none() && kind == ItemKind::UserMessage {
            self.bytes += text.len();
            self.first = Some((kind, text.clone(), at));
        }
        self.bytes += text.len();
        self.latest.push_back((kind, text, at));
        if self.latest.len() > MAX_MESSAGES
            && let Some((_, text, _)) = self.latest.pop_front()
        {
            self.bytes -= text.len();
        }
    }

    fn messages(mut self) -> (Vec<(ItemKind, String, TimestampMs)>, bool) {
        let shortened = self.total > self.latest.len();
        // The first request stays when the window has moved past it.
        if let Some(first) = self.first
            && shortened
            && !self.latest.contains(&first)
        {
            while self.latest.len() >= MAX_MESSAGES {
                self.latest.pop_front();
            }
            self.latest.push_front(first);
        }
        (self.latest.into(), shortened)
    }
}

/// Reads one conversation. `Err` says why it cannot be imported.
fn read_session(file: &Transcript) -> std::result::Result<Session, LeftOut> {
    if file.size > MAX_FILE_BYTES {
        return Err(LeftOut::TooLarge);
    }
    let reader = BufReader::new(
        open_plain(&file.path)
            .map_err(|_| LeftOut::Unreadable)?
            .take(MAX_FILE_BYTES),
    );
    let stem = file
        .path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let mut id = match file.source {
        HistorySource::Codex => String::new(),
        _ => stem.to_owned(),
    };
    let mut window = Window::default();
    // Codex writes a prompt as an event too; without one, the response items
    // are all there is.
    let mut codex_events = false;
    let mut codex_responses = Window::default();
    // Pi keeps abandoned branches: (id, parent, message).
    let mut pi = Vec::new();
    let mut pi_bytes = 0;
    let (mut title, mut custom_title) = (None, None);
    let (mut records, mut answered, mut own_error) = (0usize, false, false);
    let mut too_large = false;
    lines(reader, |line, _| {
        if too_large {
            return;
        }
        records += 1;
        if records > MAX_RECORDS || window.bytes + codex_responses.bytes + pi_bytes > MAX_KEPT_BYTES
        {
            too_large = true;
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let at = time_of(&record, file.modified);
        let kind = record["type"].as_str().unwrap_or_default();
        let payload = &record["payload"];
        match file.source {
            HistorySource::ClaudeCode => {
                let hidden = |name: &str| record[name].as_bool() == Some(true);
                if hidden("isSidechain") || hidden("isMeta") || hidden("isCompactSummary") {
                    return;
                }
                if let Some(name) = record["aiTitle"].as_str() {
                    title = title_of(name);
                }
                if let Some(name) = record["customTitle"].as_str() {
                    custom_title = title_of(name);
                }
                let queued = &record["attachment"];
                match kind {
                    "user" => window.push(
                        ItemKind::UserMessage,
                        claude_user_text(text_of(&record["message"]["content"])),
                        at,
                    ),
                    "attachment"
                        if queued["type"] == "queued_command"
                            && queued["commandMode"] == "prompt"
                            && queued["isMeta"] != true =>
                    {
                        window.push(
                            ItemKind::UserMessage,
                            claude_user_text(text_of(&queued["prompt"])),
                            at,
                        )
                    }
                    "assistant" => {
                        let text = text_of(&record["message"]["content"]);
                        // Claude Code's own errors, such as a bad API key.
                        if record["message"]["model"] == "<synthetic>" {
                            own_error = true;
                        } else if !text.is_empty() {
                            answered = true;
                        }
                        window.push(ItemKind::AssistantMessage, text, at);
                    }
                    _ => {}
                }
            }
            HistorySource::Codex => match (kind, payload["type"].as_str()) {
                ("session_meta", _) if id.is_empty() => {
                    id = payload["id"]
                        .as_str()
                        .or_else(|| payload["session_id"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                }
                ("event_msg", Some("user_message")) => {
                    codex_events = true;
                    window.push(ItemKind::UserMessage, text_of(&payload["message"]), at);
                }
                ("response_item", Some("message")) => {
                    let text = text_of(&payload["content"]);
                    match payload["role"].as_str() {
                        Some("assistant") => {
                            window.push(ItemKind::AssistantMessage, text.clone(), at);
                            codex_responses.push(ItemKind::AssistantMessage, text, at);
                        }
                        Some("user")
                            if !text.starts_with('<') && !text.starts_with("# AGENTS.md") =>
                        {
                            codex_responses.push(ItemKind::UserMessage, text, at);
                        }
                        _ => {}
                    }
                }
                _ => {}
            },
            HistorySource::Pi => {
                if kind == "session" {
                    if let Some(session) = record["id"].as_str() {
                        id = session.to_owned();
                    }
                    return;
                }
                if kind == "session_info" {
                    custom_title = record["name"].as_str().and_then(title_of);
                }
                let role = match record["message"]["role"].as_str() {
                    Some("user") if kind == "message" => Some(ItemKind::UserMessage),
                    Some("assistant") if kind == "message" => Some(ItemKind::AssistantMessage),
                    _ => None,
                };
                let text = role.map(|_| text_of(&record["message"]["content"]));
                pi_bytes += text.as_ref().map_or(0, String::len);
                pi.push((
                    record["id"].as_str().map(str::to_owned),
                    record["parentId"].as_str().map(str::to_owned),
                    role.zip(text).map(|(role, text)| (role, text, at)),
                ));
            }
        }
    })
    .map_err(|_| LeftOut::Unreadable)?;
    if too_large {
        return Err(LeftOut::TooLarge);
    }
    if file.source == HistorySource::Codex && !codex_events {
        window = codex_responses;
    }
    if file.source == HistorySource::Pi {
        // The active branch runs from the last entry up to the root.
        let by_id: HashMap<&str, usize> = pi
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| Some((entry.0.as_deref()?, ix)))
            .collect();
        let mut branch = Vec::new();
        let linear = pi.last().is_none_or(|entry| entry.0.is_none());
        let mut next = pi.len().checked_sub(1);
        while let Some(ix) = next
            && branch.len() < pi.len()
        {
            branch.push(ix);
            next = if linear {
                ix.checked_sub(1)
            } else {
                pi[ix]
                    .1
                    .as_deref()
                    .and_then(|parent| by_id.get(parent).copied())
            };
        }
        for ix in branch.into_iter().rev() {
            if let Some((kind, text, at)) = pi[ix].2.clone() {
                window.push(kind, text, at);
            }
        }
    }
    let (messages, shortened) = window.messages();
    let first_request = messages
        .iter()
        .find(|message| message.0 == ItemKind::UserMessage);
    // A session that asked nothing, or only got Claude Code's own errors.
    let Some(first_request) = first_request else {
        return Err(LeftOut::Unreadable);
    };
    if !valid_id(&id) || (own_error && !answered) {
        return Err(LeftOut::Unreadable);
    }
    let title = custom_title
        .or(title)
        .or_else(|| {
            messages
                .iter()
                .filter(|message| message.0 == ItemKind::UserMessage)
                .find_map(|message| title_of(&message.1))
        })
        .or_else(|| title_of(&first_request.1))
        .unwrap_or_else(|| "Imported thread".to_owned());
    Ok(Session {
        id,
        title,
        messages,
        shortened,
    })
}

/// The id of the thread a conversation becomes, so it is only imported once.
fn thread_id(source: HistorySource, session: &str) -> ThreadId {
    format!("import-{}-{session}", source.provider()).into()
}

/// The session id a file name carries, when it does.
fn id_in_name(file: &Transcript) -> Option<String> {
    let stem = file.path.file_stem()?.to_str()?;
    let id = match file.source {
        HistorySource::ClaudeCode => stem,
        // `rollout-<time>-<uuid>`
        HistorySource::Codex => stem.get(stem.len().checked_sub(36)?..)?,
        HistorySource::Pi => return None,
    };
    valid_id(id).then(|| id.to_owned())
}

impl Engine {
    /// Where the histories of the agents that are on are. `var` reads the
    /// process environment; a variable saved for the agent wins over it.
    pub fn history_homes(
        &self,
        home: &Path,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> Result<HistoryHomes> {
        let settings = self.settings()?;
        Ok(HistoryHomes::under(
            home,
            &|source, name| {
                settings
                    .env_of(source.provider())
                    .1
                    .iter()
                    .find(|saved| saved.name == name && !saved.sensitive)
                    .map(|saved| saved.value.clone())
                    .or_else(|| var(name))
            },
            &|source| !settings.is_off(source.provider()),
        ))
    }

    /// The folders that have conversations in the histories. Blocks, so call
    /// it off the UI thread.
    pub fn scan_histories(&self, homes: &HistoryHomes, now: TimestampMs) -> Result<HistoryScan> {
        let projects: HashSet<PathBuf> = self
            .projects()?
            .into_iter()
            .map(|project| PathBuf::from(project.root_path))
            .collect();
        let data_dir = self.inner.data_dir.canonicalize().ok();
        let mut scan = HistoryScan::default();
        let mut found: HashMap<PathBuf, FoundProject> = HashMap::new();
        // Many files share a folder.
        let mut folders: HashMap<String, Option<(PathBuf, bool)>> = HashMap::new();
        for (source, root) in &homes.roots {
            for file in transcripts(*source, root, &mut scan.truncated) {
                let Some(cwd) = working_folder(&file) else {
                    continue;
                };
                let folder = folders.entry(cwd).or_insert_with_key(|cwd| {
                    let dir = Path::new(cwd);
                    if !dir.is_absolute() {
                        return None;
                    }
                    let dir = dir.canonicalize().ok().filter(|dir| dir.is_dir())?;
                    // Perihelion's own worktrees and chat folders.
                    if data_dir.as_ref().is_some_and(|data| dir.starts_with(data)) {
                        return None;
                    }
                    let (dir, git) = project_folder(&dir);
                    (projects.contains(&dir) || !is_scratch(&dir, &homes.home))
                        .then_some((dir, git))
                });
                let Some((path, git)) = folder.clone() else {
                    continue;
                };
                let project = found.entry(path.clone()).or_insert_with(|| FoundProject {
                    name: path.file_name().map_or_else(
                        || path.to_string_lossy().into_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    ),
                    added: projects.contains(&path),
                    path,
                    sources: Vec::new(),
                    sessions: 0,
                    last_active: 0,
                    git,
                    preselected: false,
                    transcripts: Vec::new(),
                });
                if !project.sources.contains(source) {
                    project.sources.push(*source);
                }
                project.sessions += 1;
                project.last_active = project.last_active.max(file.modified);
                project.transcripts.push(file);
            }
        }
        scan.projects = found.into_values().collect();
        for project in &mut scan.projects {
            project.preselected = !project.added
                && project.git
                && project.sessions >= PRESELECT_SESSIONS
                && project.last_active >= now - RECENT_MS;
            project
                .transcripts
                .sort_by_key(|file| (std::cmp::Reverse(file.modified), file.path.clone()));
            project.sources.sort_unstable();
        }
        scan.projects
            .sort_by(|a, b| (b.last_active, &a.path).cmp(&(a.last_active, &b.path)));
        Ok(scan)
    }

    /// Adds each folder as a project and its conversations of the last 30 days
    /// as chats. `progress` hears how many folders are done. Running it again
    /// adds only what is not there yet. Blocks: call it off the UI thread.
    ///
    // shortcut: a conversation that grew after its import is not updated;
    // compare and append messages if users ask for it.
    pub fn import_histories(
        &self,
        found: &[FoundProject],
        now: TimestampMs,
        progress: &mut dyn FnMut(usize),
    ) -> Result<ImportReport> {
        let mut report = ImportReport::default();
        let mut held = self.held_sessions()?;
        let models: BTreeMap<String, String> = self
            .agents()
            .into_iter()
            .map(|agent| (agent.provider, agent.model))
            .collect();
        for (done, folder) in found.iter().enumerate() {
            progress(done);
            let project = match self.add_project(&folder.path) {
                Ok(project) => project,
                Err(error) => {
                    report.failed.push(format!("{}: {error}", folder.name));
                    continue;
                }
            };
            report.projects += 1;
            self.import_into(&project, folder, now, &models, &mut held, &mut report);
        }
        progress(found.len());
        Ok(report)
    }

    fn import_into(
        &self,
        project: &Project,
        folder: &FoundProject,
        now: TimestampMs,
        models: &BTreeMap<String, String>,
        held: &mut BTreeSet<(String, String)>,
        report: &mut ImportReport,
    ) {
        let mut sessions_left = MAX_SESSIONS_PER_PASS;
        let mut bytes_left = MAX_BYTES_PER_PASS;
        for file in &folder.transcripts {
            let mut leave = |why| *report.left_out.entry(why).or_default() += 1;
            if file.modified < now - RECENT_MS {
                leave(LeftOut::Older);
                continue;
            }
            let provider = file.source.provider().to_owned();
            // Known without reading the file, so it costs nothing of the limit.
            if let Some(id) = id_in_name(file)
                && (held.contains(&(provider.clone(), id.clone()))
                    || self.has_thread(&thread_id(file.source, &id)))
            {
                report.already += 1;
                continue;
            }
            // No later pass takes it either.
            if file.size > MAX_FILE_BYTES {
                leave(LeftOut::TooLarge);
                continue;
            }
            if sessions_left == 0 || file.size > bytes_left {
                leave(LeftOut::OverLimit);
                continue;
            }
            bytes_left -= file.size;
            let session = match read_session(file) {
                Ok(session) => session,
                Err(why) => {
                    leave(why);
                    continue;
                }
            };
            let id = thread_id(file.source, &session.id);
            if held.contains(&(provider.clone(), session.id.clone())) || self.has_thread(&id) {
                report.already += 1;
                continue;
            }
            sessions_left -= 1;
            let shortened = session.shortened;
            match self.write_imported(project, file, &id, session, models.get(&provider)) {
                Ok(native) => {
                    held.insert((provider, native));
                    report.threads += 1;
                    report.shortened += usize::from(shortened);
                }
                // Another import wrote it in the meantime.
                Err(_) if self.has_thread(&id) => report.already += 1,
                Err(error) => {
                    log::warn!("couldn't import a conversation: {error}");
                    leave(LeftOut::Unreadable);
                }
            }
        }
    }

    fn has_thread(&self, id: &ThreadId) -> bool {
        matches!(self.inner.store.get_thread(id), Ok(Some(_)))
    }

    /// Every native session a chat holds, as (provider, session id).
    fn held_sessions(&self) -> Result<BTreeSet<(String, String)>> {
        let store = &self.inner.store;
        let mut held = BTreeSet::new();
        for project in store.list_projects()? {
            for thread in store.list_threads(&project.id)? {
                for session in store.list_sessions(&thread.id)? {
                    if let Some(native) = session.native_session_id {
                        held.insert((session.provider, native));
                    }
                }
            }
        }
        Ok(held)
    }

    /// Writes the chat. Returns the session's id.
    fn write_imported(
        &self,
        project: &Project,
        file: &Transcript,
        id: &ThreadId,
        session: Session,
        model: Option<&String>,
    ) -> Result<String> {
        let provider = file.source.provider();
        // Claude Code runs on Perihelion's own accounts, which do not have the
        // terminal's sessions: its chats go on from the imported messages.
        let resumable = !crate::is_managed_provider(provider);
        let provider_session = resumable.then(|| ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: id.clone(),
            provider: provider.to_owned(),
            account_id: None,
            model: model.cloned().unwrap_or_default(),
            native_session_id: Some(session.id.clone()),
            // A resumed session has these messages; only another one needs them.
            last_completed_run_ordinal: IMPORTED_ORDINAL,
            context_window: None,
            used_tokens: None,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: file.modified,
        });
        let items: Vec<Item> = session
            .messages
            .into_iter()
            .map(|(kind, text, at)| Item {
                id: ItemId::generate(),
                thread_id: id.clone(),
                run_id: None,
                run_ordinal: IMPORTED_ORDINAL,
                session_id: provider_session.as_ref().map(|s| s.id.clone()),
                kind,
                text,
                detail: None,
                status: ItemStatus::Completed,
                run_status: None,
                created_at: at,
            })
            .collect();
        let thread = Thread {
            id: id.clone(),
            project_id: ProjectId(project.id.0.clone()),
            title: session.title,
            worktree_path: None,
            branch: None,
            parent_thread_id: None,
            forked_from_item_id: None,
            active_session_id: provider_session.as_ref().map(|s| s.id.clone()),
            status: ThreadStatus::Idle,
            created_at: items.first().map_or(file.modified, |item| item.created_at),
            updated_at: file.modified,
        };
        // Takes the project's default now and keeps it, as a new chat does.
        let mode = self.default_runtime_mode(&project.id);
        self.inner.store.insert_imported_thread(
            &thread,
            provider_session.as_ref(),
            &items,
            (&crate::permission_modes::chat_mode_key(id), mode.id()),
        )?;
        Ok(session.id)
    }
}

#[cfg(test)]
mod tests;
