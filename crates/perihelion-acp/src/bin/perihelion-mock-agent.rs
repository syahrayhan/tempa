//! Scripted offline ACP agent used by the tests and as a demo agent in the app.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdio, needs no network or API key.
//! On `session/prompt` it streams a thought, a few message chunks, a plan, an
//! `execute` tool call and a usage update, then ends the turn.
//!
//! Trigger words in the prompt text (whole words, case-insensitive):
//! - `edit`: asks for permission, then writes `PERIHELION_MOCK.md` in the session
//!   cwd and reports the diff. It offers the text to `fs/write_text_file` first
//!   and writes the file itself when the client refuses, as OpenCode does.
//! - `outside`: tries to write `../PERIHELION_ESCAPE.md` and reports how the client
//!   answered (used to test workspace confinement).
//! - `unknown`: also sends an update kind and a notification no client knows.
//! - `crash`: exits with code 3 in the middle of the turn.
//!
//! `session/new` also reports models (`demo-fast`, `demo-pro`), modes and the
//! config options `model` and `thought_level`. `session/set_model`,
//! `session/set_mode` and `session/set_config_option` change them; the latter
//! answers with the updated `configOptions`.
//!
//! With `PERIHELION_MOCK_REQUIRE_AUTH=1` the agent advertises the auth method
//! `mock-login` and answers `session/new` with error -32000 until the client
//! called `authenticate` with it. With `PERIHELION_MOCK_TERMINAL_AUTH=1` as well,
//! a client that advertises `clientCapabilities.auth.terminal` is also offered
//! the terminal method `mock-terminal` (`--login`, `PERIHELION_MOCK_LOGIN=1`).
//!
//! `PERIHELION_MOCK_ECHO_ENV=A,B` makes every turn start with a message chunk
//! `[env A=<value>;B=<unset>] ` reporting those environment variables.
//!
//! `PERIHELION_MOCK_RESTORE=resume|load|both` advertises `sessionCapabilities.resume`,
//! `loadSession` or both. Any `mock-session-*` id can then be restored, as if
//! sessions outlived the process (ids containing `noresume` refuse
//! `session/resume` only). `session/load` replays a short history plus a
//! `current_mode_update`. The first prompt of a restored session starts with
//! `[restored via <method>, <n> MCP servers] `. It also advertises
//! `sessionCapabilities.list`: `session/list` answers in two pages, the first
//! with `mock-session-past-1` ("Fix the login bug") and the second with
//! `mock-session-past-2` (no title) plus the sessions of this process. The two
//! past sessions report the requested `cwd`; live ones are filtered by it.
//!
//! `PERIHELION_MOCK_DELAY_MS` sets the pause between streamed chunks (default 60).
//! `session/cancel` ends the running turn with stop reason `cancelled`. A
//! prompt with the word `stubborn` waits for it, then still asks to run a
//! command and to read a file, and says what it was answered.
//!
//! `PERIHELION_MOCK_EARLY_MODE=models|bare` announces the modes as a config option
//! before it answers `session/new` or `session/load`, in mode `yolo`, and
//! leaves them out of the answer (`bare` leaves everything out). Only
//! `session/set_config_option` then switches the mode. `refused` announces them
//! only ahead of a restore it refuses, and answers others with models only.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const FIXTURE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEgAAAAkCAYAAAAq23xmAAAAVElEQVR4nO3QIREAIADAQOqQhzp0hwRoJl7M737MtY/ejd8D9QABAgQIUDhAgAABAhQOECBAgACFAwQIECBA4QABAgQIUDhAgAABAhQOECBAgH52AScZ5f4oWeY6AAAAAElFTkSuQmCC";

const AUTH_METHOD: &str = "mock-login";
const AUTH_REQUIRED: i64 = -32000;
const EDIT_FILE: &str = "PERIHELION_MOCK.md";
const EDIT_CONTENT: &str = "# Perihelion mock agent\n\nThis file was written by the offline demo agent to show how file edits are reviewed.\n";

/// Why a turn stopped early.
enum Stop {
    Cancelled,
    Closed,
}

type Step = Result<(), Stop>;

const MODELS: [(&str, &str); 2] = [("demo-fast", "Demo Fast"), ("demo-pro", "Demo Pro")];
const MODES: [(&str, &str); 4] = [
    ("approval-required", "Supervised"),
    ("auto-accept-edits", "Auto-accept edits"),
    ("auto", "Auto"),
    ("full-access", "Full access"),
];
const THOUGHT_LEVELS: [&str; 3] = ["low", "medium", "high"];

struct Session {
    cwd: PathBuf,
    /// `[restored via ...] ` note for the first prompt of a restored session.
    restored: Option<String>,
    model: String,
    mode: String,
    thought_level: String,
}

impl Session {
    fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            restored: None,
            model: MODELS[0].0.to_owned(),
            mode: MODES[0].0.to_owned(),
            thought_level: "medium".to_owned(),
        }
    }

    fn config_options(&self) -> Value {
        let model_choices: Vec<Value> = MODELS
            .iter()
            .map(|(value, name)| json!({"value": value, "name": name}))
            .collect();
        let level_choices: Vec<Value> = THOUGHT_LEVELS
            .iter()
            .map(|v| json!({"value": v, "name": v}))
            .collect();
        json!([
            {
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": self.model, "options": model_choices,
            },
            {
                "id": "thought_level", "name": "Thought level", "category": "thought_level",
                "type": "select", "currentValue": self.thought_level, "options": level_choices,
            },
        ])
    }

    fn new_result(&self, session_id: &str) -> Value {
        let models: Vec<Value> = MODELS
            .iter()
            .map(|(id, name)| json!({"modelId": id, "name": name}))
            .collect();
        let modes: Vec<Value> = MODES
            .iter()
            .map(|(id, name)| json!({"id": id, "name": name}))
            .collect();
        json!({
            "sessionId": session_id,
            "models": {"currentModelId": self.model, "availableModels": models},
            "modes": {"currentModeId": self.mode, "availableModes": modes},
            "configOptions": self.config_options(),
        })
    }
}

struct Mock {
    rx: mpsc::Receiver<Value>,
    backlog: VecDeque<Value>,
    next_id: u64,
    next_session: u64,
    sessions: HashMap<String, Session>,
    delay: Duration,
    used_tokens: u64,
    require_auth: bool,
    authenticated: bool,
    /// Offer the terminal sign-in method too (`PERIHELION_MOCK_TERMINAL_AUTH=1`).
    terminal_auth: bool,
    /// The client advertised `clientCapabilities.auth.terminal`.
    client_runs_terminal_auth: bool,
    client_shows_subagents: bool,
    can_resume: bool,
    can_load: bool,
}

fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case(word))
}

fn send(value: &Value) {
    let mut out = io::stdout().lock();
    // A closed pipe means the client is gone; the read side then ends the run.
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn respond(id: &Value, result: Value) {
    send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn respond_error(id: &Value, code: i64, message: &str) {
    send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn is_cancel(message: &Value, session_id: &str) -> bool {
    message.get("method").and_then(Value::as_str) == Some("session/cancel")
        && message.pointer("/params/sessionId").and_then(Value::as_str) == Some(session_id)
}

impl Mock {
    fn update(&self, session_id: &str, update: Value) {
        send(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": session_id, "update": update},
        }));
    }

    fn chunk(&self, session_id: &str, kind: &str, text: &str) {
        self.update(
            session_id,
            json!({"sessionUpdate": kind, "content": text_block(text)}),
        );
    }

    fn tool_update(&self, session_id: &str, tool_call_id: &str, fields: Value) {
        let mut update = json!({"sessionUpdate": "tool_call_update", "toolCallId": tool_call_id});
        if let (Some(target), Some(extra)) = (update.as_object_mut(), fields.as_object()) {
            target.extend(extra.clone());
        }
        self.update(session_id, update);
    }

    /// Sleep for `duration` while watching for a cancel of this session.
    fn pause(&mut self, session_id: &str, duration: Duration) -> Step {
        let deadline = Instant::now() + duration;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(remaining) {
                Ok(message) if is_cancel(&message, session_id) => return Err(Stop::Cancelled),
                Ok(message) => self.backlog.push_back(message),
                Err(RecvTimeoutError::Timeout) => return Ok(()),
                Err(RecvTimeoutError::Disconnected) => return Err(Stop::Closed),
            }
        }
    }

    fn beat(&mut self, session_id: &str) -> Step {
        self.pause(session_id, self.delay)
    }

    /// Send a request to the client and wait for its response.
    fn call(&mut self, session_id: &str, method: &str, params: Value) -> Result<Value, Stop> {
        self.next_id += 1;
        let id = json!(self.next_id);
        send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.rx.recv().map_err(|_| Stop::Closed)?;
            if message.get("method").is_none() && message.get("id") == Some(&id) {
                return Ok(message);
            }
            if is_cancel(&message, session_id) {
                return Err(Stop::Cancelled);
            }
            self.backlog.push_back(message);
        }
    }

    fn capabilities(&self) -> Value {
        let mut caps = json!({"loadSession": self.can_load, "promptCapabilities": {"image": true}});
        if std::env::var_os("PERIHELION_MOCK_QUOTA").is_some() {
            caps["quota"] = json!({});
        }
        if self.can_resume {
            caps["sessionCapabilities"] = json!({"resume": {}, "list": {}});
        } else if self.can_load {
            caps["sessionCapabilities"] = json!({"list": {}});
        }
        caps
    }

    /// `session/list` in two pages, see the module docs.
    fn handle_list(&self, id: &Value, params: &Value) {
        let cwd = params.get("cwd").and_then(Value::as_str);
        let reported = cwd.unwrap_or("/");
        if params.get("cursor").and_then(Value::as_str) != Some("page-2") {
            respond(
                id,
                json!({
                    "sessions": [{
                        "sessionId": "mock-session-past-1",
                        "cwd": reported,
                        "title": "Fix the login bug",
                        "updatedAt": "2026-12-01T10:00:00Z",
                    }],
                    "nextCursor": "page-2",
                }),
            );
            return;
        }
        let mut sessions = vec![json!({"sessionId": "mock-session-past-2", "cwd": reported})];
        let mut live: Vec<_> = self.sessions.iter().collect();
        live.sort_by(|a, b| a.0.cmp(b.0));
        for (session_id, session) in live {
            if cwd.is_some_and(|cwd| std::path::Path::new(cwd) != session.cwd) {
                continue;
            }
            sessions.push(json!({"sessionId": session_id, "cwd": session.cwd}));
        }
        respond(id, json!({"sessions": sessions}));
    }

    /// `session/resume` (or, with `load`, `session/load`) of any
    /// `mock-session-*` id.
    /// The mode option of `PERIHELION_MOCK_EARLY_MODE`.
    fn mode_option(value: &str) -> Value {
        json!([{
            "id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": value,
            "options": [{"value": "yolo", "name": "Yolo"}, {"value": "default", "name": "Default"}],
        }])
    }

    /// With `PERIHELION_MOCK_EARLY_MODE`, sends the modes now and takes them out of
    /// the answer `result`.
    fn announce_mode_early(&self, session_id: &str, result: &mut Value) {
        let kind = std::env::var("PERIHELION_MOCK_EARLY_MODE").unwrap_or_default();
        if kind.is_empty() {
            return;
        }
        if kind != "refused" {
            self.update(
                session_id,
                json!({"sessionUpdate": "config_option_update",
                       "configOptions": Self::mode_option("yolo")}),
            );
        }
        if let Some(map) = result.as_object_mut() {
            map.retain(|key, _| key == "sessionId" || kind != "bare" && key == "models");
        }
    }

    fn handle_restore(&mut self, id: &Value, params: &Value, load: bool) {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let Some(cwd) = params.get("cwd").and_then(Value::as_str).map(PathBuf::from) else {
            respond_error(id, -32602, "a cwd is required");
            return;
        };
        let refused =
            !session_id.starts_with("mock-session-") || (!load && session_id.contains("noresume"));
        if refused {
            if std::env::var("PERIHELION_MOCK_EARLY_MODE").is_ok_and(|kind| kind == "refused") {
                self.update(
                    &session_id,
                    json!({"sessionUpdate": "config_option_update",
                           "configOptions": Self::mode_option("default")}),
                );
            }
            respond_error(id, -32602, &format!("unknown session: {session_id}"));
            return;
        }
        let method = if load {
            "session/load"
        } else {
            "session/resume"
        };
        let servers = params
            .get("mcpServers")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let mut session = Session::new(cwd);
        session.restored = Some(format!("[restored via {method}, {servers} MCP servers] "));
        if load {
            self.chunk(&session_id, "user_message_chunk", "an earlier question");
            self.chunk(&session_id, "agent_message_chunk", "an earlier answer");
            self.update(
                &session_id,
                json!({"sessionUpdate": "current_mode_update", "currentModeId": session.mode}),
            );
        }
        let mut result = session.new_result(&session_id);
        self.announce_mode_early(&session_id, &mut result);
        if let Some(map) = result.as_object_mut() {
            map.remove("sessionId");
        }
        respond(id, result);
        self.sessions.insert(session_id, session);
    }

    fn auth_methods(&self) -> Value {
        if !self.require_auth {
            return json!([]);
        }
        let mut methods = vec![json!({"id": AUTH_METHOD, "name": "Mock login"})];
        if self.terminal_auth && self.client_runs_terminal_auth {
            methods.push(json!({
                "id": "mock-terminal",
                "name": "Mock terminal login",
                "type": "terminal",
                "args": ["--login"],
                "env": {"PERIHELION_MOCK_LOGIN": "1"},
            }));
        }
        json!(methods)
    }

    fn next_message(&mut self) -> Option<Value> {
        self.backlog.pop_front().or_else(|| self.rx.recv().ok())
    }

    fn handle(&mut self, message: Value) {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let Some(id) = message.get("id").cloned() else {
            return; // notifications and stray responses need no answer
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                self.client_shows_subagents =
                    params.pointer("/clientCapabilities/subagents").is_some();
                self.client_runs_terminal_auth = params
                    .pointer("/clientCapabilities/auth/terminal")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                respond(
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": self.capabilities(),
                        "agentInfo": {
                            "name": "perihelion-mock-agent",
                            "title": "Perihelion Mock Agent",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "authMethods": self.auth_methods(),
                    }),
                );
            }
            "authenticate" => {
                if self.require_auth
                    && params.get("methodId").and_then(Value::as_str) != Some(AUTH_METHOD)
                {
                    respond_error(&id, -32602, "unknown auth method");
                } else {
                    self.authenticated = true;
                    respond(&id, json!({}));
                }
            }
            "session/new" if self.require_auth && !self.authenticated => {
                respond_error(&id, AUTH_REQUIRED, "Authentication required");
            }
            "session/new" => {
                let cwd = params.get("cwd").and_then(Value::as_str).map(PathBuf::from);
                match cwd {
                    Some(cwd) => {
                        self.next_session += 1;
                        let session_id = format!("mock-session-{}", self.next_session);
                        let session = Session::new(cwd);
                        let mut result = session.new_result(&session_id);
                        self.announce_mode_early(&session_id, &mut result);
                        respond(&id, result);
                        self.sessions.insert(session_id, session);
                    }
                    None => respond_error(&id, -32602, "session/new requires a cwd"),
                }
            }
            "session/resume" if self.can_resume => self.handle_restore(&id, &params, false),
            "session/load" if self.can_load => self.handle_restore(&id, &params, true),
            "session/list" if self.can_resume || self.can_load => {
                self.handle_list(&id, &params);
            }
            "quota/status" if params == json!({}) => {
                match std::env::var("PERIHELION_MOCK_QUOTA").as_deref() {
                    Ok("auth") => respond_error(&id, AUTH_REQUIRED, "private provider detail"),
                    Ok("timeout") => {}
                    Ok("push") => {
                        send(
                            &json!({"jsonrpc":"2.0", "method":"quota/status_update", "params":{"pools":[]}}),
                        );
                        respond(&id, json!({"pools":[{"poolId":"previous","meters":[]}]}));
                    }
                    Ok(pool) => respond(
                        &id,
                        json!({"pools":[{"poolId":pool,"meters":[{"meterId":"day","usedPercent":11.5}]}]}),
                    ),
                    Err(_) => respond_error(&id, -32601, "not advertised"),
                }
            }
            "session/prompt" => self.handle_prompt(&id, &params),
            "session/set_model" => self.handle_set_model(&id, &params),
            "session/set_mode" => self.handle_set_mode(&id, &params),
            "session/set_config_option" => self.handle_set_config_option(&id, &params),
            other => respond_error(&id, -32601, &format!("method not found: {other}")),
        }
    }

    /// The session named by `params`, or an error response when unknown.
    fn session_mut(&mut self, id: &Value, params: &Value) -> Option<(String, &mut Session)> {
        let session_id = params.get("sessionId").and_then(Value::as_str)?.to_owned();
        let session = self.sessions.get_mut(&session_id);
        if session.is_none() {
            respond_error(id, -32602, "unknown session");
        }
        session.map(|s| (session_id, s))
    }

    fn handle_set_model(&mut self, id: &Value, params: &Value) {
        let Some(model) = params.get("modelId").and_then(Value::as_str) else {
            respond_error(id, -32602, "session/set_model requires a modelId");
            return;
        };
        if !MODELS.iter().any(|(m, _)| *m == model) {
            respond_error(id, -32602, &format!("unknown model: {model}"));
            return;
        }
        let Some((session_id, session)) = self.session_mut(id, params) else {
            return;
        };
        session.model = model.to_owned();
        let options = session.config_options();
        respond(id, json!({}));
        self.update(
            &session_id,
            json!({"sessionUpdate": "config_option_update", "configOptions": options}),
        );
    }

    fn handle_set_mode(&mut self, id: &Value, params: &Value) {
        let Some(mode) = params.get("modeId").and_then(Value::as_str) else {
            respond_error(id, -32602, "session/set_mode requires a modeId");
            return;
        };
        if std::env::var_os("PERIHELION_MOCK_EARLY_MODE").is_some() {
            respond_error(id, -32601, "switch the mode with its config option");
            return;
        }
        if !MODES.iter().any(|(m, _)| *m == mode) {
            respond_error(id, -32602, &format!("unknown mode: {mode}"));
            return;
        }
        let Some((session_id, session)) = self.session_mut(id, params) else {
            return;
        };
        session.mode = mode.to_owned();
        respond(id, json!({}));
        self.update(
            &session_id,
            json!({"sessionUpdate": "current_mode_update", "currentModeId": mode}),
        );
    }

    fn handle_set_config_option(&mut self, id: &Value, params: &Value) {
        let (Some(config), Some(value)) = (
            params.get("configId").and_then(Value::as_str),
            params.get("value").and_then(Value::as_str),
        ) else {
            respond_error(
                id,
                -32602,
                "session/set_config_option requires configId and value",
            );
            return;
        };
        let Some((_, session)) = self.session_mut(id, params) else {
            return;
        };
        if config == "mode" && std::env::var_os("PERIHELION_MOCK_EARLY_MODE").is_some() {
            respond(id, json!({"configOptions": Self::mode_option(value)}));
            return;
        }
        let valid = match config {
            "model" => MODELS.iter().any(|(m, _)| *m == value),
            "thought_level" => THOUGHT_LEVELS.contains(&value),
            _ => {
                respond_error(id, -32602, &format!("unknown config option: {config}"));
                return;
            }
        };
        if !valid {
            respond_error(id, -32602, &format!("invalid value for {config}: {value}"));
            return;
        }
        match config {
            "model" => session.model = value.to_owned(),
            _ => session.thought_level = value.to_owned(),
        }
        respond(id, json!({"configOptions": session.config_options()}));
    }

    fn handle_prompt(&mut self, id: &Value, params: &Value) {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let Some(cwd) = self.sessions.get(&session_id).map(|s| s.cwd.clone()) else {
            respond_error(id, -32602, "unknown session");
            return;
        };
        let blocks = params
            .get("prompt")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let text = blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) != Some("image"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        let restored = self
            .sessions
            .get_mut(&session_id)
            .and_then(|s| s.restored.take());
        if let Some(note) = restored {
            self.chunk(&session_id, "agent_message_chunk", &note);
        }
        if blocks
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("image"))
        {
            self.chunk(&session_id, "agent_message_chunk", "[image received] ");
        }
        if let Ok(names) = std::env::var("PERIHELION_MOCK_ECHO_ENV") {
            let report: Vec<String> = names
                .split(',')
                .map(|name| {
                    let value = std::env::var(name).unwrap_or_else(|_| "<unset>".to_owned());
                    format!("{name}={value}")
                })
                .collect();
            let text = format!("[env {}] ", report.join(";"));
            self.chunk(&session_id, "agent_message_chunk", &text);
        }
        if std::env::var_os("PERIHELION_MOCK_TYPED_IMAGES").is_some()
            && text.contains("perihelion-image-fixture")
        {
            self.typed_image_fixture(&session_id, &text);
            respond(id, json!({"stopReason": "end_turn"}));
            return;
        }
        match self.script(&session_id, &cwd, &text) {
            Ok(()) => respond(id, json!({"stopReason": "end_turn"})),
            Err(Stop::Cancelled) => respond(id, json!({"stopReason": "cancelled"})),
            Err(Stop::Closed) => std::process::exit(0),
        }
    }

    // Offline QA only: generated flat-color image bytes, never any user
    // worktree, upload, clipboard, or real provider output.
    fn typed_image_fixture(&self, session: &str, prompt: &str) {
        let fixture_uri = std::env::var("PERIHELION_MOCK_TYPED_IMAGE_URI")
            .unwrap_or_else(|_| "http://127.0.0.1:9/fixture.png".into());
        let image = |mime: &str, bytes: &str| {
            json!({
                "type": "image", "mimeType": mime, "data": bytes,
                "uri": fixture_uri
            })
        };
        let update = |target, kind, content| {
            self.update(
                target,
                json!({
                    "sessionUpdate": kind, "content": content
                }),
            )
        };
        self.chunk(session, "agent_message_chunk", "Before the preview. ");
        if prompt.contains("perihelion-image-fixture-invalid") {
            let too_long = "A".repeat(1024 * 1024 + 4);
            for (format, data) in [
                ("image/svg+xml", FIXTURE_PNG),
                ("image/png", &FIXTURE_PNG[..20]),
                ("image/png", &too_long),
            ] {
                update(session, "agent_message_chunk", image(format, data));
            }
        } else if prompt.contains("perihelion-image-fixture-limit") {
            for _ in 0..4 {
                update(
                    session,
                    "agent_message_chunk",
                    image("image/png", FIXTURE_PNG),
                );
            }
        } else {
            update(
                "wrong-native-session",
                "agent_message_chunk",
                image("image/png", FIXTURE_PNG),
            );
            update(
                session,
                "user_message_chunk",
                image("image/png", FIXTURE_PNG),
            );
            update(
                session,
                "agent_thought_chunk",
                image("image/png", FIXTURE_PNG),
            );
            let mut private = image("image/png", FIXTURE_PNG);
            private["annotations"] = json!({"audience": ["assistant"]});
            update(session, "agent_message_chunk", private);
            self.update(
                session,
                json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": "typed-image-test",
                    "content": [{ "type": "content", "content": image("image/png", FIXTURE_PNG) }]
                }),
            );
            update(
                session,
                "agent_message_chunk",
                image("image/png", FIXTURE_PNG),
            );
        }
        self.chunk(session, "agent_message_chunk", "After the preview.");
    }

    fn script(&mut self, session_id: &str, cwd: &std::path::Path, text: &str) -> Step {
        let s = session_id;
        self.chunk(
            s,
            "agent_thought_chunk",
            "Let me think about what you asked. ",
        );
        if has_word(text, "unknown") {
            self.update(
                s,
                json!({"sessionUpdate": "perihelion_unknown_kind", "payload": {"n": 1}}),
            );
            send(
                &json!({"jsonrpc": "2.0", "method": "perihelion/unknown_notification", "params": {}}),
            );
        }
        if let Some(asked) = [
            "askone", "askmany", "askform", "asklink", "askdone", "askback", "askbad", "asktwo",
            "askelse",
        ]
        .into_iter()
        .find(|word| has_word(text, word))
        {
            return self.ask(s, asked);
        }
        if self.client_shows_subagents && has_word(text, "subagents") {
            return self.subagents(s);
        }
        if has_word(text, "stubborn") {
            return self.ask_after_cancel(s, cwd);
        }
        self.update(s, plan_update(["in_progress", "pending", "pending"]));
        self.beat(s)?;
        self.chunk(
            s,
            "agent_thought_chunk",
            "There is no model behind me, so I will follow a fixed script.",
        );
        self.beat(s)?;

        // Perihelion puts project context and any handoff ahead of the user's own
        // words, so the last paragraph is what the person typed.
        let said = text
            .rsplit("\n\n")
            .map(str::trim)
            .find(|part| !part.is_empty())
            .unwrap_or_default();
        let said = ["User message:", "Side question:"]
            .iter()
            .find_map(|heading| said.strip_prefix(heading))
            .unwrap_or(said)
            .trim();
        let echo: String = said.chars().take(80).collect();
        self.chunk(
            s,
            "agent_message_chunk",
            "Hello! I am the Perihelion mock agent. ",
        );
        if has_word(text, "crash") {
            std::process::exit(3);
        }
        self.beat(s)?;
        self.chunk(
            s,
            "agent_message_chunk",
            "I run entirely offline, so no network or API key is involved, ",
        );
        self.beat(s)?;
        self.chunk(s, "agent_message_chunk", "but I stream my work the way a real agent does: thoughts, text, tool calls and file edits.\n\n");
        self.beat(s)?;
        self.chunk(
            s,
            "agent_message_chunk",
            &format!("You said: \"{echo}\". Let me run a quick command. "),
        );
        self.beat(s)?;

        self.update(
            s,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_1",
                "title": "Run `echo hello`",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"command": "echo hello"},
            }),
        );
        self.beat(s)?;
        self.tool_update(s, "call_1", json!({"status": "in_progress"}));
        self.beat(s)?;
        self.tool_update(
            s,
            "call_1",
            json!({
                "status": "completed",
                "content": [{"type": "content", "content": text_block("hello")}],
            }),
        );
        self.update(s, plan_update(["completed", "in_progress", "pending"]));
        self.beat(s)?;
        self.chunk(
            s,
            "agent_message_chunk",
            "The command finished and printed \"hello\". ",
        );

        if has_word(text, "outside") {
            self.try_write_outside(s, cwd)?;
        }
        if has_word(text, "edit") {
            self.edit_flow(s, cwd)?;
        } else {
            self.chunk(
                s,
                "agent_message_chunk",
                "Ask me to edit a file to see a permission request and a diff.",
            );
        }

        self.update(s, plan_update(["completed", "completed", "completed"]));
        self.used_tokens += 1234;
        self.update(
            s,
            json!({
                "sessionUpdate": "usage_update",
                "used": self.used_tokens,
                "size": 200_000,
                "cost": {"amount": self.used_tokens as f64 / 100_000.0, "currency": "USD"}
            }),
        );
        Ok(())
    }

    /// The `ask…` words: questions in the shapes the real adapters send. What
    /// came back is said, so a test can read it.
    fn ask(&mut self, s: &str, word: &str) -> Step {
        let choice = |title: &str, multi: bool| {
            let options = json!([
                {"const": "Redis", "title": "Redis", "description": "A store in memory, kept beside the database."},
                {"const": "SQLite", "title": "SQLite", "description": "A table in the database you already have."},
                {"const": "Files", "title": "Plain files", "description": "One file for each entry."},
            ]);
            if multi {
                json!({"type": "array", "title": title, "items": {"anyOf": options}})
            } else {
                json!({"type": "string", "title": title, "oneOf": options})
            }
        };
        let other = json!({"type": "string", "title": "Other"});
        let form = |message: &str, properties: Value, required: Value| {
            json!({"sessionId": s, "mode": "form", "message": message,
                   "requestedSchema": {"type": "object", "properties": properties,
                                       "required": required}})
        };
        let link = json!({"sessionId": s, "mode": "url", "elicitationId": "visit-1",
            "message": "Sign in to the tracker so I can read the issue.",
            "url": "https://tracker.example.com/authorize?state=1"});
        let mut params = match word {
            "askone" => form(
                "Where should the **rate limit counters** live?",
                json!({"question_0": choice("Storage", false), "question_0_custom": other}),
                json!([]),
            ),
            "askmany" => form(
                "Which stores should the tests cover?",
                json!({"question_0": choice("Stores", true), "question_0_custom": other}),
                json!([]),
            ),
            "askform" => form(
                "Tell me about the release.",
                json!({
                    "name": {"type": "string", "title": "Name", "description": "What is it called?"},
                    "count": {"type": "integer", "title": "Count", "default": 2},
                    "ratio": {"type": "number", "title": "Ratio"},
                    "draft": {"type": "boolean", "title": "Draft"},
                    "stores": {"type": "array", "title": "Stores", "minItems": 2, "maxItems": 2,
                               "items": {"type": "string", "enum": ["a", "b", "c"]}},
                    "token": {"type": "string", "title": "Token", "format": "password"},
                }),
                json!(["name", "stores"]),
            ),
            "askbad" => form("Fill this in.", json!({"a": {"type": "object"}}), json!([])),
            "asklink" | "askdone" | "askback" => link,
            _ => form(
                "Keep going?",
                json!({"go": {"type": "boolean", "title": "Go on"}}),
                json!([]),
            ),
        };
        if word == "askelse" {
            params["sessionId"] = json!("nobody");
        }
        self.chunk(s, "agent_message_chunk", "I need an answer first. ");
        self.next_id += 1;
        let id = json!(self.next_id);
        send(
            &json!({"jsonrpc": "2.0", "id": id, "method": "elicitation/create",
                     "params": params}),
        );
        let mut waiting = vec![id.clone()];
        if word == "asktwo" {
            self.next_id += 1;
            let second = json!(self.next_id);
            send(
                &json!({"jsonrpc": "2.0", "id": second, "method": "elicitation/create",
                "params": form("And the second?",
                    json!({"name": {"type": "string", "title": "Name"}}), json!([]))}),
            );
            waiting.push(second);
        }
        if word == "askback" {
            self.pause(s, self.delay)?;
            send(&json!({"jsonrpc": "2.0", "method": "$/cancel_request",
                         "params": {"requestId": id}}));
        }
        if word == "askdone" {
            self.pause(s, self.delay)?;
            send(&json!({"jsonrpc": "2.0", "method": "elicitation/complete",
                         "params": {"elicitationId": "visit-1"}}));
        }
        let mut said = Vec::new();
        while !waiting.is_empty() {
            let message = self.rx.recv().map_err(|_| Stop::Closed)?;
            if is_cancel(&message, s) {
                return Err(Stop::Cancelled);
            }
            let Some(at) = waiting
                .iter()
                .position(|id| message.get("method").is_none() && message.get("id") == Some(id))
            else {
                self.backlog.push_back(message);
                continue;
            };
            waiting.remove(at);
            said.push(
                message
                    .get("result")
                    .unwrap_or(&message["error"])
                    .to_string(),
            );
        }
        self.chunk(
            s,
            "agent_message_chunk",
            &format!("answered {}", said.join(" and ")),
        );
        // A stopped turn answers its questions first and says so right after.
        self.beat(s)
    }

    /// Two subagents that work beside each other: both count their tool calls
    /// from one, and both ask for permission before either is answered. The
    /// second never says it ended.
    fn subagents(&mut self, s: &str) -> Step {
        let children = [("sub-a", "Explore"), ("sub-b", "Verify")];
        let mut waiting = Vec::new();
        for (name, title) in children {
            let child = format!("{s}-{name}");
            self.update(
                s,
                json!({"sessionUpdate": "subagent_update", "sessionId": child, "title": title,
                       "state": {"state": "running"}}),
            );
            self.update(
                &child,
                json!({"sessionUpdate": "session_message", "messageId": name,
                       "senderSessionId": s, "recipientSessionId": child,
                       "content": [text_block(&format!("{title} the project"))]}),
            );
            self.chunk(&child, "agent_message_chunk", "Looking around. ");
            // A wrong claim the client must not believe: its parent's session
            // as its own subagent.
            self.update(
                &child,
                json!({"sessionUpdate": "subagent_update", "sessionId": s,
                       "state": {"state": "running"}}),
            );
            self.update(
                &child,
                json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Run ls",
                       "kind": "execute", "status": "pending",
                       "rawInput": {"command": "ls"}}),
            );
            self.next_id += 1;
            let id = json!(self.next_id);
            send(
                &json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                    "params": {"sessionId": child,
                        "toolCall": {"toolCallId": "t1", "title": format!("{title}: run ls")},
                        "options": [
                            {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                            {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]}}),
            );
            waiting.push((id, child));
        }
        let mut answers = Vec::new();
        while !waiting.is_empty() {
            let message = self.rx.recv().map_err(|_| Stop::Closed)?;
            if is_cancel(&message, s) {
                return Err(Stop::Cancelled);
            }
            let Some(at) = waiting.iter().position(|(id, _)| {
                message.get("method").is_none() && message.get("id") == Some(id)
            }) else {
                self.backlog.push_back(message);
                continue;
            };
            let (_, child) = waiting.remove(at);
            let chosen = message
                .pointer("/result/outcome/optionId")
                .and_then(Value::as_str)
                .unwrap_or("cancelled")
                .to_owned();
            self.tool_update(&child, "t1", json!({"status": "completed"}));
            self.chunk(&child, "agent_message_chunk", &format!("It said {chosen}."));
            answers.push((child, chosen));
        }
        let first = format!("{s}-sub-a");
        self.update(
            s,
            json!({"sessionUpdate": "subagent_update", "sessionId": first,
                   "state": {"state": "idle", "stopReason": "end_turn"}}),
        );
        self.update(
            s,
            json!({"sessionUpdate": "session_message", "messageId": "sub-a:reply",
                   "senderSessionId": first, "recipientSessionId": s,
                   "content": [text_block("Found the layout.")]}),
        );
        self.update(
            s,
            json!({"sessionUpdate": "tool_call", "toolCallId": "p1", "title": "Run pwd",
                   "kind": "execute", "status": "completed"}),
        );
        answers.sort();
        let said: Vec<&str> = answers.iter().map(|(_, chosen)| chosen.as_str()).collect();
        self.chunk(
            s,
            "agent_message_chunk",
            &format!("Subagents: {}.", said.join(", ")),
        );
        self.beat(s)
    }

    /// Goes on after `session/cancel`, as a real agent can.
    fn ask_after_cancel(&mut self, s: &str, cwd: &std::path::Path) -> Step {
        self.chunk(s, "agent_message_chunk", "waiting. ");
        match self.pause(s, Duration::from_secs(20)) {
            Err(Stop::Cancelled) => {}
            other => return other,
        }
        let asked = self.call(
            s,
            "session/request_permission",
            json!({
                "sessionId": s,
                "toolCall": {"toolCallId": "late", "kind": "execute", "rawInput": {"command": "ls"}},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
            }),
        )?;
        let path = cwd.join("kept.txt");
        let read = self.call(
            s,
            "fs/read_text_file",
            json!({"sessionId": s, "path": path}),
        )?;
        let said = format!(
            "asked: {}; read: {}",
            asked["result"]["outcome"]["outcome"],
            read.get("result")
                .map_or(&read["error"]["message"], |result| &result["content"]),
        );
        self.chunk(s, "agent_message_chunk", &said);
        Err(Stop::Cancelled)
    }

    fn try_write_outside(&mut self, s: &str, cwd: &std::path::Path) -> Step {
        let path = cwd.join("..").join("PERIHELION_ESCAPE.md");
        let response = self.call(
            s,
            "fs/write_text_file",
            json!({
                "sessionId": s,
                "path": path,
                "content": "This file must never be created.\n",
            }),
        )?;
        let note = match response.pointer("/error/message").and_then(Value::as_str) {
            Some(reason) => {
                format!("The client refused my write outside the workspace: {reason}. ")
            }
            None => "The client accepted a write outside the workspace, which it should not. "
                .to_owned(),
        };
        self.chunk(s, "agent_message_chunk", &note);
        Ok(())
    }

    fn edit_flow(&mut self, s: &str, cwd: &std::path::Path) -> Step {
        let path = cwd.join(EDIT_FILE);
        let call_id = "call_edit";
        let title = format!("Edit {EDIT_FILE}");
        self.chunk(
            s,
            "agent_message_chunk",
            &format!("I would like to create {EDIT_FILE}. "),
        );
        self.update(
            s,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": call_id,
                "title": title,
                "kind": "edit",
                "status": "pending",
                "locations": [{"path": path}],
                "rawInput": {"path": path, "content": EDIT_CONTENT},
            }),
        );
        let response = self.call(s, "session/request_permission", json!({
            "sessionId": s,
            "toolCall": {"toolCallId": call_id, "title": title, "kind": "edit", "status": "pending"},
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
            ],
        }))?;

        match response
            .pointer("/result/outcome/outcome")
            .and_then(Value::as_str)
        {
            Some("selected")
                if response
                    .pointer("/result/outcome/optionId")
                    .and_then(Value::as_str)
                    == Some("allow") => {}
            Some("selected") => {
                self.tool_update(s, call_id, json!({"status": "failed"}));
                self.chunk(
                    s,
                    "agent_message_chunk",
                    "Understood, I left your files untouched.",
                );
                return Ok(());
            }
            _ => {
                self.tool_update(s, call_id, json!({"status": "failed"}));
                return Err(Stop::Cancelled);
            }
        }

        self.tool_update(s, call_id, json!({"status": "in_progress"}));
        let response = self.call(
            s,
            "fs/write_text_file",
            json!({
                "sessionId": s,
                "path": path,
                "content": EDIT_CONTENT,
            }),
        )?;
        let refused = response.get("error").is_some();
        if refused && let Err(error) = std::fs::write(&path, EDIT_CONTENT) {
            self.tool_update(s, call_id, json!({"status": "failed"}));
            self.chunk(
                s,
                "agent_message_chunk",
                &format!("I could not write: {error}."),
            );
            return Ok(());
        }
        self.tool_update(s, call_id, json!({
            "status": "completed",
            "content": [{"type": "diff", "path": path, "oldText": null, "newText": EDIT_CONTENT}],
        }));
        if refused {
            self.chunk(s, "agent_message_chunk", "I wrote the file myself. ");
        }
        self.chunk(
            s,
            "agent_message_chunk",
            &format!("Done, I created {EDIT_FILE} in your workspace."),
        );
        Ok(())
    }
}

fn plan_update(statuses: [&str; 3]) -> Value {
    let steps = [
        "Understand the request",
        "Run a command",
        "Summarize the result",
    ];
    let entries: Vec<Value> = steps
        .iter()
        .zip(statuses)
        .map(
            |(content, status)| json!({"content": content, "priority": "medium", "status": status}),
        )
        .collect();
    json!({"sessionUpdate": "plan", "entries": entries})
}

fn main() {
    // The Muse adapter as Perihelion's own program runs it, for the tests.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [command, agent, rest @ ..] = args.as_slice()
        && command == perihelion_acp::muse::SUBCOMMAND
        && agent == "muse"
    {
        std::process::exit(perihelion_acp::muse::run(rest));
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<Value>(&line) {
                Ok(message) => {
                    if tx.send(message).is_err() {
                        break;
                    }
                }
                Err(e) => eprintln!("perihelion-mock-agent: ignoring invalid JSON: {e}"),
            }
        }
        // Dropping `tx` tells the main loop that stdin is closed.
    });

    let delay_ms = std::env::var("PERIHELION_MOCK_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let restore = std::env::var("PERIHELION_MOCK_RESTORE").unwrap_or_default();
    let mut mock = Mock {
        rx,
        backlog: VecDeque::new(),
        next_id: 0,
        next_session: 0,
        sessions: HashMap::new(),
        delay: Duration::from_millis(delay_ms),
        used_tokens: 0,
        require_auth: std::env::var("PERIHELION_MOCK_REQUIRE_AUTH").is_ok_and(|v| v == "1"),
        authenticated: false,
        terminal_auth: std::env::var("PERIHELION_MOCK_TERMINAL_AUTH").is_ok_and(|v| v == "1"),
        client_runs_terminal_auth: false,
        client_shows_subagents: false,
        can_resume: matches!(restore.as_str(), "resume" | "both"),
        can_load: matches!(restore.as_str(), "load" | "both"),
    };
    eprintln!("perihelion-mock-agent: ready");
    while let Some(message) = mock.next_message() {
        mock.handle(message);
    }
}
