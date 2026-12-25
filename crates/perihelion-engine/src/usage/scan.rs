//! Finding the history files and reading only what changed since the last
//! scan. Ported from T3 Code's `usageScanCache.ts` and `UsageService.ts` (MIT).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use super::databases;
use super::transcripts::{self, CodexState};
use super::{Record, UsageProvider};
use crate::error::{Error, Result};

/// Bumped when a parser changes what it records.
const VERSION: u32 = 2;
/// A longer line is skipped without being held in memory.
const MAX_LINE: u64 = 32 * 1024 * 1024;
/// Bytes before the resume point that must be unchanged.
const GUARD: u64 = 64;
/// Folders under one root, so a link into a huge tree cannot run away.
const MAX_DIRS: usize = 100_000;

/// The variables that say where `provider` keeps its history.
pub(super) fn folder_vars(provider: UsageProvider) -> &'static [&'static str] {
    match provider {
        UsageProvider::Claude => &["CLAUDE_CONFIG_DIR"],
        UsageProvider::Codex => &["CODEX_HOME"],
        UsageProvider::OpenCode => &["OPENCODE_DATA_DIR", "XDG_DATA_HOME"],
        UsageProvider::Antigravity => &["ANTIGRAVITY_DATA_DIR"],
    }
}

/// Where one agent's histories may be.
pub(super) struct Sources {
    pub provider: UsageProvider,
    pub roots: Vec<PathBuf>,
    /// Perihelion's account folders. What a removed account's files held counts on.
    pub accounts: PathBuf,
    /// The terminal login's folder is set by a sensitive variable. The history
    /// is stored by path, so that folder is neither read nor kept, and `roots`
    /// says where the login would be without the variable.
    pub hidden: bool,
}

impl Sources {
    /// Whether what is under `path` is read and counted.
    fn counts(&self, path: &Path) -> bool {
        !self.hidden || path.starts_with(&self.accounts)
    }

    /// Whether the history file `path`, there or deleted, is of these logins.
    fn hold(&self, path: &Path) -> bool {
        path.starts_with(&self.accounts)
            || self.roots.iter().any(|root| {
                let under = |dir: &str| path.starts_with(root.join(dir));
                let directly = path.parent() == Some(root);
                match self.provider {
                    UsageProvider::Claude => under("projects"),
                    UsageProvider::Codex => under("sessions") || under("archived_sessions"),
                    UsageProvider::OpenCode => directly || under("storage/message"),
                    UsageProvider::Antigravity => directly || under("conversations"),
                }
            })
    }
}

/// The environment's folders for `provider`, then Perihelion's account folders
/// under `accounts`.
pub(super) fn sources(
    provider: UsageProvider,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    accounts: &Path,
) -> Sources {
    let expand = |value: &str| match value.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(value),
    };
    let one = |key: &str| {
        env(key)
            .filter(|v| !v.trim().is_empty())
            .map(|v| expand(v.trim()))
    };
    let list = |key: &str| -> Vec<PathBuf> {
        env(key)
            .iter()
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(expand)
            .collect()
    };
    let mut roots = match provider {
        UsageProvider::Claude => {
            vec![one("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"))]
        }
        UsageProvider::Codex => vec![one("CODEX_HOME").unwrap_or_else(|| home.join(".codex"))],
        UsageProvider::OpenCode => {
            let configured = list("OPENCODE_DATA_DIR");
            if configured.is_empty() {
                let data = one("XDG_DATA_HOME")
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| home.join(".local/share"));
                vec![data.join("opencode")]
            } else {
                configured
            }
        }
        UsageProvider::Antigravity => {
            let configured = list("ANTIGRAVITY_DATA_DIR");
            if configured.is_empty() {
                [
                    ".gemini/antigravity",
                    ".gemini/antigravity-cli",
                    ".gemini/antigravity-ide",
                    ".gemini/antigravity-backup",
                    ".config/antigravity",
                ]
                .map(|dir| home.join(dir))
                .to_vec()
            } else {
                configured
            }
        }
    };
    for account in std::fs::read_dir(accounts).into_iter().flatten().flatten() {
        let dir = account.path();
        roots.push(match provider {
            UsageProvider::Claude | UsageProvider::Codex => dir,
            // See `perihelion_acp::isolate`.
            UsageProvider::OpenCode => dir.join("data/opencode"),
            UsageProvider::Antigravity => dir.join("antigravity-acp"),
        });
    }
    Sources {
        provider,
        roots,
        accounts: accounts.into(),
        hidden: false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceState {
    Ok,
    /// Some of it could not be read.
    Partial,
    /// Not read: a sensitive variable sets the folder. `path` is empty.
    Hidden,
}

/// One folder that holds history.
#[derive(Debug, Clone)]
pub struct UsageSource {
    pub provider: UsageProvider,
    pub path: PathBuf,
    pub state: SourceState,
    pub files: usize,
    /// Unreadable, or compressed in a format Perihelion cannot open.
    pub skipped: usize,
    /// Usage records that contradicted themselves and were left out.
    pub malformed: usize,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Cached {
    provider: UsageProvider,
    /// Size and modification time (of the WAL too, for a database).
    stamp: String,
    /// Bytes of complete lines already read, and a hash of the last of them.
    offset: u64,
    guard: u64,
    state: Option<CodexState>,
    records: Vec<Record>,
    /// From an unfinished last line, read again next time.
    tail: Vec<Record>,
    /// When each malformed record was, so it ages out like the others.
    broken: Vec<i64>,
    /// Records older than this were dropped; an earlier cutoff reads the file
    /// again.
    cutoff: i64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Cache {
    version: u32,
    files: BTreeMap<PathBuf, Cached>,
}

/// The stored history. Empty only when there is none worth keeping: no file, a
/// damaged one or one of another version. `Err` when it cannot be read just
/// now, and then it must not be written over.
fn load(path: &Path) -> Result<Cache> {
    let failed = |source| Error::Io {
        context: "reading the usage history".into(),
        source,
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Cache::default()),
        Err(e) => return Err(failed(e)),
    };
    match serde_json::from_reader::<_, Cache>(BufReader::new(file)) {
        Ok(cache) if cache.version == VERSION => Ok(cache),
        Err(e) if e.is_io() => Err(failed(e.into())),
        _ => Ok(Cache::default()),
    }
}

fn save(path: &Path, cache: &Cache) -> std::io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = std::io::BufWriter::new(options.open(&temp)?);
    serde_json::to_writer(&mut out, cache)?;
    out.flush()?;
    std::fs::rename(temp, path)
}

fn stamp(path: &Path) -> Option<(u64, i64, String)> {
    let meta = std::fs::metadata(path).ok()?;
    // Opening a pipe or device could block forever.
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((
        meta.len(),
        i64::try_from(modified.as_millis()).ok()?,
        format!("{}:{}", meta.len(), modified.as_nanos()),
    ))
}

/// Files under `dir` that `wanted` accepts, following each linked folder once.
fn walk(dir: &Path, wanted: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>, unread: &mut usize) {
    let mut seen = HashSet::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(real) = std::fs::canonicalize(&dir) else {
            continue;
        };
        if seen.len() >= MAX_DIRS || !seen.insert(real) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            *unread += 1;
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
                pending.push(path);
            } else if entry.file_name().to_str().is_some_and(wanted) {
                out.push(path);
            }
        }
    }
    out.sort_unstable();
}

/// FNV-1a of the bytes just before `offset`.
fn guard(file: &mut File, offset: u64) -> std::io::Result<u64> {
    let start = offset.saturating_sub(GUARD);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(offset - start).read_to_end(&mut bytes)?;
    Ok(bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    }))
}

/// Calls `line` for each line from the reader, with whether it ended in a
/// newline, and returns the bytes of the complete ones.
pub(crate) fn lines(
    mut reader: impl BufRead,
    mut line: impl FnMut(&str, bool),
) -> std::io::Result<u64> {
    let mut done = 0;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let mut read = reader
            .by_ref()
            .take(MAX_LINE)
            .read_until(b'\n', &mut buffer)? as u64;
        if read == 0 {
            return Ok(done);
        }
        let mut complete = buffer.ends_with(b"\n");
        if !complete && read == MAX_LINE {
            // Too long: discard the rest in bounded pieces.
            while !complete {
                buffer.clear();
                let more = reader
                    .by_ref()
                    .take(1 << 16)
                    .read_until(b'\n', &mut buffer)? as u64;
                if more == 0 {
                    break;
                }
                read += more;
                complete = buffer.ends_with(b"\n");
            }
            buffer.clear();
        }
        if let Ok(text) = std::str::from_utf8(&buffer) {
            line(text.trim_end(), complete);
        }
        if complete {
            done += read;
        }
    }
}

/// Reads a transcript, resuming where the cached read stopped when the file
/// only grew.
fn read_transcript(
    path: &Path,
    provider: UsageProvider,
    stamp: String,
    size: u64,
    cached: Option<Cached>,
) -> std::io::Result<Cached> {
    let mut file = File::open(path)?;
    let mut entry = match cached {
        Some(cached)
            if cached.provider == provider
                && cached.offset > 0
                && cached.offset < size
                && guard(&mut file, cached.offset)? == cached.guard =>
        {
            cached
        }
        _ => Cached {
            provider,
            ..Cached::default()
        },
    };
    let mut state = entry.state.take().unwrap_or_default();
    let mut tail = Vec::new();
    file.seek(SeekFrom::Start(entry.offset))?;
    let records = &mut entry.records;
    let read = lines(
        BufReader::with_capacity(1 << 18, &file),
        |line, complete| {
            match (provider, complete) {
                (UsageProvider::Claude, true) => transcripts::parse_claude(line, records),
                (UsageProvider::Claude, false) => transcripts::parse_claude(line, &mut tail),
                (_, true) => transcripts::parse_codex(line, &mut state, records),
                // An unfinished line must not move the saved state.
                (_, false) => transcripts::parse_codex(line, &mut state.clone(), &mut tail),
            }
        },
    )?;
    entry.offset += read;
    entry.guard = guard(&mut file, entry.offset)?;
    entry.stamp = stamp;
    entry.tail = tail;
    entry.broken.clone_from(&state.malformed);
    entry.state = (provider == UsageProvider::Codex).then_some(state);
    Ok(entry)
}

/// The databases right in `dir`, by name without `.db`.
fn databases(
    dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
    out: &mut Vec<PathBuf>,
    unread: &mut usize,
) {
    let entries = std::fs::read_dir(dir);
    if entries.is_err() && dir.is_dir() {
        *unread += 1;
    }
    for entry in entries.into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_str().and_then(|name| name.strip_suffix(".db"));
        if name.is_some_and(wanted) && entry.file_type().is_ok_and(|t| t.is_file()) {
            out.push(entry.path());
        }
    }
}

/// The history files of one root, and how to read them.
fn discover(provider: UsageProvider, root: &Path, unread: &mut usize) -> (bool, Vec<PathBuf>) {
    let jsonl = |name: &str| name.ends_with(".jsonl") || name.ends_with(".jsonl.zst");
    let mut files = Vec::new();
    let exists = match provider {
        UsageProvider::Claude => {
            let dir = root.join("projects");
            walk(&dir, &jsonl, &mut files, unread);
            dir.is_dir()
        }
        UsageProvider::Codex => {
            let dirs = ["sessions", "archived_sessions"].map(|d| root.join(d));
            for dir in &dirs {
                walk(dir, &jsonl, &mut files, unread);
            }
            dirs.iter().any(|d| d.is_dir())
        }
        UsageProvider::OpenCode => {
            databases(
                root,
                &|name| name == "opencode" || name.starts_with("opencode-"),
                &mut files,
                unread,
            );
            // `opencode.db` first: it wins over copies in the others.
            files.sort_by_key(|p| (!p.ends_with("opencode.db"), p.clone()));
            walk(
                &root.join("storage/message"),
                &|name| name.ends_with(".json"),
                &mut files,
                unread,
            );
            !files.is_empty() || *unread > 0
        }
        UsageProvider::Antigravity => {
            let nested = root.join("conversations");
            if nested.is_dir() {
                walk(&nested, &|name| name.ends_with(".db"), &mut files, unread);
            } else {
                databases(root, &|_| true, &mut files, unread);
            }
            root.is_dir()
        }
    };
    (exists, files)
}

/// Reads one file into its cache entry; `Err` leaves the old entry in place.
fn read(
    provider: UsageProvider,
    path: &Path,
    cutoff: i64,
    cache: &mut BTreeMap<PathBuf, Cached>,
) -> std::result::Result<(), ()> {
    let Some((size, modified, mut current)) = stamp(path) else {
        return Err(());
    };
    let database = path.extension().is_some_and(|e| e == "db");
    if database {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        if let Some((.., wal)) = stamp(Path::new(&wal)) {
            current = format!("{current}/{wal}");
        }
    }
    // A file last written before the cutoff holds nothing to keep.
    if modified < cutoff && !database {
        return Ok(());
    }
    // Retention was lengthened past what this entry kept.
    let stale = cache.get(path).is_some_and(|c| cutoff < c.cutoff);
    if !stale && cache.get(path).is_some_and(|c| c.stamp == current) {
        return Ok(());
    }
    let whole = |records: Vec<Record>, broken: Vec<i64>| Cached {
        provider,
        stamp: current.clone(),
        records,
        broken,
        ..Cached::default()
    };
    let entry = match provider {
        UsageProvider::Claude | UsageProvider::Codex => {
            let cached = cache.get(path).filter(|_| !stale).map(|c| Cached {
                provider: c.provider,
                offset: c.offset,
                guard: c.guard,
                state: c.state.clone(),
                records: c.records.clone(),
                broken: c.broken.clone(),
                cutoff: c.cutoff,
                ..Cached::default()
            });
            read_transcript(path, provider, current.clone(), size, cached).map_err(drop)?
        }
        UsageProvider::OpenCode if database => whole(
            databases::read_opencode(path, cutoff.max(0)).map_err(drop)?,
            Vec::new(),
        ),
        UsageProvider::OpenCode => {
            if size > MAX_LINE {
                return Err(());
            }
            let data = std::fs::read_to_string(path).map_err(drop)?;
            let id = path.file_stem().and_then(|s| s.to_str());
            let record = databases::parse_opencode(&data, id, None, None);
            whole(record.into_iter().collect(), Vec::new())
        }
        UsageProvider::Antigravity => {
            match databases::read_antigravity(path, modified).map_err(drop)? {
                // The database gives no time for them: take the file's.
                Some(read) => whole(read.records, vec![modified; read.broken]),
                None => whole(Vec::new(), Vec::new()),
            }
        }
    };
    cache.insert(path.into(), Cached { cutoff, ..entry });
    Ok(())
}

/// Counts copies of one request once, keeping each count's largest value and
/// the first copy's time, model and session.
fn dedupe<'a>(files: impl Iterator<Item = &'a Cached> + Clone, cutoff: i64) -> Vec<Record> {
    let records = |file: &'a Cached| file.records.iter().chain(&file.tail);
    // A Codex rollout can move, leaving a copy of a session in two files.
    let mut first: HashMap<&str, usize> = HashMap::new();
    let mut shared = HashSet::new();
    for (ix, file) in files.clone().enumerate() {
        if file.provider != UsageProvider::Codex {
            continue;
        }
        for record in records(file) {
            if !record.session.is_empty() && *first.entry(&record.session).or_insert(ix) != ix {
                shared.insert(record.session.as_str());
            }
        }
    }
    let mut out: Vec<Record> = Vec::new();
    let mut keys: HashMap<String, usize> = HashMap::new();
    let mut moved: HashMap<String, usize> = HashMap::new();
    for (ix, file) in files.enumerate() {
        for record in records(file) {
            if record.time < cutoff {
                continue;
            }
            let held = record
                .key
                .iter()
                .chain(&record.alt_keys)
                .find_map(|key| keys.get(key).copied());
            let at = match held {
                Some(at) => {
                    let held = &mut out[at];
                    held.tokens.max(&record.tokens);
                    held.hour_writes = held.hour_writes.max(record.hour_writes);
                    held.cost = match (held.cost, record.cost) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if held.model == "antigravity-unknown" {
                        held.model.clone_from(&record.model);
                        held.rate_model.clone_from(&record.rate_model);
                    }
                    at
                }
                None => {
                    if record.key.is_none() && shared.contains(record.session.as_str()) {
                        let identity = format!(
                            "{}|{}|{}|{:?}",
                            record.session, record.time, record.model, record.tokens
                        );
                        // Equal requests within one file are both real.
                        if *moved.entry(identity).or_insert(ix) != ix {
                            continue;
                        }
                    }
                    out.push(record.clone());
                    out.len() - 1
                }
            };
            for key in record.key.iter().chain(&record.alt_keys) {
                keys.insert(key.clone(), at);
            }
        }
    }
    out
}

/// One scan or removal writes the history at a time.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn write(history: &Path, cache: &Cache) -> Result<()> {
    save(history, cache)
        .map_err(|e| Error::Invalid(format!("saving the usage history failed: {e}")))
}

/// The agents that may be read now. `Err` when that cannot be told, which must
/// not be taken as "none": it would delete the history.
pub(super) type Allowed<'a> = &'a dyn Fn() -> Result<Vec<UsageProvider>>;

#[cfg(test)]
thread_local! {
    static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Asks again, and removes from disk at once what a refused agent left. The
/// history is walked only when the answer differs from `applied`, the last one
/// it was walked for: this runs before every file.
fn drop_refused(
    history: &Path,
    cache: &mut Cache,
    allowed: Allowed<'_>,
    applied: &mut Option<Vec<UsageProvider>>,
) -> Result<Vec<UsageProvider>> {
    let now = allowed()?;
    if applied.as_ref() != Some(&now) {
        #[cfg(test)]
        WALKS.set(WALKS.get() + 1);
        let held = cache.files.len();
        cache.files.retain(|_, file| now.contains(&file.provider));
        if cache.files.len() != held {
            write(history, cache)?;
        }
        *applied = Some(now.clone());
    }
    Ok(now)
}

/// Drops everything kept for agents that are not in `allowed`. The file is
/// written even when nothing was read from it: one of another version or a
/// damaged one can still hold a refused agent's history. On `Err` the file is
/// as it was: the next launch purges again, and the next scan that can read it
/// drops the same rows.
pub(super) fn purge(history: &Path, allowed: Allowed<'_>) -> Result<()> {
    let _one_at_a_time = lock();
    if !history.exists() {
        return Ok(());
    }
    let now = allowed()?;
    // Nothing is refused: a file that cannot be read just now stays.
    if UsageProvider::ALL.iter().all(|p| now.contains(p)) {
        return Ok(());
    }
    let mut cache = load(history)?;
    cache.version = VERSION;
    cache.files.retain(|_, file| now.contains(&file.provider));
    write(history, &cache)
}

/// Whether the history holds anything from before `cutoff`.
pub(super) fn holds_older(history: &Path, cutoff: i64) -> Result<bool> {
    let _one_at_a_time = lock();
    Ok(load(history)?.files.values().any(|file| {
        let mut records = file.records.iter().chain(&file.tail);
        records.any(|r| r.time < cutoff) || file.broken.iter().any(|t| *t < cutoff)
    }))
}

/// Updates the history at `history` from `sources` and returns every kept
/// record of those agents. Records of a deleted file stay until they age out;
/// a file, there or deleted, in no history folder of `sources` is another
/// login's and is not counted.
/// `allowed` is asked before each file and again before anything is saved: a
/// refusal stops that agent's reading and removes what was kept of it.
pub(super) fn scan(
    history: &Path,
    sources: &[Sources],
    cutoff: i64,
    allowed: Allowed<'_>,
) -> Result<(Vec<Record>, Vec<UsageSource>)> {
    let _one_at_a_time = lock();
    let before = allowed()?;
    if before.is_empty() && !history.exists() {
        return Ok(Default::default());
    }
    let mut cache = load(history)?;
    cache.version = VERSION;
    let mut applied = None;
    let mut seen = HashSet::new();
    let mut report = Vec::new();
    for source in sources {
        let provider = &source.provider;
        if !before.contains(provider) {
            continue;
        }
        if source.hidden {
            report.push(UsageSource {
                provider: *provider,
                path: PathBuf::new(),
                state: SourceState::Hidden,
                files: 0,
                skipped: 0,
                malformed: 0,
            });
        }
        'roots: for root in source.roots.iter().filter(|root| source.counts(root)) {
            if !drop_refused(history, &mut cache, allowed, &mut applied)?.contains(provider) {
                break;
            }
            let mut source = UsageSource {
                provider: *provider,
                path: root.clone(),
                state: SourceState::Ok,
                files: 0,
                skipped: 0,
                malformed: 0,
            };
            let mut unread = 0;
            let (exists, files) = discover(*provider, root, &mut unread);
            if !exists {
                continue;
            }
            for path in files {
                if !seen.insert(std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
                    continue;
                }
                if !drop_refused(history, &mut cache, allowed, &mut applied)?.contains(provider) {
                    break 'roots;
                }
                let compressed = path.extension().is_some_and(|e| e == "zst");
                if compressed || read(*provider, &path, cutoff, &mut cache.files).is_err() {
                    source.skipped += 1;
                } else if let Some(entry) = cache.files.get(&path) {
                    source.files += 1;
                    source.malformed += entry.broken.iter().filter(|t| **t >= cutoff).count();
                }
            }
            if source.skipped + unread > 0 {
                source.state = SourceState::Partial;
            }
            report.push(source);
        }
    }
    let now = allowed()?;
    report.retain(|source| now.contains(&source.provider));
    cache.files.retain(|path, file| {
        // shortcut: a path read before its variable was marked sensitive goes with
        // the next scan, do it on that save if the wait matters.
        let secret = |source: &Sources| {
            source.hidden && source.provider == file.provider && !source.hold(path)
        };
        if !now.contains(&file.provider) || sources.iter().any(secret) {
            return false;
        }
        file.records.retain(|r| r.time >= cutoff);
        file.tail.retain(|r| r.time >= cutoff);
        file.broken.retain(|t| *t >= cutoff);
        if let Some(state) = &mut file.state {
            state.malformed.retain(|t| *t >= cutoff);
        }
        // Kept when a longer retention could not read the file again.
        file.cutoff = file.cutoff.max(cutoff);
        let present = path.is_file();
        // An empty entry still saves reading its file again.
        present || !file.records.is_empty() || !file.tail.is_empty() || !file.broken.is_empty()
    });
    let counted = cache.files.iter().filter(|(path, file)| {
        sources.iter().any(|source| {
            source.provider == file.provider && source.counts(path) && source.hold(path)
        })
    });
    let records = dedupe(counted.map(|(_, file)| file), cutoff);
    write(history, &cache)?;
    Ok((records, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_line(id: &str, output: u64) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-01-02T03:04:05Z","message":{{"id":"{id}","model":"claude-a","content":"SECRET TEXT","usage":{{"output_tokens":{output}}}}}}}"#
        )
    }

    fn only(provider: UsageProvider, root: &Path) -> Vec<Sources> {
        vec![Sources {
            provider,
            roots: vec![root.into()],
            accounts: "/no/accounts".into(),
            hidden: false,
        }]
    }

    fn all() -> Result<Vec<UsageProvider>> {
        Ok(UsageProvider::ALL.to_vec())
    }

    fn none() -> Result<Vec<UsageProvider>> {
        Ok(Vec::new())
    }

    /// A Claude folder with one request per `(file, id, time)`.
    fn claude_history(dir: &Path, files: &[(&str, &str, &str)]) -> Vec<Sources> {
        let project = dir.join("claude/projects/p");
        std::fs::create_dir_all(&project).unwrap();
        for (file, id, time) in files {
            let line = claude_line(id, 1).replace("2026-01-02T03:04:05Z", time);
            std::fs::write(project.join(file), line + "\n").unwrap();
        }
        only(UsageProvider::Claude, &dir.join("claude"))
    }

    #[test]
    fn refusing_an_agent_after_or_during_a_scan_removes_what_was_kept() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        let sources = claude_history(dir.path(), &[("a.jsonl", "m1", "2026-01-02T03:04:05Z")]);
        let kept = || std::fs::read_to_string(&history).unwrap().contains("m1");

        scan(&history, &sources, i64::MIN, &all).unwrap();
        assert!(kept());
        purge(&history, &none).unwrap();
        assert!(!kept());

        scan(&history, &sources, i64::MIN, &all).unwrap();
        // A later scan without the agent drops it too, though it reads nothing.
        scan(&history, &[], i64::MIN, &none).unwrap();
        assert!(!kept());

        // Refused while the files were being read.
        let asked = std::cell::Cell::new(0);
        let once = || {
            asked.set(asked.get() + 1);
            if asked.get() == 1 { all() } else { none() }
        };
        let (records, report) = scan(&history, &sources, i64::MIN, &once).unwrap();
        assert!(records.is_empty() && report.is_empty() && !kept());
    }

    #[test]
    fn a_refusal_during_the_reading_opens_no_later_file_and_purges_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        let day = "2026-01-02T03:04:05Z";
        let sources = claude_history(dir.path(), &[("a.jsonl", "m1", day)]);
        scan(&history, &sources, i64::MIN, &all).unwrap();
        claude_history(
            dir.path(),
            &[("b.jsonl", "m2", day), ("c.jsonl", "m3", day)],
        );
        let kept = |id| std::fs::read_to_string(&history).unwrap().contains(id);
        // Asked before the scan, the folder, a.jsonl and then b.jsonl, where
        // the answer is no. It is yes again afterwards, so a file read past the
        // refusal would be kept.
        let asked = std::cell::Cell::new(0);
        let refused_once = || {
            asked.set(asked.get() + 1);
            match asked.get() {
                4 => none(),
                5 => {
                    assert!(!kept("m1"), "purged before the scan ended");
                    all()
                }
                _ => all(),
            }
        };
        let (records, _) = scan(&history, &sources, i64::MIN, &refused_once).unwrap();
        assert!(records.is_empty());
        assert!(!kept("m1") && !kept("m2") && !kept("m3"));
        assert_eq!(asked.get(), 5);
    }

    #[test]
    fn the_history_is_walked_for_refused_rows_once_and_not_for_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        let day = "2026-01-02T03:04:05Z";
        let files = [("a.jsonl", "m1", day), ("b.jsonl", "m2", day)];
        let sources = claude_history(dir.path(), &files);
        WALKS.set(0);
        scan(&history, &sources, i64::MIN, &all).unwrap();
        assert_eq!(WALKS.get(), 1);
    }

    #[test]
    fn a_purge_replaces_a_history_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        for unreadable in [r#"{"version":0,"files":{"SECRET":{}}}"#, "{damaged SECRET"] {
            std::fs::write(&history, unreadable).unwrap();
            purge(&history, &all).unwrap();
            assert_eq!(std::fs::read_to_string(&history).unwrap(), unreadable);
            purge(&history, &none).unwrap();
            assert!(
                !std::fs::read_to_string(&history)
                    .unwrap()
                    .contains("SECRET")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_history_that_cannot_be_opened_is_left_alone_and_purged_later() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        let sources = claude_history(dir.path(), &[("a.jsonl", "m1", "2026-01-02T03:04:05Z")]);
        scan(&history, &sources, i64::MIN, &all).unwrap();
        let before = std::fs::read(&history).unwrap();
        let mode = |mode| {
            std::fs::set_permissions(&history, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o000);
        let failed = [
            purge(&history, &none).is_err(),
            scan(&history, &sources, i64::MIN, &all).is_err(),
            scan(&history, &[], i64::MIN, &none).is_err(),
        ];
        mode(0o600);
        assert_eq!(failed, [true; 3]);
        assert_eq!(std::fs::read(&history).unwrap(), before);
        // The next launch, or scan, removes the refused agent's rows.
        let kept = || std::fs::read_to_string(&history).unwrap().contains("m1");
        purge(&history, &none).unwrap();
        assert!(!kept());
        std::fs::write(&history, &before).unwrap();
        scan(&history, &[], i64::MIN, &none).unwrap();
        assert!(!kept());
    }

    #[test]
    fn a_longer_retention_reads_again_and_keeps_what_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        let sources = claude_history(dir.path(), &[("a.jsonl", "m1", "2026-01-02T03:04:05Z")]);
        let line = claude_line("m2", 1).replace("2026-01-02", "2026-03-02");
        let file = dir.path().join("claude/projects/p/a.jsonl");
        let mut append = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(append, "{line}").unwrap();
        let february = transcripts::time_ms("2026-02-01T00:00:00Z").unwrap();
        let count = |cutoff| scan(&history, &sources, cutoff, &all).unwrap().0.len();

        assert_eq!(count(i64::MIN), 2);
        assert_eq!(count(february), 1);
        assert_eq!(count(i64::MIN), 2);

        std::fs::remove_file(&file).unwrap();
        assert_eq!(count(february), 1);
        assert_eq!(count(i64::MIN), 1);
    }

    #[test]
    fn malformed_records_age_out_and_an_emptied_entry_of_a_gone_file_goes() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history.json");
        std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
        let file = dir.path().join("sessions/r.jsonl");
        std::fs::write(
            &file,
            concat!(
                r#"{"type":"turn_context","timestamp":"2026-01-02T03:00:00Z","payload":{"model":"m"}}"#,
                "\n",
                r#"{"type":"event_msg","timestamp":"2026-01-02T03:00:01Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":4,"output_tokens":2,"total_tokens":99},"total_token_usage":{"input_tokens":4,"output_tokens":2}}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let sources = only(UsageProvider::Codex, dir.path());
        let malformed = |cutoff| scan(&history, &sources, cutoff, &all).unwrap().1[0].malformed;
        assert_eq!(malformed(i64::MIN), 1);
        assert_eq!(malformed(i64::MAX), 0);
        std::fs::remove_file(&file).unwrap();
        scan(&history, &sources, i64::MAX, &all).unwrap();
        assert!(load(&history).unwrap().files.is_empty());
    }

    #[test]
    fn scans_resume_dedupe_tolerate_junk_and_keep_deleted_history() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("claude/projects/p");
        std::fs::create_dir_all(&project).unwrap();
        let history = dir.path().join("history.json");
        let sources = only(UsageProvider::Claude, &dir.path().join("claude"));
        let total = |records: &[Record]| records.iter().map(|r| r.tokens.output).sum::<u64>();

        let file = project.join("a.jsonl");
        let first = format!(
            "{}\nnot json \"usage\"\n{}\n",
            claude_line("m1", 1),
            claude_line("m1", 5)
        );
        // The last line has no newline yet.
        std::fs::write(&file, format!("{first}{}", claude_line("m2", 7))).unwrap();
        // A resumed session copies the message into another file.
        std::fs::write(project.join("b.jsonl"), claude_line("m1", 3) + "\n").unwrap();
        let (records, report) = scan(&history, &sources, i64::MIN, &all).unwrap();
        assert_eq!((records.len(), total(&records)), (2, 12));
        assert_eq!((report[0].files, report[0].skipped), (2, 0));
        assert!(
            !std::fs::read_to_string(&history)
                .unwrap()
                .contains("SECRET")
        );

        let mut more = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(more, "\n{}", claude_line("m3", 11)).unwrap();
        let (records, _) = scan(&history, &sources, i64::MIN, &all).unwrap();
        assert_eq!((records.len(), total(&records)), (3, 23));

        std::fs::remove_file(&file).unwrap();
        let (records, _) = scan(&history, &sources, i64::MIN, &all).unwrap();
        assert_eq!(total(&records), 23);
        // Older than the retention cutoff: gone.
        let (records, _) = scan(&history, &sources, i64::MAX, &all).unwrap();
        assert!(records.is_empty());
    }

    #[test]
    fn a_codex_session_left_in_two_places_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            r#"{"type":"session_meta","timestamp":"2026-01-02T03:00:00Z","payload":{"id":"s"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-01-02T03:00:00Z","payload":{"model":"m"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-01-02T03:00:01Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":4,"output_tokens":2},"total_token_usage":{"input_tokens":4,"output_tokens":2}}}}"#,
        ]
        .join("\n")
            + "\n";
        for folder in ["sessions", "archived_sessions"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
            std::fs::write(dir.path().join(folder).join("r.jsonl"), &body).unwrap();
        }
        std::fs::write(dir.path().join("sessions/old.jsonl.zst"), "zz").unwrap();
        let (records, report) = scan(
            &dir.path().join("history.json"),
            &only(UsageProvider::Codex, dir.path()),
            i64::MIN,
            &all,
        )
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(report[0].state, SourceState::Partial);
        assert_eq!(report[0].skipped, 1);
    }

    #[test]
    fn environment_variables_and_account_folders_name_the_roots() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        let env = |key: &str| match key {
            "CODEX_HOME" => Some("~/elsewhere".to_owned()),
            "OPENCODE_DATA_DIR" => Some("/a, /b".to_owned()),
            _ => None,
        };
        let roots = |provider| sources(provider, Path::new("/home/x"), &env, dir.path()).roots;
        assert_eq!(
            roots(UsageProvider::Codex),
            [PathBuf::from("/home/x/elsewhere"), dir.path().join("work")]
        );
        assert_eq!(
            roots(UsageProvider::Claude)[0],
            PathBuf::from("/home/x/.claude")
        );
        assert_eq!(
            roots(UsageProvider::OpenCode),
            [
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                dir.path().join("work/data/opencode")
            ]
        );
        assert_eq!(roots(UsageProvider::Antigravity).len(), 6);
    }

    #[test]
    fn a_login_holds_only_the_files_its_agent_writes() {
        let holds = |provider, file: &str| {
            only(provider, Path::new("/root"))[0].hold(&Path::new("/root").join(file))
        };
        for (provider, held, other) in [
            (UsageProvider::Claude, "projects/p/a.jsonl", "a.jsonl"),
            (
                UsageProvider::Codex,
                "sessions/2026/a.jsonl",
                "work/sessions/a.jsonl",
            ),
            (UsageProvider::Codex, "archived_sessions/a.jsonl", "a.jsonl"),
            (
                UsageProvider::OpenCode,
                "opencode.db",
                "work/opencode/opencode.db",
            ),
            (
                UsageProvider::OpenCode,
                "storage/message/s/m.json",
                "storage/part/m.json",
            ),
            (
                UsageProvider::Antigravity,
                "conversations/2026/a.db",
                "work/conversations/a.db",
            ),
            (UsageProvider::Antigravity, "a.db", "work/a.db"),
        ] {
            assert!(holds(provider, held), "{held}");
            assert!(!holds(provider, other), "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_database_folder_that_cannot_be_read_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("locked");
        std::fs::create_dir(&root).unwrap();
        let mode = |mode| std::fs::set_permissions(&root, PermissionsExt::from_mode(mode)).unwrap();
        mode(0o000);
        let found = [UsageProvider::OpenCode, UsageProvider::Antigravity].map(|provider| {
            let mut unread = 0;
            let (exists, _) = discover(provider, &root, &mut unread);
            let mut missing = 0;
            discover(provider, &dir.path().join("none"), &mut missing);
            (exists, unread, missing)
        });
        mode(0o700);
        assert_eq!(found, [(true, 1, 0); 2]);
    }

    #[test]
    fn antigravity_databases_below_a_folder_of_another_login_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("other/conversations")).unwrap();
        for file in ["a.db", "other/b.db", "other/conversations/c.db"] {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        let found = |root: &Path| discover(UsageProvider::Antigravity, root, &mut 0).1;
        assert_eq!(found(dir.path()), [dir.path().join("a.db")]);
        let other = dir.path().join("other");
        assert_eq!(found(&other), [other.join("conversations/c.db")]);
    }
}
