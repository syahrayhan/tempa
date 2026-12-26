//! Muse Code as an ACP agent: ACP on one side, `muse serve` (the Muse Session
//! Protocol) on the other. [`Adapter`] is the whole translation and does no I/O;
//! [`run`] drives it over the pipes. Behaviour follows T3 Code's
//! `provider-muse` (MIT).

mod io;
mod items;
mod notify;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub use io::run;
use items::{Model, text_of};

/// The argument that makes Perihelion's program be this adapter.
pub const SUBCOMMAND: &str = "agent-adapter";

/// What the program's arguments ask of it as an adapter: `None` when they do
/// not name the command, else the arguments for [`run`]. An agent without an
/// adapter gets none, so [`run`] prints its usage instead of the app starting.
pub fn adapter_args(args: &[OsString]) -> Option<&[OsString]> {
    let (command, rest) = args.split_first()?;
    (command == SUBCOMMAND).then(|| match rest.split_first() {
        Some((agent, rest)) if agent == "muse" => rest,
        _ => &[],
    })
}

/// The `muse` program of a launch that runs this adapter.
pub fn program_of(launch: &crate::AgentLaunch) -> Option<&str> {
    match launch.args.as_slice() {
        [command, agent, program, ..] if command == SUBCOMMAND && agent == "muse" => Some(program),
        _ => None,
    }
}

/// Runs another `muse` program through the adapter; false when `launch` does
/// not run it.
pub fn set_program(launch: &mut crate::AgentLaunch, program: &str) -> bool {
    let runs = program_of(launch).is_some();
    if runs {
        program.clone_into(&mut launch.args[2]);
    }
    runs
}

/// T3 Code's limit for one request to Muse, and the shorter one for its start.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// A compaction is a model request of its own, so it gets longer.
const COMPACT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Muse accepted a session whose events it will not send.
const NO_VIEW: &str = "Muse cannot stream this session because its live view is unavailable";
/// Refusals of an answer that only say Muse no longer waits for it.
const SETTLED: [&str; 5] = [
    "approvalAlreadyResolved",
    "approvalNotFound",
    "approvalRequirementStale",
    "userInputAlreadySettled",
    "userInputNotFound",
];

/// What the adapter wants done, in order.
#[derive(Debug, Clone, PartialEq)]
enum Effect {
    /// Write to the ACP client.
    Client(Value),
    /// Write to `muse serve`.
    Muse(Value),
    /// Start `muse serve`, replacing none: [`Effect::Kill`] comes first.
    Spawn { full_access: bool },
    /// End `muse serve` and what it started.
    Kill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Supervised,
    Auto,
    Full,
}

impl Mode {
    const ALL: [(Self, &str, &str, &str); 3] = [
        (
            Self::Supervised,
            "supervised",
            "Supervised",
            "Muse asks before it acts.",
        ),
        (
            Self::Auto,
            "auto",
            "Auto",
            "Muse's own reviewer decides what needs you.",
        ),
        (
            Self::Full,
            "full-access",
            "Full access",
            "No sandbox and no questions.",
        ),
    ];

    fn approval_mode(full: bool) -> &'static str {
        if full { "allowAll" } else { "promptUnmatched" }
    }

    fn profile(self) -> &'static str {
        match self {
            Self::Supervised => ":ask-me",
            Self::Auto => ":auto-review",
            Self::Full => ":unrestricted",
        }
    }
}

struct Host {
    /// `initialize` is answered.
    ready: bool,
    full_access: bool,
    session_mcp: bool,
    /// The profile the session is open with on this host.
    opened: Option<Mode>,
    /// Whether Muse's approval mode is `allowAll`, once known.
    allow_all: Option<bool>,
    model: Option<String>,
}

struct Session {
    id: String,
    cwd: String,
    mcp: Value,
    mode: Mode,
    model: Option<String>,
    effort: Option<String>,
    /// Muse holds it, so a new host resumes it.
    exists: bool,
}

/// The ACP request that waits for Muse.
enum Opening {
    Initialize(Value),
    New(Value),
    Resume(Value),
}

/// What a request to Muse was for.
#[derive(Debug)]
enum Then {
    Initialize,
    Models,
    /// The mode the session was asked to open with.
    Start(Mode),
    Resume(Mode),
    /// The approval mode, before a turn.
    Approval(bool),
    /// The stricter approval mode, during a turn.
    Stricter,
    Model(String),
    Turn,
    Compact,
    /// A decision or an answer; Muse waits for it.
    Answer,
    /// An interrupt, which has its own deadline.
    Ignore,
}

struct Call {
    then: Then,
    method: &'static str,
    deadline: Instant,
}

struct Turn {
    /// The `session/prompt` id to answer.
    request: Value,
    /// The command id, which is the turn's id in Muse.
    id: String,
    input: Vec<Value>,
    display: String,
    compact: bool,
    sent: bool,
    /// Turns Muse started by itself that run as part of this one.
    joined: Vec<String>,
    cancel_by: Option<Instant>,
    compact_by: Option<Instant>,
}

/// A request to the client that is not answered yet.
enum Ask {
    /// The card of one stage of an approval: what an answer to it decides.
    Approval {
        id: String,
        requirement: Value,
        choices: items::Choices,
    },
    /// Muse's question, as asked.
    Question(Value),
}

#[derive(Default)]
struct Adapter {
    host: Option<Host>,
    session: Option<Session>,
    models: Option<Vec<Model>>,
    opening: Option<Opening>,
    turn: Option<Turn>,
    calls: HashMap<u64, Call>,
    next_id: u64,
    /// The request to Muse that the next step waits for.
    gate: Option<u64>,
    /// Requests to the client, by their id.
    asks: HashMap<String, Ask>,
    /// Never reused, so a late answer finds no newer request.
    asked: u64,
    /// The client shows subagents as sessions of their own.
    subagents: bool,
    /// The last `usage/changed`.
    usage: Option<Value>,
    feed: notify::Feed,
    out: Vec<Effect>,
}

impl Adapter {
    // ---- the client's side ---------------------------------------------------

    fn client_line(&mut self, line: &str, now: Instant) -> Vec<Effect> {
        if let Ok(message) = serde_json::from_str::<Value>(line) {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            let params = &message["params"];
            match message["method"].as_str() {
                Some("session/cancel") => self.cancel(now),
                Some(method) if !id.is_null() => self.request(id, method, params, now),
                Some(_) => {}
                None => self.answered(&id, &message["result"], now),
            }
        }
        self.advance(now);
        std::mem::take(&mut self.out)
    }

    fn reply(&mut self, id: Value, result: Value) {
        self.out.push(Effect::Client(
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        ));
    }

    fn refuse(&mut self, id: Value, code: i64, message: &str) {
        self.out.push(Effect::Client(
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        ));
    }

    fn update(&mut self, session_id: &str, update: Value) {
        self.out.push(Effect::Client(json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": session_id, "update": update},
        })));
    }

    /// An update of the open session.
    fn say(&mut self, update: Value) {
        if let Some(id) = self.session.as_ref().map(|s| s.id.clone()) {
            self.update(&id, update);
        }
    }

    fn request(&mut self, id: Value, method: &str, params: &Value, now: Instant) {
        match method {
            "initialize" => {
                self.subagents = !params
                    .pointer("/clientCapabilities/subagents")
                    .unwrap_or(&Value::Null)
                    .is_null();
                self.opening = Some(Opening::Initialize(id));
            }
            "session/new" | "session/resume" => {
                let new = method == "session/new";
                let session_id = match (new, text_of(params, "sessionId")) {
                    (false, Some(resumed)) => resumed.to_owned(),
                    (false, None) => return self.refuse(id, -32602, "sessionId is missing"),
                    (true, _) => io::uuid_v7(),
                };
                if self.turn.is_some() {
                    return self.refuse(id, -32600, "a turn is running");
                }
                if self.host.as_ref().is_some_and(|h| h.opened.is_some()) {
                    self.kill();
                }
                self.feed = Default::default();
                self.asks.clear();
                self.session = Some(Session {
                    id: session_id,
                    cwd: params["cwd"].as_str().unwrap_or(".").to_owned(),
                    mcp: params["mcpServers"].clone(),
                    mode: Mode::default(),
                    model: None,
                    effort: None,
                    exists: !new,
                });
                self.opening = Some(if new {
                    Opening::New(id)
                } else {
                    Opening::Resume(id)
                });
            }
            "session/set_mode" => self.set_mode(id, params["modeId"].as_str(), now),
            "session/set_model" | "session/set_config_option" => {
                let Some(session) = self.session.as_mut() else {
                    return self.refuse(id, -32002, "no session is open");
                };
                let (key, value) = match method {
                    "session/set_model" => ("model", params["modelId"].as_str()),
                    _ => (
                        params["configId"].as_str().unwrap_or_default(),
                        params["value"].as_str(),
                    ),
                };
                let value = value.filter(|v| v.len() <= 256).map(str::to_owned);
                match key {
                    "model" => session.model = value,
                    "reasoning_effort" => session.effort = value,
                    _ => return self.refuse(id, -32602, "unknown option"),
                }
                let options = self.config_options();
                self.reply(id, json!({"configOptions": options}));
                if key == "model" {
                    self.say(json!({
                        "sessionUpdate": "config_option_update", "configOptions": options,
                    }));
                }
            }
            "session/prompt" => self.prompt(id, &params["prompt"]),
            _ => self.refuse(id, -32601, "method not found"),
        }
    }

    fn set_mode(&mut self, id: Value, wanted: Option<&str>, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            return self.refuse(id, -32002, "no session is open");
        };
        let found = Mode::ALL.iter().find(|m| Some(m.1) == wanted);
        // An unknown mode leaves the strictest one, never the last one.
        session.mode = found.map_or(Mode::Supervised, |m| m.0);
        let loose = self.host.as_ref().is_some_and(|h| {
            h.allow_all == Some(true) && h.opened.is_some() && session.mode != Mode::Full
        });
        if loose && self.turn.as_ref().is_some_and(|t| t.sent) {
            let params = json!({
                "sessionId": session.id, "commandId": io::uuid_v7(), "mode": "promptUnmatched",
            });
            self.call("session/setApprovalMode", params, Then::Stricter, now);
            if let Some(host) = self.host.as_mut() {
                host.allow_all = Some(false);
            }
        }
        match found {
            Some(_) => self.reply(id, json!({})),
            None => self.refuse(id, -32602, "Muse Code has no such permission mode"),
        }
    }

    fn model(&self) -> Option<Model> {
        let models = self.models.as_deref().unwrap_or_default();
        let picked = self
            .session
            .as_ref()
            .and_then(|s| s.model.as_deref())
            .filter(|m| *m != "default");
        match picked {
            Some(picked) => Some(
                models
                    .iter()
                    .find(|m| m.id == picked)
                    .cloned()
                    .unwrap_or_else(|| items::unlisted(picked)),
            ),
            None => models
                .iter()
                .find(|m| m.is_default)
                .or_else(|| models.first())
                .cloned(),
        }
    }

    fn config_options(&self) -> Value {
        let effort = self.session.as_ref().and_then(|s| s.effort.as_deref());
        self.model()
            .map_or_else(|| json!([]), |m| m.options(effort))
    }

    fn prompt(&mut self, id: Value, blocks: &Value) {
        if self.session.is_none() {
            return self.refuse(id, -32002, "no session is open");
        }
        if self.turn.is_some() {
            return self.refuse(id, -32600, "a turn is already running");
        }
        let mut input = Vec::new();
        let mut display = String::new();
        for block in blocks.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or_default();
                    display.push_str(text);
                    input.push(json!({"type": "text", "text": text}));
                }
                Some("image") => input.push(json!({
                    "type": "image", "base64Data": block["data"], "mediaType": block["mimeType"],
                })),
                _ => return self.refuse(id, -32602, "Muse Code takes text and images only"),
            }
        }
        if input.is_empty() {
            return self.refuse(id, -32602, "the prompt is empty");
        }
        let compact = input.len() == 1 && display.trim() == "/compact";
        if display.is_empty() {
            display = "Image attachment".into();
        }
        self.turn = Some(Turn {
            request: id,
            id: io::uuid_v7(),
            input,
            display,
            compact,
            sent: false,
            joined: Vec::new(),
            cancel_by: None,
            compact_by: None,
        });
    }

    fn cancel(&mut self, now: Instant) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if !turn.sent {
            return self.finish_turn("cancelled");
        }
        if turn.compact {
            // A compaction has no turn to interrupt.
            self.finish_turn("cancelled");
            return self.kill();
        }
        if turn.cancel_by.is_some() {
            return;
        }
        turn.cancel_by = Some(now + REQUEST_TIMEOUT);
        let ids: Vec<String> = turn.joined.iter().chain([&turn.id]).cloned().collect();
        let session = self.session.as_ref().map(|s| s.id.clone());
        for turn_id in ids {
            let params =
                json!({"sessionId": session, "commandId": io::uuid_v7(), "turnId": turn_id});
            self.call("turn/interrupt", params, Then::Ignore, now);
        }
    }

    fn finish_turn(&mut self, stop: &str) {
        if let Some(turn) = self.turn.take() {
            self.end_feed(stop == "end_turn");
            self.reply(turn.request, json!({"stopReason": stop}));
        }
    }

    fn fail_turn(&mut self, code: i64, message: &str) {
        if let Some(turn) = self.turn.take() {
            self.end_feed(false);
            self.refuse(turn.request, code, message);
        }
    }

    // ---- the next step -------------------------------------------------------

    /// Takes the next step toward what the client waits for.
    fn advance(&mut self, now: Instant) {
        while self.gate.is_none() && self.step(now) {}
    }

    /// One step; false when there is nothing left to do now.
    fn step(&mut self, now: Instant) -> bool {
        if self.opening.is_none() && self.turn.as_ref().is_none_or(|t| t.sent) {
            return false;
        }
        let mode = self.session.as_ref().map_or_else(Mode::default, |s| s.mode);
        let full = mode == Mode::Full;
        let Some(host) = self.host.as_ref() else {
            self.host = Some(Host {
                ready: false,
                full_access: full,
                session_mcp: false,
                opened: None,
                allow_all: None,
                model: None,
            });
            self.out.push(Effect::Spawn { full_access: full });
            let params = json!({
                "clientInfo": {"name": "perihelion", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"requestedCapabilities": ["sessionMcp"]},
            });
            self.gate = Some(self.call("initialize", params, Then::Initialize, now));
            return false;
        };
        if !host.ready {
            return false;
        }
        if let Some(Opening::Initialize(_)) = self.opening {
            let Some(Opening::Initialize(id)) = self.opening.take() else {
                return false;
            };
            self.reply(
                id,
                json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "promptCapabilities": {"image": true},
                        "sessionCapabilities": {"resume": {}},
                        "mcpCapabilities": {"http": true},
                    },
                    "agentInfo": {"name": "muse-code", "version": env!("CARGO_PKG_VERSION")},
                }),
            );
            return true;
        }
        if self.models.is_none() {
            self.gate = Some(self.call("model/list", json!({}), Then::Models, now));
            return false;
        }
        if matches!(self.opening, Some(Opening::New(_))) {
            let Some(Opening::New(id)) = self.opening.take() else {
                return false;
            };
            self.open_reply(id, true);
            return true;
        }
        let (full_host, opened, allow_all, on_model, session_mcp) = (
            host.full_access,
            host.opened,
            host.allow_all,
            host.model.clone(),
            host.session_mcp,
        );
        // The sandbox and the profile are fixed for a host's session.
        if full_host != full || opened.is_some_and(|opened| opened != mode) {
            self.kill();
            return true;
        }
        let model = self.model();
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let session_id = session.id.clone();
        if opened.is_none() {
            let mut params = json!({
                "sessionId": session_id, "commandId": io::uuid_v7(),
                "permissionProfile": mode.profile(),
            });
            if session_mcp && let Some(config) = mcp_config(&session.mcp) {
                params["config"] = json!({"mcpServers": config});
            }
            let (method, then) = if session.exists {
                params["excludeItems"] = true.into();
                ("session/resume", Then::Resume(mode))
            } else {
                params["workspaceRoot"] = workspace_root(&session.cwd).into();
                params["approvalMode"] = Mode::approval_mode(full).into();
                params["providerId"] = "meta".into();
                if let Some(model) = &model {
                    params["modelId"] = model.id.clone().into();
                }
                ("session/start", Then::Start(mode))
            };
            self.gate = Some(self.call(method, params, then, now));
            return false;
        }
        if allow_all != Some(full) {
            let params = json!({
                "sessionId": session_id, "commandId": io::uuid_v7(),
                "mode": Mode::approval_mode(full),
            });
            self.gate =
                Some(self.call("session/setApprovalMode", params, Then::Approval(full), now));
            return false;
        }
        if matches!(self.opening, Some(Opening::Resume(_))) {
            let Some(Opening::Resume(id)) = self.opening.take() else {
                return false;
            };
            self.open_reply(id, false);
            return true;
        }
        let picked = session.model.as_deref().is_some_and(|m| m != "default");
        if let Some(model) = &model
            && on_model.as_deref() != Some(model.id.as_str())
            && (picked || on_model.is_some())
        {
            let params = json!({
                "sessionId": session_id, "commandId": io::uuid_v7(),
                "model": {"modelId": model.id, "providerId": "meta"},
            });
            let then = Then::Model(model.id.clone());
            self.gate = Some(self.call("session/setModel", params, then, now));
            return false;
        }
        let effort = model.and_then(|m| m.effort(session.effort.as_deref()));
        let root = workspace_root(&session.cwd);
        let Some(turn) = self.turn.as_mut() else {
            return false;
        };
        turn.sent = true;
        if turn.compact {
            let params = json!({"sessionId": session_id, "commandId": turn.id});
            turn.compact_by = Some(now + COMPACT_TIMEOUT);
            self.call("session/compact", params, Then::Compact, now);
        } else {
            let mut params = json!({
                "sessionId": session_id, "commandId": turn.id,
                "input": std::mem::take(&mut turn.input), "displayText": turn.display,
                "workspaceRoots": [root], "ifBusy": "queue",
            });
            if let Some(effort) = effort {
                params["reasoningEffort"] = effort.into();
            }
            self.call("turn/start", params, Then::Turn, now);
        }
        self.replay_wake();
        false
    }

    fn open_reply(&mut self, id: Value, new: bool) {
        let Some(session_id) = self.session.as_ref().map(|s| s.id.clone()) else {
            return;
        };
        let models = self.models.as_deref().unwrap_or_default();
        let available: Vec<Value> = models
            .iter()
            .map(|m| json!({"modelId": m.id, "name": m.name}))
            .collect();
        let current = self.model().map(|m| m.id);
        let modes: Vec<Value> = Mode::ALL
            .iter()
            .map(|(_, id, name, about)| json!({"id": id, "name": name, "description": about}))
            .collect();
        let mut result = json!({
            "modes": {"currentModeId": "supervised", "availableModes": modes},
            "configOptions": self.config_options(),
        });
        if let Some(current) = current {
            result["models"] = json!({"currentModelId": current, "availableModels": available});
        }
        if new {
            result["sessionId"] = session_id.into();
        }
        self.reply(id, result);
        self.say(json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{"name": "compact", "description": "Compact the conversation"}],
        }));
    }

    // ---- Muse's side ---------------------------------------------------------

    fn call(&mut self, method: &'static str, params: Value, then: Then, now: Instant) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let limit = match then {
            Then::Initialize => START_TIMEOUT,
            _ => REQUEST_TIMEOUT,
        };
        self.calls.insert(
            id,
            Call {
                then,
                method,
                deadline: now + limit,
            },
        );
        self.out.push(Effect::Muse(
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        ));
        id
    }

    fn muse_line(&mut self, line: &str, now: Instant) -> Vec<Effect> {
        match serde_json::from_str::<Value>(line) {
            Ok(message) => {
                let id = message.get("id").filter(|id| !id.is_null()).cloned();
                match (message["method"].as_str(), id) {
                    // A presentation receipt; the answer travels as a command.
                    (Some(method), Some(id)) => {
                        self.out.push(Effect::Muse(
                            json!({"jsonrpc": "2.0", "id": id, "result": {}}),
                        ));
                        self.notification(method, &message["params"], now);
                    }
                    (Some(method), None) => self.notification(method, &message["params"], now),
                    (None, Some(id)) => {
                        if let Some(call) = id.as_u64().and_then(|id| self.calls.remove(&id)) {
                            if self.gate == id.as_u64() {
                                self.gate = None;
                            }
                            self.response(call, &message);
                        }
                    }
                    (None, None) => {}
                }
            }
            Err(_) => self.fail_host("Muse sent something that is not its protocol"),
        }
        self.advance(now);
        std::mem::take(&mut self.out)
    }

    /// `muse serve` is gone, or the pipes to it failed.
    fn muse_closed(&mut self, reason: &str, now: Instant) -> Vec<Effect> {
        self.fail_host(reason);
        self.advance(now);
        std::mem::take(&mut self.out)
    }

    fn response(&mut self, call: Call, message: &Value) {
        let error = message.get("error").filter(|e| !e.is_null());
        if let Some(error) = error {
            let text = error["message"].as_str().unwrap_or("unknown error");
            let kind = error.pointer("/data/kind").and_then(Value::as_str);
            let code = if items::is_signed_out(kind.unwrap_or_default(), text) {
                -32000
            } else {
                -32603
            };
            let said = failure(code, &format!("Muse refused {}: {text}", call.method));
            return match call.then {
                Then::Ignore => {}
                Then::Answer
                    if kind.is_some_and(|kind| SETTLED.contains(&kind))
                        || self.turn.as_ref().is_some_and(|t| t.cancel_by.is_some()) => {}
                // The answer to an earlier start was lost and Muse has the
                // session: the next step resumes it.
                Then::Start(_)
                    if error.pointer("/data/reason").and_then(Value::as_str)
                        == Some("session_id_conflict") =>
                {
                    if let Some(session) = self.session.as_mut() {
                        session.exists = true;
                    }
                }
                // Nothing may go on looser than asked, and a refused answer
                // leaves Muse waiting with no card to answer it.
                Then::Stricter | Then::Initialize | Then::Answer => self.fail_host(&said),
                Then::Turn | Then::Compact => self.fail_turn(code, &said),
                Then::Models
                | Then::Start(_)
                | Then::Resume(_)
                | Then::Approval(_)
                | Then::Model(_) => {
                    if matches!(call.then, Then::Approval(_) | Then::Resume(_)) {
                        self.kill();
                    }
                    match self.opening.take() {
                        Some(Opening::Initialize(id) | Opening::New(id) | Opening::Resume(id)) => {
                            self.refuse(id, code, &said)
                        }
                        None => self.fail_turn(code, &said),
                    }
                }
            };
        }
        let result = &message["result"];
        match call.then {
            Then::Initialize => {
                if result.pointer("/schema/version").and_then(Value::as_u64) != Some(1) {
                    return self.fail_host(
                        "This Muse Code speaks a protocol Perihelion does not know. Update both.",
                    );
                }
                self.out.push(Effect::Muse(
                    json!({"jsonrpc": "2.0", "method": "initialized"}),
                ));
                if let Some(host) = self.host.as_mut() {
                    host.ready = true;
                    host.session_mcp = result["grantedCapabilities"]
                        .as_array()
                        .is_some_and(|all| all.iter().any(|c| c == "sessionMcp"));
                }
            }
            Then::Models => self.models = Some(items::catalog(result)),
            Then::Start(sent) | Then::Resume(sent) => {
                if result["history"]["noneReason"] == "projectionUnavailable" {
                    return self.fail_host(NO_VIEW);
                }
                let ours = self.session.as_ref().map(|s| s.id.as_str());
                if result["session"]["sessionId"].as_str() != ours {
                    return self
                        .fail_host("Muse opened a different session than the one asked for");
                }
                let started = call.method == "session/start";
                let model = started.then(|| self.model().map(|m| m.id)).flatten();
                if let Some(session) = self.session.as_mut() {
                    session.exists = true;
                    if let Some(host) = self.host.as_mut() {
                        // What was sent: a mode picked meanwhile differs, and
                        // the next step switches to it.
                        host.opened = Some(sent);
                        host.allow_all = started.then_some(sent == Mode::Full);
                        host.model = model;
                    }
                }
            }
            Then::Approval(full) => {
                if let Some(host) = self.host.as_mut() {
                    host.allow_all = Some(full);
                }
            }
            Then::Model(model) => {
                if let Some(host) = self.host.as_mut() {
                    host.model = Some(model);
                }
            }
            Then::Turn => {
                let ours = self.turn.as_ref().map(|t| t.id.as_str());
                if ours.is_some() && result["turnId"].as_str() != ours {
                    self.fail_turn(-32603, "Muse accepted a different turn");
                    self.kill();
                }
            }
            Then::Compact => {
                if result["status"] != "accepted" {
                    let why = result["reason"].as_str().unwrap_or("nothing to compact");
                    self.say(json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": format!("Not compacted: {}.", items::cut(why, 300, false))},
                    }));
                    self.finish_turn("end_turn");
                }
            }
            Then::Stricter | Then::Answer | Then::Ignore => {}
        }
    }

    fn kill(&mut self) {
        if self.host.take().is_some() {
            self.out.push(Effect::Kill);
        }
        self.calls.clear();
        self.gate = None;
        self.drop_asks();
    }

    /// Ends the host and fails everything that waited on it.
    fn fail_host(&mut self, reason: &str) {
        let code = if items::is_signed_out("", reason) {
            -32000
        } else {
            -32603
        };
        self.kill();
        match self.opening.take() {
            Some(Opening::Initialize(id) | Opening::New(id) | Opening::Resume(id)) => {
                self.refuse(id, code, reason);
            }
            None => {}
        }
        self.fail_turn(code, reason);
        self.feed = Default::default();
    }

    // ---- time ----------------------------------------------------------------

    fn next_deadline(&self) -> Option<Instant> {
        self.calls
            .values()
            .map(|c| c.deadline)
            .chain(self.turn.as_ref().and_then(|t| t.cancel_by))
            .chain(self.turn.as_ref().and_then(|t| t.compact_by))
            .chain(self.feed.due())
            .min()
    }

    fn tick(&mut self, now: Instant) -> Vec<Effect> {
        if let Some(call) = self.calls.values().find(|c| c.deadline <= now) {
            let reason = format!("Muse did not answer {} in time", call.method);
            self.fail_host(&reason);
        }
        if self
            .turn
            .as_ref()
            .and_then(|t| t.cancel_by)
            .is_some_and(|t| t <= now)
        {
            self.finish_turn("cancelled");
            self.kill();
        }
        if let Some(by) = self.turn.as_ref().and_then(|t| t.compact_by)
            && by <= now
        {
            self.fail_turn(-32603, "Muse did not finish compacting in time");
            self.kill();
        }
        self.flush_due(now);
        self.advance(now);
        std::mem::take(&mut self.out)
    }
}

/// The message of a failed request; a signed-out one says what to do.
fn failure(code: i64, message: &str) -> String {
    let message = items::cut(message, 4096, false);
    match code {
        -32000 => format!("{message} Run `muse login`, then try again."),
        _ => message.to_owned(),
    }
}

/// The folder Muse works in, without links.
fn workspace_root(cwd: &str) -> String {
    std::fs::canonicalize(cwd)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| cwd.to_owned())
}

/// ACP's `mcpServers` as Muse's session config; SSE has no counterpart.
fn mcp_config(servers: &Value) -> Option<Value> {
    let pairs = |list: &Value| -> serde_json::Map<String, Value> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["value"].clone())))
            .collect()
    };
    let config: serde_json::Map<String, Value> = servers
        .as_array()?
        .iter()
        .filter_map(|server| {
            let name = text_of(server, "name")?.to_owned();
            let entry = match server["type"].as_str() {
                None | Some("stdio") => json!({
                    "transport": "stdio", "command": text_of(server, "command")?,
                    "args": server["args"], "env": pairs(&server["env"]), "mode": "optional",
                }),
                Some("http") => json!({
                    "transport": "streamableHttp", "url": text_of(server, "url")?,
                    "headers": pairs(&server["headers"]), "mode": "optional",
                }),
                _ => return None,
            };
            Some((name, entry))
        })
        .collect();
    (!config.is_empty()).then(|| config.into())
}
