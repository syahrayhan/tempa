//! Schema migrations, applied in order and tracked by `PRAGMA user_version`.
//!
//! Never edit a shipped migration: append a new entry instead.

/// Migration `n` (1-based) moves the database from `user_version = n - 1` to
/// `n`.
pub(crate) const MIGRATIONS: &[&str] = &[
    MIGRATION_1,
    MIGRATION_2,
    MIGRATION_3,
    MIGRATION_4,
    MIGRATION_5,
    MIGRATION_6,
    MIGRATION_7,
    MIGRATION_8,
    MIGRATION_9,
    MIGRATION_10,
];

const MIGRATION_1: &str = r#"
CREATE TABLE projects (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    root_path  TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE threads (
    id                  TEXT PRIMARY KEY,
    project_id          TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title               TEXT NOT NULL,
    worktree_path       TEXT,
    branch              TEXT,
    parent_thread_id    TEXT REFERENCES threads(id) ON DELETE SET NULL,
    forked_from_item_id TEXT,
    active_session_id   TEXT,
    status              TEXT NOT NULL,
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL
);
CREATE INDEX threads_by_project ON threads(project_id, updated_at DESC);
CREATE INDEX threads_by_parent ON threads(parent_thread_id);

CREATE TABLE provider_sessions (
    id                        TEXT PRIMARY KEY,
    thread_id                 TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    provider                  TEXT NOT NULL,
    model                     TEXT NOT NULL,
    native_session_id         TEXT,
    last_completed_run_ordinal INTEGER NOT NULL DEFAULT 0,
    context_window            INTEGER,
    used_tokens               INTEGER,
    created_at                INTEGER NOT NULL
);
CREATE INDEX provider_sessions_by_thread
    ON provider_sessions(thread_id, provider, model, created_at);

CREATE TABLE runs (
    id          TEXT PRIMARY KEY,
    thread_id   TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    ordinal     INTEGER NOT NULL,
    session_id  TEXT NOT NULL REFERENCES provider_sessions(id) ON DELETE CASCADE,
    status      TEXT NOT NULL,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    UNIQUE (thread_id, ordinal)
);
CREATE INDEX runs_by_session ON runs(session_id);

-- `seq` is the stable chronological tie-breaker and the FTS5 rowid; it must be
-- an INTEGER PRIMARY KEY so VACUUM never renumbers it.
CREATE TABLE items (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    id          TEXT NOT NULL UNIQUE,
    thread_id   TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    run_id      TEXT REFERENCES runs(id) ON DELETE SET NULL,
    run_ordinal INTEGER NOT NULL DEFAULT 0,
    session_id  TEXT REFERENCES provider_sessions(id) ON DELETE SET NULL,
    kind        TEXT NOT NULL,
    text        TEXT NOT NULL,
    detail      TEXT,
    status      TEXT NOT NULL,
    created_at  INTEGER NOT NULL
);
CREATE INDEX items_by_thread ON items(thread_id, created_at, seq);
CREATE INDEX items_by_thread_run ON items(thread_id, run_ordinal);
CREATE INDEX items_by_run ON items(run_id);
CREATE INDEX items_by_session ON items(session_id);

CREATE TABLE handoffs (
    id                TEXT PRIMARY KEY,
    thread_id         TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    to_session_id     TEXT NOT NULL REFERENCES provider_sessions(id) ON DELETE CASCADE,
    native_session_id TEXT,
    strategy          TEXT NOT NULL,
    covered_run_from  INTEGER NOT NULL,
    covered_run_to    INTEGER NOT NULL,
    item_ids          TEXT NOT NULL,
    omitted_item_ids  TEXT NOT NULL,
    status            TEXT NOT NULL,
    bytes             INTEGER NOT NULL,
    elapsed_micros    INTEGER NOT NULL,
    created_at        INTEGER NOT NULL
);
CREATE INDEX handoffs_by_thread ON handoffs(thread_id, created_at);
CREATE INDEX handoffs_by_target ON handoffs(to_session_id, native_session_id);

CREATE TABLE memories (
    seq               INTEGER PRIMARY KEY AUTOINCREMENT,
    id                TEXT NOT NULL UNIQUE,
    project_id        TEXT REFERENCES projects(id) ON DELETE CASCADE,
    scope             TEXT NOT NULL,
    branch            TEXT,
    text              TEXT NOT NULL,
    anchor_path       TEXT,
    anchor_symbol     TEXT,
    anchor_ast_hash   TEXT,
    freshness         TEXT NOT NULL,
    supersedes        TEXT REFERENCES memories(id) ON DELETE SET NULL,
    source_thread_id  TEXT REFERENCES threads(id) ON DELETE SET NULL,
    created_at        INTEGER NOT NULL,
    verified_at       INTEGER
);
CREATE INDEX memories_by_project ON memories(project_id, created_at);
CREATE INDEX memories_by_supersedes ON memories(supersedes);
CREATE INDEX memories_by_source_thread ON memories(source_thread_id);

CREATE TABLE kv (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE VIRTUAL TABLE items_fts USING fts5(
    text,
    content = 'items',
    content_rowid = 'seq',
    tokenize = 'porter unicode61'
);
CREATE TRIGGER items_fts_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, text) VALUES (new.seq, new.text);
END;
CREATE TRIGGER items_fts_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, text) VALUES ('delete', old.seq, old.text);
END;
CREATE TRIGGER items_fts_au AFTER UPDATE OF text ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, text) VALUES ('delete', old.seq, old.text);
    INSERT INTO items_fts(rowid, text) VALUES (new.seq, new.text);
END;

CREATE VIRTUAL TABLE memories_fts USING fts5(
    text,
    content = 'memories',
    content_rowid = 'seq',
    tokenize = 'porter unicode61'
);
CREATE TRIGGER memories_fts_ai AFTER INSERT ON memories BEGIN
    INSERT INTO memories_fts(rowid, text) VALUES (new.seq, new.text);
END;
CREATE TRIGGER memories_fts_ad AFTER DELETE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, text) VALUES ('delete', old.seq, old.text);
END;
CREATE TRIGGER memories_fts_au AFTER UPDATE OF text ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, text) VALUES ('delete', old.seq, old.text);
    INSERT INTO memories_fts(rowid, text) VALUES (new.seq, new.text);
END;
"#;

const MIGRATION_2: &str = r#"
CREATE TABLE item_bookmarks (
    item_id    TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
"#;

/// What each provider session has cost, when the agent reports it.
const MIGRATION_3: &str = r#"
ALTER TABLE provider_sessions ADD COLUMN cost_micros INTEGER;
ALTER TABLE provider_sessions ADD COLUMN native_cost_micros INTEGER;
ALTER TABLE provider_sessions ADD COLUMN cost_currency TEXT;
"#;

/// Old multi-account sessions do not say which account owned them. Keep their
/// transcript, cost and history but never restore them under a guessed identity.
const MIGRATION_4: &str = r#"
ALTER TABLE provider_sessions ADD COLUMN account_id TEXT;
UPDATE provider_sessions SET account_id = 'legacy:unknown'
WHERE provider IN ('claude-code','antigravity','codex','opencode','kiro','gemini','cursor','pi');
DROP INDEX provider_sessions_by_thread;
CREATE INDEX provider_sessions_by_thread
    ON provider_sessions(thread_id, provider, model, account_id, created_at);
"#;

/// Local, capped RGBA previews. Do not put these in item detail, FTS, replay
/// data or any file that can be picked for a new prompt.
const MIGRATION_5: &str = r#"
CREATE TABLE assistant_image_previews (
    item_id     TEXT NOT NULL PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    thread_id   TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    run_id      TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    session_id  TEXT NOT NULL REFERENCES provider_sessions(id) ON DELETE CASCADE,
    width       INTEGER NOT NULL CHECK (width BETWEEN 1 AND 512),
    height      INTEGER NOT NULL CHECK (height BETWEEN 1 AND 512),
    rgba        BLOB NOT NULL CHECK (typeof(rgba) = 'blob' AND length(rgba) = width * height * 4)
);
CREATE INDEX assistant_images_by_thread ON assistant_image_previews(thread_id);
"#;

/// Scheduled tasks, one JSON document each. `revision` counts the writes, so
/// two Perihelion processes on one data folder cannot both claim the same run.
const MIGRATION_6: &str = r#"
CREATE TABLE scheduled_tasks (
    id       TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    data     TEXT NOT NULL
);
"#;

/// Pages agents published into a chat. Beside `items`, so reading a chat's
/// history never loads them.
const MIGRATION_7: &str = r#"
CREATE TABLE html_pages (
    item_id TEXT NOT NULL PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    html    TEXT NOT NULL
);
"#;

/// Pictures tool calls returned, beside `items` like `html_pages`.
const MIGRATION_8: &str = r#"
CREATE TABLE tool_images (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    ix      INTEGER NOT NULL,
    mime    TEXT NOT NULL,
    bytes   BLOB NOT NULL,
    PRIMARY KEY (item_id, ix)
);
"#;

/// Which chats are an agent's own subagents, and how each stands.
const MIGRATION_9: &str = r#"
CREATE TABLE subagents (
    thread_id     TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    agent_session TEXT NOT NULL,
    description   TEXT,
    model         TEXT,
    status        TEXT NOT NULL,
    started_at    INTEGER NOT NULL,
    ended_at      INTEGER
);
"#;

/// Thread groups: named sets of chats listed together in the sidebar. A chat is
/// in at most one, and being in one changes neither its project nor its folder.
const MIGRATION_10: &str = r#"
CREATE TABLE thread_groups (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE thread_group_members (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    group_id  TEXT NOT NULL REFERENCES thread_groups(id) ON DELETE CASCADE,
    joined_at INTEGER NOT NULL
);
"#;
