//! The gateway's side for URL servers Perihelion signed in: each JSON-RPC
//! message of the agent goes to the server with the token added here, so the
//! agent never holds it.
//!
//! shortcut: no stream of the server's own (`GET`), so what it says between
//! calls is not passed on; add one if a server needs it.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use perihelion_core::ThreadId;
use serde_json::{Value, json};

use super::{CHANGED, MAX_LINE, Route, apps, lock};
use crate::engine::Engine;
use crate::mcp_oauth::{curl, curl_config, destination, read_head};

/// The longest one call may take.
const CALL_LIMIT: Duration = Duration::from_secs(600);
/// Requests one agent may have open at once, each on a thread of its own; more
/// are refused. A call counts until the page of its answer is read.
const MAX_OPEN: usize = 64;

struct Remote {
    engine: Engine,
    chat: ThreadId,
    route: Route,
    output: Mutex<Box<dyn Write + Send>>,
    session: Mutex<Option<String>>,
    version: Mutex<Option<String>>,
    hello: Mutex<Option<Value>>,
    /// The `curl` processes running now, ended when the agent goes.
    running: Mutex<HashSet<u32>>,
    gone: AtomicBool,
    /// The tools listed so far, for the apps.
    tools: apps::Tools,
}

/// The server's answer to a request, when Perihelion wants it too.
type Kept = Mutex<Option<Value>>;

/// Serves one agent's relay until it goes.
pub(super) fn serve(
    engine: Engine,
    chat: ThreadId,
    route: Route,
    input: impl Read,
    output: impl Write + Send + 'static,
) {
    let remote = Arc::new(Remote {
        engine,
        chat,
        route,
        output: Mutex::new(Box::new(output)),
        session: Mutex::new(None),
        version: Mutex::new(None),
        hello: Mutex::new(None),
        running: Mutex::new(HashSet::new()),
        gone: AtomicBool::new(false),
        tools: apps::Tools::default(),
    });
    let mut input = BufReader::new(input);
    std::thread::scope(|scope| {
        let mut open: Vec<std::thread::ScopedJoinHandle<'_, ()>> = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            match (&mut input).take(MAX_LINE + 1).read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if line.len() as u64 > MAX_LINE => break,
                Ok(_) => {}
            }
            let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            let request = message.get("id").is_some() && message["method"].is_string();
            if !remote.engine.still_allowed(&remote.chat, &remote.route) {
                if request {
                    remote.error(&message["id"], CHANGED);
                }
                continue;
            }
            // The handshake and what expects no answer keep their order.
            if !request || message["method"] == "initialize" {
                remote.post(&message, true, None);
                continue;
            }
            open.retain(|call| !call.is_finished());
            // Never waited for here: a cancel and the agent's end must be read.
            if open.len() >= MAX_OPEN {
                let name = &remote.route.config.name;
                let why = format!("Too many calls to {name} are open; try again when one ends.");
                remote.error(&message["id"], &why);
                continue;
            }
            let remote = &remote;
            open.push(scope.spawn(move || remote.serve_call(&message)));
        }
        remote.gone.store(true, Ordering::SeqCst);
        for pid in lock(&remote.running).iter() {
            kill(*pid);
        }
    });
}

fn kill(pid: u32) {
    #[cfg(unix)]
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

enum Outcome {
    /// The answer to the request was passed on, or none was due.
    Done,
    /// The token was refused.
    Refused(String),
    /// The server forgot the session.
    Expired,
    Failed(String),
}

impl Remote {
    /// One request of the agent, and the page of its tool if it has one.
    fn serve_call(self: &Arc<Self>, message: &Value) {
        let kept = Mutex::new(None);
        self.post(message, true, Some(&kept));
        let answer = lock(&kept).take();
        let Some(call) = answer
            .as_ref()
            .and_then(|reply| apps::Call::with_page(&self.tools, message, reply))
        else {
            return;
        };
        let mut read = call.read_page();
        read["id"] = json!("perihelion:page");
        self.post(&read, false, Some(&kept));
        let Some(page) = lock(&kept).take() else {
            return;
        };
        let remote = Arc::downgrade(self);
        let link = apps::Link {
            tools: self.tools.clone(),
            call: Box::new(move |mut request, cancelled| {
                let remote = remote.upgrade()?;
                if remote.gone.load(Ordering::SeqCst)
                    || !remote.engine.still_allowed(&remote.chat, &remote.route)
                {
                    return None;
                }
                static NUMBERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let number = NUMBERS.fetch_add(1, Ordering::SeqCst);
                request["jsonrpc"] = json!("2.0");
                request["id"] = json!(format!("perihelion:app:{number}"));
                let kept = Mutex::new(None);
                remote.post_until(&request, false, Some(&kept), Some(cancelled));
                lock(&kept).take()
            }),
        };
        self.engine
            .show_mcp_app(&self.chat, &self.route.config.name, call, &page, link);
    }

    fn write(&self, message: &Value) {
        let mut output = lock(&self.output);
        let _ = writeln!(output, "{message}").and_then(|()| output.flush());
    }

    fn error(&self, id: &Value, message: &str) {
        self.write(&json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32000, "message": message}}));
    }

    /// Sends `message`, passes the answers on when `deliver`, and leaves the
    /// answer to it in `kept`.
    fn post(&self, message: &Value, deliver: bool, kept: Option<&Kept>) {
        self.post_until(message, deliver, kept, None);
    }

    /// [`Remote::post`], given up once `cancelled` is set.
    fn post_until(
        &self,
        message: &Value,
        deliver: bool,
        kept: Option<&Kept>,
        cancelled: Option<&AtomicBool>,
    ) {
        let name = &self.route.config.name;
        let request = message.get("id").is_some() && message["method"].is_string();
        if message["method"] == "initialize" {
            let mut hello = message.clone();
            apps::declare(&mut hello);
            *lock(&self.hello) = Some(hello);
            *lock(&self.session) = None;
        }
        let sign_in = || {
            // A failed start shows in Settings; a failed call gets a notice,
            // added before the agent hears of it.
            if message["method"] != "initialize" {
                self.engine.announce_mcp_sign_in(&self.chat, name);
            }
            if request && deliver {
                self.error(
                    &message["id"],
                    &format!("Sign in to {name} in Perihelion, then try again."),
                );
            }
        };
        let mut refused = None;
        let mut reopened = false;
        loop {
            let Some(token) = self
                .engine
                .mcp_token(&self.route.config, refused.as_deref())
            else {
                return sign_in();
            };
            if refused.as_deref() == Some(token.as_str()) {
                return sign_in();
            }
            // The server is told that apps are shown here.
            let message = match lock(&self.hello).clone() {
                Some(hello) if message["method"] == "initialize" => hello,
                _ => message.clone(),
            };
            let failed = match self.send(&message, &token, deliver, kept, cancelled) {
                Outcome::Done => return,
                Outcome::Refused(used) if refused.is_none() => {
                    refused = Some(used);
                    continue;
                }
                Outcome::Refused(_) => return sign_in(),
                Outcome::Expired if !reopened && message["method"] != "initialize" => {
                    reopened = true;
                    let hello = lock(&self.hello).clone();
                    if let Some(hello) = hello {
                        self.post(&hello, false, None);
                        self.post(
                            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                            false,
                            None,
                        );
                        continue;
                    }
                    format!("{name} ended the session.")
                }
                Outcome::Expired => format!("{name} ended the session."),
                Outcome::Failed(why) => why,
            };
            if request && deliver && !self.gone.load(Ordering::SeqCst) {
                self.error(&message["id"], &failed);
            }
            return;
        }
    }

    fn send(
        &self,
        message: &Value,
        token: &str,
        deliver: bool,
        kept: Option<&Kept>,
        cancelled: Option<&AtomicBool>,
    ) -> Outcome {
        let name = &self.route.config.name;
        let unreached = || Outcome::Failed("The MCP server couldn't be reached.".into());
        // Checked before every request, as the address may have been typed by hand.
        let Some(url) = destination(&self.route.spec.url) else {
            return Outcome::Failed(format!(
                "Perihelion does not send a sign-in to {name}'s address."
            ));
        };
        let mut headers: Vec<(String, String)> = self
            .route
            .spec
            .headers
            .iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("authorization"))
            .cloned()
            .collect();
        let mut add = |name: &str, value: String| headers.push((name.to_owned(), value));
        add("Accept", "application/json, text/event-stream".into());
        add("Content-Type", "application/json".into());
        add("Authorization", format!("Bearer {token}"));
        let session = lock(&self.session).clone();
        if let Some(session) = &session {
            add("Mcp-Session-Id", session.clone());
        }
        if let Some(version) = lock(&self.version).clone() {
            add("MCP-Protocol-Version", version);
        }
        let Ok(config) = curl_config("POST", &url, &headers, Some(&message.to_string())) else {
            return unreached();
        };
        let mut command = curl(&url, CALL_LIMIT);
        command
            .arg("--no-buffer")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return unreached();
        };
        lock(&self.running).insert(child.id());
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(config.as_bytes()).is_ok());
        let (pid, stdout) = (child.id(), child.stdout.take().filter(|_| written));
        let done = AtomicBool::new(false);
        let outcome = std::thread::scope(|scope| {
            if let Some(cancelled) = cancelled {
                let done = &done;
                // Reading blocks, so a cancel ends the process from beside it.
                scope.spawn(move || {
                    while !done.load(Ordering::SeqCst) {
                        if cancelled.load(Ordering::SeqCst) {
                            return kill(pid);
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                });
            }
            let outcome = match stdout {
                Some(stdout) => {
                    let session = session.is_some();
                    self.answers(message, token, session, deliver, kept, stdout)
                }
                None => unreached(),
            };
            done.store(true, Ordering::SeqCst);
            outcome
        });
        // An event stream can stay open after its answer.
        let _ = child.kill();
        let _ = child.wait();
        lock(&self.running).remove(&child.id());
        outcome
    }

    fn answers(
        &self,
        message: &Value,
        token: &str,
        had_session: bool,
        deliver: bool,
        kept: Option<&Kept>,
        stdout: impl Read,
    ) -> Outcome {
        let name = &self.route.config.name;
        let request = message.get("id").is_some() && message["method"].is_string();
        let mut input = BufReader::new(stdout.take(MAX_LINE * 4));
        let Some((status, headers)) = read_head(&mut input) else {
            return Outcome::Failed("The MCP server couldn't be reached.".into());
        };
        let header = |wanted: &str| {
            headers
                .iter()
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| value.as_str())
        };
        match status {
            200..=299 => {}
            401 => return Outcome::Refused(token.to_owned()),
            300..=399 => return Outcome::Failed(format!("{name} answered with a redirect.")),
            404 if had_session => return Outcome::Expired,
            status => {
                return Outcome::Failed(format!("{name} refused the request (HTTP {status})."));
            }
        }
        if let Some(id) = header("mcp-session-id") {
            *lock(&self.session) = Some(id.to_owned());
        }
        let mut answered = false;
        let mut pass = |answer: Value| {
            let mine = request && answer["id"] == message["id"] && answer["method"].is_null();
            if mine
                && message["method"] == "initialize"
                && let Some(version) = answer["result"]["protocolVersion"].as_str()
            {
                *lock(&self.version) = Some(version.to_owned());
            }
            answered |= mine;
            if mine && message["method"] == "tools/list" {
                apps::learn(&self.tools, &answer["result"]);
            }
            if mine && let Some(kept) = kept {
                *lock(kept) = Some(answer.clone());
            }
            if deliver && answer.is_object() {
                self.write(&answer);
            }
            mine
        };
        if header("content-type").is_some_and(|t| t.starts_with("text/event-stream")) {
            let mut data = String::new();
            let mut line = String::new();
            loop {
                line.clear();
                if (&mut input)
                    .take(MAX_LINE)
                    .read_line(&mut line)
                    .is_ok_and(|read| read == 0)
                    || line.is_empty()
                {
                    break;
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if let Some(part) = line.strip_prefix("data:") {
                    if data.len() + part.len() > MAX_LINE as usize {
                        break;
                    }
                    data.push_str(part.strip_prefix(' ').unwrap_or(part));
                } else if line.is_empty() && !data.is_empty() {
                    let event = serde_json::from_str::<Value>(&data);
                    data.clear();
                    if event.is_ok_and(&mut pass) {
                        break;
                    }
                }
            }
        } else {
            let mut body = Vec::new();
            let _ = (&mut input).take(MAX_LINE).read_to_end(&mut body);
            if let Ok(answer) = serde_json::from_slice::<Value>(&body) {
                pass(answer);
            }
        }
        if request && !answered {
            return Outcome::Failed(format!("{name} did not answer."));
        }
        Outcome::Done
    }
}
