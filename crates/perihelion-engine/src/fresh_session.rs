//! `/clear`: the next message of a chat starts a fresh agent session. The chat keeps what was
//! said above a "New session" divider; the agent is told none of it.

use std::collections::HashMap;
use std::sync::{MutexGuard, PoisonError};

use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, ProviderSessionId, Run, RunStatus, ThreadId,
};
use serde_json::json;

use crate::engine::Engine;
use crate::error::Result;

/// The `detail.kind` of the divider's [`ItemKind::HandoffMarker`].
const DIVIDER: &str = "new_session";

fn armed_key(thread_id: &ThreadId) -> String {
    format!("fresh_armed:{thread_id}")
}

/// Whether `item` is the divider a fresh session starts below.
pub fn is_new_session(item: &Item) -> bool {
    item.kind == ItemKind::HandoffMarker
        && item
            .detail
            .as_ref()
            .and_then(|detail| detail["kind"].as_str())
            == Some(DIVIDER)
}

fn has_message(items: &[Item]) -> bool {
    items.iter().any(|item| {
        item.kind == ItemKind::UserMessage && item.run_status != Some(RunStatus::RolledBack)
    })
}

impl Engine {
    /// Arms a fresh session for the next message of `thread_id`. `false`, arming nothing, when
    /// nothing was said yet: the session is fresh already.
    pub fn arm_fresh_session(&self, thread_id: &ThreadId) -> Result<bool> {
        self.refuse_subagent(thread_id)?;
        if !has_message(&self.store().list_items(thread_id)?) {
            return Ok(false);
        }
        self.set_fresh_armed(thread_id, true)?;
        Ok(true)
    }

    fn fresh_armed(&self) -> MutexGuard<'_, HashMap<ThreadId, bool>> {
        (self.inner.fresh_armed.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    fn set_fresh_armed(&self, thread_id: &ThreadId, armed: bool) -> Result<()> {
        // Held over the write, so that memory and store agree.
        let mut known = self.fresh_armed();
        let value = if armed { "1" } else { "" };
        self.store().set_setting(&armed_key(thread_id), value)?;
        known.insert(thread_id.clone(), armed);
        Ok(())
    }

    /// Keeps the current session after all.
    pub fn disarm_fresh_session(&self, thread_id: &ThreadId) -> Result<()> {
        self.set_fresh_armed(thread_id, false)
    }

    pub fn fresh_session_armed(&self, thread_id: &ThreadId) -> bool {
        if let Some(armed) = self.fresh_armed().get(thread_id) {
            return *armed;
        }
        // One that can't be read now is asked for again.
        let Ok(armed) = self.store().get_setting(&armed_key(thread_id)) else {
            return false;
        };
        let armed = armed.as_deref() == Some("1");
        // One set since then is the newer one.
        *(self.fresh_armed().entry(thread_id.clone())).or_insert(armed)
    }

    /// Makes every session of `thread_id` forget its native session, so none is resumed.
    pub(crate) fn drop_native_sessions(&self, thread_id: &ThreadId) -> Result<()> {
        for mut session in self.store().list_sessions(thread_id)? {
            session.drop_native();
            self.store().upsert_session(&session)?;
        }
        Ok(())
    }

    /// Stores the divider in front of the message of `run`, and uses up the arm. A chat where
    /// nothing was said gets none. The caller calls this before it stores that message.
    pub(crate) fn divide_session(
        &self,
        run: &Run,
        session: &ProviderSessionId,
    ) -> Result<Option<Item>> {
        let store = self.store();
        let said = has_message(&store.list_items(&run.thread_id)?);
        let divider = said.then(|| Item {
            id: ItemId::generate(),
            thread_id: run.thread_id.clone(),
            run_id: Some(run.id.clone()),
            run_ordinal: run.ordinal,
            session_id: Some(session.clone()),
            kind: ItemKind::HandoffMarker,
            text: "New session".to_owned(),
            detail: Some(json!({ "kind": DIVIDER })),
            status: ItemStatus::Completed,
            run_status: Some(RunStatus::Running),
            created_at: run.started_at,
        });
        if let Some(divider) = &divider {
            store.insert_item(divider)?;
        }
        self.disarm_fresh_session(&run.thread_id)?;
        Ok(divider)
    }
}

#[cfg(test)]
mod tests {
    use perihelion_core::{ItemKind, RunStatus, ThreadId};

    use super::*;
    use crate::{AgentChoice, Isolation, TurnPlan, UserMessageContext};

    struct Chat {
        _tmp: tempfile::TempDir,
        engine: Engine,
        id: ThreadId,
        choice: AgentChoice,
    }

    fn chat() -> Chat {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(&repo).unwrap();
        perihelion_git::init_repository(&repo).unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&repo).unwrap();
        let id = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let choice = engine.agents().into_iter().find(|a| a.offline).unwrap();
        Chat {
            _tmp: tmp,
            engine,
            id,
            choice,
        }
    }

    /// One finished turn, with a native session as a live agent leaves it.
    fn turn(chat: &Chat, text: &str, fresh: bool) -> TurnPlan {
        let mut context = UserMessageContext::default();
        if fresh {
            context = context.with_fresh_session();
        }
        let plan = chat
            .engine
            .begin_turn_with_context(&chat.id, &chat.choice, text, true, context)
            .unwrap();
        let mut session = chat
            .engine
            .store()
            .get_session(&plan.session.id)
            .unwrap()
            .unwrap();
        session.native_session_id = Some(format!("native-{}", plan.run.ordinal));
        session.last_completed_run_ordinal = plan.run.ordinal;
        chat.engine.store().upsert_session(&session).unwrap();
        chat.engine
            .store()
            .finish_run(&plan.run.id, RunStatus::Completed, plan.run.started_at)
            .unwrap();
        chat.engine
            .store()
            .modify_thread(&chat.id, |thread| {
                thread.status = perihelion_core::ThreadStatus::Idle
            })
            .unwrap();
        plan
    }

    fn dividers(chat: &Chat) -> usize {
        let items = chat.engine.store().list_items(&chat.id).unwrap();
        items.iter().filter(|item| is_new_session(item)).count()
    }

    #[test]
    fn clearing_an_empty_chat_makes_no_divider() {
        let chat = chat();
        assert!(!chat.engine.arm_fresh_session(&chat.id).unwrap());
        assert!(!chat.engine.fresh_session_armed(&chat.id));
        turn(&chat, "hello", true);
        assert_eq!(dividers(&chat), 0);
    }

    #[test]
    fn the_next_message_starts_without_the_old_session_or_a_handover() {
        let chat = chat();
        turn(&chat, "the secret word is heron", false);
        assert!(chat.engine.arm_fresh_session(&chat.id).unwrap());
        assert!(chat.engine.fresh_session_armed(&chat.id));
        let plan = turn(&chat, "what did I say?", true);
        assert!(plan.needs_new_native_session);
        assert!(plan.session.native_session_id.is_none());
        assert!(plan.handoff.is_none());
        assert!(!plan.prompt_text.contains("heron"), "{}", plan.prompt_text);
        // The divider is stored once, above the message.
        assert_eq!(plan.new_items[0].text, "New session");
        assert_eq!(plan.new_items[1].id, plan.user_item.id);
        assert_eq!(dividers(&chat), 1);
        assert!(!chat.engine.fresh_session_armed(&chat.id));
        // Later turns go on from the new session and still leave the old words out.
        let next = chat
            .engine
            .begin_turn(&chat.id, &chat.choice, "again", false)
            .unwrap();
        assert!(!next.prompt_text.contains("heron"), "{}", next.prompt_text);
        assert!(next.prompt_text.contains("what did I say?"));
        assert_eq!(dividers(&chat), 1);
    }

    #[test]
    fn rewinding_past_the_divider_brings_the_earlier_session_back_as_history() {
        let chat = chat();
        turn(&chat, "the secret word is heron", false);
        let fresh = turn(&chat, "start over", true);
        let after = turn(&chat, "and then", false);

        // Below the divider: what was said since it stays the context.
        chat.engine
            .rewind_thread(&chat.id, &after.user_item.id, false)
            .unwrap();
        let plan = turn(&chat, "once more", false);
        assert!(plan.prompt_text.contains("start over"));
        assert!(!plan.prompt_text.contains("heron"), "{}", plan.prompt_text);

        // At the divider: it goes with its message, so the earlier talk counts again, told to
        // a new session.
        chat.engine
            .rewind_thread(&chat.id, &fresh.user_item.id, false)
            .unwrap();
        let plan = turn(&chat, "carry on", false);
        assert!(plan.needs_new_native_session);
        assert!(plan.prompt_text.contains("heron"), "{}", plan.prompt_text);
        let items = chat.engine.store().list_items(&chat.id).unwrap();
        assert!(!items.iter().any(|item| {
            item.kind == ItemKind::HandoffMarker
                && item.run_status != Some(RunStatus::RolledBack)
                && is_new_session(item)
        }));
    }

    #[test]
    fn a_fork_of_a_cleared_chat_leaves_the_old_words_behind() {
        let chat = chat();
        turn(&chat, "the secret word is heron", false);
        turn(&chat, "start over", true);
        let child = chat.engine.fork_thread(&chat.id, None, "child").unwrap();
        let plan = chat
            .engine
            .begin_turn(&child.id, &chat.choice, "hi", false)
            .unwrap();
        assert!(!plan.prompt_text.contains("heron"), "{}", plan.prompt_text);
    }

    #[test]
    fn the_arm_and_the_divider_outlive_a_restart() {
        let mut chat = chat();
        let data = chat._tmp.path().join("data");
        let db = chat._tmp.path().join("app.db");
        // The same chat over a database on disk.
        let engine = Engine::on_file(&data, &db).unwrap();
        let project = engine.add_project(&chat._tmp.path().join("app")).unwrap();
        chat.id = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        chat.engine = engine;
        turn(&chat, "the secret word is heron", false);
        chat.engine.arm_fresh_session(&chat.id).unwrap();

        chat.engine = Engine::on_file(&data, &db).unwrap();
        assert!(chat.engine.fresh_session_armed(&chat.id));
        let plan = turn(&chat, "what did I say?", true);
        assert!(plan.needs_new_native_session && plan.handoff.is_none());
        assert!(!plan.prompt_text.contains("heron"), "{}", plan.prompt_text);

        chat.engine = Engine::on_file(&data, &db).unwrap();
        assert!(!chat.engine.fresh_session_armed(&chat.id));
        assert_eq!(dividers(&chat), 1);
    }

    #[test]
    fn keeping_the_session_disarms() {
        let chat = chat();
        turn(&chat, "hello", false);
        chat.engine.arm_fresh_session(&chat.id).unwrap();
        chat.engine.disarm_fresh_session(&chat.id).unwrap();
        assert!(!chat.engine.fresh_session_armed(&chat.id));
    }
}
