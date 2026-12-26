//! "Delete old tool calls", as T3 Code: off unless switched on, and only while
//! the database holds more than 1 GiB. The caller goes chat by chat, so each
//! is one short transaction and the open chats can be left out.

use perihelion_core::TimestampMs;
use perihelion_store::{PruneChat, Pruned};
use serde::{Deserialize, Serialize};

use crate::{Engine, Result};

const PRUNE_OVER_BYTES: u64 = 1 << 30;
const HOUR_MS: i64 = 60 * 60_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const EVERY_MS: i64 = 6 * HOUR_MS;
/// A subagent's answer is in its parent, so its own steps age out first.
const SUBAGENT_IDLE_MS: i64 = 2 * DAY_MS;
const THREAD_IDLE_MS: i64 = 30 * DAY_MS;
/// Agents still look up output from just before a compaction for a while.
const COMPACTED_MS: i64 = 2 * DAY_MS;
const REPORT_KEY: &str = "tool_call_pruning_report";

/// What the last pass removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub finished_at: TimestampMs,
    pub tool_calls: u64,
    pub reasoning: u64,
    pub bytes_freed: u64,
}

/// A pass under way.
#[derive(Debug)]
pub struct PrunePass {
    pub chats: Vec<PruneChat>,
    used_before: u64,
    pub removed: Pruned,
}

impl Engine {
    pub fn last_tool_call_pruning(&self) -> Result<Option<PruneReport>> {
        let saved = self.store().get_setting(REPORT_KEY)?;
        Ok(saved.and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// A pass when one is due: the setting on, six hours since the last and a
    /// database over the limit.
    pub fn start_tool_call_pruning(&self, now: TimestampMs) -> Result<Option<PrunePass>> {
        self.start_tool_call_pruning_over(PRUNE_OVER_BYTES, now)
    }

    fn start_tool_call_pruning_over(
        &self,
        limit: u64,
        now: TimestampMs,
    ) -> Result<Option<PrunePass>> {
        if !self.settings()?.delete_old_tool_calls {
            return Ok(None);
        }
        let last = self.last_tool_call_pruning()?;
        if last.is_some_and(|last| now - last.finished_at < EVERY_MS) {
            return Ok(None);
        }
        let used_before = self.store().used_bytes()?;
        if used_before <= limit {
            return Ok(None);
        }
        Ok(Some(PrunePass {
            chats: self.store().prune_chats()?,
            used_before,
            removed: Pruned::default(),
        }))
    }

    /// Prunes one chat. `false` once the setting was switched off.
    pub fn prune_tool_calls(
        &self,
        chat: &PruneChat,
        removed: &mut Pruned,
        now: TimestampMs,
    ) -> Result<bool> {
        if !self.settings()?.delete_old_tool_calls {
            return Ok(false);
        }
        let idle = if chat.subagent {
            SUBAGENT_IDLE_MS
        } else {
            THREAD_IDLE_MS
        };
        let pruned = self
            .store()
            .prune_chat(&chat.id, now - idle, now - COMPACTED_MS)?;
        removed.tool_calls += pruned.tool_calls;
        removed.reasoning += pruned.reasoning;
        Ok(true)
    }

    pub fn finish_tool_call_pruning(
        &self,
        pass: PrunePass,
        now: TimestampMs,
    ) -> Result<PruneReport> {
        let report = PruneReport {
            finished_at: now,
            tool_calls: pass.removed.tool_calls,
            reasoning: pass.removed.reasoning,
            bytes_freed: pass.used_before.saturating_sub(self.store().used_bytes()?),
        };
        let json = serde_json::to_string(&report).unwrap_or_default();
        self.store().set_setting(REPORT_KEY, &json)?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use perihelion_core::{
        Item, ItemId, ItemKind, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId,
        RunStatus, ThreadId, now_ms,
    };
    use serde_json::json;

    use super::*;

    /// A chat with one run of each step kind, last changed `days` ago.
    fn chat(engine: &Engine, repo: &Path, days: i64, status: RunStatus) -> ThreadId {
        let project = engine.add_project(repo).unwrap();
        let mut thread = engine
            .create_thread(&project.id, "Chat", crate::Isolation::ProjectRoot)
            .unwrap();
        let store = engine.store();
        let session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
            provider: "claude-code".into(),
            account_id: None,
            model: "opus".into(),
            native_session_id: None,
            last_completed_run_ordinal: 1,
            context_window: None,
            used_tokens: None,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: 1,
        };
        store.upsert_session(&session).unwrap();
        let long = "x".repeat(8 * 1024);
        let add = |ordinal: u32, steps: &[(ItemKind, ItemStatus, &str, &str)]| {
            let run = Run {
                id: RunId::generate(),
                thread_id: thread.id.clone(),
                ordinal,
                session_id: session.id.clone(),
                status,
                started_at: 1,
                // Compacted yesterday.
                finished_at: Some(now_ms() - DAY_MS),
            };
            store.insert_run(&run).unwrap();
            for &(kind, status, text, output) in steps {
                let detail = json!({ "command": "ls", "output": output, "new_text": "kept" });
                store
                    .insert_item(&Item {
                        id: ItemId::generate(),
                        thread_id: thread.id.clone(),
                        run_id: Some(run.id.clone()),
                        run_ordinal: ordinal,
                        session_id: Some(session.id.clone()),
                        kind,
                        text: text.into(),
                        detail: Some(detail),
                        status,
                        run_status: None,
                        created_at: 1,
                    })
                    .unwrap();
            }
        };
        use ItemKind::{
            AssistantMessage, CommandExecution, FileChange, Reasoning, ToolCall, UserMessage,
        };
        use ItemStatus::{Completed, Failed};
        add(
            1,
            &[
                (UserMessage, Completed, "Fix it", ""),
                (Reasoning, Completed, "thinking", ""),
                (CommandExecution, Completed, "long", &long),
                (ToolCall, Completed, "short", "ok"),
                (CommandExecution, Failed, "failed", "boom"),
                (FileChange, Completed, "file", "diff"),
                (AssistantMessage, Completed, "Done", ""),
            ],
        );
        add(2, &[(UserMessage, Completed, "/compact", "")]);
        add(3, &[(CommandExecution, Completed, "after", &long)]);
        thread.updated_at = now_ms() - days * DAY_MS;
        store.update_thread(&thread).unwrap();
        thread.id
    }

    /// The step titles that still have their output, and how many rows there are.
    fn outputs(engine: &Engine, id: &ThreadId) -> (Vec<String>, usize) {
        let items = engine.store().list_items(id).unwrap();
        let kept = items
            .iter()
            .filter(|item| !matches!(item.kind, ItemKind::UserMessage))
            .filter(|item| {
                let detail = item.detail.as_ref().unwrap();
                detail["output"].as_str().is_some_and(|o| !o.is_empty())
            })
            .map(|item| item.text.clone())
            .collect();
        (kept, items.len())
    }

    #[test]
    fn old_steps_lose_their_payload_only_when_on_due_and_over_the_limit() {
        let data = tempfile::tempdir().unwrap();
        let repos: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let engine = Engine::open(data.path()).unwrap();
        let old = chat(&engine, repos[0].path(), 31, RunStatus::Completed);
        let recent = chat(&engine, repos[1].path(), 1, RunStatus::Completed);
        let running = chat(&engine, repos[2].path(), 31, RunStatus::Running);
        let now = now_ms() + 3 * DAY_MS;
        let start = |limit| engine.start_tool_call_pruning_over(limit, now).unwrap();

        assert!(start(0).is_none(), "off unless switched on");
        engine
            .update_settings(|s| s.delete_old_tool_calls = true)
            .unwrap();
        assert!(engine.start_tool_call_pruning(now).unwrap().is_none());
        assert!(start(u64::MAX).is_none(), "under the limit");

        let mut pass = start(0).unwrap();
        for chat in pass.chats.clone() {
            assert!(
                engine
                    .prune_tool_calls(&chat, &mut pass.removed, now_ms())
                    .unwrap()
            );
        }
        // The old chat: everything but the failed step and the file change.
        assert_eq!(outputs(&engine, &old).0, ["failed", "file"]);
        assert_eq!(outputs(&engine, &old).1, 8, "only the reasoning row goes");
        let kept = engine.store().list_items(&old).unwrap();
        let long = kept.iter().find(|item| item.text == "long").unwrap();
        assert_eq!(long.detail.as_ref().unwrap()["command"], "ls");
        // A chat in use: nothing, until its compaction is two days old.
        assert_eq!(outputs(&engine, &recent).1, 9);
        assert!(outputs(&engine, &running).0.contains(&"long".to_owned()));
        let compacted = engine.store().prune_chat(&recent, 0, now_ms()).unwrap();
        assert_eq!(compacted.tool_calls, 1);
        assert_eq!(
            outputs(&engine, &recent).0,
            ["short", "failed", "file", "after"]
        );

        let report = engine.finish_tool_call_pruning(pass, now).unwrap();
        assert_eq!((report.tool_calls, report.reasoning), (3, 1));
        assert_eq!(engine.last_tool_call_pruning().unwrap(), Some(report));
        assert!(start(0).is_none(), "six hours between passes");
    }
}
