//! Events delivered to the GUI and the small value types they carry.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::elicitation::Elicitation;

/// An MCP server handed to the agent in `session/new`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSpec {
    /// Display name of the server.
    pub name: String,
    /// Executable that starts the server (stdio transport).
    pub command: String,
    /// Arguments for `command`.
    pub args: Vec<String>,
    /// Environment variables as `(name, value)` pairs.
    pub env: Vec<(String, String)>,
    /// Address of a remote server; empty for a stdio one.
    pub url: String,
    /// The URL speaks SSE rather than streamable HTTP.
    pub sse: bool,
    /// HTTP headers for `url`.
    pub headers: Vec<(String, String)>,
}

/// Values and arguments can hold secrets, so only names are shown.
impl std::fmt::Debug for McpServerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerSpec")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// One content block of a prompt sent with `session/prompt`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptBlock {
    /// Plain text.
    Text(String),
    /// An inline image.
    Image {
        /// MIME type, for example `image/png`.
        mime_type: String,
        /// Base64-encoded image bytes.
        data_base64: String,
    },
    /// An inline recording.
    Audio {
        /// MIME type, for example `audio/wav`.
        mime_type: String,
        /// Base64-encoded audio bytes.
        data_base64: String,
    },
}

/// Kind of a tool call, as reported by the agent (`toolCall.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Reading files or data.
    Read,
    /// Modifying files.
    Edit,
    /// Removing files or data.
    Delete,
    /// Moving or renaming.
    Move,
    /// Searching.
    Search,
    /// Running a command.
    Execute,
    /// Internal reasoning.
    Think,
    /// Retrieving external data.
    Fetch,
    /// Switching the session mode.
    SwitchMode,
    /// Anything else, including kinds this client does not know.
    #[serde(other)]
    Other,
}

/// Execution status of a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Not started yet (for example waiting for approval).
    Pending,
    /// Running.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
    /// A status this client does not know.
    #[serde(other)]
    Unknown,
}

/// Status of a plan entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// Not started.
    Pending,
    /// Being worked on.
    InProgress,
    /// Done.
    Completed,
    /// A status this client does not know.
    #[serde(other)]
    Unknown,
}

/// Kind of a permission option offered by the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionKind {
    /// Allow this one time.
    AllowOnce,
    /// Allow and remember the choice.
    AllowAlways,
    /// Reject this one time.
    RejectOnce,
    /// Reject and remember the choice.
    RejectAlways,
    /// A kind this client does not know.
    #[serde(other)]
    Other,
}

/// One entry of an agent plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// Human readable description of the step.
    pub content: String,
    /// Current status of the step.
    pub status: PlanStatus,
}

/// A file diff attached to a tool call update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDiff {
    /// Path of the changed file, exactly as the agent sent it.
    pub path: String,
    /// Previous content, `None` for a new file.
    pub old_text: Option<String>,
    /// New content.
    pub new_text: String,
}

/// One choice in a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    /// Identifier to send back through [`PermissionDecision::Selected`].
    pub id: String,
    /// Label to show to the user.
    pub label: String,
    /// What the option does.
    pub kind: PermissionKind,
}

/// The user's answer to a [`AgentEvent::PermissionRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// The user picked the option with this id.
    Selected(String),
    /// The user dismissed the request.
    Cancelled,
}

/// A model the agent offers for a session (`models.availableModels`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    /// Id to pass to `session/set_model`.
    pub id: String,
    /// Label to show.
    pub name: String,
    /// What the model is good for, when the agent says.
    pub description: Option<String>,
}

/// A session mode the agent offers (`modes.availableModes`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeOption {
    /// Id to pass to `session/set_mode`.
    pub id: String,
    /// Label to show.
    pub name: String,
    /// What the mode does, when the agent says.
    pub description: Option<String>,
}

/// One choice of a select config option.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSelectOption {
    /// Value to pass to `session/set_config_option`.
    pub value: String,
    /// Label to show.
    pub name: String,
    /// What the choice does, when the agent says.
    pub description: Option<String>,
    /// Label of the group this choice is listed under, `None` when flat.
    pub group: Option<String>,
}

/// A select-type session config option (`configOptions`), for example a
/// thought level.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOption {
    /// Id to pass to `session/set_config_option`.
    pub id: String,
    /// Label to show.
    pub name: String,
    /// Semantic category (`model`, `mode`, `thought_level`, ...), if any.
    pub category: Option<String>,
    /// Value currently selected.
    pub current_value: String,
    /// Choices, flattened across groups.
    pub options: Vec<ConfigSelectOption>,
}

/// One of the agent's own sessions, as `session/list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionInfo {
    /// The agent's session id, for `session/load` or `session/resume`.
    pub session_id: String,
    /// The directory the session ran in, when the agent says.
    pub cwd: Option<PathBuf>,
    /// A human-readable title, when the agent has one.
    pub title: Option<String>,
    /// When the session last changed (ISO 8601), when the agent says.
    pub updated_at: Option<String>,
}

/// Everything an agent reports about the models, modes and config options of
/// a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfig {
    /// Currently selected model id.
    pub current_model_id: Option<String>,
    /// Models the agent offers.
    pub available_models: Vec<ModelOption>,
    /// Currently selected mode id.
    pub current_mode_id: Option<String>,
    /// Modes the agent offers.
    pub available_modes: Vec<ModeOption>,
    /// Select config options.
    pub config_options: Vec<ConfigOption>,
}

impl SessionConfig {
    /// Whether the agent reported nothing at all.
    pub fn is_empty(&self) -> bool {
        self.current_model_id.is_none()
            && self.available_models.is_empty()
            && self.current_mode_id.is_none()
            && self.available_modes.is_empty()
            && self.config_options.is_empty()
    }
}

/// A way to sign in that the agent advertised in `initialize` (`authMethods`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethod {
    /// Id to pass to [`crate::AgentConnection::authenticate`].
    pub id: String,
    /// Label to show.
    pub name: String,
    /// What the method does, when the agent says.
    pub description: Option<String>,
    /// Set for a `"type": "terminal"` method: the user signs in by running
    /// the agent's own program with these extra arguments in a terminal.
    /// Never pass such a method to `authenticate`.
    pub terminal: Option<TerminalAuth>,
}

/// How to run a terminal sign-in method: the agent's launch command with
/// `args` appended and `env` applied on top of the launch environment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TerminalAuth {
    /// Arguments appended to the agent's own launch arguments.
    pub args: Vec<String>,
    /// Environment variables set for the sign-in run.
    pub env: Vec<(String, String)>,
}

/// How an agent's own subagent stands (`subagent_update.state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentState {
    Running,
    RequiresAction,
    /// Done, with the stop reason when the agent gives one.
    Idle(Option<String>),
    /// The agent can no longer see it.
    Unknown,
}

/// Everything the connection reports to the GUI.
///
/// Money a session has spent so far, as the agent reports it in a usage
/// update. The amount is cumulative for the agent's own session.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCost {
    /// Amount in `currency`, for example `0.42`.
    pub amount: f64,
    /// ISO 4217 code, for example `USD`.
    pub currency: String,
}

/// One command an agent offers, named without its leading `/`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Events arrive in the order the agent produced them. The last event is
/// always [`AgentEvent::Exited`]; the channel closes right after it.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// The `initialize` handshake finished. Always the first event.
    Initialized {
        /// Agent name from `agentInfo`, or the launch name when absent.
        agent_name: String,
        /// Agent version from `agentInfo`, empty when absent.
        agent_version: String,
        /// Negotiated ACP protocol version.
        protocol_version: u32,
        /// Whether `load_session` may be called.
        can_load_session: bool,
        /// Whether `resume_session` may be called.
        can_resume_session: bool,
    },
    /// A session was created, loaded or resumed.
    SessionStarted {
        /// ACP session id; pass it to `prompt` and `cancel`.
        session_id: String,
    },
    /// Models, modes and config options of a session. Sent right before
    /// [`AgentEvent::SessionStarted`], only when the agent reported any.
    SessionConfig {
        /// Session the config belongs to.
        session_id: String,
        /// What the agent reported.
        config: SessionConfig,
    },
    /// The agent changed its config options (a `config_option_update`
    /// notification or the answer to `session/set_config_option`). Carries the
    /// full new list.
    ConfigOptionsUpdated {
        /// Session the options belong to.
        session_id: String,
        /// The full list of options.
        config_options: Vec<ConfigOption>,
    },
    /// The agent answered a `session/set_config_option` or
    /// `session/set_model`; what that changed was reported before this.
    ConfigOptionAnswered {
        /// Session the option belongs to.
        session_id: String,
        /// The option that was set; `model` for a `session/set_model`.
        config_id: String,
        /// What was asked for.
        value: String,
        /// Whether the agent took it.
        ok: bool,
    },
    /// The session mode changed: a `current_mode_update` notification or a
    /// successful `session/set_mode`.
    ModeUpdated {
        /// Session whose mode changed.
        session_id: String,
        /// Id of the new mode.
        mode_id: String,
    },
    /// The slash commands the agent offers in this session, replacing any
    /// earlier list.
    CommandsUpdated {
        /// Session the commands belong to.
        session_id: String,
        /// The full list.
        commands: Vec<AgentCommand>,
    },
    /// What the user is likely to write next, as the agent predicts it after a
    /// turn. `None` withdraws the last prediction.
    PromptSuggested {
        /// Session the prediction belongs to.
        session_id: String,
        /// The predicted message.
        text: Option<String>,
    },
    /// A chunk of the agent's reply text.
    MessageChunk {
        /// Session the chunk belongs to.
        session_id: String,
        /// Text to append.
        text: String,
    },
    /// An image in the active native session's assistant message. Only
    /// sanitized preview pixels cross the transport/UI boundary. A rejected
    /// image is represented without its source, MIME, URI or encoded data.
    AssistantImage {
        session_id: String,
        preview: Option<perihelion_core::assistant_image::PreviewPixels>,
    },
    /// The pictures a tool call returned, beside its update.
    ToolImages {
        /// Session the call belongs to.
        session_id: String,
        /// Id of the call.
        tool_call_id: String,
        /// At most [`perihelion_core::assistant_image::TOOL_IMAGES`].
        images: Vec<perihelion_core::assistant_image::ToolImage>,
    },
    /// A chunk of the agent's reasoning text.
    ThoughtChunk {
        /// Session the chunk belongs to.
        session_id: String,
        /// Text to append.
        text: String,
    },
    /// The agent started a tool call.
    ToolCall {
        /// Session the call belongs to.
        session_id: String,
        /// Id used by later updates.
        tool_call_id: String,
        /// Short description of the call.
        title: String,
        /// Kind of the call.
        kind: ToolKind,
        /// Initial status.
        status: ToolStatus,
        /// Raw tool input, `Null` when the agent sent none.
        raw_input: serde_json::Value,
        /// File paths the call touches, as sent by the agent.
        locations: Vec<String>,
    },
    /// Progress on a tool call. Only the fields the agent sent are `Some`.
    ToolCallUpdate {
        /// Session the call belongs to.
        session_id: String,
        /// Id of the tool call being updated.
        tool_call_id: String,
        /// New status, if it changed.
        status: Option<ToolStatus>,
        /// New title, if it changed.
        title: Option<String>,
        /// Text content blocks of the update, joined with newlines.
        content_text: Option<String>,
        /// First diff of the update, if any.
        diff: Option<ToolDiff>,
    },
    /// The agent started one of its own subagents, or reports on one. Only
    /// sent to a client that declared it shows them; the subagent's messages
    /// and tool calls then come as events of its own session.
    Subagent {
        /// The session that runs it.
        session_id: String,
        /// The subagent's session.
        subagent_id: String,
        title: Option<String>,
        description: Option<String>,
        state: Option<SubagentState>,
    },
    /// A message between a session and one of its subagents.
    SessionMessage {
        /// The session whose history it belongs to.
        session_id: String,
        sender: Option<String>,
        recipient: Option<String>,
        text: String,
    },
    /// The agent's plan changed.
    Plan {
        /// Session the plan belongs to.
        session_id: String,
        /// The full list of entries.
        entries: Vec<PlanEntry>,
    },
    /// Context window usage.
    Usage {
        /// Session the numbers belong to.
        session_id: String,
        /// Tokens currently in context.
        used_tokens: u64,
        /// Total context window size in tokens.
        context_window: u64,
        /// What the session has cost so far, when the agent reports it.
        cost: Option<UsageCost>,
    },
    /// What a tool call, or a permission request for it, says it changes.
    /// Sent beside [`AgentEvent::ToolCall`] and its updates, and ahead of
    /// [`AgentEvent::PermissionRequest`].
    ToolPaths {
        /// Tool call this is about.
        tool_call_id: String,
        /// The kind, when this message states one.
        kind: Option<ToolKind>,
        /// Every path named as changed; `None` when some part of the change
        /// could not be read, so no folder check may approve it.
        paths: Option<Vec<String>>,
        /// The commands its raw input names, empty text for an unreadable one.
        commands: Vec<String>,
        /// Every path it names anywhere, for rules and protected files.
        named: Vec<String>,
    },
    /// A tool call that codex-acp says is an MCP server's tool.
    McpCall {
        /// The tool call.
        tool_call_id: String,
        /// Name of the server it goes to.
        server: String,
        /// Name of the tool on that server.
        tool: String,
    },
    /// codex-acp did not start a server it was handed, or it failed: a server
    /// of that name in this session is not the one handed over.
    McpUnavailable {
        /// The server's name.
        server: String,
    },
    /// The permission request that follows is for running an MCP tool. Sent
    /// ahead of [`AgentEvent::PermissionRequest`].
    McpApproval {
        /// The tool call of the request.
        tool_call_id: String,
        /// Server and tool, when the request names them itself
        /// (claude-agent-acp, for a server this client handed it). `None` when
        /// they are those of the [`AgentEvent::McpCall`] with this id
        /// (codex-acp).
        named: Option<(String, String)>,
    },
    /// The agent asks for permission. Answer with
    /// [`crate::AgentConnection::respond_permission`].
    PermissionRequest {
        /// Id to answer with.
        request_id: String,
        /// Session the request belongs to.
        session_id: String,
        /// Tool call the permission is about.
        tool_call_id: String,
        /// Title of the tool call, empty when the agent sent none.
        title: String,
        /// Choices to present.
        options: Vec<PermissionOption>,
    },
    /// The agent asks the user a question (`elicitation/create`). Answer with
    /// [`crate::AgentConnection::respond_question`].
    Question {
        /// Id to answer with.
        request_id: String,
        /// Session it belongs to; `None` when it is tied to a request only.
        session_id: Option<String>,
        /// What the agent says about it, as Markdown.
        message: String,
        /// The form or the link.
        elicitation: Box<Elicitation>,
    },
    /// The agent took a permission request back; it needs no answer.
    PermissionWithdrawn {
        /// The request.
        request_id: String,
    },
    /// The agent took a question back; it can no longer be answered.
    QuestionWithdrawn {
        /// The request.
        request_id: String,
    },
    /// The agent says the visit of a link question is over.
    QuestionCompleted {
        /// The request.
        request_id: String,
    },
    /// A prompt turn ended.
    PromptFinished {
        /// Session the turn belongs to.
        session_id: String,
        /// Wire value of the stop reason (`end_turn`, `max_tokens`,
        /// `max_turn_requests`, `refusal`, `cancelled`), or `error` when the
        /// prompt request itself failed (an [`AgentEvent::Error`] precedes it).
        stop_reason: String,
    },
    /// One line the agent wrote to stderr, or non-JSON noise on stdout.
    Stderr {
        /// The line without its trailing newline.
        line: String,
    },
    /// A recoverable problem, for example a failed request or a refused write.
    Error {
        /// Human readable description.
        message: String,
    },
    /// The agent process ended. Always the last event.
    Exited {
        /// Exit code, `None` when killed by a signal.
        code: Option<i32>,
    },
    /// A request failed because the agent is not signed in (error code
    /// -32000). An [`AgentEvent::Error`] follows for the failed request.
    AuthRequired {
        /// Sign-in methods the agent advertised, possibly empty.
        methods: Vec<AuthMethod>,
    },
    /// [`crate::AgentConnection::authenticate`] succeeded.
    Authenticated {
        /// The method that was used.
        method_id: String,
    },
}
