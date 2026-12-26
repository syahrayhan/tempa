//! The agent's own subagents: each one is recorded into a chat of its own
//! under the chat that runs it, by the same recorder, from the events of its
//! own session. The parent's history has one row per subagent.

use std::collections::HashMap;

use perihelion_acp::{AgentEvent, ConfigOption, SubagentState};
use perihelion_core::{
    Item, ItemKind, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId, RunStatus,
    ThreadStatus, now_ms,
};
use perihelion_store::{Store, Subagent, SubagentStatus};
use serde_json::json;

use super::{ItemChange, TurnRecorder};
use crate::error::Result;
use crate::threads::Isolation;

/// Key of an item's detail that names the subagent's chat.
pub const SUBAGENT_DETAIL: &str = "subagent";
/// Key of an item's detail holding what the subagent told its parent.
pub const SUBAGENT_REPORT: &str = "report";

/// The subagents of one turn.
#[derive(Default)]
pub(super) struct Subagents {
    /// By the session the agent gave each.
    children: HashMap<String, Child>,
    /// Items of the subagents' own chats the last events changed.
    changes: Vec<ItemChange>,
    /// The sessions of the chats above this one, when it is a subagent's.
    above: Vec<String>,
}

struct Child {
    recorder: Box<TurnRecorder>,
    /// Its row in the parent's history.
    row: usize,
    name: String,
    status: SubagentStatus,
}

/// The session an event that adds to a history belongs to.
pub(super) fn event_session(event: &AgentEvent) -> Option<&str> {
    match event {
        AgentEvent::MessageChunk { session_id, .. }
        | AgentEvent::ThoughtChunk { session_id, .. }
        | AgentEvent::ToolCall { session_id, .. }
        | AgentEvent::ToolCallUpdate { session_id, .. }
        | AgentEvent::ToolImages { session_id, .. }
        | AgentEvent::AssistantImage { session_id, .. }
        | AgentEvent::Plan { session_id, .. }
        | AgentEvent::Usage { session_id, .. }
        | AgentEvent::ConfigOptionsUpdated { session_id, .. }
        | AgentEvent::PromptFinished { session_id, .. } => Some(session_id),
        _ => None,
    }
}

/// The model a subagent says it runs, by its name when it has one.
fn model_name(options: &[ConfigOption]) -> Option<String> {
    let option = options
        .iter()
        .find(|option| option.id == "model" || option.category.as_deref() == Some("model"))?;
    let chosen = option
        .options
        .iter()
        .find(|choice| choice.value == option.current_value);
    let name = chosen.map_or(&option.current_value, |choice| &choice.name);
    (!name.is_empty()).then(|| name.chars().take(100).collect())
}

impl TurnRecorder {
    /// Whether `session` is a subagent of this turn, or of one of its own.
    pub fn is_subagent(&self, session: &str) -> bool {
        self.subagents.children.contains_key(session)
            || self
                .subagents
                .children
                .values()
                .any(|child| child.recorder.is_subagent(session))
    }

    /// The name of the subagent that runs `session`.
    pub fn subagent_name(&self, session: &str) -> Option<&str> {
        match self.subagents.children.get(session) {
            Some(child) => Some(&child.name),
            None => self
                .subagents
                .children
                .values()
                .find_map(|child| child.recorder.subagent_name(session)),
        }
    }

    /// The items of the subagents' chats changed since the last call.
    pub fn take_subagent_changes(&mut self) -> Vec<ItemChange> {
        std::mem::take(&mut self.subagents.changes)
    }

    /// The direct subagent that is, or leads to, `session`.
    fn child_holding(&self, session: &str) -> Option<String> {
        if self.subagents.children.contains_key(session) {
            return Some(session.to_owned());
        }
        self.subagents
            .children
            .iter()
            .find(|(_, child)| child.recorder.is_subagent(session))
            .map(|(id, _)| id.clone())
    }

    /// Whether `session` is this chat's: the one its prompt went to, or the
    /// one the agent said it started.
    fn is_own(&self, session: &str) -> bool {
        !self.is_subagent(session)
            && (self
                .dispatched_native
                .as_deref()
                .is_none_or(|own| own == session)
                || self.session.native_session_id.as_deref() == Some(session))
    }

    /// Whether `session` is this chat's or one above it, so no subagent of it.
    fn in_line(&self, session: &str) -> bool {
        self.dispatched_native.as_deref() == Some(session)
            || self.session.native_session_id.as_deref() == Some(session)
            || self.subagents.above.iter().any(|above| above == session)
    }

    /// Whether the subagent that runs `session` is over.
    fn has_ended(&self, session: &str) -> bool {
        match self.subagents.children.get(session) {
            Some(child) => child.recorder.finished,
            None => self
                .subagents
                .children
                .values()
                .any(|child| child.recorder.has_ended(session)),
        }
    }

    /// Records an event that concerns a subagent. `None` when the event is
    /// this chat's own.
    pub(super) fn subagent_event(&mut self, event: &AgentEvent) -> Option<Vec<ItemChange>> {
        let mut changes = Vec::new();
        match event {
            AgentEvent::Subagent {
                session_id,
                subagent_id,
                title,
                description,
                state,
            } => {
                if self.is_own(session_id) {
                    if self.in_line(subagent_id) {
                        log::debug!("ignoring a subagent that names a chat above it");
                    } else if let Err(error) = self.update_subagent(
                        subagent_id,
                        title.as_deref(),
                        description.as_deref(),
                        state.as_ref(),
                        &mut changes,
                    ) {
                        log::warn!("could not record a subagent: {error}");
                    }
                } else if let Some(id) = self.child_holding(session_id) {
                    self.forward(&id, event);
                }
            }
            AgentEvent::SessionMessage {
                session_id,
                sender,
                recipient,
                text,
            } => {
                if self.is_own(session_id) {
                    if let Some(sender) = sender {
                        self.report(sender, text, &mut changes);
                    }
                } else if let Some(id) = self.child_holding(session_id) {
                    if id == *session_id && recipient.as_ref() == Some(session_id) {
                        self.tell(&id, text);
                    } else {
                        self.forward(&id, event);
                    }
                }
            }
            _ => {
                let session = event_session(event)?;
                if self.is_own(session) {
                    return None;
                }
                match self.child_holding(session) {
                    Some(id) => self.forward(&id, event),
                    // A subagent an earlier turn started may speak again; any
                    // other stranger must not write into this chat.
                    None => match self.stored_holder(session) {
                        Some(id) => match self.open_child(&id, None, &mut changes) {
                            Ok(()) => self.forward(&id, event),
                            Err(error) => log::warn!("could not record a subagent: {error}"),
                        },
                        None => log::debug!("ignoring an event of an unknown session"),
                    },
                }
            }
        }
        Some(changes)
    }

    fn stored_subagent(&self, session: &str) -> Option<Subagent> {
        self.engine
            .store()
            .subagent_of_session(&self.thread_id, session)
            .ok()
            .flatten()
    }

    /// The session of this chat's own subagent that is `session`, or that an
    /// earlier turn saw lead to it.
    fn stored_holder(&self, session: &str) -> Option<String> {
        fn leads_to(store: &Store, chat: &Subagent, session: &str) -> bool {
            chat.agent_session == session
                || store
                    .subagents_of(&chat.thread_id)
                    .unwrap_or_default()
                    .iter()
                    .any(|below| leads_to(store, below, session))
        }
        let store = self.engine.store();
        store
            .subagents_of(&self.thread_id)
            .ok()?
            .into_iter()
            .find(|child| leads_to(store, child, session))
            .map(|child| child.agent_session)
    }

    /// Hands an event to the subagent `id`, which keeps what it changed.
    fn forward(&mut self, id: &str, event: &AgentEvent) {
        let Some(child) = self.subagents.children.get_mut(id) else {
            return;
        };
        if let AgentEvent::ConfigOptionsUpdated {
            session_id,
            config_options,
        } = event
            && session_id == id
        {
            if let Some(model) = model_name(config_options) {
                child.recorder.update_session(|s| s.model = model.clone());
                self.save_status(id, None, Some(model));
            }
            return;
        }
        let mut changed = child.recorder.apply(event);
        changed.extend(child.recorder.take_subagent_changes());
        self.subagents.changes.extend(changed);
        // What one under it asked goes with its end.
        let asked = self.pending.len();
        self.pending
            .retain(|asked| !child.recorder.has_ended(&asked.session_id));
        if self.pending.len() < asked {
            self.restore_status();
        }
        // It goes on, so whatever it waited for is answered.
        if self.subagents.children[id].status == SubagentStatus::Waiting
            && event_session(event) == Some(id)
        {
            self.save_status(id, Some(SubagentStatus::Running), None);
        }
    }

    /// Notes that the subagent that runs `session` waits for the user. One
    /// that had ended goes on in its chat: it may ask without saying first.
    pub(super) fn subagent_waits(&mut self, session: &str, changes: &mut Vec<ItemChange>) {
        if self.is_own(session) {
            return;
        }
        // Or an earlier turn's.
        let Some(id) = self
            .child_holding(session)
            .or_else(|| self.stored_holder(session))
        else {
            return;
        };
        let child = self.subagents.children.get(&id);
        if child.is_none_or(|child| child.recorder.finished)
            && let Err(error) = self.open_child(&id, None, changes)
        {
            log::warn!("could not record a subagent: {error}");
            return;
        }
        if id == session {
            self.save_status(&id, Some(SubagentStatus::Waiting), None);
        } else if let Some(child) = self.subagents.children.get_mut(&id) {
            let mut own = Vec::new();
            child.recorder.subagent_waits(session, &mut own);
            own.extend(child.recorder.take_subagent_changes());
            self.subagents.changes.extend(own);
        }
    }

    /// Writes how the subagent `id` stands, or the model it runs.
    fn save_status(&mut self, id: &str, status: Option<SubagentStatus>, model: Option<String>) {
        let Some(child) = self.subagents.children.get_mut(id) else {
            return;
        };
        if let Some(status) = status {
            child.status = status;
        }
        let store = self.engine.store();
        let Ok(Some(mut record)) = store.subagent(&child.recorder.thread_id) else {
            return;
        };
        if let Some(status) = status {
            record.status = status;
            record.ended_at = (!status.is_live()).then(now_ms);
        }
        if model.is_some() {
            record.model = model;
        }
        if let Err(error) = store.save_subagent(&record) {
            log::warn!("could not keep a subagent's state: {error}");
        }
    }

    fn update_subagent(
        &mut self,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        state: Option<&SubagentState>,
        changes: &mut Vec<ItemChange>,
    ) -> Result<()> {
        let live = self
            .subagents
            .children
            .get(id)
            .is_some_and(|child| !child.recorder.is_finished());
        let wanted = matches!(
            state,
            Some(SubagentState::Running | SubagentState::RequiresAction)
        );
        if !self.subagents.children.contains_key(id) {
            // One that is new, or an earlier turn's that goes on.
            if wanted || self.stored_subagent(id).is_none() {
                self.open_child(id, title, changes)?;
            } else {
                return Ok(());
            }
        } else if !live && wanted {
            self.open_child(id, title, changes)?;
        }
        self.label_child(id, title, description, changes)?;
        match state {
            Some(SubagentState::Running) => {
                self.save_status(id, Some(SubagentStatus::Running), None)
            }
            Some(SubagentState::RequiresAction) => {
                self.save_status(id, Some(SubagentStatus::Waiting), None)
            }
            Some(SubagentState::Idle(reason)) => {
                let status = match reason.as_deref() {
                    Some("cancelled") => SubagentStatus::Stopped,
                    Some("error" | "refusal") => SubagentStatus::Failed,
                    _ => SubagentStatus::Completed,
                };
                self.end_child(id, status, changes);
            }
            Some(SubagentState::Unknown) => self.end_child(id, SubagentStatus::Ended, changes),
            None => {}
        }
        Ok(())
    }

    /// Starts recording the subagent `id`, in its own chat from an earlier
    /// turn when it has one, with a row for it in this history.
    fn open_child(
        &mut self,
        id: &str,
        title: Option<&str>,
        changes: &mut Vec<ItemChange>,
    ) -> Result<()> {
        let engine = self.engine.clone();
        let store = engine.store();
        let record = self.stored_subagent(id);
        let thread = match &record {
            Some(record) => engine.thread_of(&record.thread_id)?,
            None => {
                let parent = engine.thread_of(&self.thread_id)?;
                let title = title.unwrap_or("Subagent");
                engine.create_child_thread(&parent, title, Isolation::ProjectRoot)?
            }
        };
        let now = now_ms();
        let session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
            provider: self.session.provider.clone(),
            account_id: self.session.account_id.clone(),
            model: record
                .as_ref()
                .and_then(|r| r.model.clone())
                .unwrap_or_default(),
            native_session_id: None,
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            created_at: now,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
        };
        // Kept before the run, which names it.
        store.upsert_session(&session)?;
        let run = Run {
            id: RunId::generate(),
            thread_id: thread.id.clone(),
            ordinal: store.next_run_ordinal(&thread.id)?,
            session_id: session.id.clone(),
            status: RunStatus::Running,
            started_at: now,
            finished_at: None,
        };
        store.insert_run(&run)?;
        store.modify_thread(&thread.id, |thread| {
            thread.status = ThreadStatus::Running;
            thread.active_session_id = Some(session.id.clone());
            thread.updated_at = now;
        })?;
        store.save_subagent(&Subagent {
            thread_id: thread.id.clone(),
            agent_session: id.to_owned(),
            description: record.as_ref().and_then(|r| r.description.clone()),
            model: record.as_ref().and_then(|r| r.model.clone()),
            status: SubagentStatus::Running,
            started_at: record.as_ref().map_or(now, |r| r.started_at),
            ended_at: None,
        })?;
        let mut recorder = TurnRecorder::start(
            engine.clone(),
            thread.id.clone(),
            run,
            session,
            None,
            self.workdir.clone(),
            now,
        );
        recorder.dispatched_native = Some(id.to_owned());
        recorder.subagents.above = self
            .subagents
            .above
            .iter()
            .chain(&self.dispatched_native)
            .chain(&self.session.native_session_id)
            .cloned()
            .collect();
        self.close_streaming(changes);
        let item = self.new_item(
            ItemKind::ToolCall,
            format!("Subagent: {}", thread.title),
            Some(json!({ (SUBAGENT_DETAIL): thread.id.as_str() })),
            ItemStatus::InProgress,
        );
        let row = self.push(item, false, None);
        changes.push(self.change(row, true));
        self.subagents.children.insert(
            id.to_owned(),
            Child {
                recorder: Box::new(recorder),
                row,
                name: thread.title,
                status: SubagentStatus::Running,
            },
        );
        Ok(())
    }

    /// Takes the title and description the agent gives a subagent.
    fn label_child(
        &mut self,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        changes: &mut Vec<ItemChange>,
    ) -> Result<()> {
        let Some(child) = self.subagents.children.get_mut(id) else {
            return Ok(());
        };
        let store = self.engine.store();
        let thread = child.recorder.thread_id.clone();
        if let Some(description) = description
            && let Some(mut record) = store.subagent(&thread)?
        {
            record.description = Some(description.to_owned());
            store.save_subagent(&record)?;
        }
        let Some(title) = title.filter(|title| *title != child.name) else {
            return Ok(());
        };
        child.name = title.to_owned();
        let row = child.row;
        store.modify_thread(&thread, |thread| thread.title = title.to_owned())?;
        self.tracked[row].item.text = format!("Subagent: {title}");
        self.tracked[row].dirty = true;
        self.persist(row, true);
        changes.push(self.change(row, false));
        Ok(())
    }

    /// The prompt, or a later message, the subagent `id` was given.
    fn tell(&mut self, id: &str, text: &str) {
        let Some(child) = self.subagents.children.get_mut(id) else {
            return;
        };
        if child.recorder.finished {
            return;
        }
        let recorder = &mut child.recorder;
        let mut changes = Vec::new();
        recorder.close_streaming(&mut changes);
        let item: Item = recorder.new_item(
            ItemKind::UserMessage,
            text.to_owned(),
            None,
            ItemStatus::Completed,
        );
        let at = recorder.push(item, false, None);
        changes.push(recorder.change(at, true));
        self.subagents.changes.extend(changes);
    }

    /// What a subagent told this chat's agent, kept on its row.
    fn report(&mut self, sender: &str, text: &str, changes: &mut Vec<ItemChange>) {
        let Some(child) = self.subagents.children.get(sender) else {
            return;
        };
        let row = child.row;
        let item = &mut self.tracked[row].item;
        if let Some(detail) = item.detail.as_mut() {
            detail[SUBAGENT_REPORT] = json!(text);
            if let Err(error) = self
                .engine
                .inner
                .store
                .update_item_detail(&item.id, item.detail.as_ref())
            {
                log::warn!("could not keep a subagent's report: {error}");
            }
        }
        changes.push(self.change(row, false));
    }

    /// Ends the subagent `id` as `status`, with everything it has open.
    fn end_child(&mut self, id: &str, status: SubagentStatus, changes: &mut Vec<ItemChange>) {
        let Some(child) = self.subagents.children.get_mut(id) else {
            return;
        };
        // Its recorder may be done while its record still says it works.
        if child.recorder.finished && !child.status.is_live() {
            return;
        }
        let stop_reason = match status {
            SubagentStatus::Failed => "error",
            SubagentStatus::Stopped => "cancelled",
            _ => "end_turn",
        };
        let mut changed = child.recorder.apply(&AgentEvent::PromptFinished {
            session_id: id.to_owned(),
            stop_reason: stop_reason.to_owned(),
        });
        changed.extend(child.recorder.take_subagent_changes());
        let row = child.row;
        // Those under it ended with it, and so did what they asked.
        self.pending.retain(|asked| {
            asked.session_id != id && !child.recorder.is_subagent(&asked.session_id)
        });
        self.subagents.changes.extend(changed);
        self.save_status(id, Some(status), None);
        let ended = match status {
            SubagentStatus::Completed | SubagentStatus::Ended => ItemStatus::Completed,
            _ => ItemStatus::Failed,
        };
        self.complete(row, ended, changes);
        self.restore_status();
    }

    /// Ends the subagents still at work when the turn that runs them ends.
    pub(super) fn end_subagents(&mut self, turn: RunStatus, changes: &mut Vec<ItemChange>) {
        let status = match turn {
            RunStatus::Interrupted => SubagentStatus::Stopped,
            RunStatus::Failed => SubagentStatus::Failed,
            _ => SubagentStatus::Ended,
        };
        let open: Vec<String> = self
            .subagents
            .children
            .iter()
            .filter(|(_, child)| !child.recorder.finished || child.status.is_live())
            .map(|(id, _)| id.clone())
            .collect();
        for id in open {
            self.end_child(&id, status, changes);
        }
    }
}
