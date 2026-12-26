//! Recording what an agent does during one turn into the thread history.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use perihelion_acp::{
    AgentEvent, Answers, Elicitation, PermissionOption, PlanEntry, PlanStatus, ToolDiff, ToolKind,
    ToolStatus,
};
use perihelion_core::assistant_image::{TOOL_IMAGES_KEY, ToolImage};
use perihelion_core::{
    DeliveryStatus, HandoffId, Item, ItemId, ItemKind, ItemStatus, ProviderSession, Run, RunStatus,
    ThreadId, ThreadStatus, now_ms,
};
use serde_json::{Value, json};

use crate::diagnostics::{Operation, Outcome, Stopwatch};
use crate::engine::Engine;
use crate::questions::{AnswerFiles, QuestionRecord, QuestionState};
use crate::turn::TurnPlan;

mod subagents;

pub use subagents::{SUBAGENT_DETAIL, SUBAGENT_REPORT};
use subagents::{Subagents, event_session};

/// Streaming text is written to the database at most this often.
const PERSIST_INTERVAL: Duration = Duration::from_millis(250);

/// One item created or changed by an event.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemChange {
    /// The item as it is now.
    pub item: Item,
    /// Whether the event created the item.
    pub created: bool,
}

/// A permission request the agent is waiting on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPermission {
    /// Id to answer with (`AgentConnection::respond_permission`).
    pub request_id: String,
    /// The agent's session.
    pub session_id: String,
    /// The tool call the permission is about.
    pub tool_call_id: String,
    /// Title of the tool call.
    pub title: String,
    /// The choices to offer.
    pub options: Vec<PermissionOption>,
}

/// A question the agent is waiting on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingQuestion {
    /// Id to answer with (`AgentConnection::respond_question`).
    pub request_id: String,
    /// The session it belongs to, when the agent names one.
    pub session_id: Option<String>,
    /// What the agent says about it, as Markdown.
    pub message: String,
    /// The form or the link.
    pub elicitation: Elicitation,
}

/// How an open question ends.
pub enum QuestionOutcome<'a> {
    /// The answers went to the agent; `files` are those kept with them.
    Answered {
        answers: &'a Answers,
        files: &'a AnswerFiles,
    },
    /// The user dismissed it.
    Dismissed,
    /// The agent no longer waits.
    Withdrawn,
    /// The agent said it was through with a link the user never opened.
    Completed,
}

/// What is known about a tool call.
struct ToolState {
    tool_call_id: String,
    kind: ToolKind,
    title: String,
    command: Option<String>,
    output: String,
    path: String,
    old_text: Option<String>,
    new_text: Option<String>,
    stats: Option<(u32, u32)>,
    raw_input: Value,
    locations: Vec<String>,
    /// The pictures the call returned last, each named by its content.
    returned: Vec<String>,
    /// Those the store holds, which is all the item says it has.
    kept: Vec<String>,
    /// Pictures not yet stored: they wait for the item's row.
    images: Vec<ToolImage>,
}

struct Tracked {
    item: Item,
    /// Whether the row exists in the database.
    persisted: bool,
    /// Detail-carrying items (tool calls, plans) are inserted once complete,
    /// because the store cannot change an item's detail afterwards.
    defer: bool,
    /// Text or status changed since the last write.
    dirty: bool,
    last_write: Instant,
    tool: Option<ToolState>,
}

/// Records the events of one turn into the thread history.
///
/// Created by [`Engine::recorder`]. Feed every [`AgentEvent`] of the turn to
/// [`TurnRecorder::apply`]; the returned [`ItemChange`]s are what the UI
/// should redraw. Streaming text is kept in memory and written to the
/// database at most every 250 ms and at every item boundary. Tool calls and
/// plans are written once they are complete (or when the turn ends), so a
/// reader of the database sees them only then; the returned changes show them
/// immediately.
pub struct TurnRecorder {
    engine: Engine,
    thread_id: ThreadId,
    run: Run,
    session: ProviderSession,
    handoff: Option<HandoffId>,
    workdir: PathBuf,
    tracked: Vec<Tracked>,
    current_message: Option<usize>,
    dispatched_native: Option<String>,
    current_thought: Option<usize>,
    plan_index: Option<usize>,
    tools: HashMap<String, usize>,
    /// Published pages already reported.
    renders: HashSet<ItemId>,
    /// Requests not known to be answered, one per session and the oldest first:
    /// subagents ask beside each other.
    pending: VecDeque<PendingPermission>,
    subagents: Subagents,
    /// Open questions, the oldest first, each with its item.
    questions: Vec<(PendingQuestion, usize)>,
    diagnostic_turn: Option<Stopwatch>,
    diagnostic_response: Option<Stopwatch>,
    diagnostic_approval: Option<Stopwatch>,
    last_stamp: i64,
    stop_requested: bool,
    finished: bool,
}

impl Drop for TurnRecorder {
    fn drop(&mut self) {
        let mut turns = self
            .engine
            .inner
            .turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = turns.iter().position(|chat| *chat == self.thread_id) {
            turns.swap_remove(at);
        }
    }
}

impl TurnRecorder {
    /// Which turn of the thread this records.
    pub fn run_ordinal(&self) -> u32 {
        self.run.ordinal
    }

    pub(crate) fn new(engine: Engine, plan: &TurnPlan, workdir: PathBuf) -> Self {
        let last_stamp = plan
            .new_items
            .iter()
            .map(|item| item.created_at)
            .max()
            .unwrap_or_else(now_ms);
        Self::start(
            engine,
            plan.thread_id.clone(),
            plan.run.clone(),
            plan.session.clone(),
            plan.handoff.as_ref().map(|h| h.id.clone()),
            workdir,
            last_stamp,
        )
    }

    fn start(
        engine: Engine,
        thread_id: ThreadId,
        run: Run,
        session: ProviderSession,
        handoff: Option<HandoffId>,
        workdir: PathBuf,
        last_stamp: i64,
    ) -> Self {
        engine
            .inner
            .turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(thread_id.clone());
        TurnRecorder {
            engine,
            thread_id,
            run,
            session,
            handoff,
            workdir,
            tracked: Vec::new(),
            current_message: None,
            dispatched_native: None,
            current_thought: None,
            plan_index: None,
            tools: HashMap::new(),
            renders: HashSet::new(),
            pending: VecDeque::new(),
            subagents: Subagents::default(),
            questions: Vec::new(),
            diagnostic_turn: None,
            diagnostic_response: None,
            diagnostic_approval: None,
            last_stamp,
            stop_requested: false,
            finished: false,
        }
    }

    /// Start timings once the prompt is dispatched, not while the caller is opening a session.
    pub fn prompt_dispatched(&mut self, native_session: &str) {
        self.dispatched_native = Some(native_session.to_owned());
        self.diagnostic_turn = self.engine.diagnostic_start();
        self.diagnostic_response = self.diagnostic_turn;
    }

    /// Tells the recorder the user stopped the turn. However the agent ends it
    /// from here, by its answer or by going away, it counts as interrupted.
    pub fn stop_requested(&mut self, stopped: bool) {
        self.stop_requested = stopped;
    }

    /// Stable identity of this turn, even if a provider reuses a request ID.
    pub fn run_id(&self) -> &perihelion_core::RunId {
        &self.run.id
    }

    /// Whether the turn has ended (the prompt finished or the agent exited).
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// The recorded outcome, once the turn ends.
    pub fn outcome(&self) -> Option<RunStatus> {
        self.is_finished().then_some(self.run.status)
    }

    /// The oldest permission request the agent is waiting on, if any. It stays
    /// until its session's next event, which means the caller answered.
    pub fn pending_permission(&self) -> Option<&PendingPermission> {
        self.pending.front()
    }

    /// Every permission request still open, the oldest first.
    pub fn permissions(&self) -> impl Iterator<Item = &PendingPermission> {
        self.pending.iter()
    }

    /// The questions the agent is waiting on, the oldest first.
    pub fn questions(&self) -> impl Iterator<Item = &PendingQuestion> {
        self.questions.iter().map(|(question, _)| question)
    }

    /// Ends the question `request_id` and records how. Nothing is returned for
    /// one that is not open any more.
    pub fn close_question(
        &mut self,
        request_id: &str,
        outcome: QuestionOutcome<'_>,
    ) -> Vec<ItemChange> {
        let mut changes = Vec::new();
        let Some(at) = self
            .questions
            .iter()
            .position(|(q, _)| q.request_id == request_id)
        else {
            return changes;
        };
        let (question, idx) = self.questions.remove(at);
        self.end_question(&question, idx, outcome, &mut changes);
        self.restore_status();
        changes
    }

    fn end_question(
        &mut self,
        question: &PendingQuestion,
        idx: usize,
        outcome: QuestionOutcome<'_>,
        changes: &mut Vec<ItemChange>,
    ) {
        let tracked = &mut self.tracked[idx];
        let Some(mut record) = QuestionRecord::of(&tracked.item) else {
            return;
        };
        let status = match outcome {
            QuestionOutcome::Answered { answers, files } => {
                record.answered(&question.elicitation, answers, files);
                ItemStatus::Completed
            }
            QuestionOutcome::Dismissed => {
                record.state = QuestionState::Dismissed;
                ItemStatus::Completed
            }
            QuestionOutcome::Completed => {
                record.state = QuestionState::Completed;
                ItemStatus::Completed
            }
            QuestionOutcome::Withdrawn => {
                record.state = QuestionState::Withdrawn;
                ItemStatus::Failed
            }
        };
        tracked.item.text = record.text();
        tracked.item.detail = Some(record.detail());
        tracked.item.status = status;
        tracked.dirty = true;
        if let Err(error) = self
            .engine
            .inner
            .store
            .update_item_detail(&tracked.item.id, tracked.item.detail.as_ref())
        {
            log::warn!("could not record the answer {}: {error}", tracked.item.id);
        }
        self.persist(idx, true);
        changes.push(self.change(idx, false));
    }

    /// Ends what is still open when the turn ends.
    fn withdraw_questions(&mut self, changes: &mut Vec<ItemChange>) {
        for (question, idx) in std::mem::take(&mut self.questions) {
            self.end_question(&question, idx, QuestionOutcome::Withdrawn, changes);
        }
    }

    /// Running again once nothing waits for the user.
    fn restore_status(&self) {
        if !self.finished && self.pending.is_empty() && self.questions.is_empty() {
            self.set_thread_status(ThreadStatus::Running);
        }
    }

    /// Drops the requests `event` shows were answered: the agent only goes on
    /// in a session after the caller answered what it asked there.
    fn close_answered(&mut self, event: &AgentEvent) {
        if self.pending.is_empty()
            || matches!(
                event,
                AgentEvent::PermissionRequest { .. }
                    | AgentEvent::ToolPaths { .. }
                    | AgentEvent::McpCall { .. }
                    | AgentEvent::McpApproval { .. }
                    | AgentEvent::McpUnavailable { .. }
                    | AgentEvent::PermissionWithdrawn { .. }
                    | AgentEvent::Stderr { .. }
                    | AgentEvent::Question { .. }
                    | AgentEvent::QuestionWithdrawn { .. }
                    | AgentEvent::QuestionCompleted { .. }
                    | AgentEvent::Subagent { .. }
                    | AgentEvent::SessionMessage { .. }
            )
        {
            return;
        }
        let session = event_session(event);
        let theirs = session.is_some_and(|session| self.is_subagent(session));
        let ends = matches!(event, AgentEvent::Exited { .. })
            || matches!(event, AgentEvent::PromptFinished { .. }) && !theirs;
        let mut open = std::mem::take(&mut self.pending);
        let before = open.len();
        open.retain(|asked| {
            !ends
                && session != Some(asked.session_id.as_str())
                && (theirs || self.is_subagent(&asked.session_id))
        });
        let answered = open.len() < before;
        self.pending = open;
        if !answered || !self.pending.is_empty() {
            return;
        }
        let wait = self.diagnostic_approval.take();
        let outcome = match event {
            AgentEvent::Exited { .. } | AgentEvent::Error { .. } => Outcome::Failed,
            AgentEvent::PromptFinished { stop_reason, .. } if stop_reason == "error" => {
                Outcome::Failed
            }
            AgentEvent::PromptFinished { stop_reason, .. } if stop_reason == "cancelled" => {
                Outcome::Cancelled
            }
            _ => Outcome::Success,
        };
        self.engine
            .diagnostic_finish(wait, Operation::ApprovalWait, outcome);
        self.restore_status();
    }

    /// Records one agent event and returns the items it created or changed.
    /// Events after the end of the turn are ignored.
    pub fn apply(&mut self, event: &AgentEvent) -> Vec<ItemChange> {
        let mut changes = Vec::new();
        if self.finished {
            return changes;
        }
        self.close_answered(event);
        if let Some(changes) = self.subagent_event(event) {
            return changes;
        }
        match event {
            AgentEvent::SessionStarted { session_id } => {
                let native = session_id.clone();
                self.update_session(|s| s.native_session_id = Some(native));
            }
            AgentEvent::MessageChunk { text, .. } => {
                if !text.is_empty() {
                    self.engine.diagnostic_finish(
                        self.diagnostic_response.take(),
                        Operation::FirstResponse,
                        Outcome::Success,
                    );
                }
                self.stream_chunk(ItemKind::AssistantMessage, text, &mut changes);
            }
            AgentEvent::AssistantImage {
                session_id,
                preview,
            } => {
                if self.dispatched_native.as_ref() == Some(session_id) {
                    self.assistant_image(preview.as_ref(), &mut changes);
                }
            }
            AgentEvent::ThoughtChunk { text, .. } => {
                self.stream_chunk(ItemKind::Reasoning, text, &mut changes);
            }
            AgentEvent::ToolCall {
                tool_call_id,
                title,
                kind,
                status,
                raw_input,
                locations,
                ..
            } => self.tool_call(
                ToolCallArgs {
                    tool_call_id,
                    title,
                    kind: *kind,
                    status: *status,
                    raw_input,
                    locations,
                },
                &mut changes,
            ),
            AgentEvent::ToolCallUpdate {
                tool_call_id,
                status,
                title,
                content_text,
                diff,
                ..
            } => self.tool_update(
                tool_call_id,
                *status,
                title.as_deref(),
                content_text.as_deref(),
                diff.as_ref(),
                &mut changes,
            ),
            AgentEvent::ToolImages {
                tool_call_id,
                images,
                ..
            } => self.tool_images(tool_call_id, images, &mut changes),
            AgentEvent::Plan { entries, .. } => self.plan(entries, &mut changes),
            AgentEvent::Usage {
                used_tokens,
                context_window,
                cost,
                ..
            } => {
                let used = u32::try_from(*used_tokens).unwrap_or(u32::MAX);
                let window = u32::try_from(*context_window).unwrap_or(u32::MAX);
                self.update_session(|s| {
                    s.used_tokens = Some(used);
                    if window > 0 {
                        s.context_window = Some(window);
                    }
                    if let Some(cost) = cost {
                        s.record_cost(cost.amount, &cost.currency);
                    }
                });
            }
            AgentEvent::PermissionRequest {
                request_id,
                session_id,
                tool_call_id,
                title,
                options,
            } => {
                self.flush_streaming(&mut changes);
                if self.pending.is_empty() {
                    self.diagnostic_approval = self.engine.diagnostic_start();
                }
                // One per session: a newer one of the same session takes its place.
                self.pending.retain(|asked| asked.session_id != *session_id);
                self.pending.push_back(PendingPermission {
                    request_id: request_id.clone(),
                    session_id: session_id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    title: title.clone(),
                    options: options.clone(),
                });
                self.subagent_waits(session_id, &mut changes);
                self.set_thread_status(ThreadStatus::NeedsApproval);
            }
            AgentEvent::PermissionWithdrawn { request_id } => {
                let before = self.pending.len();
                self.pending.retain(|asked| asked.request_id != *request_id);
                if self.pending.len() < before && self.pending.is_empty() {
                    let wait = self.diagnostic_approval.take();
                    self.engine
                        .diagnostic_finish(wait, Operation::ApprovalWait, Outcome::Cancelled);
                    self.restore_status();
                }
            }
            AgentEvent::Question {
                request_id,
                session_id,
                message,
                elicitation,
            } => {
                self.close_streaming(&mut changes);
                let record = QuestionRecord::asked(message, elicitation);
                let item = self.new_item(
                    ItemKind::Question,
                    record.text(),
                    Some(record.detail()),
                    ItemStatus::InProgress,
                );
                let idx = self.push(item, false, None);
                changes.push(self.change(idx, true));
                self.questions.push((
                    PendingQuestion {
                        request_id: request_id.clone(),
                        session_id: session_id.clone(),
                        message: message.clone(),
                        elicitation: (**elicitation).clone(),
                    },
                    idx,
                ));
                self.set_thread_status(ThreadStatus::NeedsApproval);
            }
            AgentEvent::QuestionWithdrawn { request_id } => {
                changes.extend(self.close_question(request_id, QuestionOutcome::Withdrawn));
            }
            AgentEvent::Error { message } => {
                self.close_streaming(&mut changes);
                let item =
                    self.new_item(ItemKind::Error, message.clone(), None, ItemStatus::Failed);
                let idx = self.push(item, false, None);
                self.persist(idx, true);
                changes.push(self.change(idx, true));
            }
            AgentEvent::PromptFinished { stop_reason, .. } => {
                self.finish_prompt(stop_reason, &mut changes);
            }
            AgentEvent::Exited { code } => {
                let reason = match code {
                    Some(code) => format!("the agent exited unexpectedly (exit code {code})"),
                    None => "the agent exited unexpectedly".to_owned(),
                };
                self.fail_run(&reason, &mut changes);
            }
            AgentEvent::Initialized { .. }
            | AgentEvent::ToolPaths { .. }
            | AgentEvent::McpCall { .. }
            | AgentEvent::McpApproval { .. }
            | AgentEvent::McpUnavailable { .. }
            | AgentEvent::Stderr { .. }
            | AgentEvent::SessionConfig { .. }
            | AgentEvent::CommandsUpdated { .. }
            | AgentEvent::PromptSuggested { .. }
            | AgentEvent::ConfigOptionsUpdated { .. }
            | AgentEvent::ConfigOptionAnswered { .. }
            | AgentEvent::ModeUpdated { .. }
            | AgentEvent::AuthRequired { .. }
            | AgentEvent::Authenticated { .. }
            | AgentEvent::QuestionCompleted { .. }
            // Taken by `subagent_event`.
            | AgentEvent::Subagent { .. }
            | AgentEvent::SessionMessage { .. } => {}
        }
        if matches!(
            event,
            AgentEvent::ToolCallUpdate { .. } | AgentEvent::PromptFinished { .. }
        ) {
            self.adopt_renders(&mut changes);
        }
        changes
    }

    /// Ends the turn as failed when it has not ended yet, for example when the
    /// event channel closed without a final event. Does nothing otherwise.
    pub fn finish_if_needed(&mut self) {
        if !self.finished {
            let mut changes = Vec::new();
            self.fail_run("the turn ended without a result", &mut changes);
        }
    }

    /// Pages Perihelion's MCP server, another process, added to this turn: they
    /// come into the history the app shows.
    fn adopt_renders(&mut self, changes: &mut Vec<ItemChange>) {
        let items = match self.engine.inner.store.html_render_items(&self.run.id) {
            Ok(items) => items,
            Err(error) => {
                log::warn!("could not read the pages of run {}: {error}", self.run.id);
                return;
            }
        };
        for item in items {
            if self.renders.insert(item.id.clone()) {
                changes.push(ItemChange {
                    item,
                    created: true,
                });
            }
        }
    }

    // ---- streaming text ------------------------------------------------------

    fn stream_chunk(&mut self, kind: ItemKind, text: &str, changes: &mut Vec<ItemChange>) {
        // Starting one stream ends the other, so the history reads in order.
        let other = if kind == ItemKind::Reasoning {
            self.current_message.take()
        } else {
            self.current_thought.take()
        };
        if let Some(idx) = other {
            self.complete(idx, ItemStatus::Completed, changes);
        }
        let slot = if kind == ItemKind::Reasoning {
            self.current_thought
        } else {
            self.current_message
        };
        let (idx, created) = match slot {
            Some(idx) => (idx, false),
            None => {
                let item = self.new_item(kind, String::new(), None, ItemStatus::InProgress);
                let idx = self.push(item, false, None);
                if kind == ItemKind::Reasoning {
                    self.current_thought = Some(idx);
                } else {
                    self.current_message = Some(idx);
                }
                (idx, true)
            }
        };
        let tracked = &mut self.tracked[idx];
        tracked.item.text.push_str(text);
        tracked.dirty = true;
        self.persist(idx, false);
        changes.push(self.change(idx, created));
    }

    fn assistant_image(
        &mut self,
        preview: Option<&perihelion_core::assistant_image::PreviewPixels>,
        changes: &mut Vec<ItemChange>,
    ) {
        use perihelion_core::assistant_image::{DETAIL_KEY, OwnedAssistantImage, PreviewPixels};

        self.close_streaming(changes);
        let mut item = self.new_item(
            ItemKind::AssistantMessage,
            String::new(),
            None,
            ItemStatus::Completed,
        );
        let Some(owner) =
            OwnedAssistantImage::for_item(&item, preview.map(PreviewPixels::dimensions))
        else {
            return;
        };
        item.detail = Some(serde_json::json!({ (DETAIL_KEY): owner }));
        if let Err(error) = self.engine.store().insert_assistant_image(&item, preview) {
            log::warn!("could not store local image preview {}: {error}", item.id);
            return;
        }
        // The store already committed both metadata and pixels together.
        let idx = self.push(item, true, None);
        self.tracked[idx].persisted = true;
        self.engine.diagnostic_finish(
            self.diagnostic_response.take(),
            Operation::FirstResponse,
            Outcome::Success,
        );
        changes.push(self.change(idx, true));
    }

    /// Ends the streaming message and thought (a tool call, error or the end
    /// of the turn starts a new item).
    fn close_streaming(&mut self, changes: &mut Vec<ItemChange>) {
        for idx in [self.current_message.take(), self.current_thought.take()]
            .into_iter()
            .flatten()
        {
            self.complete(idx, ItemStatus::Completed, changes);
        }
    }

    /// Writes streaming items without ending them.
    fn flush_streaming(&mut self, changes: &mut Vec<ItemChange>) {
        for idx in [self.current_message, self.current_thought]
            .into_iter()
            .flatten()
        {
            self.persist(idx, true);
            changes.push(self.change(idx, false));
        }
    }

    // ---- tool calls ------------------------------------------------------------

    fn tool_call(&mut self, call: ToolCallArgs<'_>, changes: &mut Vec<ItemChange>) {
        self.close_streaming(changes);
        let (kind, status) = (
            call.kind,
            map_status(call.status).unwrap_or(ItemStatus::InProgress),
        );
        let command = ["command", "cmd"]
            .iter()
            .find_map(|key| call.raw_input.get(key).and_then(Value::as_str))
            .map(str::to_owned);
        let path = call
            .locations
            .first()
            .map(String::as_str)
            .or_else(|| {
                ["path", "file_path", "filePath"]
                    .iter()
                    .find_map(|key| call.raw_input.get(key).and_then(Value::as_str))
            })
            .map(|p| self.relative(p))
            .unwrap_or_default();
        let state = ToolState {
            tool_call_id: call.tool_call_id.to_owned(),
            kind,
            title: call.title.to_owned(),
            command,
            output: String::new(),
            path,
            old_text: None,
            new_text: None,
            stats: None,
            raw_input: call.raw_input.clone(),
            locations: call.locations.to_vec(),
            returned: Vec::new(),
            kept: Vec::new(),
            images: Vec::new(),
        };
        let item_kind = match kind {
            ToolKind::Execute => ItemKind::CommandExecution,
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => ItemKind::FileChange,
            _ => ItemKind::ToolCall,
        };
        let item = self.new_item(item_kind, String::new(), None, status);
        let idx = self.push(item, true, Some(state));
        self.tools.insert(call.tool_call_id.to_owned(), idx);
        self.refresh_tool_item(idx);
        self.persist(idx, status != ItemStatus::InProgress);
        changes.push(self.change(idx, true));
    }

    fn tool_update(
        &mut self,
        tool_call_id: &str,
        status: Option<ToolStatus>,
        title: Option<&str>,
        content: Option<&str>,
        diff: Option<&ToolDiff>,
        changes: &mut Vec<ItemChange>,
    ) {
        let (idx, created) = match self.tools.get(tool_call_id) {
            Some(&idx) => (idx, false),
            None => {
                // An update for a call the agent never announced.
                self.close_streaming(changes);
                let state = ToolState {
                    tool_call_id: tool_call_id.to_owned(),
                    kind: ToolKind::Other,
                    title: title.unwrap_or(tool_call_id).to_owned(),
                    command: None,
                    output: String::new(),
                    path: String::new(),
                    old_text: None,
                    new_text: None,
                    stats: None,
                    raw_input: Value::Null,
                    locations: Vec::new(),
                    returned: Vec::new(),
                    kept: Vec::new(),
                    images: Vec::new(),
                };
                let item = self.new_item(
                    ItemKind::ToolCall,
                    String::new(),
                    None,
                    ItemStatus::InProgress,
                );
                let idx = self.push(item, true, Some(state));
                self.tools.insert(tool_call_id.to_owned(), idx);
                (idx, true)
            }
        };
        let diff_path = diff.map(|d| self.relative(&d.path));
        let tracked = &mut self.tracked[idx];
        if let Some(state) = tracked.tool.as_mut() {
            if let Some(title) = title {
                state.title = title.to_owned();
            }
            if let Some(content) = content {
                // Content may repeat the output so far or continue it.
                if content.starts_with(&state.output) {
                    state.output = content.to_owned();
                } else {
                    if !state.output.is_empty() {
                        state.output.push('\n');
                    }
                    state.output.push_str(content);
                }
            }
            if let (Some(diff), Some(path)) = (diff, diff_path) {
                state.path = path;
                state.old_text = diff.old_text.clone();
                state.new_text = Some(diff.new_text.clone());
                state.stats = Some(line_stats(diff.old_text.as_deref(), &diff.new_text));
                if !tracked.persisted && tracked.item.kind == ItemKind::ToolCall {
                    // A call that turns out to edit a file reads as a file change.
                    tracked.item.kind = ItemKind::FileChange;
                }
            }
        }
        if let Some(status) = status.and_then(map_status) {
            tracked.item.status = status;
        }
        let done = tracked.item.status != ItemStatus::InProgress;
        self.refresh_tool_item(idx);
        self.persist(idx, done || diff.is_some());
        changes.push(self.change(idx, created));
    }

    /// The pictures of a call replace the ones it sent before.
    fn tool_images(
        &mut self,
        tool_call_id: &str,
        images: &[ToolImage],
        changes: &mut Vec<ItemChange>,
    ) {
        let Some(&idx) = self.tools.get(tool_call_id) else {
            return;
        };
        let Some(state) = self.tracked[idx].tool.as_mut() else {
            return;
        };
        // Agents send them again with each update: they are written once.
        let returned: Vec<String> = images.iter().map(picture_key).collect();
        if returned == state.returned {
            return;
        }
        state.returned = returned;
        state.images = images.to_vec();
        self.persist(idx, false);
        changes.push(self.change(idx, false));
    }

    /// Writes the pictures waiting for their item's row, then names them on it.
    fn save_tool_images(&mut self, idx: usize) {
        let tracked = &mut self.tracked[idx];
        let Some(state) = tracked.tool.as_mut() else {
            return;
        };
        if !tracked.persisted || state.images.is_empty() {
            return;
        }
        let images = std::mem::take(&mut state.images);
        let store = &self.engine.inner.store;
        // shortcut: written on the caller's thread, the UI's: the recorder has
        // no writer of its own. Release build, Apple silicon: 1 MiB 3 ms,
        // 4 MiB 16 ms, 16 MiB 47 ms, once per picture. Give the recorder a
        // writer thread if that shows as a stall.
        if let Err(error) = store.set_tool_images(&tracked.item.id, &images) {
            log::warn!(
                "could not store the pictures of {}: {error}",
                tracked.item.id
            );
            // So that the next update tries again.
            state.returned.clear();
            return;
        }
        state.kept.clone_from(&state.returned);
        self.refresh_tool_item(idx);
        let item = &self.tracked[idx].item;
        let store = &self.engine.inner.store;
        if let Err(error) = store.update_item_detail(&item.id, item.detail.as_ref()) {
            log::warn!("could not note the pictures of {}: {error}", item.id);
        }
    }

    /// Rebuilds the text and detail of a tool item from its state.
    fn refresh_tool_item(&mut self, idx: usize) {
        let tracked = &mut self.tracked[idx];
        let Some(state) = tracked.tool.as_ref() else {
            return;
        };
        let kind_name = tool_kind_name(state.kind);
        let (text, detail) = match tracked.item.kind {
            ItemKind::CommandExecution => {
                let head = if state.title.is_empty() {
                    state.command.clone().unwrap_or_default()
                } else {
                    state.title.clone()
                };
                let text = if state.output.is_empty() {
                    head
                } else {
                    format!("{head}\n{}", state.output)
                };
                let detail = json!({
                    "tool_call_id": state.tool_call_id,
                    "kind": kind_name,
                    "command": state.command,
                    "output": state.output,
                    "raw_input": state.raw_input,
                });
                (text, detail)
            }
            ItemKind::FileChange => {
                let name = if state.path.is_empty() {
                    state.title.clone()
                } else {
                    state.path.clone()
                };
                let text = match state.stats {
                    Some((added, removed)) => format!("{name} (+{added} -{removed})"),
                    None => name,
                };
                let detail = json!({
                    "tool_call_id": state.tool_call_id,
                    "kind": kind_name,
                    "path": state.path,
                    "old_text": state.old_text,
                    "new_text": state.new_text,
                    "additions": state.stats.map(|s| s.0),
                    "deletions": state.stats.map(|s| s.1),
                });
                (text, detail)
            }
            _ => {
                let text = if state.output.is_empty() {
                    state.title.clone()
                } else {
                    format!("{}\n{}", state.title, state.output)
                };
                let detail = json!({
                    "tool_call_id": state.tool_call_id,
                    "kind": kind_name,
                    "raw_input": state.raw_input,
                    "locations": state.locations,
                    "output": state.output,
                });
                (text, detail)
            }
        };
        let mut detail = detail;
        if !state.kept.is_empty() {
            detail[TOOL_IMAGES_KEY] = state.kept.clone().into();
        }
        tracked.item.text = text;
        tracked.item.detail = Some(detail);
        tracked.dirty = true;
    }

    // ---- plan -----------------------------------------------------------------

    fn plan(&mut self, entries: &[PlanEntry], changes: &mut Vec<ItemChange>) {
        let text = entries
            .iter()
            .map(|entry| {
                let mark = match entry.status {
                    PlanStatus::Completed => "x",
                    PlanStatus::InProgress => "~",
                    PlanStatus::Pending | PlanStatus::Unknown => " ",
                };
                format!("- [{mark}] {}", entry.content)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let detail = json!({
            "entries": entries
                .iter()
                .map(|e| json!({"content": e.content, "status": plan_status_name(e.status)}))
                .collect::<Vec<_>>(),
        });
        let (idx, created) = match self.plan_index {
            Some(idx) => (idx, false),
            None => {
                let item = self.new_item(
                    ItemKind::ProposedPlan,
                    String::new(),
                    None,
                    ItemStatus::InProgress,
                );
                let idx = self.push(item, true, None);
                self.plan_index = Some(idx);
                (idx, true)
            }
        };
        let tracked = &mut self.tracked[idx];
        tracked.item.text = text;
        tracked.item.detail = Some(detail);
        tracked.dirty = true;
        changes.push(self.change(idx, created));
    }

    // ---- the end of the turn ----------------------------------------------------

    fn finish_prompt(&mut self, stop_reason: &str, changes: &mut Vec<ItemChange>) {
        let status = match stop_reason {
            _ if self.stop_requested => RunStatus::Interrupted,
            "cancelled" => RunStatus::Interrupted,
            "error" => RunStatus::Failed,
            _ => RunStatus::Completed,
        };
        self.close_streaming(changes);
        self.withdraw_questions(changes);
        self.end_subagents(status, changes);
        if status == RunStatus::Interrupted {
            self.note_interrupt(changes);
        }
        self.settle_items(status, changes);
        // The agent saw the prompt, whatever way the turn ended; only a failed
        // prompt request leaves the delivery of the handoff unknown.
        if let Some(handoff) = self.handoff.clone()
            && stop_reason != "error"
            && let Err(error) = self
                .engine
                .inner
                .store
                .update_handoff_status(&handoff, DeliveryStatus::Inline)
        {
            log::warn!("could not mark handoff {handoff} as delivered: {error}");
        }
        let ordinal = self.run.ordinal;
        self.update_session(|s| {
            s.last_completed_run_ordinal = s.last_completed_run_ordinal.max(ordinal);
        });
        if let Err(error) = self.engine.set_merge_back_pending(&self.thread_id, false) {
            log::warn!("could not clear the merge-back flag: {error}");
        }
        self.end_run(status);
        self.set_thread_status(if status == RunStatus::Failed {
            ThreadStatus::Failed
        } else {
            ThreadStatus::Idle
        });
    }

    fn note_interrupt(&mut self, changes: &mut Vec<ItemChange>) {
        let item = self.new_item(
            ItemKind::RunInterruptResult,
            "The run was interrupted before it finished.".to_owned(),
            None,
            ItemStatus::Completed,
        );
        let idx = self.push(item, false, None);
        self.persist(idx, true);
        changes.push(self.change(idx, true));
    }

    /// The agent went away before the prompt finished.
    fn fail_run(&mut self, reason: &str, changes: &mut Vec<ItemChange>) {
        self.close_streaming(changes);
        self.withdraw_questions(changes);
        let (run, thread) = if self.stop_requested {
            self.note_interrupt(changes);
            (RunStatus::Interrupted, ThreadStatus::Idle)
        } else {
            let item = self.new_item(ItemKind::Error, reason.to_owned(), None, ItemStatus::Failed);
            let idx = self.push(item, false, None);
            self.persist(idx, true);
            changes.push(self.change(idx, true));
            (RunStatus::Failed, ThreadStatus::Failed)
        };
        self.end_subagents(run, changes);
        self.settle_items(run, changes);
        // The provider remembers nothing once its process is gone.
        self.update_session(|s| s.drop_native());
        self.end_run(run);
        self.set_thread_status(thread);
    }

    /// Ends every item still in progress and writes everything that is
    /// pending.
    fn settle_items(&mut self, run_status: RunStatus, changes: &mut Vec<ItemChange>) {
        for idx in 0..self.tracked.len() {
            let tracked = &mut self.tracked[idx];
            let was_open = tracked.item.status == ItemStatus::InProgress;
            if was_open {
                tracked.item.status = match tracked.item.kind {
                    ItemKind::ProposedPlan | ItemKind::AssistantMessage | ItemKind::Reasoning => {
                        ItemStatus::Completed
                    }
                    _ if run_status == RunStatus::Completed => ItemStatus::Completed,
                    _ => ItemStatus::Failed,
                };
                tracked.dirty = true;
            }
            tracked.item.run_status = Some(run_status);
            self.persist(idx, true);
            if was_open {
                changes.push(self.change(idx, false));
            }
        }
    }

    fn end_run(&mut self, status: RunStatus) {
        let outcome = match status {
            RunStatus::Completed => Outcome::Success,
            RunStatus::Interrupted => Outcome::Cancelled,
            _ => Outcome::Failed,
        };
        self.engine
            .diagnostic_finish(self.diagnostic_turn.take(), Operation::AgentTurn, outcome);
        self.engine.diagnostic_finish(
            self.diagnostic_approval.take(),
            Operation::ApprovalWait,
            outcome,
        );
        self.diagnostic_response = None;
        if let Err(error) = self
            .engine
            .inner
            .store
            .finish_run(&self.run.id, status, now_ms())
        {
            log::warn!("could not finish run {}: {error}", self.run.id);
        }
        if status != RunStatus::Interrupted {
            self.engine.forget_recoveries(&self.run.thread_id);
        }
        self.run.status = status;
        self.pending.clear();
        self.finished = true;
    }

    // ---- helpers ----------------------------------------------------------------

    /// A monotonically increasing timestamp, so items keep their order even
    /// when they are written out of order or within one millisecond.
    fn stamp(&mut self) -> i64 {
        self.last_stamp = now_ms().max(self.last_stamp + 1);
        self.last_stamp
    }

    fn new_item(
        &mut self,
        kind: ItemKind,
        text: String,
        detail: Option<Value>,
        status: ItemStatus,
    ) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: self.thread_id.clone(),
            run_id: Some(self.run.id.clone()),
            run_ordinal: self.run.ordinal,
            session_id: Some(self.session.id.clone()),
            kind,
            text,
            detail,
            status,
            run_status: Some(RunStatus::Running),
            created_at: self.stamp(),
        }
    }

    fn push(&mut self, item: Item, defer: bool, tool: Option<ToolState>) -> usize {
        self.tracked.push(Tracked {
            item,
            persisted: false,
            defer,
            dirty: false,
            last_write: Instant::now(),
            tool,
        });
        let idx = self.tracked.len() - 1;
        if !defer {
            self.persist(idx, true);
        }
        idx
    }

    fn change(&self, idx: usize, created: bool) -> ItemChange {
        ItemChange {
            item: self.tracked[idx].item.clone(),
            created,
        }
    }

    /// Ends an item and writes it.
    fn complete(&mut self, idx: usize, status: ItemStatus, changes: &mut Vec<ItemChange>) {
        let tracked = &mut self.tracked[idx];
        if tracked.item.status != status {
            tracked.item.status = status;
            tracked.dirty = true;
        }
        self.persist(idx, true);
        changes.push(self.change(idx, false));
    }

    /// Writes an item: inserts it the first time (unless it is deferred and
    /// `force` is off), later updates its text and status, at most every
    /// 250 ms unless `force` is set.
    fn persist(&mut self, idx: usize, force: bool) {
        let store = &self.engine.inner.store;
        let tracked = &mut self.tracked[idx];
        if !tracked.persisted {
            if tracked.defer && !force {
                return;
            }
            match store.insert_item(&tracked.item) {
                Ok(()) => {
                    tracked.persisted = true;
                    tracked.dirty = false;
                    tracked.last_write = Instant::now();
                }
                Err(error) => log::warn!("could not store item {}: {error}", tracked.item.id),
            }
        } else if tracked.dirty && (force || tracked.last_write.elapsed() >= PERSIST_INTERVAL) {
            match store.update_item_text_status(
                &tracked.item.id,
                &tracked.item.text,
                tracked.item.status,
            ) {
                Ok(()) => {
                    tracked.dirty = false;
                    tracked.last_write = Instant::now();
                }
                Err(error) => log::warn!("could not update item {}: {error}", tracked.item.id),
            }
        }
        self.save_tool_images(idx);
    }

    fn update_session(&mut self, change: impl FnOnce(&mut ProviderSession)) {
        let store = &self.engine.inner.store;
        let mut session = match store.get_session(&self.session.id) {
            Ok(Some(session)) => session,
            _ => self.session.clone(),
        };
        change(&mut session);
        match store.upsert_session(&session) {
            Ok(()) => self.session = session,
            Err(error) => log::warn!("could not update session {}: {error}", session.id),
        }
    }

    fn set_thread_status(&self, status: ThreadStatus) {
        let store = &self.engine.inner.store;
        let result = store.modify_thread(&self.thread_id, |thread| {
            thread.status = status;
            thread.updated_at = now_ms();
        });
        if let Err(error) = result {
            log::warn!("could not set thread status: {error}");
        }
    }

    /// `path` relative to the work directory when it lies inside it.
    fn relative(&self, path: &str) -> String {
        relative_to(&self.workdir, path)
    }
}

fn picture_key(image: &ToolImage) -> String {
    let mut hasher = std::hash::DefaultHasher::new();
    image.bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

struct ToolCallArgs<'a> {
    tool_call_id: &'a str,
    title: &'a str,
    kind: ToolKind,
    status: ToolStatus,
    raw_input: &'a Value,
    locations: &'a [String],
}

fn relative_to(workdir: &Path, path: &str) -> String {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        let canonical = workdir.canonicalize().ok();
        for base in std::iter::once(workdir).chain(canonical.as_deref()) {
            if let Ok(rest) = candidate.strip_prefix(base) {
                return rest.to_string_lossy().replace('\\', "/");
            }
        }
    }
    path.to_owned()
}

/// `None` for statuses that say nothing (`Unknown`).
fn map_status(status: ToolStatus) -> Option<ItemStatus> {
    match status {
        ToolStatus::Pending | ToolStatus::InProgress => Some(ItemStatus::InProgress),
        ToolStatus::Completed => Some(ItemStatus::Completed),
        ToolStatus::Failed => Some(ItemStatus::Failed),
        ToolStatus::Unknown => None,
    }
}

fn tool_kind_name(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        ToolKind::Other => "other",
    }
}

fn plan_status_name(status: PlanStatus) -> &'static str {
    match status {
        PlanStatus::Pending => "pending",
        PlanStatus::InProgress => "in_progress",
        PlanStatus::Completed => "completed",
        PlanStatus::Unknown => "unknown",
    }
}

/// Largest product of line counts the exact diff handles; bigger middles are
/// counted as fully replaced.
const MAX_DIFF_CELLS: usize = 4_000_000;

/// Added and removed line counts between two texts (`None` is an empty file).
pub(crate) fn line_stats(old: Option<&str>, new: &str) -> (u32, u32) {
    let old: Vec<&str> = old.map(|text| text.lines().collect()).unwrap_or_default();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[prefix..old.len() - suffix];
    let new = &new[prefix..new.len() - suffix];
    let common = if old.len().saturating_mul(new.len()) <= MAX_DIFF_CELLS {
        lcs_len(old, new)
    } else {
        0
    };
    let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    (clamp(new.len() - common), clamp(old.len() - common))
}

/// Length of the longest common subsequence of two line lists.
fn lcs_len(a: &[&str], b: &[&str]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for left in a {
        let mut diagonal = 0;
        for (j, right) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if left == right {
                diagonal + 1
            } else {
                above.max(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_added_and_removed_lines() {
        assert_eq!(line_stats(None, "a\nb\nc\n"), (3, 0));
        assert_eq!(line_stats(Some("a\nb\nc\n"), "a\nB\nc\nd\n"), (2, 1));
        assert_eq!(line_stats(Some("a\nb\n"), ""), (0, 2));
        assert_eq!(line_stats(Some("same\n"), "same\n"), (0, 0));
        assert_eq!(line_stats(None, ""), (0, 0));
    }

    #[test]
    fn paths_inside_the_workdir_become_relative() {
        let work = Path::new("/work/tree");
        assert_eq!(relative_to(work, "/work/tree/src/lib.rs"), "src/lib.rs");
        assert_eq!(relative_to(work, "/elsewhere/file"), "/elsewhere/file");
        assert_eq!(relative_to(work, "src/lib.rs"), "src/lib.rs");
    }
}
