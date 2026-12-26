//! The ACP client: one child process, three helper threads, a handle.
//!
//! Threads: a writer draining an unbounded queue into the child's stdin (so
//! handle methods never block on a full pipe), a reader parsing stdout, and a
//! stderr forwarder. All shared state lives in [`Core`] behind one mutex.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::account_quota::{AccountQuotaError, AccountQuotaSnapshot};
use crate::elicitation::{self, Answers, Elicitation};
use crate::error::{AcpError, Result};
use crate::event::{
    AgentEvent, AuthMethod, ConfigOption, McpServerSpec, PermissionDecision, PromptBlock,
};
use crate::fsops::{self, FsError};
use crate::launch::AgentLaunch;
use crate::shell_env::{login_path, resolve_program, run_with_timeout};
use crate::wire::{self, PROTOCOL_VERSION};

/// How long [`AgentConnection::spawn`] waits for the `initialize` answer.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
/// JSON-RPC error code agents use for "authentication required".
const AUTH_REQUIRED_CODE: i64 = -32000;
/// How long a shut down agent gets to exit on stdin EOF before it is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);
/// How long the reader waits for the child to be reaped after stdout closed.
const REAP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RPC_LINE: usize = 32 * 1024 * 1024;
const IMAGE_ATTEMPTS_PER_PROMPT: u8 = 3;
/// Most `session/list` pages [`AgentConnection::list_sessions`] follows.
pub const LIST_PAGES: usize = 10;
/// `session/update` kinds that carry conversation history. While a
/// `session/load` is replaying, these are dropped: the client already has the
/// history and must not record it twice.
const HISTORY_UPDATES: [&str; 9] = [
    "user_message_chunk",
    "agent_message_chunk",
    "agent_thought_chunk",
    "tool_call",
    "tool_call_update",
    "plan",
    "subagent_update",
    "session_message",
    "session_message_chunk",
];

/// Most subagents of one agent process that are followed.
const MAX_SUBAGENTS: usize = 2048;

/// What a subagent's session may report; the rest would change the chat's own.
fn subagent_event(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::MessageChunk { .. }
            | AgentEvent::ThoughtChunk { .. }
            | AgentEvent::ToolCall { .. }
            | AgentEvent::ToolCallUpdate { .. }
            | AgentEvent::ToolImages { .. }
            | AgentEvent::ToolPaths { .. }
            | AgentEvent::McpCall { .. }
            | AgentEvent::Plan { .. }
            | AgentEvent::Subagent { .. }
            | AgentEvent::SessionMessage { .. }
            | AgentEvent::ConfigOptionsUpdated { .. }
    )
}

/// How [`AgentConnection::restore_session`] brought a stored session back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRestore {
    /// `session/resume`: the agent restored its context without replaying it.
    Resumed,
    /// `session/load`: the agent replayed its history, which this client
    /// dropped because the caller already has it.
    Loaded,
}

impl SessionRestore {
    fn method(self) -> &'static str {
        match self {
            SessionRestore::Resumed => "session/resume",
            SessionRestore::Loaded => "session/load",
        }
    }
}

/// Where the outcome of a restore request goes, for blocking callers.
type RestoreDone = mpsc::Sender<std::result::Result<(), String>>;

/// Options for the client side of the connection.
///
/// Perihelion never writes files for an agent: `fs/write_text_file` would change a
/// file with no permission asked for it, so it is neither offered nor served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientOptions {
    /// Advertise and serve `fs/read_text_file` (confined to the session cwd).
    pub allow_fs_read: bool,
    /// Client name sent in `clientInfo`.
    pub client_name: String,
    /// Client version sent in `clientInfo`.
    pub client_version: String,
    /// More directories the file requests may reach besides the session cwd,
    /// such as the other repositories of a multi-repo project.
    pub extra_roots: Vec<PathBuf>,
    /// Permit bounded typed assistant images in the primary recorded chat.
    pub assistant_images: bool,
    /// The agent is to be started with its own rules for asking first. The
    /// engine adds them; the connection only remembers it.
    pub asks_first: bool,
    /// Ask for the next message the user is likely to write, which an agent
    /// that predicts one then sends after a turn.
    pub prompt_suggestions: bool,
    /// Show the agent's own subagents: each then reports as a session of its
    /// own, whose events carry that session's id.
    pub subagents: bool,
    /// The `_meta` of the requests that open, resume or load a session: what one
    /// agent takes beyond the protocol.
    pub session_meta: Option<Value>,
}

impl Default for ClientOptions {
    /// File reading on, client name `perihelion`, this crate's version.
    fn default() -> Self {
        Self {
            allow_fs_read: true,
            client_name: "perihelion".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            extra_roots: Vec::new(),
            assistant_images: false,
            asks_first: false,
            prompt_suggestions: false,
            subagents: false,
            session_meta: None,
        }
    }
}

/// What to do with the response to a request we sent.
enum Pending {
    Initialize(mpsc::Sender<std::result::Result<(), String>>),
    NewSession {
        cwd: PathBuf,
    },
    Restore {
        how: SessionRestore,
        session_id: String,
        cwd: PathBuf,
        done: Option<RestoreDone>,
    },
    Prompt {
        session_id: String,
        image_attempts: u8,
    },
    SetModel {
        session_id: String,
        model_id: String,
    },
    SetMode {
        session_id: String,
        mode_id: String,
    },
    SetConfigOption {
        session_id: String,
        config_id: String,
        value: String,
    },
    Authenticate {
        method_id: String,
    },
    AccountQuota(mpsc::Sender<std::result::Result<AccountQuotaSnapshot, AccountQuotaError>>),
    ListSessions(mpsc::Sender<std::result::Result<Value, String>>),
}

impl Pending {
    fn method(&self) -> &'static str {
        match self {
            Pending::Initialize(_) => "initialize",
            Pending::NewSession { .. } => "session/new",
            Pending::Restore { how, .. } => how.method(),
            Pending::Prompt { .. } => "session/prompt",
            Pending::SetModel { .. } => "session/set_model",
            Pending::SetMode { .. } => "session/set_mode",
            Pending::SetConfigOption { .. } => "session/set_config_option",
            Pending::Authenticate { .. } => "authenticate",
            Pending::ListSessions(_) => "session/list",
            Pending::AccountQuota(_) => "quota/status",
        }
    }
}

/// A permission request waiting for the user.
struct PendingPermission {
    rpc_id: Value,
    session_id: String,
}

/// Most questions one agent may have open at once.
const MAX_QUESTIONS: usize = 16;

/// A question waiting for the user.
struct PendingQuestion {
    rpc_id: Value,
    session_id: Option<String>,
    elicitation: Elicitation,
}

#[derive(Default)]
struct State {
    pending: HashMap<u64, Pending>,
    permissions: HashMap<String, PendingPermission>,
    questions: HashMap<String, PendingQuestion>,
    session_roots: HashMap<String, PathBuf>,
    /// Each subagent's session, with the session at the top of its chain.
    subagents: HashMap<String, String>,
    /// Sessions whose modes are a config option, with that option's id.
    mode_options: HashMap<String, String>,
    /// Sessions that have not offered any mode yet.
    modeless: HashSet<String>,
    /// Config options an agent sent for a session before it answered with it.
    early_options: HashMap<String, Vec<ConfigOption>>,
    next_permission: u64,
    /// The turn was cancelled and no prompt has gone since: whatever the agent
    /// still asks for is cancelled too.
    stopped: bool,
    // Connection-local only. An auth boundary also invalidates in-flight responses.
    quota_epoch: u64,
    quota_enabled: bool,
    quota_updates: u64,
    quota: Option<AccountQuotaSnapshot>,
    auth_methods: Vec<AuthMethod>,
    /// Sessions whose `session/load` history replay is being dropped.
    replaying: HashSet<String>,
    /// Fresh native sessions with no outbound image input, never restored
    /// sessions with unknown provenance. Scope is the live connection only.
    image_sessions: HashSet<String>,
}

struct Core {
    launch_name: String,
    options: ClientOptions,
    /// Canonical spawn directory, the fs root for sessions without their own.
    root: PathBuf,
    events: async_channel::Sender<AgentEvent>,
    outgoing: async_channel::Sender<String>,
    state: Mutex<State>,
    next_id: AtomicU64,
    can_load_session: AtomicBool,
    can_resume_session: AtomicBool,
    can_list_sessions: AtomicBool,
    advertises_quota: AtomicBool,
    quota_read_gate: Mutex<()>,
    supports_images: AtomicBool,
    supports_audio: AtomicBool,
    mcp_http: AtomicBool,
    mcp_sse: AtomicBool,
    closing: AtomicBool,
    exited: AtomicBool,
    child: Mutex<Child>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read one `\n`-terminated line, lossily decoded, without the line ending.
/// Returns `None` at EOF or on a read error.
fn read_line(reader: &mut impl BufRead) -> Option<String> {
    let mut buf = Vec::new();
    match reader.read_until(b'\n', &mut buf) {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            Some(String::from_utf8_lossy(&buf).into_owned())
        }
    }
}

/// Bound memory without treating the remainder of an oversized line as a
/// fresh JSON-RPC message. Never expose discarded bytes as stderr or logs.
pub(crate) fn read_rpc_line(reader: &mut impl BufRead, limit: usize) -> Option<String> {
    let mut line = Vec::new();
    let mut overflow = false;
    loop {
        let chunk = reader.fill_buf().ok()?;
        if chunk.is_empty() {
            if line.is_empty() || overflow {
                return None;
            }
            break;
        }
        let end = chunk.iter().position(|&c| c == b'\n');
        let count = end.map_or(chunk.len(), |i| i + 1);
        if !overflow {
            if line.len().saturating_add(count) <= limit {
                line.extend_from_slice(&chunk[..count]);
            } else {
                overflow = true;
                line.clear();
            }
        }
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    Some(String::from_utf8_lossy(&line).into_owned())
}

fn parse_params<T: DeserializeOwned>(params: Option<&Value>) -> Option<T> {
    serde_json::from_value(params?.clone()).ok()
}

impl Core {
    fn emit(&self, event: AgentEvent) {
        // The receiver may be gone; the GUI is then not interested any more.
        let _ = self.events.try_send(event);
    }

    /// New config options of a session, followed by its mode when that is one
    /// of them.
    fn emit_config_options(&self, session_id: String, config_options: Vec<ConfigOption>) {
        let option = {
            let mut state = lock(&self.state);
            // Kept for the answer that starts the session, which may hold
            // none of them.
            let starting = state.pending.values().any(|pending| match pending {
                Pending::Restore { session_id: id, .. } => *id == session_id,
                Pending::NewSession { .. } => !state.session_roots.contains_key(&session_id),
                _ => false,
            });
            if starting {
                state.early_options.insert(session_id, config_options);
                return;
            }
            // Modes first offered after the session started.
            if let Some(option) = wire::mode_option(&config_options)
                && state.modeless.remove(&session_id)
            {
                state
                    .mode_options
                    .insert(session_id.clone(), option.id.clone());
            }
            state.mode_options.get(&session_id).cloned()
        };
        let mode_id = option.and_then(|id| {
            let option = config_options.iter().find(|option| option.id == id)?;
            Some(option.current_value.clone())
        });
        let session = session_id.clone();
        self.emit(AgentEvent::ConfigOptionsUpdated {
            session_id,
            config_options,
        });
        if let Some(mode_id) = mode_id {
            self.emit(AgentEvent::ModeUpdated {
                session_id: session,
                mode_id,
            });
        }
    }

    fn send_json(&self, value: &Value) -> Result<()> {
        self.outgoing
            .try_send(value.to_string())
            .map_err(|_| AcpError::Closed)
    }

    fn send_request(&self, method: &str, params: Value, pending: Pending) -> Result<()> {
        self.send_request_id(method, params, pending).map(|_| ())
    }

    /// Like [`Core::send_request`], returning the request id.
    fn send_request_id(&self, method: &str, params: Value, pending: Pending) -> Result<u64> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        // Register before sending so a fast response cannot be missed.
        lock(&self.state).pending.insert(id, pending);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_json(&message)
            .inspect_err(|_| {
                lock(&self.state).pending.remove(&id);
            })
            .map(|()| id)
    }

    /// The `mcpServers` array of a session request.
    fn mcp_json(&self, servers: &[McpServerSpec]) -> Vec<Value> {
        mcp_servers_json(
            servers,
            self.mcp_http.load(Ordering::SeqCst),
            self.mcp_sse.load(Ordering::SeqCst),
        )
    }

    fn add_meta(&self, params: &mut Value) {
        if let Some(meta) = &self.options.session_meta {
            params["_meta"] = meta.clone();
        }
    }

    /// Sends `session/resume` or `session/load` for `session_id`. With `done`
    /// the outcome goes there instead of becoming an [`AgentEvent::Error`].
    fn send_restore(
        &self,
        how: SessionRestore,
        session_id: &str,
        cwd: PathBuf,
        mcp_servers: &[McpServerSpec],
        done: Option<RestoreDone>,
    ) -> Result<u64> {
        let mut params = json!({
            "sessionId": session_id,
            "cwd": cwd,
            "mcpServers": self.mcp_json(mcp_servers),
        });
        self.add_meta(&mut params);
        {
            let mut state = lock(&self.state);
            state.image_sessions.remove(session_id);
            if how == SessionRestore::Loaded {
                state.replaying.insert(session_id.to_owned());
            }
        }
        let pending = Pending::Restore {
            how,
            session_id: session_id.to_owned(),
            cwd,
            done,
        };
        self.send_request_id(how.method(), params, pending)
    }

    /// Restores `session_id` with `how` and waits up to `timeout` for the
    /// agent's answer. On success the usual `SessionConfig`/`SessionStarted`
    /// events are already queued on the event channel when this returns.
    fn restore_blocking(
        &self,
        how: SessionRestore,
        session_id: &str,
        cwd: PathBuf,
        mcp_servers: &[McpServerSpec],
        timeout: Duration,
    ) -> std::result::Result<(), String> {
        let (done_tx, done_rx) = mpsc::channel();
        let id = self
            .send_restore(how, session_id, cwd, mcp_servers, Some(done_tx))
            .map_err(|e| e.to_string())?;
        match done_rx.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // A late answer must not start the session behind the caller's
                // back. A late `session/load` replay stays filtered.
                let mut state = lock(&self.state);
                state.pending.remove(&id);
                state.early_options.remove(session_id);
                Err(format!(
                    "{} got no answer within {} seconds",
                    how.method(),
                    timeout.as_secs()
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("the agent exited before it answered".to_owned())
            }
        }
    }

    fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        self.send_json(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn respond(&self, id: Value, result: Value) {
        let _ = self.send_json(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn respond_error(&self, id: Value, code: i64, message: &str) {
        let _ = self.send_json(
            &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        );
    }

    fn permission_response(decision: &PermissionDecision) -> Value {
        match decision {
            PermissionDecision::Selected(option_id) => {
                json!({"outcome": {"outcome": "selected", "optionId": option_id}})
            }
            PermissionDecision::Cancelled => json!({"outcome": {"outcome": "cancelled"}}),
        }
    }

    /// Close the outgoing queue (the child sees stdin EOF) and kill the child
    /// if it does not exit within the grace period. Does not block.
    fn shutdown(self: &Arc<Self>) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        self.clear_account_quota();
        self.outgoing.close();
        let core = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("acp-reaper".into())
            .spawn(move || {
                let deadline = Instant::now() + SHUTDOWN_GRACE;
                while Instant::now() < deadline {
                    if core.exited.load(Ordering::SeqCst) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                if !core.exited.load(Ordering::SeqCst) {
                    let _ = lock(&core.child).kill();
                }
            });
        if spawned.is_err() {
            let _ = lock(&self.child).kill();
        }
    }

    fn clear_account_quota(&self) {
        let mut state = lock(&self.state);
        state.quota_epoch = state.quota_epoch.wrapping_add(1);
        state.quota_enabled = false;
        state.quota = None;
    }

    fn session_root(&self, session_id: &str) -> PathBuf {
        let state = lock(&self.state);
        let session_id = state
            .subagents
            .get(session_id)
            .map_or(session_id, String::as_str);
        state
            .session_roots
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| self.root.clone())
    }

    /// The root a file request is confined to: the session cwd, or the
    /// extra root that holds `path`.
    fn fs_root(&self, session_id: &str, path: &Path) -> PathBuf {
        let mut roots = vec![self.session_root(session_id)];
        roots.extend(self.options.extra_roots.iter().cloned());
        fsops::pick_root(&roots, path)
    }

    // ---- incoming messages -------------------------------------------------

    fn handle_line(&self, line: &str) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            // A malformed JSON frame may contain private encoded content.
            if line.trim_start().starts_with(['{', '[']) {
                return;
            }
            self.emit(AgentEvent::Stderr {
                line: line.to_owned(),
            });
            return;
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        match (method, id) {
            (Some(method), Some(id)) => self.handle_request(method, id, message.get("params")),
            (Some(method), None) => self.handle_notification(method, message.get("params")),
            (None, Some(id)) => self.handle_response(&id, &message),
            (None, None) => log::debug!("ignoring message without method and id"),
        }
    }

    fn handle_notification(&self, method: &str, params: Option<&Value>) {
        if method == "$/cancel_request" {
            return self.cancel_request(params);
        }
        if method == "elicitation/complete" {
            return self.complete_link(params);
        }
        if method == "auth/status_update" {
            lock(&self.state).image_sessions.clear();
            self.clear_account_quota();
            return;
        }
        if method == "quota/status_update" {
            let mut state = lock(&self.state);
            if state.quota_enabled && self.advertises_quota.load(Ordering::SeqCst) {
                state.quota_updates = state.quota_updates.wrapping_add(1);
                state.quota = params.and_then(|p| AccountQuotaSnapshot::parse(p).ok());
            }
            return;
        }
        if method == "session/update" {
            let named = params.map(|params| self.name_subagent_calls(params, "update"));
            let params = named.as_ref().map(|(params, _)| params.as_ref()).or(params);
            let of_subagent = named.as_ref().is_some_and(|(_, subagent)| *subagent);
            if self.is_replayed_history(params) {
                return;
            }
            if let Some(params) = params
                && params
                    .pointer("/update/sessionUpdate")
                    .and_then(Value::as_str)
                    == Some("agent_message_chunk")
                && let Some(content) = params.pointer("/update/content")
                && content.get("type").and_then(Value::as_str) == Some("image")
            {
                if let Some(session) = params.get("sessionId").and_then(Value::as_str) {
                    self.handle_assistant_image(session, content);
                }
                return;
            }
            for event in params.map(wire::session_update_events).unwrap_or_default() {
                // A subagent's modes, commands and context are not the chat's.
                if of_subagent && !subagent_event(&event) {
                    continue;
                }
                match event {
                    AgentEvent::ConfigOptionsUpdated {
                        session_id,
                        config_options,
                    } => self.emit_config_options(session_id, config_options),
                    // Only a chat keeps the pictures of its tool calls.
                    AgentEvent::ToolImages { .. } if !self.options.assistant_images => {}
                    event => self.emit(event),
                }
            }
        } else {
            log::debug!("ignoring notification `{method}`");
        }
    }

    /// Only an actual in-flight prompt in a new, text-only native session
    /// may produce previews. Tool output, replies for another session,
    /// user-image echoes and untrusted source locators never reach decoding.
    fn handle_assistant_image(&self, session: &str, content: &Value) {
        if !self.options.assistant_images || session.is_empty() || session.len() > 256 {
            return;
        }
        if let Some(annotations) = content.get("annotations").filter(|value| !value.is_null()) {
            let Some(fields) = annotations.as_object() else {
                return;
            };
            if let Some(audience) = fields.get("audience").filter(|value| !value.is_null())
                && !audience
                    .as_array()
                    .is_some_and(|roles| roles.iter().any(|role| role.as_str() == Some("user")))
            {
                return;
            }
        }
        let request_id = {
            let mut state = lock(&self.state);
            if !state.image_sessions.contains(session) {
                return;
            }
            let mut prompts = state
                .pending
                .iter_mut()
                .filter_map(|(id, pending)| match pending {
                    Pending::Prompt {
                        session_id,
                        image_attempts,
                    } if session_id == session => Some((*id, image_attempts)),
                    _ => None,
                });
            let Some((id, attempts)) = prompts.next() else {
                return;
            };
            if prompts.next().is_some() || *attempts == 0 {
                return;
            }
            *attempts -= 1;
            id
        };
        let preview = content
            .get("mimeType")
            .and_then(Value::as_str)
            .zip(content.get("data").and_then(Value::as_str))
            .and_then(|(mime, data)| perihelion_core::assistant_image::normalize_image(mime, data));
        // The UI may have cancelled or blocked the session during decode.
        let state = lock(&self.state);
        if state.image_sessions.contains(session) && state.pending.contains_key(&request_id) {
            self.emit(AgentEvent::AssistantImage {
                session_id: session.to_owned(),
                preview,
            });
        }
    }

    /// Notes the subagent `params` announces, and gives the tool calls of a
    /// subagent ids of their own: an agent may count them per session. Returns
    /// the params and whether they are a subagent's.
    fn name_subagent_calls<'a>(&self, params: &'a Value, call: &str) -> (Cow<'a, Value>, bool) {
        let Some(session) = params.get("sessionId").and_then(Value::as_str) else {
            return (Cow::Borrowed(params), false);
        };
        let mut state = lock(&self.state);
        if params
            .pointer("/update/sessionUpdate")
            .and_then(Value::as_str)
            == Some("subagent_update")
            && let Some(child) = params
                .pointer("/update/sessionId")
                .and_then(wire::session_name)
            && child != session
            // A chat's own session is nobody's subagent.
            && !state.session_roots.contains_key(&child)
            && state.subagents.len() < MAX_SUBAGENTS
        {
            let root = state.subagents.get(session).cloned();
            state
                .subagents
                .insert(child, root.unwrap_or_else(|| session.to_owned()));
        }
        if !state.subagents.contains_key(session) {
            return (Cow::Borrowed(params), false);
        }
        drop(state);
        let mut params = params.clone();
        let prefix = format!("{}:", params["sessionId"].as_str().unwrap_or_default());
        if let Some(Value::String(id)) = params.get_mut(call).and_then(|c| c.get_mut("toolCallId"))
        {
            id.insert_str(0, &prefix);
        }
        (Cow::Owned(params), true)
    }

    /// Whether `params` is a history update of a session whose `session/load`
    /// replay is being dropped.
    fn is_replayed_history(&self, params: Option<&Value>) -> bool {
        let Some(params) = params else { return false };
        let kind = params
            .pointer("/update/sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !HISTORY_UPDATES.contains(&kind) {
            return false;
        }
        params
            .get("sessionId")
            .and_then(Value::as_str)
            .is_some_and(|id| {
                let state = lock(&self.state);
                let root = state.subagents.get(id).map_or(id, String::as_str);
                state.replaying.contains(root)
            })
    }

    fn handle_request(&self, method: &str, id: Value, params: Option<&Value>) {
        if lock(&self.state).stopped {
            match method {
                "session/request_permission" => self.respond(
                    id,
                    Core::permission_response(&PermissionDecision::Cancelled),
                ),
                "elicitation/create" => self.respond(id, json!({"action": "cancel"})),
                _ => self.respond_error(id, -32800, "the user stopped this turn"),
            }
            return;
        }
        match method {
            "session/request_permission" => self.handle_permission_request(id, params),
            "elicitation/create" => self.handle_elicitation(id, params),
            "fs/read_text_file" => self.handle_read(id, params),
            // Some agents call this without being offered it, as OpenCode does
            // after an allowed edit, and then write the file themselves.
            "fs/write_text_file" => self.respond_error(
                id,
                -32601,
                "Perihelion does not write files for an agent; use your own edit tool, which asks",
            ),
            other => self.respond_error(
                id,
                -32601,
                &format!("method not supported by this client: {other}"),
            ),
        }
    }

    fn handle_permission_request(&self, rpc_id: Value, params: Option<&Value>) {
        let named = params.map(|params| self.name_subagent_calls(params, "toolCall"));
        let params = named.as_ref().map(|(params, _)| params.as_ref()).or(params);
        let Some(request) = parse_params::<wire::PermissionParams>(params) else {
            self.respond_error(rpc_id, -32602, "invalid session/request_permission params");
            return;
        };
        let request_id = {
            let mut state = lock(&self.state);
            state.next_permission += 1;
            let request_id = format!("perm-{}", state.next_permission);
            state.permissions.insert(
                request_id.clone(),
                PendingPermission {
                    rpc_id,
                    session_id: request.session_id.clone(),
                },
            );
            request_id
        };
        if let Some(paths) = params.and_then(wire::permission_tool_paths) {
            self.emit(paths);
        }
        if let Some(approval) = params.and_then(wire::mcp_approval) {
            self.emit(approval);
        }
        self.emit(request.into_event(request_id));
    }

    fn handle_elicitation(&self, rpc_id: Value, params: Option<&Value>) {
        let session_id = params
            .and_then(|p| p.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let parsed = elicitation::parse(params);
        let (message, elicitation) = match parsed {
            Ok(parsed) => parsed,
            Err(refused) => {
                self.refuse_question(rpc_id, &refused.0);
                return;
            }
        };
        let request_id = {
            let mut state = lock(&self.state);
            // Nothing would ever withdraw a question of another's session.
            let unknown = session_id.as_ref().is_some_and(|id| {
                !state.session_roots.contains_key(id) && !state.subagents.contains_key(id)
            });
            if unknown {
                drop(state);
                self.refuse_question(rpc_id, "this client has no such session");
                return;
            }
            if state.questions.len() >= MAX_QUESTIONS {
                drop(state);
                self.refuse_question(rpc_id, "too many questions are open");
                return;
            }
            state.next_permission += 1;
            let request_id = format!("ask-{}", state.next_permission);
            state.questions.insert(
                request_id.clone(),
                PendingQuestion {
                    rpc_id,
                    session_id: session_id.clone(),
                    elicitation: elicitation.clone(),
                },
            );
            request_id
        };
        self.emit(AgentEvent::Question {
            request_id,
            session_id,
            message,
            elicitation: Box::new(elicitation),
        });
    }

    /// Turns a question down in words the agent can read, and says so here.
    fn refuse_question(&self, rpc_id: Value, why: &str) {
        self.respond_error(rpc_id, -32602, why);
        self.emit(AgentEvent::Error {
            message: format!("The agent's question was declined. {why}."),
        });
    }

    /// Takes every open question of `session_id`, and those tied to no session.
    fn take_questions(&self, session_id: &str) -> Vec<(String, PendingQuestion)> {
        let mut state = lock(&self.state);
        let ids: Vec<String> = state
            .questions
            .iter()
            .filter(|(_, q)| {
                q.session_id.as_deref().is_none_or(|s| {
                    s == session_id || state.subagents.get(s).is_some_and(|r| r == session_id)
                })
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| state.questions.remove(&id).map(|q| (id, q)))
            .collect()
    }

    /// Cancels the open questions of a session, and says that they are gone.
    fn withdraw_questions(&self, session_id: &str) {
        for (request_id, question) in self.take_questions(session_id) {
            self.respond(question.rpc_id, json!({"action": "cancel"}));
            self.emit(AgentEvent::QuestionWithdrawn { request_id });
        }
    }

    /// `$/cancel_request`: the agent no longer waits for that request.
    fn cancel_request(&self, params: Option<&Value>) {
        let Some(rpc_id) = params.and_then(|p| p.get("requestId")) else {
            return;
        };
        let permission = {
            let mut state = lock(&self.state);
            let id = state
                .permissions
                .iter()
                .find(|(_, p)| p.rpc_id == *rpc_id)
                .map(|(id, _)| id.clone());
            id.and_then(|id| state.permissions.remove(&id).map(|p| (id, p)))
        };
        if let Some((request_id, permission)) = permission {
            self.respond_error(permission.rpc_id, -32800, "the request was cancelled");
            return self.emit(AgentEvent::PermissionWithdrawn { request_id });
        }
        let found = {
            let mut state = lock(&self.state);
            let id = state
                .questions
                .iter()
                .find(|(_, q)| q.rpc_id == *rpc_id)
                .map(|(id, _)| id.clone());
            id.and_then(|id| state.questions.remove(&id).map(|q| (id, q)))
        };
        if let Some((request_id, question)) = found {
            self.respond_error(question.rpc_id, -32800, "the request was cancelled");
            self.emit(AgentEvent::QuestionWithdrawn { request_id });
        }
    }

    /// `elicitation/complete`: the agent's own word that a link visit is over.
    fn complete_link(&self, params: Option<&Value>) {
        let Some(link) = params
            .and_then(|p| p.get("elicitationId"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let found = lock(&self.state)
            .questions
            .iter()
            .find(|(_, q)| matches!(&q.elicitation, Elicitation::Link(l) if l.id == link))
            .map(|(id, _)| id.clone());
        if let Some(request_id) = found {
            self.emit(AgentEvent::QuestionCompleted { request_id });
        }
    }

    fn handle_read(&self, id: Value, params: Option<&Value>) {
        if !self.options.allow_fs_read {
            self.respond_error(
                id,
                -32601,
                "fs/read_text_file is not enabled by this client",
            );
            return;
        }
        let Some(p) = parse_params::<wire::ReadParams>(params) else {
            self.respond_error(id, -32602, "invalid fs/read_text_file params");
            return;
        };
        let root = self.fs_root(&p.session_id, Path::new(&p.path));
        match fsops::read_text(&root, Path::new(&p.path), p.line, p.limit) {
            Ok(content) => self.respond(id, json!({"content": content})),
            Err(e) => {
                if matches!(e, FsError::Outside(_)) {
                    self.emit(AgentEvent::Error {
                        message: format!("refused file read: {}", e.message()),
                    });
                }
                self.respond_error(id, e.code(), &e.message());
            }
        }
    }

    fn handle_response(&self, id: &Value, message: &Value) {
        let Some(pending) = id
            .as_u64()
            .and_then(|id| lock(&self.state).pending.remove(&id))
        else {
            log::debug!("ignoring response with unknown id {id}");
            return;
        };
        if let Some(error) = message.get("error") {
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
            if let Pending::AccountQuota(done) = pending {
                let _ = done.send(Err(if code == AUTH_REQUIRED_CODE {
                    AccountQuotaError::SignInRequired
                } else {
                    AccountQuotaError::Unavailable
                }));
                return; // No sign-in prompt or raw provider errors from a quota read.
            }
            if code == AUTH_REQUIRED_CODE
                && !matches!(
                    pending,
                    Pending::Initialize(_) | Pending::Authenticate { .. }
                )
            {
                let methods = {
                    let mut state = lock(&self.state);
                    state.image_sessions.clear();
                    state.auth_methods.clone()
                };
                self.emit(AgentEvent::AuthRequired { methods });
            }
            self.fail_pending(pending, format!("{text} (code {code})"));
            return;
        }
        let result = message.get("result").cloned().unwrap_or(Value::Null);
        match pending {
            Pending::Initialize(done) => {
                let _ = done.send(self.finish_initialize(&result));
            }
            Pending::AccountQuota(done) => {
                let _ = done.send(AccountQuotaSnapshot::parse(&result));
            }
            Pending::ListSessions(done) => {
                let _ = done.send(Ok(result));
            }
            Pending::NewSession { cwd } => match result.get("sessionId").and_then(Value::as_str) {
                Some(session_id) => {
                    {
                        let mut state = lock(&self.state);
                        if state
                            .session_roots
                            .insert(session_id.to_owned(), cwd)
                            .is_none()
                            && self.options.assistant_images
                        {
                            state.image_sessions.insert(session_id.to_owned());
                        }
                    }
                    self.emit_session_started(session_id.to_owned(), &result);
                }
                None => self.emit(AgentEvent::Error {
                    message: "session/new answered without a sessionId".to_owned(),
                }),
            },
            Pending::Restore {
                session_id,
                cwd,
                done,
                ..
            } => {
                {
                    let mut state = lock(&self.state);
                    state.replaying.remove(&session_id);
                    state.session_roots.insert(session_id.clone(), cwd);
                }
                // Events first, so a blocking caller finds them queued.
                self.emit_session_started(session_id, &result);
                if let Some(done) = done {
                    let _ = done.send(Ok(()));
                }
            }
            Pending::SetModel {
                session_id,
                model_id,
            } => {
                match result.get("configOptions") {
                    Some(options) => {
                        let options = wire::parse_config_options(options);
                        self.emit_config_options(session_id.clone(), options);
                    }
                    None => {
                        log::debug!("model of {session_id} set to {model_id}; no configOptions")
                    }
                }
                self.emit(AgentEvent::ConfigOptionAnswered {
                    session_id,
                    config_id: "model".to_owned(),
                    value: model_id,
                    ok: true,
                });
            }
            // Not every agent sends `current_mode_update`, so the response
            // itself confirms the switch.
            Pending::SetMode {
                session_id,
                mode_id,
            } => {
                let option = lock(&self.state).mode_options.get(&session_id).cloned();
                let mut current = None;
                if let Some(options) = result.get("configOptions") {
                    let config_options = wire::parse_config_options(options);
                    current = option.as_ref().and_then(|id| {
                        let option = config_options.iter().find(|option| option.id == *id)?;
                        Some(option.current_value.clone())
                    });
                    self.emit(AgentEvent::ConfigOptionsUpdated {
                        session_id: session_id.clone(),
                        config_options,
                    });
                }
                // Where the mode is a config option the answer holds it, and
                // says which mode the agent is in now: success is not enough.
                let stayed = option.is_some() && current.as_ref() != Some(&mode_id);
                if let Some(mode_id) = current.or_else(|| option.is_none().then_some(mode_id)) {
                    self.emit(AgentEvent::ModeUpdated {
                        session_id,
                        mode_id,
                    });
                }
                if stayed {
                    self.emit(AgentEvent::Error {
                        message: "session/set_mode failed: the agent did not say it is in the \
                                  mode asked for"
                            .to_owned(),
                    });
                }
            }
            Pending::SetConfigOption {
                session_id,
                config_id,
                value,
            } => {
                if let Some(options) = result.get("configOptions") {
                    let options = wire::parse_config_options(options);
                    self.emit_config_options(session_id.clone(), options);
                }
                self.emit(AgentEvent::ConfigOptionAnswered {
                    session_id,
                    config_id,
                    value,
                    ok: true,
                });
            }
            Pending::Authenticate { method_id } => {
                lock(&self.state).image_sessions.clear();
                self.clear_account_quota();
                self.emit(AgentEvent::Authenticated { method_id });
            }
            Pending::Prompt { session_id, .. } => {
                // Nobody is left to use an answer once the turn is over.
                self.withdraw_questions(&session_id);
                let stop_reason = result
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn")
                    .to_owned();
                self.emit(AgentEvent::PromptFinished {
                    session_id,
                    stop_reason,
                });
            }
        }
    }

    /// `SessionConfig` when the result has any, then `SessionStarted`, so the
    /// GUI knows the models and modes before it sends the first prompt.
    fn emit_session_started(&self, session_id: String, result: &Value) {
        let mut config = wire::parse_session_config(result);
        // What the answer says is newer; the rest still holds.
        let early = lock(&self.state).early_options.remove(&session_id);
        for option in early.into_iter().flatten() {
            if !config.config_options.iter().any(|o| o.id == option.id) {
                config.config_options.push(option);
            }
        }
        config.adopt_mode_option();
        let real = result.pointer("/modes/availableModes");
        if real.and_then(Value::as_array).is_none_or(Vec::is_empty) {
            let mut state = lock(&self.state);
            match wire::mode_option(&config.config_options) {
                Some(option) => {
                    state
                        .mode_options
                        .insert(session_id.clone(), option.id.clone());
                }
                None => {
                    state.modeless.insert(session_id.clone());
                }
            }
        }
        if !config.is_empty() {
            self.emit(AgentEvent::SessionConfig {
                session_id: session_id.clone(),
                config,
            });
        }
        self.emit(AgentEvent::SessionStarted { session_id });
    }

    fn fail_pending(&self, pending: Pending, text: String) {
        let message = format!("{} failed: {text}", pending.method());
        match pending {
            Pending::SetConfigOption {
                session_id,
                config_id,
                value,
            } => {
                self.emit(AgentEvent::Error { message });
                self.emit(AgentEvent::ConfigOptionAnswered {
                    session_id,
                    config_id,
                    value,
                    ok: false,
                });
            }
            Pending::SetModel {
                session_id,
                model_id,
            } => {
                self.emit(AgentEvent::Error { message });
                self.emit(AgentEvent::ConfigOptionAnswered {
                    session_id,
                    config_id: "model".to_owned(),
                    value: model_id,
                    ok: false,
                });
            }
            Pending::Initialize(done) => {
                let _ = done.send(Err(message));
            }
            Pending::ListSessions(done) => {
                let _ = done.send(Err(message));
            }
            Pending::Prompt { session_id, .. } => {
                self.withdraw_questions(&session_id);
                self.emit(AgentEvent::Error { message });
                self.emit(AgentEvent::PromptFinished {
                    session_id,
                    stop_reason: "error".to_owned(),
                });
            }
            Pending::Restore {
                session_id, done, ..
            } => {
                {
                    let mut state = lock(&self.state);
                    state.replaying.remove(&session_id);
                    // What came before a refusal says nothing about the next try.
                    state.early_options.remove(&session_id);
                }
                match done {
                    Some(done) => {
                        let _ = done.send(Err(message));
                    }
                    None => self.emit(AgentEvent::Error { message }),
                }
            }
            _ => self.emit(AgentEvent::Error { message }),
        }
    }

    fn finish_initialize(&self, result: &Value) -> std::result::Result<(), String> {
        let init: wire::InitializeResult = serde_json::from_value(result.clone())
            .map_err(|e| format!("invalid initialize result: {e}"))?;
        if init.protocol_version != PROTOCOL_VERSION {
            return Err(format!(
                "agent speaks ACP protocol version {}, this client supports {PROTOCOL_VERSION}",
                init.protocol_version
            ));
        }
        self.advertises_quota.store(
            result
                .pointer("/agentCapabilities/quota")
                .is_some_and(Value::is_object),
            Ordering::SeqCst,
        );
        self.can_load_session
            .store(init.can_load_session(), Ordering::SeqCst);
        self.can_resume_session
            .store(init.can_resume_session(), Ordering::SeqCst);
        self.can_list_sessions
            .store(init.can_list_sessions(), Ordering::SeqCst);
        self.supports_images
            .store(init.supports_images(), Ordering::SeqCst);
        self.supports_audio
            .store(init.supports_audio(), Ordering::SeqCst);
        let (http, sse) = init.mcp_transports();
        self.mcp_http.store(http, Ordering::SeqCst);
        self.mcp_sse.store(sse, Ordering::SeqCst);
        lock(&self.state).auth_methods = init.auth_methods();
        let (agent_name, agent_version) = init.agent(&self.launch_name);
        self.emit(AgentEvent::Initialized {
            agent_name,
            agent_version,
            protocol_version: init.protocol_version,
            can_load_session: init.can_load_session(),
            can_resume_session: init.can_resume_session(),
        });
        Ok(())
    }

    /// Called by the reader once stdout is closed: fail what is pending, reap
    /// the child and announce the exit.
    fn finish(&self, stderr_done: &mpsc::Receiver<()>) {
        self.clear_account_quota();
        self.outgoing.close();
        let pending: Vec<Pending> = {
            let mut state = lock(&self.state);
            state.permissions.clear();
            state.questions.clear();
            state.pending.drain().map(|(_, p)| p).collect()
        };
        for p in pending {
            if let Pending::Initialize(done) = p {
                let _ = done.send(Err("agent exited before it answered initialize".to_owned()));
            }
        }

        let deadline = Instant::now() + REAP_TIMEOUT;
        let code = loop {
            let status = lock(&self.child).try_wait();
            match status {
                Ok(Some(status)) => break status.code(),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Ok(None) | Err(_) => {
                    let mut child = lock(&self.child);
                    let _ = child.kill();
                    break child.wait().ok().and_then(|s| s.code());
                }
            }
        };
        // Let trailing stderr lines arrive before the final event.
        let _ = stderr_done.recv_timeout(Duration::from_millis(500));
        self.exited.store(true, Ordering::SeqCst);
        self.emit(AgentEvent::Exited { code });
        self.events.close();
    }
}

/// Keeps the child alive for as long as any handle clone exists.
struct Guard(Arc<Core>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

/// A running agent. Cheap to clone, `Send + Sync`, and every method returns
/// immediately; results arrive on the event channel returned by
/// [`AgentConnection::spawn`].
///
/// The agent is shut down when the last clone is dropped or when
/// [`AgentConnection::shutdown`] is called.
#[derive(Clone)]
pub struct AgentConnection {
    core: Arc<Core>,
    _guard: Arc<Guard>,
}

/// A process handle that does not keep an otherwise unused agent alive.
#[derive(Clone)]
pub struct WeakAgentProcess(std::sync::Weak<Core>);

impl WeakAgentProcess {
    pub fn is_running(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|core| !core.exited.load(Ordering::SeqCst))
    }

    /// Stop an idle agent and wait for its profile files to be released.
    pub fn stop_and_wait(&self, timeout: Duration) -> bool {
        let Some(core) = self.0.upgrade() else {
            return true;
        };
        core.shutdown();
        let deadline = Instant::now() + timeout;
        while !core.exited.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

impl std::fmt::Debug for AgentConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConnection")
            .field("agent", &self.core.launch_name)
            .finish_non_exhaustive()
    }
}

/// The agent's program with `args`, in the environment the agent gets.
fn launch_command(launch: &AgentLaunch, args: &[String], cwd: &Path) -> Command {
    let program = resolve_program(&launch.program)
        .map_or_else(|| launch.program.clone().into(), PathBuf::into_os_string);
    let mut command = Command::new(program);
    command.args(args);
    // A GUI app inherits a bare PATH; use the login shell's unless the
    // launch sets its own.
    if !launch.env.iter().any(|(k, _)| k == "PATH") {
        command.env("PATH", login_path());
    }
    for key in &launch.env_remove {
        command.env_remove(key);
    }
    command
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd);
    command
}

/// Runs the agent's program with other arguments, as it would be started, and
/// returns what it printed. Blocks up to `timeout`.
pub fn launch_output(
    launch: &AgentLaunch,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    let mut command = launch_command(launch, args, cwd);
    command.stdin(Stdio::null());
    run_with_timeout(&mut command, timeout)
}

impl AgentConnection {
    /// The agent process, to tell its children apart from other chats'.
    pub fn pid(&self) -> u32 {
        lock(&self.core.child).id()
    }

    /// Whether it was started with [`ClientOptions::asks_first`].
    pub fn asks_first(&self) -> bool {
        self.core.options.asks_first
    }

    /// Start the agent in `cwd`, run the `initialize` handshake and return the
    /// handle together with the event channel.
    ///
    /// This call **blocks** until the handshake finishes (at most 60 seconds),
    /// so call it from a background thread, not from the UI thread. The first
    /// event on the channel is [`AgentEvent::Initialized`]. The channel closes
    /// after [`AgentEvent::Exited`].
    ///
    /// `cwd` is the agent's working directory and the default root that file
    /// requests are confined to.
    pub fn spawn(
        launch: AgentLaunch,
        cwd: PathBuf,
        options: ClientOptions,
    ) -> Result<(AgentConnection, async_channel::Receiver<AgentEvent>)> {
        let root = cwd.canonicalize().map_err(|source| AcpError::InvalidCwd {
            path: cwd.clone(),
            source,
        })?;
        let spawn_error = |source| AcpError::Spawn {
            program: launch.program.clone(),
            source,
        };

        let mut child = launch_command(&launch, &launch.args, &root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(spawn_error)?;
        let (stdin, stdout, stderr) =
            match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
                (Some(i), Some(o), Some(e)) => (i, o, e),
                _ => {
                    let _ = child.kill();
                    return Err(spawn_error(std::io::Error::other(
                        "child stdio pipes are unavailable",
                    )));
                }
            };

        let (events_tx, events_rx) = async_channel::unbounded();
        let (out_tx, out_rx) = async_channel::unbounded::<String>();
        let core = Arc::new(Core {
            launch_name: launch.name.clone(),
            options: options.clone(),
            root,
            events: events_tx,
            outgoing: out_tx,
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            can_load_session: AtomicBool::new(false),
            can_resume_session: AtomicBool::new(false),
            can_list_sessions: AtomicBool::new(false),
            advertises_quota: AtomicBool::new(false),
            quota_read_gate: Mutex::new(()),
            supports_images: AtomicBool::new(false),
            supports_audio: AtomicBool::new(false),
            mcp_http: AtomicBool::new(false),
            mcp_sse: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            child: Mutex::new(child),
        });
        let guard = Arc::new(Guard(Arc::clone(&core)));

        if let Err(e) = start_threads(&core, out_rx, stdin, stdout, stderr) {
            return Err(spawn_error(e));
        }

        let (done_tx, done_rx) = mpsc::channel();
        let mut params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": options.allow_fs_read,
                    "writeTextFile": false,
                },
                "terminal": false,
                // Questions of the agent: a form, or a page to visit.
                "elicitation": {"form": {}, "url": {}},
                // Terminal sign-in methods: Perihelion runs the agent's own
                // program with the method's arguments in its auth terminal.
                "auth": {"terminal": true},
            },
            "clientInfo": {"name": options.client_name, "version": options.client_version},
        });
        // ACP forbids `prompt_suggestions_update` to a client without this.
        if options.prompt_suggestions {
            params["clientCapabilities"]["session"] = json!({"promptSuggestions": {}});
        }
        if options.subagents {
            params["clientCapabilities"]["subagents"] = json!({});
        }
        // A program that exits at once can close its stdin before the
        // request goes out; that is the same failure as no answer.
        core.send_request("initialize", params, Pending::Initialize(done_tx))
            .map_err(|error| match error {
                AcpError::Closed => {
                    AcpError::Initialize("the agent exited before initialize".to_owned())
                }
                other => other,
            })?;

        match done_rx.recv_timeout(INITIALIZE_TIMEOUT) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(AcpError::Initialize(message)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(AcpError::Initialize(format!(
                    "no answer within {} seconds",
                    INITIALIZE_TIMEOUT.as_secs()
                )));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AcpError::Initialize(
                    "connection closed during initialize".to_owned(),
                ));
            }
        }
        // `guard` is dropped on every error path above, which shuts the child down.
        Ok((
            AgentConnection {
                core,
                _guard: guard,
            },
            events_rx,
        ))
    }

    /// The sign-in methods the agent advertised in `initialize`.
    pub fn auth_methods(&self) -> Vec<AuthMethod> {
        lock(&self.core.state).auth_methods.clone()
    }

    /// Sign in with one of [`AgentConnection::auth_methods`] (`authenticate`).
    /// Success arrives as [`AgentEvent::Authenticated`], failure as
    /// [`AgentEvent::Error`].
    pub fn authenticate(&self, method_id: &str) -> Result<()> {
        self.core.clear_account_quota();
        self.core.send_request(
            "authenticate",
            json!({"methodId": method_id}),
            Pending::Authenticate {
                method_id: method_id.to_owned(),
            },
        )
    }

    /// Whether nothing more can be sent: it was shut down, or the agent went away.
    pub fn is_closed(&self) -> bool {
        self.core.outgoing.is_closed() || self.core.closing.load(Ordering::SeqCst)
    }

    /// Whether this already-connected ACP v1 agent advertised `quota: {}`.
    pub fn can_read_account_quota(&self) -> bool {
        self.core.advertises_quota.load(Ordering::SeqCst) && !self.is_closed()
    }

    /// Previously reported allowance from this exact connection; never persisted or shared.
    pub fn cached_account_quota(&self) -> Option<AccountQuotaSnapshot> {
        self.can_read_account_quota()
            .then(|| lock(&self.core.state).quota.clone())
            .flatten()
    }

    /// Forget the reading, cancel its validity, and ignore pushes until another explicit read.
    /// Call when the user disconnects, removes, or switches the bound profile.
    pub fn forget_account_quota(&self) {
        self.core.clear_account_quota();
    }

    /// Fetch only on the user's request and the trusted, profile-bound live connection.
    /// No model turn, new session, subprocess, authentication, or polling. Call off the UI thread.
    pub fn read_account_quota(
        &self,
        timeout: Duration,
    ) -> std::result::Result<AccountQuotaSnapshot, AccountQuotaError> {
        use AccountQuotaError as E;
        if self.is_closed() {
            return Err(E::Disconnected);
        }
        if !self.can_read_account_quota() {
            return Err(E::Unsupported);
        }
        let _guard = self.core.quota_read_gate.try_lock().map_err(|_| E::Busy)?;
        let (epoch, updates) = {
            let mut state = lock(&self.core.state);
            if state
                .pending
                .values()
                .any(|p| matches!(p, Pending::Authenticate { .. }))
            {
                return Err(E::Busy);
            }
            state.quota_enabled = true;
            (state.quota_epoch, state.quota_updates)
        };
        let (tx, rx) = mpsc::channel();
        let id = self
            .core
            .send_request_id("quota/status", json!({}), Pending::AccountQuota(tx))
            .map_err(|_| E::Disconnected)?;
        let response = match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(E::Disconnected),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.core.state).pending.remove(&id);
                Err(E::TimedOut)
            }
        };
        let mut state = lock(&self.core.state);
        if state.quota_epoch != epoch
            || self.core.outgoing.is_closed()
            || self.core.closing.load(Ordering::SeqCst)
        {
            return Err(E::Disconnected);
        }
        match response {
            Ok(snapshot) => {
                if updates == state.quota_updates {
                    state.quota = Some(snapshot);
                }
                state.quota.clone().ok_or(E::Unavailable)
            }
            Err(e) => {
                state.quota = None;
                state.quota_enabled = false;
                Err(e)
            }
        }
    }

    /// Whether the agent advertised `agentCapabilities.promptCapabilities.image`.
    pub fn supports_images(&self) -> bool {
        self.core.supports_images.load(Ordering::SeqCst)
    }

    /// Whether the agent advertised `agentCapabilities.promptCapabilities.audio`.
    pub fn supports_audio(&self) -> bool {
        self.core.supports_audio.load(Ordering::SeqCst)
    }

    /// Ask the agent for a new session in `cwd` (must exist). The answer
    /// arrives as [`AgentEvent::SessionStarted`], preceded by
    /// [`AgentEvent::SessionConfig`] when the agent reports models, modes or
    /// config options. File requests of that session
    /// are confined to `cwd`.
    pub fn new_session(&self, cwd: PathBuf) -> Result<()> {
        self.new_session_with_mcp(cwd, &[])
    }

    /// Like [`AgentConnection::new_session`], handing `mcp_servers` to the
    /// agent in the `session/new` `mcpServers` array.
    pub fn new_session_with_mcp(&self, cwd: PathBuf, mcp_servers: &[McpServerSpec]) -> Result<()> {
        let cwd = cwd
            .canonicalize()
            .map_err(|source| AcpError::InvalidCwd { path: cwd, source })?;
        let mut params = json!({"cwd": cwd, "mcpServers": self.core.mcp_json(mcp_servers)});
        self.core.add_meta(&mut params);
        self.core
            .send_request("session/new", params, Pending::NewSession { cwd })
    }

    /// Whether the agent advertised `loadSession`.
    pub fn can_load_session(&self) -> bool {
        self.core.can_load_session.load(Ordering::SeqCst)
    }

    /// Whether the agent advertised `sessionCapabilities.resume`.
    pub fn can_resume_session(&self) -> bool {
        self.core.can_resume_session.load(Ordering::SeqCst)
    }

    /// Whether the agent advertised `sessionCapabilities.list`.
    pub fn can_list_sessions(&self) -> bool {
        self.core.can_list_sessions.load(Ordering::SeqCst)
    }

    /// The agent's own sessions (`session/list`), newest first as the agent
    /// orders them, following `nextCursor` for at most [`LIST_PAGES`] pages.
    /// With `cwd`, only sessions that ran in that directory. Returns
    /// [`AcpError::ListSessionsUnsupported`] unless the agent advertised
    /// `sessionCapabilities.list`.
    ///
    /// This call **blocks** (up to `timeout` per page), so call it from a
    /// background thread.
    pub fn list_sessions(
        &self,
        cwd: Option<PathBuf>,
        timeout: Duration,
    ) -> Result<Vec<crate::AgentSessionInfo>> {
        if !self.can_list_sessions() {
            return Err(AcpError::ListSessionsUnsupported);
        }
        let cwd = cwd.map(canonical).transpose()?;
        let mut sessions = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..LIST_PAGES {
            let mut params = serde_json::Map::new();
            if let Some(cwd) = &cwd {
                params.insert("cwd".into(), json!(cwd));
            }
            if let Some(cursor) = &cursor {
                params.insert("cursor".into(), json!(cursor));
            }
            let (done_tx, done_rx) = mpsc::channel();
            let id = self.core.send_request_id(
                "session/list",
                Value::Object(params),
                Pending::ListSessions(done_tx),
            )?;
            let result = match done_rx.recv_timeout(timeout) {
                Ok(Ok(result)) => result,
                Ok(Err(message)) => return Err(AcpError::ListSessions(message)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    lock(&self.core.state).pending.remove(&id);
                    return Err(AcpError::ListSessions(format!(
                        "no answer within {} seconds",
                        timeout.as_secs()
                    )));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(AcpError::ListSessions(
                        "the agent exited before it answered".to_owned(),
                    ));
                }
            };
            let page: wire::ListSessionsResult = serde_json::from_value(result)
                .map_err(|e| AcpError::ListSessions(format!("invalid result: {e}")))?;
            sessions.extend(page.sessions.into_iter().map(|s| crate::AgentSessionInfo {
                session_id: s.session_id,
                cwd: s.cwd,
                title: s.title.filter(|t| !t.trim().is_empty()),
                updated_at: s.updated_at,
            }));
            match page.next_cursor {
                Some(next) if !next.is_empty() && cursor.as_deref() != Some(&next) => {
                    cursor = Some(next);
                }
                _ => break,
            }
        }
        Ok(sessions)
    }

    /// Load the agent session `native_id` in `cwd` (`session/load`). Returns
    /// [`AcpError::LoadSessionUnsupported`] unless the agent advertised
    /// `loadSession`. The agent replays its history first; this client drops
    /// the replayed messages, tool calls and plans (the caller already has
    /// them) and passes on everything else. Then [`AgentEvent::SessionStarted`]
    /// arrives, preceded by [`AgentEvent::SessionConfig`] when the agent
    /// reports models, modes or config options.
    pub fn load_session(&self, native_id: &str, cwd: PathBuf) -> Result<()> {
        self.load_session_with_mcp(native_id, cwd, &[])
    }

    /// Like [`AgentConnection::load_session`], handing `mcp_servers` to the
    /// agent in the `session/load` `mcpServers` array.
    pub fn load_session_with_mcp(
        &self,
        native_id: &str,
        cwd: PathBuf,
        mcp_servers: &[McpServerSpec],
    ) -> Result<()> {
        if !self.can_load_session() {
            return Err(AcpError::LoadSessionUnsupported);
        }
        let cwd = canonical(cwd)?;
        self.core
            .send_restore(SessionRestore::Loaded, native_id, cwd, mcp_servers, None)
            .map(|_| ())
    }

    /// Resume the agent session `native_id` in `cwd` (`session/resume`),
    /// handing it `mcp_servers`. Returns
    /// [`AcpError::ResumeSessionUnsupported`] unless the agent advertised
    /// `sessionCapabilities.resume`. Nothing is replayed;
    /// [`AgentEvent::SessionStarted`] arrives once the agent is ready,
    /// preceded by [`AgentEvent::SessionConfig`] when it reports any.
    pub fn resume_session(
        &self,
        native_id: &str,
        cwd: PathBuf,
        mcp_servers: &[McpServerSpec],
    ) -> Result<()> {
        if !self.can_resume_session() {
            return Err(AcpError::ResumeSessionUnsupported);
        }
        let cwd = canonical(cwd)?;
        self.core
            .send_restore(SessionRestore::Resumed, native_id, cwd, mcp_servers, None)
            .map(|_| ())
    }

    /// Bring the stored agent session `native_id` back in `cwd`, preferring
    /// `session/resume` and falling back to `session/load`, whichever the
    /// agent advertised. Each attempt waits at most `timeout`.
    ///
    /// This call **blocks**, so call it from a background thread. On success
    /// the session's [`AgentEvent::SessionConfig`] (if any) and
    /// [`AgentEvent::SessionStarted`] are already queued on the event
    /// channel. On failure nothing is emitted and the connection stays
    /// usable, so the caller can open a new session instead; the error says
    /// why ([`AcpError::SessionRestore`]).
    pub fn restore_session(
        &self,
        native_id: &str,
        cwd: PathBuf,
        mcp_servers: &[McpServerSpec],
        timeout: Duration,
    ) -> Result<SessionRestore> {
        let cwd = canonical(cwd)?;
        let mut ways = Vec::new();
        if self.can_resume_session() {
            ways.push(SessionRestore::Resumed);
        }
        if self.can_load_session() {
            ways.push(SessionRestore::Loaded);
        }
        if ways.is_empty() {
            return Err(AcpError::SessionRestore(
                "the agent supports neither session/resume nor session/load".to_owned(),
            ));
        }
        let mut failures = Vec::new();
        for how in ways {
            match self
                .core
                .restore_blocking(how, native_id, cwd.clone(), mcp_servers, timeout)
            {
                Ok(()) => return Ok(how),
                Err(message) => failures.push(message),
            }
        }
        Err(AcpError::SessionRestore(failures.join("; ")))
    }

    /// Send a text prompt. Progress arrives as events and the turn ends with
    /// [`AgentEvent::PromptFinished`].
    pub fn prompt(&self, session_id: &str, text: &str) -> Result<()> {
        self.prompt_blocks(session_id, &[PromptBlock::Text(text.to_owned())])
    }

    /// Like [`AgentConnection::prompt`], sending several content blocks
    /// (text and images) in one turn.
    pub fn prompt_blocks(&self, session_id: &str, blocks: &[PromptBlock]) -> Result<()> {
        let prompt: Vec<Value> = blocks
            .iter()
            .map(|b| match b {
                PromptBlock::Text(t) => json!({"type": "text", "text": t}),
                PromptBlock::Image {
                    mime_type,
                    data_base64,
                } => json!({"type": "image", "mimeType": mime_type, "data": data_base64}),
                PromptBlock::Audio {
                    mime_type,
                    data_base64,
                } => json!({"type": "audio", "mimeType": mime_type, "data": data_base64}),
            })
            .collect();
        let params = json!({"sessionId": session_id, "prompt": prompt});
        lock(&self.core.state).stopped = false;
        if blocks
            .iter()
            .any(|block| matches!(block, PromptBlock::Image { .. }))
        {
            // Don't retain input fingerprints or bytes. Once a native
            // session received image input we cannot establish that a later
            // image response is new output rather than an input echo.
            lock(&self.core.state).image_sessions.remove(session_id);
        }
        self.core.send_request(
            "session/prompt",
            params,
            Pending::Prompt {
                session_id: session_id.to_owned(),
                image_attempts: IMAGE_ATTEMPTS_PER_PROMPT,
            },
        )
    }

    /// Switch the model of a session (`session/set_model`). When the agent
    /// answers with its updated options they arrive as
    /// [`AgentEvent::ConfigOptionsUpdated`]. Failures arrive as
    /// [`AgentEvent::Error`].
    pub fn set_model(
        &self,
        session_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Result<()> {
        let (session_id, model_id) = (session_id.into(), model_id.into());
        let params = json!({"sessionId": &session_id, "modelId": &model_id});
        let pending = Pending::SetModel {
            session_id,
            model_id,
        };
        self.core.send_request("session/set_model", params, pending)
    }

    /// Switch the mode of a session (`session/set_mode`, or its config option
    /// when the agent offers modes only that way). Success arrives as
    /// [`AgentEvent::ModeUpdated`] (a second one may follow if the agent also
    /// notifies). Failures arrive as [`AgentEvent::Error`].
    pub fn set_mode(
        &self,
        session_id: impl Into<String>,
        mode_id: impl Into<String>,
    ) -> Result<()> {
        let (session_id, mode_id) = (session_id.into(), mode_id.into());
        let option = lock(&self.core.state)
            .mode_options
            .get(&session_id)
            .cloned();
        let (method, params) = match option {
            Some(config_id) => (
                "session/set_config_option",
                json!({"sessionId": &session_id, "configId": config_id, "value": &mode_id}),
            ),
            None => (
                "session/set_mode",
                json!({"sessionId": &session_id, "modeId": &mode_id}),
            ),
        };
        let pending = Pending::SetMode {
            session_id,
            mode_id,
        };
        self.core.send_request(method, params, pending)
    }

    /// Set a config option of a session (`session/set_config_option`). When
    /// the agent answers with the updated options they arrive as
    /// [`AgentEvent::ConfigOptionsUpdated`].
    pub fn set_config_option(
        &self,
        session_id: impl Into<String>,
        config_id: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<()> {
        let (session_id, config_id) = (session_id.into(), config_id.into());
        let value = value.into();
        let params = json!({
            "sessionId": session_id,
            "configId": config_id,
            "value": &value,
        });
        self.core.send_request(
            "session/set_config_option",
            params,
            Pending::SetConfigOption {
                session_id,
                config_id,
                value,
            },
        )
    }

    /// Cancel the running turn of a session. Permission requests of that
    /// session that are still open are answered as cancelled. The turn ends
    /// with [`AgentEvent::PromptFinished`] (usually `cancelled`).
    pub fn cancel(&self, session_id: &str) -> Result<()> {
        let open: Vec<Value> = {
            let mut state = lock(&self.core.state);
            // Drop any in-flight previews as soon as cancellation starts.
            // Future prompts on this stopped native session stay text-only.
            state.image_sessions.remove(session_id);
            state.stopped = true;
            let ids: Vec<String> = state
                .permissions
                .iter()
                .filter(|(_, p)| {
                    p.session_id == session_id
                        || state
                            .subagents
                            .get(&p.session_id)
                            .is_some_and(|root| root == session_id)
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter()
                .filter_map(|id| state.permissions.remove(id))
                .map(|p| p.rpc_id)
                .collect()
        };
        for rpc_id in open {
            self.core.respond(
                rpc_id,
                Core::permission_response(&PermissionDecision::Cancelled),
            );
        }
        for (_, question) in self.core.take_questions(session_id) {
            self.core
                .respond(question.rpc_id, json!({"action": "cancel"}));
        }
        self.core
            .send_notification("session/cancel", json!({"sessionId": session_id}))
    }

    /// The folders opened to the agent besides its session's own.
    pub fn extra_roots(&self) -> &[PathBuf] {
        &self.core.options.extra_roots
    }

    /// Answer a [`AgentEvent::PermissionRequest`].
    pub fn respond_permission(&self, request_id: &str, decision: PermissionDecision) -> Result<()> {
        let pending = lock(&self.core.state).permissions.remove(request_id);
        let Some(pending) = pending else {
            return Err(AcpError::UnknownPermissionRequest(request_id.to_owned()));
        };
        self.core
            .respond(pending.rpc_id, Core::permission_response(&decision));
        Ok(())
    }

    /// Answer a [`AgentEvent::Question`]: with the answers of a form (or none
    /// for a link), or with `None` to dismiss it. A request gets one answer.
    pub fn respond_question(&self, request_id: &str, answers: Option<&Answers>) -> Result<()> {
        let (rpc_id, response) = {
            let mut state = lock(&self.core.state);
            let Some(question) = state.questions.get(request_id) else {
                return Err(AcpError::UnknownQuestion);
            };
            let response = match (answers, &question.elicitation) {
                (None, _) => json!({"action": "cancel"}),
                (Some(_), Elicitation::Link(_)) => json!({"action": "accept"}),
                (Some(answers), Elicitation::Form(form)) => {
                    let content = form.content(answers).ok_or(AcpError::IncompleteAnswer)?;
                    json!({"action": "accept", "content": content})
                }
            };
            let Some(question) = state.questions.remove(request_id) else {
                return Err(AcpError::UnknownQuestion);
            };
            (question.rpc_id, response)
        };
        self.core.respond(rpc_id, response);
        Ok(())
    }

    /// Observe and stop the underlying process without extending its lifetime.
    pub fn weak_process(&self) -> WeakAgentProcess {
        WeakAgentProcess(Arc::downgrade(&self.core))
    }

    /// Stop the agent: close its stdin and kill it if it does not exit
    /// promptly. Returns immediately; [`AgentEvent::Exited`] confirms it.
    pub fn shutdown(&self) {
        self.core.shutdown();
    }
}

fn start_threads(
    core: &Arc<Core>,
    out_rx: async_channel::Receiver<String>,
    mut stdin: impl Write + Send + 'static,
    stdout: impl Read + Send + 'static,
    stderr: impl Read + Send + 'static,
) -> std::io::Result<()> {
    let (stderr_done_tx, stderr_done_rx) = mpsc::channel::<()>();

    thread::Builder::new()
        .name("acp-writer".into())
        .spawn(move || {
            while let Ok(line) = out_rx.recv_blocking() {
                if stdin
                    .write_all(line.as_bytes())
                    .and_then(|()| stdin.write_all(b"\n"))
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
            // Dropping stdin here signals EOF to the agent.
        })?;

    let stderr_core = Arc::clone(core);
    thread::Builder::new()
        .name("acp-stderr".into())
        .spawn(move || {
            let mut reader = BufReader::new(stderr);
            while let Some(line) = read_line(&mut reader) {
                stderr_core.emit(AgentEvent::Stderr { line });
            }
            let _ = stderr_done_tx.send(());
        })?;

    let reader_core = Arc::clone(core);
    thread::Builder::new()
        .name("acp-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(line) = read_rpc_line(&mut reader, MAX_RPC_LINE) {
                if !line.trim().is_empty() {
                    reader_core.handle_line(&line);
                }
            }
            reader_core.finish(&stderr_done_rx);
        })?;
    Ok(())
}

/// `cwd` made absolute and canonical, as ACP requires.
fn canonical(cwd: PathBuf) -> Result<PathBuf> {
    cwd.canonicalize()
        .map_err(|source| AcpError::InvalidCwd { path: cwd, source })
}

/// Remote servers are left out unless the agent said it speaks their
/// transport (`http`, `sse`); every ACP agent takes stdio ones.
fn mcp_servers_json(servers: &[McpServerSpec], http: bool, sse: bool) -> Vec<Value> {
    let pairs = |pairs: &[(String, String)]| -> Vec<Value> {
        pairs
            .iter()
            .map(|(k, v)| json!({"name": k, "value": v}))
            .collect()
    };
    servers
        .iter()
        .filter_map(|s| {
            if s.url.is_empty() {
                return Some(json!({
                    "name": s.name, "command": s.command, "args": s.args, "env": pairs(&s.env),
                }));
            }
            let (kind, supported) = if s.sse { ("sse", sse) } else { ("http", http) };
            if !supported {
                log::warn!(
                    "MCP server {} not passed on: the agent takes no {kind} servers",
                    s.name
                );
                return None;
            }
            Some(json!({
                "type": kind, "name": s.name, "url": s.url, "headers": pairs(&s.headers),
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_rpc_line_consumes_oversize_frame_and_keeps_next_message() {
        let mut data =
            BufReader::with_capacity(3, std::io::Cursor::new(b"Long first line\nnext\r\n"));
        assert_eq!(read_rpc_line(&mut data, 7), Some(String::new()));
        assert_eq!(read_rpc_line(&mut data, 7).as_deref(), Some("next"));
        assert_eq!(read_rpc_line(&mut data, 7), None);
    }

    #[test]
    fn remote_mcp_servers_go_only_to_agents_that_take_their_transport() {
        let remote = |name: &str, sse| McpServerSpec {
            name: name.into(),
            url: "https://example.test/mcp".into(),
            sse,
            headers: vec![("Authorization".into(), "Bearer x".into())],
            ..McpServerSpec::default()
        };
        let servers = [remote("web", false), remote("old", true)];
        assert!(mcp_servers_json(&servers, false, false).is_empty());
        let http = mcp_servers_json(&servers, true, false);
        assert_eq!(
            http,
            [json!({
                "type": "http", "name": "web", "url": "https://example.test/mcp",
                "headers": [{"name": "Authorization", "value": "Bearer x"}],
            })]
        );
        assert_eq!(mcp_servers_json(&servers, true, true)[1]["type"], "sse");
    }

    #[test]
    fn handle_is_send_sync_and_clone() {
        fn assert_traits<T: Send + Sync + Clone>() {}
        assert_traits::<AgentConnection>();
    }

    #[test]
    fn read_line_strips_line_endings_and_survives_bad_utf8() {
        let mut data: &[u8] = b"abc\r\n\xff\xfe\nlast";
        assert_eq!(read_line(&mut data).as_deref(), Some("abc"));
        assert_eq!(read_line(&mut data).as_deref(), Some("\u{fffd}\u{fffd}"));
        assert_eq!(read_line(&mut data).as_deref(), Some("last"));
        assert_eq!(read_line(&mut data), None);
    }
}
