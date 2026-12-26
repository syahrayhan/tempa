//! Domain types shared by every Perihelion crate.
//!
//! The model uses a thread / run / item hierarchy: a thread owns ordered runs,
//! a run owns ordered items, and a thread can talk to several provider sessions
//! over its lifetime. Portable handoff moves history between those sessions.

use serde::{Deserialize, Serialize};
use std::fmt;

pub mod assistant_image;
mod find;
mod reply;
pub use find::find_ranges;
mod sent_attachment;
pub use reply::{
    CHAT_REFERENCE_DIVIDER, CITATIONS_CLOSE, CITATIONS_COMMENTED, CITATIONS_OPEN, CITATIONS_PLAIN,
    COMPOSER_PLAN_PREFIX, CitationEntry, CitationWire, REPLY_DETAIL_KEY, ReplyContext, mention_ref,
    only_attachment_references, plain_citations, split_citation_block, without_citations,
    without_cut_citations,
};
pub use sent_attachment::{
    AttachmentRoot, AttachmentVersion, CapturedFrom, SENT_ATTACHMENTS_DETAIL_KEY,
    SENT_ATTACHMENTS_LIMIT, SentAttachment, SentAttachmentLocator, SentAttachments,
};

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            /// A new time-ordered id (UUID v7).
            pub fn generate() -> Self {
                Self(uuid::Uuid::now_v7().to_string())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }
    };
}

id_type!(
    /// A repository opened in the app.
    ProjectId
);
id_type!(
    /// A conversation bound to one worktree.
    ThreadId
);
id_type!(
    /// One user prompt and the agent work that answers it.
    RunId
);
id_type!(
    /// One entry in a thread's history.
    ItemId
);
id_type!(
    /// One provider's native conversation inside a thread.
    ProviderSessionId
);
id_type!(
    /// One recorded context handoff.
    HandoffId
);
id_type!(
    /// One stored memory.
    MemoryId
);

/// Milliseconds since the Unix epoch.
pub type TimestampMs = i64;

/// The current time in milliseconds since the Unix epoch.
pub fn now_ms() -> TimestampMs {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as TimestampMs)
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    /// Absolute path of the main checkout.
    pub root_path: String,
    pub created_at: TimestampMs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub title: String,
    /// Absolute path of the git worktree this thread edits. `None` means the
    /// project root.
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    /// Set when this thread was forked from another one.
    pub parent_thread_id: Option<ThreadId>,
    /// The last item of the parent that the fork inherited.
    pub forked_from_item_id: Option<ItemId>,
    /// The provider session new prompts go to.
    pub active_session_id: Option<ProviderSessionId>,
    pub status: ThreadStatus,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Running,
    /// An agent is blocked on a permission decision.
    NeedsApproval,
    Failed,
    Archived,
}

/// One provider's native conversation inside a thread. Switching model or
/// provider creates (or resumes) a different session on the same thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSession {
    pub id: ProviderSessionId,
    pub thread_id: ThreadId,
    /// Stable provider key, for example `claude`, `codex`, `gemini`.
    pub provider: String,
    /// Isolated account that owns this native session. None means terminal/default.
    /// Pre-account database rows of multi-account providers have an unmatched
    /// scope ("legacy:unknown"), since their original owner cannot be inferred.
    #[serde(default)]
    pub account_id: Option<String>,
    pub model: String,
    /// The provider's own session id. `None` until the provider has started
    /// one, and again after Perihelion abandons a session that ran out of room.
    pub native_session_id: Option<String>,
    /// Ordinal of the last run this session completed, or 0 for none.
    pub last_completed_run_ordinal: u32,
    /// The model's context window in tokens, when the provider reports it.
    pub context_window: Option<u32>,
    /// Tokens the provider last reported as used in this session.
    pub used_tokens: Option<u32>,
    /// Everything this session has cost, in millionths of `cost_currency`,
    /// summed over every native session the provider started for it.
    #[serde(default)]
    pub cost_micros: Option<i64>,
    /// The cost the current native session last reported, in millionths;
    /// `None` once that native session is abandoned.
    #[serde(default)]
    pub native_cost_micros: Option<i64>,
    /// ISO 4217 code the provider reports costs in.
    #[serde(default)]
    pub cost_currency: Option<String>,
    pub created_at: TimestampMs,
}

/// The same account scope even if the menu label, order or active account changes.
pub fn provider_scope(provider: &str, account_id: Option<&str>) -> String {
    match account_id {
        Some(id) => format!("{provider}@{id}"),
        None => provider.to_owned(),
    }
}

impl ProviderSession {
    /// Routing identity used for provider/account selection and recovery.
    pub fn provider_scope(&self) -> String {
        provider_scope(&self.provider, self.account_id.as_deref())
    }

    /// Forgets the provider's own session, which is gone or abandoned. What
    /// it cost stays in [`Self::cost_micros`].
    pub fn drop_native(&mut self) {
        self.native_session_id = None;
        self.used_tokens = None;
        self.native_cost_micros = None;
    }

    /// Takes in a cost the provider reported, cumulative for its current
    /// native session, and adds what is new to [`Self::cost_micros`]. A
    /// smaller figure than the last one means a new native session began.
    /// A report in another currency than the earlier ones starts over.
    pub fn record_cost(&mut self, amount: f64, currency: &str) {
        if !amount.is_finite() || amount < 0.0 {
            return;
        }
        let reported = (amount * 1_000_000.0).round() as i64;
        let currency = currency.trim().to_uppercase();
        if self.cost_currency.as_deref() != Some(currency.as_str()) {
            self.cost_micros = None;
            self.native_cost_micros = None;
            self.cost_currency = Some(currency);
        }
        let previous = self.native_cost_micros.unwrap_or(0);
        let added = if reported >= previous {
            reported - previous
        } else {
            reported
        };
        self.cost_micros = Some(self.cost_micros.unwrap_or(0).saturating_add(added));
        self.native_cost_micros = Some(reported);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: RunId,
    pub thread_id: ThreadId,
    /// 1-based position of this run in its thread.
    pub ordinal: u32,
    pub session_id: ProviderSessionId,
    pub status: RunStatus,
    pub started_at: TimestampMs,
    pub finished_at: Option<TimestampMs>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    /// The run's changes were reverted; its items are not handed off.
    RolledBack,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Interrupted => "interrupted",
            RunStatus::RolledBack => "rolled_back",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "running" => RunStatus::Running,
            "completed" => RunStatus::Completed,
            "failed" => RunStatus::Failed,
            "interrupted" => RunStatus::Interrupted,
            "rolled_back" => RunStatus::RolledBack,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    UserMessage,
    AssistantMessage,
    /// Model reasoning. Never handed to another provider.
    Reasoning,
    /// A tool call other than a shell command or file edit.
    ToolCall,
    CommandExecution,
    FileChange,
    ProposedPlan,
    Error,
    RunInterruptResult,
    /// A marker the UI draws where a handoff happened. Not handed off itself.
    HandoffMarker,
    /// A question the agent asked the user, with the answer.
    Question,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::UserMessage => "user_message",
            ItemKind::AssistantMessage => "assistant_message",
            ItemKind::Reasoning => "reasoning",
            ItemKind::ToolCall => "tool_call",
            ItemKind::CommandExecution => "command_execution",
            ItemKind::FileChange => "file_change",
            ItemKind::ProposedPlan => "proposed_plan",
            ItemKind::Error => "error",
            ItemKind::RunInterruptResult => "run_interrupt_result",
            ItemKind::HandoffMarker => "handoff_marker",
            ItemKind::Question => "question",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user_message" => ItemKind::UserMessage,
            "assistant_message" => ItemKind::AssistantMessage,
            "reasoning" => ItemKind::Reasoning,
            "tool_call" => ItemKind::ToolCall,
            "command_execution" => ItemKind::CommandExecution,
            "file_change" => ItemKind::FileChange,
            "proposed_plan" => ItemKind::ProposedPlan,
            "error" => ItemKind::Error,
            "run_interrupt_result" => ItemKind::RunInterruptResult,
            "handoff_marker" => ItemKind::HandoffMarker,
            "question" => ItemKind::Question,
            _ => return None,
        })
    }

    /// Whether this kind is a user or assistant chat message.
    pub fn is_conversation(self) -> bool {
        matches!(self, ItemKind::UserMessage | ItemKind::AssistantMessage)
    }

    /// The role a provider sees this item as when it is replayed as history.
    pub fn role(self) -> Role {
        match self {
            ItemKind::UserMessage => Role::User,
            _ => Role::Assistant,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    InProgress,
    Completed,
    Failed,
}

impl ItemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemStatus::InProgress => "in_progress",
            ItemStatus::Completed => "completed",
            ItemStatus::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "in_progress" => ItemStatus::InProgress,
            "completed" => ItemStatus::Completed,
            "failed" => ItemStatus::Failed,
            _ => return None,
        })
    }
}

/// One entry in a thread's history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
    /// Ordinal of the run this item belongs to; 0 for imported history.
    pub run_ordinal: u32,
    /// The provider session that produced or received this item.
    pub session_id: Option<ProviderSessionId>,
    pub kind: ItemKind,
    /// Message text, command plus output, or a file-change summary.
    pub text: String,
    /// Structured detail for the UI (tool input, diff stats, exit code).
    pub detail: Option<serde_json::Value>,
    pub status: ItemStatus,
    pub run_status: Option<RunStatus>,
    pub created_at: TimestampMs,
}

/// Which slice of history a handoff carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffStrategy {
    /// The target has no native session yet: send the whole thread, budgeted.
    FullThreadSummary,
    /// The target has seen the thread before: send only what happened since.
    DeltaSinceTargetLastSeen,
    /// A fork is merging its work back into its parent thread.
    ForkDeltaSummary,
}

impl HandoffStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            HandoffStrategy::FullThreadSummary => "full_thread_summary",
            HandoffStrategy::DeltaSinceTargetLastSeen => "delta_since_target_last_seen",
            HandoffStrategy::ForkDeltaSummary => "fork_delta_summary",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "full_thread_summary" => HandoffStrategy::FullThreadSummary,
            "delta_since_target_last_seen" => HandoffStrategy::DeltaSinceTargetLastSeen,
            "fork_delta_summary" => HandoffStrategy::ForkDeltaSummary,
            _ => return None,
        })
    }
}

/// Whether a handoff reached the target provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    /// Sent, outcome unknown. Never redelivered to the same native session.
    Pending,
    /// Written into the provider's native history.
    Injected,
    /// Prepended to the user's prompt text.
    Inline,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DeliveryStatus::Pending => "pending",
            DeliveryStatus::Injected => "injected",
            DeliveryStatus::Inline => "inline",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => DeliveryStatus::Pending,
            "injected" => DeliveryStatus::Injected,
            "inline" => DeliveryStatus::Inline,
            _ => return None,
        })
    }
}

/// A recorded handoff: what was sent to which provider session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub id: HandoffId,
    pub thread_id: ThreadId,
    pub to_session_id: ProviderSessionId,
    /// The native session the history was delivered into.
    pub native_session_id: Option<String>,
    pub strategy: HandoffStrategy,
    pub covered_run_from: u32,
    pub covered_run_to: u32,
    /// Items delivered intact.
    pub item_ids: Vec<ItemId>,
    /// Items left out; the target can read them on demand.
    pub omitted_item_ids: Vec<ItemId>,
    pub status: DeliveryStatus,
    /// Size of the delivered history in bytes.
    pub bytes: u32,
    /// Time spent selecting and rendering, in microseconds.
    pub elapsed_micros: u64,
    pub created_at: TimestampMs,
}

/// How far a memory applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    /// Every project on this machine.
    User,
    /// One repository.
    Project,
    /// One branch or worktree of a repository.
    Branch,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryScope::User => "user",
            MemoryScope::Project => "project",
            MemoryScope::Branch => "branch",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user" => MemoryScope::User,
            "project" => MemoryScope::Project,
            "branch" => MemoryScope::Branch,
            _ => return None,
        })
    }
}

/// Whether the code a memory describes still looks the way it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryFreshness {
    /// The anchored code is unchanged since the memory was written or verified.
    Fresh,
    /// The anchored code changed; the memory needs a human or agent check.
    Stale,
    /// The anchor no longer exists (file or symbol removed).
    Orphaned,
    /// The memory has no code anchor, so it cannot go stale this way.
    Unanchored,
}

impl MemoryFreshness {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryFreshness::Fresh => "fresh",
            MemoryFreshness::Stale => "stale",
            MemoryFreshness::Orphaned => "orphaned",
            MemoryFreshness::Unanchored => "unanchored",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "fresh" => MemoryFreshness::Fresh,
            "stale" => MemoryFreshness::Stale,
            "orphaned" => MemoryFreshness::Orphaned,
            "unanchored" => MemoryFreshness::Unanchored,
            _ => return None,
        })
    }
}

/// The code a memory is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeAnchor {
    /// Path relative to the project root.
    pub path: String,
    /// Symbol inside the file, for example `flush_wal` or `Store::open`.
    /// `None` anchors the whole file.
    pub symbol: Option<String>,
    /// Hash of the anchored syntax node, ignoring whitespace and comments.
    pub ast_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub id: MemoryId,
    pub project_id: Option<ProjectId>,
    pub scope: MemoryScope,
    /// Branch name when `scope` is `Branch`.
    pub branch: Option<String>,
    pub text: String,
    pub anchor: Option<CodeAnchor>,
    pub freshness: MemoryFreshness,
    /// The memory this one replaces. Superseded memories are not recalled.
    pub supersedes: Option<MemoryId>,
    pub source_thread_id: Option<ThreadId>,
    pub created_at: TimestampMs,
    pub verified_at: Option<TimestampMs>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cost_adds_up_across_native_sessions() {
        let mut session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: ThreadId::generate(),
            account_id: None,
            provider: "claude".into(),
            model: "default".into(),
            native_session_id: Some("n1".into()),
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            created_at: 0,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
        };
        session.record_cost(0.10, "usd");
        session.record_cost(0.25, "USD");
        assert_eq!(session.cost_micros, Some(250_000));
        // A new native session reports from zero again.
        session.drop_native();
        session.record_cost(0.05, "USD");
        assert_eq!(session.cost_micros, Some(300_000));
        // A smaller figure without a drop also means a new native session.
        session.record_cost(0.01, "USD");
        assert_eq!(session.cost_micros, Some(310_000));
        // Nonsense is ignored; another currency starts over.
        session.record_cost(f64::NAN, "USD");
        session.record_cost(-1.0, "USD");
        assert_eq!(session.cost_micros, Some(310_000));
        session.record_cost(2.0, "EUR");
        assert_eq!(session.cost_micros, Some(2_000_000));
        assert_eq!(session.cost_currency.as_deref(), Some("EUR"));
    }

    #[test]
    fn generated_ids_are_unique_and_time_ordered() {
        let first = ItemId::generate();
        let second = ItemId::generate();
        assert_ne!(first, second);
        assert!(first <= second);
    }

    #[test]
    fn enum_string_forms_round_trip() {
        for kind in [
            ItemKind::UserMessage,
            ItemKind::AssistantMessage,
            ItemKind::Reasoning,
            ItemKind::ToolCall,
            ItemKind::CommandExecution,
            ItemKind::FileChange,
            ItemKind::ProposedPlan,
            ItemKind::Error,
            ItemKind::RunInterruptResult,
            ItemKind::HandoffMarker,
            ItemKind::Question,
        ] {
            assert_eq!(ItemKind::parse(kind.as_str()), Some(kind));
        }
        for strategy in [
            HandoffStrategy::FullThreadSummary,
            HandoffStrategy::DeltaSinceTargetLastSeen,
            HandoffStrategy::ForkDeltaSummary,
        ] {
            assert_eq!(HandoffStrategy::parse(strategy.as_str()), Some(strategy));
        }
    }

    #[test]
    fn only_user_messages_replay_as_user() {
        assert_eq!(ItemKind::UserMessage.role(), Role::User);
        assert_eq!(ItemKind::CommandExecution.role(), Role::Assistant);
        assert!(ItemKind::AssistantMessage.is_conversation());
        assert!(!ItemKind::FileChange.is_conversation());
    }
}
