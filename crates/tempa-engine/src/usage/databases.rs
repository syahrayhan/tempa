//! OpenCode's and Antigravity's SQLite histories, ported from T3 Code's
//! `provider-opencode/usage.ts` and `antigravityUsageReader.ts` (MIT). Opened
//! read only, and only token counts, model names and times are selected.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::transcripts::count;
use super::{Record, Tokens, UsageProvider, pricing};

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // A running agent holds locks; fail this read instead of waiting on it.
    db.busy_timeout(Duration::from_millis(100))?;
    Ok(db)
}

fn tables(db: &Connection) -> rusqlite::Result<HashSet<String>> {
    db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
        .query_map([], |row| row.get(0))?
        .collect()
}

fn columns(db: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    db.prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |row| row.get(1))?
        .collect()
}

// OpenCode ---------------------------------------------------------------

/// Free gateway models whose names lack the usual `-free` suffix.
const FREE_MODELS: [&str; 2] = ["opencode/big-pickle", "opencode-go/beam-contributor"];

/// One stored message. `created` and the ids come from its row, when known.
pub(super) fn parse_opencode(
    data: &str,
    id: Option<&str>,
    session: Option<&str>,
    created: Option<i64>,
) -> Option<Record> {
    let message: Value = serde_json::from_str(data).ok()?;
    if matches!(message["role"].as_str(), Some(role) if role != "assistant") {
        return None;
    }
    let text = |value: &Value| value.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let reference = &message["model"];
    let model = text(&reference["id"])
        .or_else(|| text(&reference["modelID"]))
        .or_else(|| text(&message["modelID"]))?;
    let vendor = text(&reference["providerID"])
        .or_else(|| text(&message["providerID"]))
        .unwrap_or_default();
    let time = message["time"]["created"].as_i64().or(created)?;
    let usage = &message["tokens"];
    let reasoning = count(&usage["reasoning"]);
    let tokens = Tokens {
        input: count(&usage["input"]),
        cached: count(&usage["cache"]["read"]),
        cache_write: count(&usage["cache"]["write"]),
        output: count(&usage["output"]).saturating_add(reasoning),
        reasoning,
    };
    let cost = message["cost"].as_f64().filter(|c| c.is_finite());
    let paid = cost.is_some_and(|c| c > 0.);
    if tokens.total() == 0 && !paid {
        return None;
    }
    let rate_model = match vendor.as_str() {
        "opencode-go" if !model.contains('/') => Some(format!("opencode_go/{model}")),
        "nvidia" => model.split_once('/').and_then(|(maker, name)| {
            let maker = match maker {
                "minimaxai" => "minimax",
                "moonshotai" => "moonshot",
                "z-ai" => "zai",
                _ => return None,
            };
            Some(format!("{maker}/{name}"))
        }),
        _ => None,
    };
    // OpenCode records zero for unknown rates and subscriptions alike, so only
    // its own free models report zero.
    let free = matches!(vendor.as_str(), "opencode" | "opencode-go")
        && (model.ends_with("-free")
            || FREE_MODELS.contains(&format!("{vendor}/{model}").as_str()));
    let id = id
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| text(&message["id"]));
    Some(Record {
        model,
        rate_model,
        session: session
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| text(&message["sessionID"]))
            .unwrap_or_default(),
        tokens,
        cost: cost.filter(|c| paid || (free && *c == 0.)),
        key: id.map(|id| format!("opencode:{id}")),
        ..Record::empty(UsageProvider::OpenCode, time)
    })
}

/// Where each OpenCode 2 fork's copied messages end.
struct Fork {
    parent: String,
    last_copied: i64,
    created: i64,
}

fn forks(db: &Connection, tables: &HashSet<String>) -> rusqlite::Result<HashMap<String, Fork>> {
    if !(tables.contains("session_v2")
        && tables.contains("session_message")
        && columns(db, "session_message")?.contains("seq")
        && columns(db, "session_v2")?.contains("fork_boundary"))
    {
        return Ok(HashMap::new());
    }
    let mut statement = db.prepare(
        "SELECT fork.id, fork.fork_session_id, fork.time_created,
           (SELECT MAX(copied.seq) FROM session_message AS copied
            WHERE copied.session_id = fork.fork_session_id
              AND CASE json_extract(fork.fork_boundary, '$.type')
                WHEN 'through' THEN copied.seq <= boundary.seq
                WHEN 'before' THEN copied.seq < boundary.seq
              END)
         FROM session_v2 AS fork
         JOIN session_message AS boundary
           ON boundary.session_id = fork.fork_session_id
          AND boundary.id = json_extract(fork.fork_boundary, '$.messageID')
         WHERE fork.fork_session_id IS NOT NULL AND json_valid(fork.fork_boundary)",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|(id, parent, created, last)| {
            let fork = Fork {
                parent,
                last_copied: last?,
                created: created?,
            };
            Some((id, fork))
        })
        .collect())
}

/// The assistant messages of one `opencode*.db` since `since`.
pub(super) fn read_opencode(path: &Path, since: i64) -> rusqlite::Result<Vec<Record>> {
    let db = open(path)?;
    let db = db.unchecked_transaction()?;
    let tables = tables(&db)?;
    if !tables.contains("message") && !tables.contains("session_message") {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    let forks = forks(&db, &tables)?;
    let mut originals = HashSet::new();
    let mut records = Vec::new();
    for table in ["message", "session_message"] {
        if !tables.contains(table) {
            continue;
        }
        let columns = columns(&db, table)?;
        let time = if columns.contains("time_created") {
            "time_created"
        } else {
            "NULL"
        };
        let seq = if table == "session_message" && !forks.is_empty() && columns.contains("seq") {
            "seq"
        } else {
            "NULL"
        };
        let mut filter = vec![
            "typeof(data) = 'text' AND json_valid(data) \
             AND (json_type(data, '$.role') IS NULL OR data ->> '$.role' = 'assistant')"
                .to_owned(),
        ];
        // OpenCode 2 records a compaction's spend on its compaction message.
        if table == "session_message" {
            filter.push("type IN ('assistant', 'compaction')".into());
        }
        if time != "NULL" {
            filter.push("time_created >= ?1".into());
        }
        // Projected in SQLite: message bodies and diffs can be huge.
        let mut statement = db.prepare(&format!(
            "SELECT id, session_id, {time}, {seq}, json_object(
               'tokens', data -> '$.tokens', 'cost', data -> '$.cost',
               'model', data -> '$.model', 'modelID', data -> '$.modelID',
               'providerID', data -> '$.providerID', 'time', data -> '$.time',
               'id', data -> '$.id', 'sessionID', data -> '$.sessionID')
             FROM {table} WHERE {} ORDER BY rowid",
            filter.join(" AND ")
        ))?;
        let params: &[i64] = if time == "NULL" { &[] } else { &[since] };
        let mut rows = statement.query(rusqlite::params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            let text = |ix| row.get::<_, String>(ix).ok();
            let Some(record) = text(4).and_then(|data| {
                parse_opencode(
                    &data,
                    text(0).as_deref(),
                    text(1).as_deref(),
                    row.get::<_, i64>(2).ok(),
                )
            }) else {
                continue;
            };
            if let Ok(seq) = row.get::<_, i64>(3) {
                // A fork copies its parent's messages under new ids, keeping
                // their position and time: name each copy by its original.
                let mut session = record.session.as_str();
                let mut visited = HashSet::new();
                while let Some(fork) = forks.get(session)
                    && seq <= fork.last_copied
                    && record.time < fork.created
                    && visited.insert(session)
                {
                    session = &fork.parent;
                }
                if !originals.insert((session.to_owned(), seq)) {
                    continue;
                }
            }
            if record.time >= since {
                records.push(record);
            }
        }
    }
    Ok(records)
}

// Antigravity ------------------------------------------------------------

#[derive(Clone, Copy)]
enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

/// One protobuf message by field number. `None` for broken input.
#[derive(Default)]
struct Message<'a>(HashMap<u64, Vec<Field<'a>>>);

fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 127) << shift;
        if byte < 128 {
            return Some(value);
        }
    }
    None
}

impl<'a> Message<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut fields: HashMap<u64, Vec<Field<'a>>> = HashMap::new();
        let mut at = 0;
        while at < bytes.len() {
            let tag = varint(bytes, &mut at)?;
            let (number, wire) = (tag / 8, tag % 8);
            if number == 0 {
                return None;
            }
            let value = match wire {
                0 => Field::Number(varint(bytes, &mut at)?),
                1 | 2 | 5 => {
                    let length = match wire {
                        2 => usize::try_from(varint(bytes, &mut at)?).ok()?,
                        1 => 8,
                        _ => 4,
                    };
                    let end = at.checked_add(length)?;
                    let slice = bytes.get(at..end)?;
                    at = end;
                    if wire != 2 {
                        continue;
                    }
                    Field::Bytes(slice)
                }
                _ => return None,
            };
            fields.entry(number).or_default().push(value);
        }
        Some(Self(fields))
    }

    fn number(&self, key: u64) -> u64 {
        match self.0.get(&key).and_then(|v| v.first()) {
            Some(Field::Number(n)) => *n,
            _ => 0,
        }
    }

    fn bytes(&self, key: u64) -> Option<&'a [u8]> {
        match self.0.get(&key).and_then(|v| v.first()) {
            Some(Field::Bytes(b)) => Some(b),
            _ => None,
        }
    }

    fn all(&self, key: u64) -> impl Iterator<Item = &'a [u8]> {
        self.0
            .get(&key)
            .into_iter()
            .flatten()
            .filter_map(|field| match field {
                Field::Bytes(b) => Some(*b),
                Field::Number(_) => None,
            })
    }

    /// The nested message, empty when absent or broken.
    fn nested(&self, key: u64) -> Message<'a> {
        self.bytes(key).and_then(Message::parse).unwrap_or_default()
    }

    fn text(&self, key: u64) -> &'a str {
        self.bytes(key)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or_default()
            .trim()
    }

    fn time(&self) -> Option<i64> {
        let seconds = i64::try_from(self.number(1)).ok().filter(|s| *s > 0)?;
        seconds
            .checked_mul(1000)?
            .checked_add(i64::try_from(self.number(2) / 1_000_000).ok()?)
    }
}

/// Model ids Antigravity records without a name.
const MODEL_IDS: &[(u64, &str)] = &[
    (246, "gemini-2.5-pro"),
    (312, "gemini-2.5-flash"),
    (313, "gemini-2.5-flash-thinking"),
    (329, "gemini-2.5-flash-thinking"),
    (330, "gemini-2.5-flash-lite"),
    (281, "claude-sonnet-4"),
    (282, "claude-sonnet-4"),
    (290, "claude-opus-4"),
    (291, "claude-opus-4"),
    (333, "claude-sonnet-4-5"),
    (334, "claude-sonnet-4-5"),
    (340, "claude-haiku-4-5"),
    (341, "claude-haiku-4-5"),
    (342, "gpt-oss-120b-medium"),
    (1026, "claude-opus-4-6"),
    (1035, "claude-sonnet-4-6"),
    (1016, "gemini-3.1-pro"),
    (1036, "gemini-3.1-pro"),
    (1037, "gemini-3.1-pro"),
    (1018, "gemini-3-flash-preview"),
    (1084, "gemini-3-flash-preview"),
    (1047, "gemini-3-flash-preview"),
    (1020, "gemini-3.5-flash-medium"),
    (1021, "gemini-3.1-flash-image"),
    (1050, "gemini-3.1-flash-lite"),
    (1071, "gemini-3.6-flash-high"),
    (1072, "gemini-3.6-flash-medium"),
    (1073, "gemini-3.6-flash-low"),
    (1132, "gemini-3.5-flash-high"),
    (1133, "gemini-3.5-flash-high"),
    (1187, "gemini-3.5-flash-extra-low"),
    (1196, "gemini-3.6-flash"),
    (1266, "gemini-3.6-flash"),
    (1298, "gemini-3.7-flash-high"),
    (1299, "gemini-3.7-flash-medium"),
    (1300, "gemini-3.7-flash-low"),
    (1301, "gemini-3.7-flash-tiered"),
    (1318, "gemini-3.8-flash-high"),
    (1319, "gemini-3.8-flash-medium"),
    (1320, "gemini-3.8-flash-low"),
    (1322, "gemini-3.8-flash-tiered"),
    (1402, "claude-opus-5-5"),
    (1417, "gemini-4-argon"),
    (1418, "gemini-4-argon"),
    (1419, "gemini-4-argon"),
    (1427, "gemini-4-carbon"),
    (1437, "gemini-4-carbon"),
    (1525, "gemini-4-hydrogen"),
    (1526, "gemini-4-hydrogen"),
    (1527, "gemini-4-hydrogen"),
    (1532, "gemini-4-neon"),
    (1533, "gemini-4-neon"),
    (1537, "gemini-pro-orchestrator-neon"),
    (1667, "gemini-pro-orchestrator"),
    (1669, "gemini-4-hydrogen-orchestrator"),
    (1681, "gemini-pro-orchestrator-argon"),
];

/// `Claude 4.5 Sonnet (Thinking)` → `claude-sonnet-4-5-thinking`.
fn model_name(name: &str) -> String {
    let mut name = name.trim().to_lowercase();
    if let Some(open) = name.rfind('(')
        && name.ends_with(')')
    {
        name = format!(
            "{}-{}",
            name[..open].trim_end(),
            &name[open + 1..name.len() - 1]
        );
    }
    let mut name = name.split_whitespace().collect::<Vec<_>>().join("-");
    if name.starts_with("claude-") {
        let parts: Vec<&str> = name.split('-').collect();
        if parts.len() >= 3
            && parts[1].starts_with(|c: char| c.is_ascii_digit())
            && matches!(parts[2], "sonnet" | "opus" | "haiku")
        {
            let mut parts = parts;
            parts.swap(1, 2);
            name = parts.join("-");
        }
        name = name.replace('.', "-");
    }
    name
}

fn is_concrete(model: &str) -> bool {
    let digit_after = |prefix: &str| {
        model
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let alias = matches!(
        model,
        "gemini-3-flash-a"
            | "gemini-3-flash-b"
            | "gemini-3-flash-agent"
            | "gemini-3-flash-agent-a"
            | "gemini-3-flash-agent-b"
    );
    !alias
        && (digit_after("gemini-")
            || digit_after("claude-sonnet-")
            || digit_after("claude-opus-")
            || digit_after("claude-haiku-")
            || model.starts_with("gpt-"))
}

struct Usage {
    tokens: Tokens,
    model_id: u64,
    keys: Vec<String>,
}

struct Metadata {
    model: String,
    model_id: u64,
    time: Option<i64>,
    usages: Vec<Usage>,
}

fn usage(message: &Message) -> Usage {
    let output = message
        .number(3)
        .max(message.number(9).saturating_add(message.number(10)));
    Usage {
        tokens: Tokens {
            input: message.number(2),
            cached: message.number(5),
            cache_write: message.number(4),
            output,
            reasoning: message.number(9).min(output),
        },
        model_id: message.number(1),
        keys: [11, 12, 7]
            .into_iter()
            .filter_map(|key| {
                let id = message.text(key);
                (!id.is_empty()).then(|| format!("antigravity:{key}:{id}"))
            })
            .collect(),
    }
}

/// One `gen_metadata.data` blob (`step = false`) or `steps.metadata` blob.
fn metadata(bytes: &[u8], step: bool) -> Option<Metadata> {
    let root = Message::parse(bytes)?;
    if !step && root.bytes(1).is_none() {
        return None;
    }
    let data = if step { root } else { root.nested(1) };
    let nested_model = data.nested(24);
    let model = if step { &nested_model } else { &data };
    let primary = data
        .bytes(if step { 9 } else { 4 })
        .map(|bytes| Message::parse(bytes).map(|m| usage(&m)))
        .unwrap_or(None);
    let primary_id = primary.as_ref().map_or(0, |u| u.model_id);
    let mut usages: Vec<Usage> = primary.into_iter().collect();
    // Retries are billed too.
    for retry in data.all(if step { 28 } else { 17 }) {
        if let Some(bytes) = Message::parse(retry)?.bytes(2) {
            usages.push(usage(&Message::parse(bytes)?));
        }
    }
    let names: Vec<String> = [if step { 12 } else { 19 }, if step { 8 } else { 21 }]
        .into_iter()
        .map(|key| model_name(model.text(key)))
        .collect();
    let name = names
        .iter()
        .find(|n| is_concrete(n))
        .or_else(|| {
            names
                .iter()
                .find(|n| !n.is_empty() && !n.starts_with("model-") && !n.starts_with("model_"))
        })
        .cloned()
        .unwrap_or_default();
    let model_id = match model.number(if step { 1 } else { 3 }) {
        0 => primary_id,
        id => id,
    };
    let time = if step {
        data.nested(8).time().or_else(|| data.nested(1).time())
    } else {
        data.nested(9).nested(4).time()
    };
    Some(Metadata {
        model: name,
        model_id,
        time,
        usages,
    })
}

/// Blobs larger than this are not conversation metadata.
const MAX_BLOB: i64 = 8 * 1024 * 1024;

fn rows(
    db: &Connection,
    table: &str,
    column: &str,
    broken: &mut usize,
) -> rusqlite::Result<Vec<(i64, Metadata)>> {
    let mut statement = db.prepare(&format!(
        "SELECT idx, {column} FROM {table}
         WHERE typeof({column}) = 'blob' AND length({column}) <= {MAX_BLOB} ORDER BY idx, rowid"
    ))?;
    let mut rows = statement.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let parsed = row
            .get::<_, i64>(0)
            .ok()
            .zip(row.get_ref(1)?.as_blob().ok())
            .and_then(|(idx, blob)| Some((idx, metadata(blob, table == "steps")?)));
        match parsed {
            Some(entry) => out.push(entry),
            None => *broken += 1,
        }
    }
    Ok(out)
}

pub(super) struct Conversation {
    pub records: Vec<Record>,
    pub broken: usize,
}

/// One conversation database. `None` for a database that is not one, such as
/// the CLI's summary index.
pub(super) fn read_antigravity(
    path: &Path,
    fallback_time: i64,
) -> rusqlite::Result<Option<Conversation>> {
    let db = open(path)?;
    let db = db.unchecked_transaction()?;
    let tables = tables(&db)?;
    if !tables.contains("gen_metadata") && !tables.contains("steps") {
        return Ok(None);
    }
    let mut broken = 0;
    let generations = if tables.contains("gen_metadata") {
        rows(&db, "gen_metadata", "data", &mut broken)?
    } else {
        Vec::new()
    };
    let steps = if tables.contains("steps") {
        rows(&db, "steps", "metadata", &mut broken)?
    } else {
        Vec::new()
    };
    let mut trajectory = None;
    if tables.contains("trajectory_metadata_blob") {
        let mut statement = db.prepare("SELECT data FROM trajectory_metadata_blob")?;
        let mut blobs = statement.query([])?;
        while let Some(row) = blobs.next()? {
            trajectory = trajectory.or_else(|| {
                let blob = row.get_ref(0).ok()?.as_blob().ok()?;
                Message::parse(blob)?.nested(2).time()
            });
        }
    }
    let session = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Some(Conversation {
        records: antigravity_records(&session, &generations, &steps, trajectory, fallback_time),
        broken,
    }))
}

fn antigravity_records(
    session: &str,
    generations: &[(i64, Metadata)],
    steps: &[(i64, Metadata)],
    trajectory: Option<i64>,
    fallback_time: i64,
) -> Vec<Record> {
    // Names learned from rows that have one; `None` once two disagree.
    let mut learned: HashMap<u64, Option<&str>> = HashMap::new();
    for (_, entry) in generations.iter().chain(steps) {
        if entry.model_id > 0 && is_concrete(&entry.model) {
            let known = learned.entry(entry.model_id).or_insert(Some(&entry.model));
            let price = |m: &str| {
                pricing::rate_model(UsageProvider::Antigravity, m).unwrap_or_else(|| m.to_owned())
            };
            if known.is_some_and(|known| price(known) != price(&entry.model)) {
                *known = None;
            }
        }
    }
    let generation_by_idx: HashMap<i64, &Metadata> =
        generations.iter().map(|(idx, m)| (*idx, m)).collect();
    let mut records = Vec::new();
    for (source, entries) in [("step", steps), ("generation", generations)] {
        for (position, (idx, entry)) in entries.iter().enumerate() {
            for (n, usage) in entry.usages.iter().enumerate() {
                if usage.tokens.total() == 0 {
                    continue;
                }
                let id = match usage.model_id {
                    0 => entry.model_id,
                    id => id,
                };
                // A retry can use another model than the step around it.
                let matches = |m: &Metadata| id == 0 || m.model_id == id;
                let generation = generation_by_idx.get(idx).filter(|_| source == "step");
                let own = if matches(entry) && !entry.model.is_empty() {
                    entry.model.as_str()
                } else {
                    generation
                        .filter(|g| matches(g))
                        .map_or("", |g| g.model.as_str())
                };
                let model = Some(own)
                    .filter(|m| is_concrete(m))
                    .or_else(|| learned.get(&id).copied().flatten())
                    .or_else(|| {
                        // Not when the database disagrees about this id.
                        MODEL_IDS
                            .iter()
                            .find(|(known, _)| *known == id && learned.get(&id) != Some(&None))
                            .map(|(_, name)| *name)
                    })
                    .or_else(|| Some(own).filter(|m| !m.is_empty()))
                    .map_or_else(
                        || match id {
                            0 => "antigravity-unknown".to_owned(),
                            id => format!("antigravity-model-{id}"),
                        },
                        str::to_owned,
                    );
                let mut keys = usage.keys.iter().cloned();
                records.push(Record {
                    rate_model: pricing::rate_model(UsageProvider::Antigravity, &model),
                    model,
                    session: session.to_owned(),
                    tokens: usage.tokens,
                    key: Some(keys.next().unwrap_or_else(|| {
                        format!("antigravity:{session}:{source}:{position}:{n}")
                    })),
                    alt_keys: keys.collect(),
                    ..Record::empty(
                        UsageProvider::Antigravity,
                        entry.time.or(trajectory).unwrap_or(fallback_time),
                    )
                });
            }
        }
    }
    records
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Encodes protobuf fields, for synthetic fixtures.
    pub(crate) fn number(field: u64, value: u64) -> Vec<u8> {
        let mut out = varint_bytes(field << 3);
        out.extend(varint_bytes(value));
        out
    }

    pub(crate) fn bytes(field: u64, value: &[u8]) -> Vec<u8> {
        let mut out = varint_bytes(field << 3 | 2);
        out.extend(varint_bytes(value.len() as u64));
        out.extend_from_slice(value);
        out
    }

    fn varint_bytes(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 128 {
            out.push((value & 127) as u8 | 128);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    #[test]
    fn antigravity_steps_and_generations_name_one_response() {
        let usage = [
            number(2, 10),
            number(5, 4),
            number(9, 3),
            number(10, 2),
            bytes(11, b"resp-1"),
        ]
        .concat();
        let time = bytes(8, &number(1, 1_700_000_000));
        let step = [
            bytes(9, &usage),
            time,
            bytes(
                24,
                &[number(1, 1298), bytes(12, b"Gemini 3.7 Flash (High)")].concat(),
            ),
        ]
        .concat();
        let generation = bytes(1, &[bytes(4, &usage), number(3, 1298)].concat());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE steps(idx INTEGER, metadata BLOB);
             CREATE TABLE gen_metadata(idx INTEGER, data BLOB);",
        )
        .unwrap();
        db.execute("INSERT INTO steps VALUES (0, ?1)", [&step])
            .unwrap();
        db.execute("INSERT INTO gen_metadata VALUES (0, ?1)", [&generation])
            .unwrap();
        db.execute("INSERT INTO gen_metadata VALUES (1, x'ff')", [])
            .unwrap();
        drop(db);

        let read = read_antigravity(&path, 5).unwrap().unwrap();
        assert_eq!(read.broken, 1);
        assert_eq!(read.records.len(), 2);
        assert_eq!(read.records[0].key, read.records[1].key);
        assert_eq!(read.records[0].model, "gemini-3.7-flash-high");
        assert_eq!(
            read.records[0].rate_model.as_deref(),
            Some("gemini-3.7-flash")
        );
        assert_eq!(read.records[0].tokens.output, 5);
        assert_eq!(read.records[0].tokens.reasoning, 3);
        assert_eq!(read.records[0].time, 1_700_000_000_000);
        // The generation has no time of its own: it takes the file's.
        assert_eq!(read.records[1].time, 5);
        assert_eq!(
            model_name("Claude 4.5 Sonnet (Thinking)"),
            "claude-sonnet-4-5-thinking"
        );
    }

    #[test]
    fn opencode_reads_assistant_rows_and_skips_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE message(id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
            INSERT INTO message VALUES ('a','s',10,'{"role":"assistant","modelID":"m-free",
              "providerID":"opencode","cost":0,"content":"SECRET",
              "tokens":{"input":1,"output":2,"reasoning":3,"cache":{"read":4,"write":5}}}');
            INSERT INTO message VALUES ('b','s',10,'{"role":"user","modelID":"m"}');
            INSERT INTO message VALUES ('c','s',10,'not json');
            INSERT INTO message VALUES ('d','s',1,'{"modelID":"m","tokens":{"input":9}}');"#,
        )
        .unwrap();
        drop(db);
        let records = read_opencode(&path, 5).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].tokens.output, 5);
        assert_eq!(records[0].cost, Some(0.));
        assert_eq!(records[0].key.as_deref(), Some("opencode:a"));
        assert!(!format!("{records:?}").contains("SECRET"));
    }
}
