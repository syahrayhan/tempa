//! Compacting an idle Claude chat with the agent's own `/compact`, as T3 Code
//! does: shortly before its prompt cache expires, or before the next message
//! once it has. ACP does not report the cache, so it is read from the
//! transcript Claude Code writes.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use perihelion_acp::AgentLaunch;
use perihelion_core::{ItemKind, RunStatus, ThreadId, TimestampMs};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AgentChoice, AppSettings, Engine, Result, TaskDestination};

/// The provider whose sessions can be compacted this way.
const CLAUDE: &str = "claude-code";
/// Below this a cold re-read is cheap: compacting would mostly lose context.
pub const IDLE_COMPACTION_MIN_TOKENS: u32 = 200_000;
/// How long before the cache expires `/compact` is sent.
const LEAD_MS: i64 = 2 * 60_000;
/// How long after a turn the cache counts as cold when its lifetime is unknown.
const UNKNOWN_CACHE_MS: i64 = 70 * 60_000;
/// Enough of a transcript's end to hold its last request.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// The message that compacts.
pub const COMPACT_COMMAND: &str = "/compact";
/// Where the user message of an automatic compaction says why it was sent.
pub const IDLE_COMPACTION_DETAIL_KEY: &str = "idle_compaction";

/// When to compact an idle Claude chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IdleCompaction {
    #[default]
    OnReturn,
    BeforeCacheExpires,
    Off,
}

impl IdleCompaction {
    pub const ALL: [Self; 3] = [Self::OnReturn, Self::BeforeCacheExpires, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::OnReturn => "When you return",
            Self::BeforeCacheExpires => "Before the cache expires (beta)",
            Self::Off => "Never",
        }
    }
}

/// The mode of the account `scope`: its own, else the one for every account.
pub fn idle_compaction_for(settings: &AppSettings, scope: &str) -> IdleCompaction {
    let own = settings.account_idle_compaction.get(scope);
    own.copied().unwrap_or(settings.idle_compaction)
}

/// An idle Claude chat large enough to be worth compacting.
#[derive(Clone, Debug, PartialEq)]
pub struct IdleClaudeChat {
    /// The run that ended last: a chat compacts once per run.
    pub run: u32,
    pub finished_at: TimestampMs,
    pub used_tokens: u32,
    pub model: String,
    /// The account it runs on.
    pub scope: String,
    pub native_session_id: String,
}

/// What is to be done with an idle chat now.
#[derive(Clone, Debug, PartialEq)]
pub struct IdleCheck {
    pub chat: IdleClaudeChat,
    /// `/compact` goes now, while the cache is warm.
    pub due: bool,
    /// The cache is gone: the next message is offered a compaction first.
    pub cold: bool,
}

/// The `CLAUDE_CONFIG_DIR` an agent started with `launch` uses.
pub fn claude_config_dir(launch: &AgentLaunch) -> Option<PathBuf> {
    const VAR: &str = "CLAUDE_CONFIG_DIR";
    let own = launch.env.iter().find(|(name, _)| name == VAR);
    let inherited = || {
        let removed = launch.env_remove.iter().any(|name| name == VAR);
        std::env::var_os(VAR).filter(|dir| !removed && !dir.is_empty())
    };
    own.map(|(_, dir)| PathBuf::from(dir))
        .or_else(|| inherited().map(PathBuf::from))
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".claude")))
}

impl Engine {
    /// Whether `thread_id` is due or offered a compaction at `now`. `None`
    /// when it is not a candidate or compaction is off for its account.
    /// `config_dirs` names each account's `CLAUDE_CONFIG_DIR` by its scope.
    pub fn check_idle_compaction(
        &self,
        thread_id: &ThreadId,
        config_dirs: &BTreeMap<String, PathBuf>,
        now: TimestampMs,
    ) -> Result<Option<IdleCheck>> {
        let Some(chat) = self.idle_claude_chat(thread_id)? else {
            return Ok(None);
        };
        let mode = idle_compaction_for(&self.settings()?, &chat.scope);
        let Some(config_dir) = config_dirs.get(&chat.scope) else {
            return Ok(None);
        };
        if mode == IdleCompaction::Off {
            return Ok(None);
        }
        let expires = claude_cache_expiry(config_dir, &chat.native_session_id);
        let next_run = self.next_task_run_in_chat(thread_id, chat.run)?;
        Ok(Some(IdleCheck {
            due: compaction_due(mode, expires, next_run, now),
            cold: cache_is_cold(expires, chat.finished_at, now),
            chat,
        }))
    }

    /// Whether `/compact` sent with `choice` would be the whole prompt. A
    /// pending merge-back or `/clear` belongs to the user's next message, and
    /// a session that has not seen the last turn gets history first.
    pub(crate) fn compaction_goes_alone(
        &self,
        thread_id: &ThreadId,
        choice: &AgentChoice,
    ) -> Result<bool> {
        if self.merge_back_pending(thread_id)? || self.fresh_session_armed(thread_id) {
            return Ok(false);
        }
        let store = self.store();
        let Some(run) = store.latest_run(thread_id)? else {
            return Ok(false);
        };
        let session = store.find_session(
            thread_id,
            &choice.provider,
            &choice.model,
            choice.account_id(),
        )?;
        Ok(session.is_some_and(|session| {
            session.native_session_id.is_some() && session.last_completed_run_ordinal >= run.ordinal
        }))
    }

    /// The latest turn of `chat` somebody asked for: its result stands, also
    /// after Perihelion compacted the idle chat.
    pub(crate) fn latest_asked_run(
        &self,
        chat: &ThreadId,
    ) -> perihelion_store::Result<Option<perihelion_core::Run>> {
        self.store()
            .latest_run_without(chat, IDLE_COMPACTION_DETAIL_KEY)
    }

    /// The chat as a candidate: a Claude session over the limit whose last
    /// turn completed and was not itself a compaction, with no merge-back or
    /// `/clear` waiting for the next message.
    pub fn idle_claude_chat(&self, thread_id: &ThreadId) -> Result<Option<IdleClaudeChat>> {
        let store = self.store();
        if self.merge_back_pending(thread_id)? || self.fresh_session_armed(thread_id) {
            return Ok(None);
        }
        let Some(thread) = store.get_thread(thread_id)? else {
            return Ok(None);
        };
        let Some(session) = thread
            .active_session_id
            .as_ref()
            .map(|id| store.get_session(id))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        let used_tokens = session.used_tokens.unwrap_or_default();
        if session.provider != CLAUDE || used_tokens < IDLE_COMPACTION_MIN_TOKENS {
            return Ok(None);
        }
        let Some(native_session_id) = session.native_session_id.clone() else {
            return Ok(None);
        };
        let Some(run) = store.latest_run(thread_id)? else {
            return Ok(None);
        };
        let Some(finished_at) = run.finished_at else {
            return Ok(None);
        };
        if run.status != RunStatus::Completed || run.session_id != session.id {
            return Ok(None);
        }
        let compacted = store.list_items(thread_id)?.iter().any(|item| {
            item.run_ordinal == run.ordinal
                && item.kind == ItemKind::UserMessage
                && item.text.trim().eq_ignore_ascii_case(COMPACT_COMMAND)
        });
        Ok((!compacted).then(|| IdleClaudeChat {
            run: run.ordinal,
            finished_at,
            used_tokens,
            scope: session.provider_scope(),
            model: session.model,
            native_session_id,
        }))
    }

    /// When the scheduled task that sent turn `run` fires again in this same
    /// session of the chat.
    pub fn next_task_run_in_chat(
        &self,
        thread_id: &ThreadId,
        run: u32,
    ) -> Result<Option<TimestampMs>> {
        let task = self.task_with_turn(thread_id, run)?;
        Ok(task
            .filter(|task| {
                task.enabled
                    && task.thread_id.as_ref() == Some(thread_id)
                    && !matches!(
                        task.destination,
                        TaskDestination::NewThread | TaskDestination::FreshSession
                    )
            })
            .and_then(|task| task.next_run_at))
    }
}

/// When the prompt cache of the session's last request expires. `None` when
/// the transcript does not say: a request served wholly from cache reports no
/// lifetime.
///
/// `config_dir` is the account's `CLAUDE_CONFIG_DIR`.
pub fn claude_cache_expiry(config_dir: &Path, session: &str) -> Option<TimestampMs> {
    // The id names a file, so it must be nothing else.
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if session.is_empty() || !session.chars().all(plain) {
        return None;
    }
    let file = format!("{session}.jsonl");
    let path: PathBuf = std::fs::read_dir(config_dir.join("projects"))
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path().join(&file)))
        .find(|path| path.is_file())?;
    expiry_in(&tail(&path)?)
}

fn tail(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    // A cut first line does not parse and is skipped.
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The cache lifetime starts with the request, which follows the line before
/// the answer's first one.
fn expiry_in(transcript: &str) -> Option<TimestampMs> {
    let mut before: Option<TimestampMs> = None;
    let mut answer: Option<(String, TimestampMs)> = None;
    let mut expiry = None;
    for line in transcript.lines() {
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // Subagents have caches of their own.
        if line["isSidechain"] == true {
            continue;
        }
        let time = line["timestamp"].as_str().and_then(millis);
        let usage = &line["message"]["usage"];
        if line["type"] == "assistant" && usage.is_object() {
            let id = line["message"]["id"].as_str().unwrap_or_default();
            if answer.as_ref().is_none_or(|(seen, _)| seen != id) {
                answer = before.or(time).map(|asked| (id.to_owned(), asked));
            }
            let written = |bucket: &str| {
                usage["cache_creation"][bucket]
                    .as_u64()
                    .is_some_and(|tokens| tokens > 0)
            };
            let lifetime = if written("ephemeral_1h_input_tokens") {
                Some(60 * 60_000)
            } else if written("ephemeral_5m_input_tokens") {
                Some(5 * 60_000)
            } else {
                None
            };
            expiry = lifetime.and_then(|ms| Some(answer.as_ref()?.1 + ms));
        }
        before = time.or(before);
    }
    expiry
}

fn millis(stamp: &str) -> Option<TimestampMs> {
    let time = time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339);
    i64::try_from(time.ok()?.unix_timestamp_nanos() / 1_000_000).ok()
}

/// Whether `/compact` goes now to keep the history cached. A scheduled run
/// that fires again after the cache expired compacts right away, while it is
/// warm; otherwise only "Before the cache expires" does, near the end.
pub fn compaction_due(
    mode: IdleCompaction,
    expires_at: Option<TimestampMs>,
    next_task_run: Option<TimestampMs>,
    now: TimestampMs,
) -> bool {
    let Some(end) = expires_at.filter(|end| mode != IdleCompaction::Off && now < *end) else {
        return false;
    };
    next_task_run.is_some_and(|next| next > end)
        || mode == IdleCompaction::BeforeCacheExpires && now >= end - LEAD_MS
}

/// Whether the cache is cold, so the next message would re-read everything.
pub fn cache_is_cold(
    expires_at: Option<TimestampMs>,
    finished_at: TimestampMs,
    now: TimestampMs,
) -> bool {
    now >= expires_at.unwrap_or(finished_at + UNKNOWN_CACHE_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: &str, stamp: &str, id: &str, bucket: &str) -> String {
        let usage = match bucket {
            "" => r#"{"cache_read_input_tokens":9}"#.to_owned(),
            bucket => format!(r#"{{"cache_creation":{{"{bucket}":7}}}}"#),
        };
        format!(
            r#"{{"type":"{kind}","timestamp":"2026-01-01T00:{stamp}Z","message":{{"id":"{id}","usage":{usage}}}}}"#
        )
    }

    #[test]
    fn the_cache_lives_from_the_request_for_the_reported_time() {
        let asked = millis("2026-01-01T00:01:00Z").unwrap();
        let user = line("user", "01:00", "", "");
        let hour = line("assistant", "02:00", "a", "ephemeral_1h_input_tokens");
        // A second block of the same answer does not move the start.
        let again = line("assistant", "03:00", "a", "ephemeral_1h_input_tokens");
        let transcript = [user.as_str(), &hour, &again, "{cut"].join("\n");
        assert_eq!(expiry_in(&transcript), Some(asked + 3_600_000));
        let five = line("assistant", "02:00", "b", "ephemeral_5m_input_tokens");
        assert_eq!(expiry_in(&format!("{user}\n{five}")), Some(asked + 300_000));
        // Served wholly from cache: unknown, not the earlier answer's.
        let cached = line("assistant", "04:00", "c", "");
        assert_eq!(expiry_in(&format!("{user}\n{five}\n{cached}")), None);
    }

    #[test]
    fn a_session_id_never_leaves_the_projects_folder() {
        let config = tempfile::tempdir().unwrap();
        let project = config.path().join("projects/repo");
        std::fs::create_dir_all(&project).unwrap();
        let answer = line("assistant", "02:00", "a", "ephemeral_1h_input_tokens");
        std::fs::write(project.join("abc-1.jsonl"), &answer).unwrap();
        std::fs::write(config.path().join("secret.jsonl"), &answer).unwrap();
        assert!(claude_cache_expiry(config.path(), "abc-1").is_some());
        assert_eq!(claude_cache_expiry(config.path(), "../secret"), None);
        assert_eq!(claude_cache_expiry(config.path(), "../../secret"), None);
    }

    #[test]
    fn it_goes_in_the_last_two_minutes_and_is_cold_after() {
        use IdleCompaction::{BeforeCacheExpires, Off, OnReturn};
        let due = |mode, next, now| compaction_due(mode, Some(600_000), next, now);
        assert!(!due(BeforeCacheExpires, None, 479_999));
        assert!(due(BeforeCacheExpires, None, 480_000));
        assert!(!due(BeforeCacheExpires, None, 600_000));
        assert!(!due(OnReturn, None, 480_000));
        // A task that comes back after the cache: at once, unless turned off.
        assert!(due(OnReturn, Some(600_001), 0));
        assert!(!due(OnReturn, Some(600_000), 0));
        assert!(!due(Off, Some(900_000), 0));
        assert!(!compaction_due(BeforeCacheExpires, None, None, 0));
        assert!(cache_is_cold(Some(10), 0, 10));
        assert!(!cache_is_cold(None, 0, UNKNOWN_CACHE_MS - 1));
        assert!(cache_is_cold(None, 0, UNKNOWN_CACHE_MS));
    }

    #[test]
    fn only_a_large_completed_claude_chat_that_was_not_just_compacted() {
        use perihelion_core::{
            Item, ItemId, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId,
        };

        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let mut thread = engine
            .create_thread(&project.id, "Chat", crate::Isolation::ProjectRoot)
            .unwrap();
        let store = engine.store();
        let mut session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
            provider: CLAUDE.into(),
            account_id: None,
            model: "opus".into(),
            native_session_id: Some("abc".into()),
            last_completed_run_ordinal: 1,
            context_window: Some(1_000_000),
            used_tokens: Some(IDLE_COMPACTION_MIN_TOKENS),
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: 1,
        };
        store.upsert_session(&session).unwrap();
        thread.active_session_id = Some(session.id.clone());
        store.update_thread(&thread).unwrap();
        let answer = |ordinal: u32, text: &str| {
            let run = Run {
                id: RunId::generate(),
                thread_id: thread.id.clone(),
                ordinal,
                session_id: session.id.clone(),
                status: RunStatus::Completed,
                started_at: 1,
                finished_at: Some(2),
            };
            store.insert_run(&run).unwrap();
            store
                .insert_item(&Item {
                    id: ItemId::generate(),
                    thread_id: thread.id.clone(),
                    run_id: Some(run.id),
                    run_ordinal: ordinal,
                    session_id: Some(session.id.clone()),
                    kind: ItemKind::UserMessage,
                    text: text.into(),
                    detail: None,
                    status: ItemStatus::Completed,
                    run_status: Some(RunStatus::Completed),
                    created_at: 1,
                })
                .unwrap();
        };
        let found = || engine.idle_claude_chat(&thread.id).unwrap();

        answer(1, "Fix it");
        assert_eq!(found().map(|chat| chat.run), Some(1));
        answer(2, " /Compact ");
        assert_eq!(found(), None, "one compaction for one idle time");
        answer(3, "More");
        assert_eq!(found().map(|chat| chat.run), Some(3));
        engine.set_merge_back_pending(&thread.id, true).unwrap();
        assert_eq!(found(), None, "the merge-back goes with the next message");
        engine.set_merge_back_pending(&thread.id, false).unwrap();
        assert!(engine.arm_fresh_session(&thread.id).unwrap());
        assert_eq!(found(), None, "/clear waits for the next message");
        engine.disarm_fresh_session(&thread.id).unwrap();
        assert_eq!(found().map(|chat| chat.run), Some(3));
        session.used_tokens = Some(IDLE_COMPACTION_MIN_TOKENS - 1);
        store.upsert_session(&session).unwrap();
        assert_eq!(found(), None, "small enough to re-read");
    }

    #[test]
    fn a_compaction_goes_alone_or_not_at_all() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        perihelion_git::init_repository(repo.path()).unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let id = engine
            .create_thread(&project.id, "t", crate::Isolation::ProjectRoot)
            .unwrap()
            .id;
        let choice = engine.agents().into_iter().find(|a| a.offline).unwrap();
        let other = AgentChoice {
            model: "another".into(),
            ..choice.clone()
        };
        let finish = |plan: crate::TurnPlan| {
            let store = engine.store();
            let mut session = store.get_session(&plan.session.id).unwrap().unwrap();
            session.native_session_id = Some("native".into());
            session.last_completed_run_ordinal = plan.run.ordinal;
            store.upsert_session(&session).unwrap();
            store
                .finish_run(&plan.run.id, RunStatus::Completed, plan.run.started_at)
                .unwrap();
            let idle = |thread: &mut perihelion_core::Thread| {
                thread.status = perihelion_core::ThreadStatus::Idle
            };
            store.modify_thread(&id, idle).unwrap();
        };
        let compact = |choice: &AgentChoice, alive: bool| {
            let context = crate::UserMessageContext::default()
                .with_idle_compaction(IdleCompaction::OnReturn)
                .as_agent_command();
            engine.begin_turn_with_context(&id, choice, COMPACT_COMMAND, alive, context)
        };
        let schema = serde_json::json!({"type": "object"});
        engine.expect_output(&id, &schema).unwrap();
        let first = engine.begin_turn(&id, &choice, "hello", true).unwrap();
        let output = serde_json::json!({"json": "{\"count\":3}"});
        let answer = engine.output_tool(&id, "submit_output", &output);
        assert!(answer.is_ok());
        finish(first);
        let rows = || engine.store().list_items(&id).unwrap().len();
        let before = rows();

        engine.set_merge_back_pending(&id, true).unwrap();
        assert!(compact(&choice, true).is_err(), "a merge-back waits");
        engine.set_merge_back_pending(&id, false).unwrap();
        engine.arm_fresh_session(&id).unwrap();
        assert!(compact(&choice, true).is_err(), "/clear is armed");
        engine.disarm_fresh_session(&id).unwrap();
        assert!(compact(&other, true).is_err(), "another model gets history");
        assert!(compact(&choice, false).is_err(), "so does a new session");
        assert_eq!(rows(), before, "a refusal writes nothing");

        let plan = compact(&choice, true).unwrap();
        assert_eq!(plan.prompt_text, COMPACT_COMMAND);
        assert!(plan.handoff.is_none());
        finish(plan);
        let output = engine.output_of(&id);
        assert_eq!(output.as_deref(), Some("{\"count\":3}"), "it still stands");
    }

    #[test]
    fn an_account_follows_the_default_until_it_has_its_own() {
        let mut settings = AppSettings::default();
        assert_eq!(
            idle_compaction_for(&settings, CLAUDE),
            IdleCompaction::OnReturn
        );
        settings.idle_compaction = IdleCompaction::Off;
        settings.account_idle_compaction.insert(
            "claude-code@work".into(),
            IdleCompaction::BeforeCacheExpires,
        );
        assert_eq!(idle_compaction_for(&settings, CLAUDE), IdleCompaction::Off);
        assert_eq!(
            idle_compaction_for(&settings, "claude-code@work"),
            IdleCompaction::BeforeCacheExpires
        );
    }
}
