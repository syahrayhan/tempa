//! The bridge from Tempa's MCP server, a process the agent starts, to the running
//! app: one request with chat, tool, arguments and deadline, one answer.
//!
//! It is a Unix domain socket in a folder of the data folder that only this
//! user can open. Every agent session gets a random token in the environment of
//! its MCP server; the app checks token and chat on each request, and the token
//! is worth nothing once the session's [`BridgeSession`] is dropped.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempa_core::ThreadId;

/// Environment of the MCP server that names the socket.
pub(crate) const SOCKET_ENV: &str = "TEMPA_BRIDGE_SOCKET";
/// Environment of the MCP server that carries the session's token.
pub(crate) const TOKEN_ENV: &str = "TEMPA_BRIDGE_TOKEN";

/// Largest request the app reads.
const MAX_REQUEST: u64 = 256 * 1024;
/// Largest answer either side handles; a screenshot is the biggest part.
const MAX_ANSWER: u64 = 12 * 1024 * 1024;
/// Requests one chat may have open at once.
const MAX_OPEN_PER_CHAT: usize = 4;
/// Connections handled at once.
const MAX_CONNECTIONS: usize = 32;
/// The longest a request may wait for its answer.
const MAX_WAIT: Duration = Duration::from_secs(75);
/// The longest a client may take to send its request.
const READ_LIMIT: Duration = Duration::from_secs(5);

/// What the app answers: MCP content blocks, or a sentence that says why not.
pub type BridgeReply = Result<Vec<Value>, String>;

/// One request the app has to answer. Dropping it unanswered tells the caller
/// that the app let go of it.
pub struct BridgeCall {
    pub chat: ThreadId,
    pub tool: String,
    pub args: Value,
    /// When the caller stops waiting.
    pub deadline: Instant,
    reply: SyncSender<BridgeReply>,
}

impl BridgeCall {
    pub fn answer(self, reply: BridgeReply) {
        let _ = self.reply.try_send(reply);
    }
}

#[derive(Default)]
struct Registry {
    /// Token to the chat of its session.
    tokens: HashMap<String, ThreadId>,
    /// Open requests per chat.
    open: HashMap<ThreadId, usize>,
}

type Shared = Arc<Mutex<Registry>>;

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Registry> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The app's end of the bridge.
pub struct Bridge {
    socket: PathBuf,
    registry: Shared,
}

/// One agent session's right to call. Dropping it takes the right away.
pub struct BridgeSession {
    pub(crate) chat: ThreadId,
    pub(crate) token: String,
    pub(crate) socket: PathBuf,
    registry: Shared,
}

impl Drop for BridgeSession {
    fn drop(&mut self) {
        lock(&self.registry).tokens.remove(&self.token);
    }
}

impl std::fmt::Debug for BridgeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The token is not for logs.
        f.debug_struct("BridgeSession")
            .field("chat", &self.chat)
            .finish_non_exhaustive()
    }
}

impl Bridge {
    /// A token for one agent session of `chat`.
    pub(crate) fn session(&self, chat: &ThreadId) -> BridgeSession {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        lock(&self.registry)
            .tokens
            .insert(token.clone(), chat.clone());
        BridgeSession {
            chat: chat.clone(),
            token,
            socket: self.socket.clone(),
            registry: self.registry.clone(),
        }
    }

    /// Listens in `data_dir/bridge`; requests arrive on the returned channel.
    #[cfg(unix)]
    pub fn listen(data_dir: &Path) -> std::io::Result<(Self, async_channel::Receiver<BridgeCall>)> {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        use std::os::unix::net::{UnixListener, UnixStream};

        let dir = data_dir.join("bridge");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        // Sockets of runs that are gone.
        for entry in std::fs::read_dir(&dir)?.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|kind| kind == "sock")
                && UnixStream::connect(&path).is_err()
            {
                let _ = std::fs::remove_file(path);
            }
        }
        // One socket per run, so two apps on one data folder do not take each other's.
        let socket = dir.join(format!("{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;

        let registry = Shared::default();
        let (calls, inbox) = async_channel::unbounded();
        let shared = registry.clone();
        let connections = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("tempa-bridge".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if calls.is_closed() {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    if connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        connections.fetch_sub(1, Ordering::SeqCst);
                        continue;
                    }
                    let (shared, calls) = (shared.clone(), calls.clone());
                    let open = connections.clone();
                    std::thread::spawn(move || {
                        serve(&stream, &shared, &calls);
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            })?;
        Ok((Self { socket, registry }, inbox))
    }

    #[cfg(not(unix))]
    pub fn listen(_: &Path) -> std::io::Result<(Self, async_channel::Receiver<BridgeCall>)> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(unix)]
fn serve(
    stream: &std::os::unix::net::UnixStream,
    registry: &Shared,
    calls: &async_channel::Sender<BridgeCall>,
) {
    let _ = stream.set_read_timeout(Some(READ_LIMIT));
    let _ = stream.set_write_timeout(Some(READ_LIMIT));
    let reply = handle(stream, registry, calls);
    let mut line = match reply {
        Ok(content) => json!({"content": content}),
        Err(error) => json!({"error": error}),
    }
    .to_string();
    if line.len() as u64 > MAX_ANSWER {
        line = json!({"error": "The answer was too large to send."}).to_string();
    }
    line.push('\n');
    let mut stream = stream;
    let _ = stream.write_all(line.as_bytes());
}

#[cfg(unix)]
fn handle(
    stream: &std::os::unix::net::UnixStream,
    registry: &Shared,
    calls: &async_channel::Sender<BridgeCall>,
) -> BridgeReply {
    let mut line = Vec::new();
    BufReader::new(stream.take(MAX_REQUEST + 1))
        .read_until(b'\n', &mut line)
        .map_err(|_| "The request could not be read.".to_owned())?;
    if line.len() as u64 > MAX_REQUEST {
        return Err("The request is too large.".into());
    }
    let request: Value =
        serde_json::from_slice(&line).map_err(|_| "The request is not valid.".to_owned())?;
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or("");
    let chat = ThreadId::from(text("chat").to_owned());
    let tool = text("tool").to_owned();
    let wait = request
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map_or(MAX_WAIT, Duration::from_millis)
        .min(MAX_WAIT);
    {
        let mut registry = lock(registry);
        if registry.tokens.get(text("token")) != Some(&chat) {
            return Err(
                "This agent session may not use the browser. Start a new session of this chat."
                    .into(),
            );
        }
        let open = registry.open.entry(chat.clone()).or_default();
        if *open >= MAX_OPEN_PER_CHAT {
            return Err("Too many browser requests are open. Wait for one to finish.".into());
        }
        *open += 1;
    }
    let (reply, answer) = sync_channel(1);
    let sent = calls.try_send(BridgeCall {
        chat: chat.clone(),
        tool,
        args: request.get("args").cloned().unwrap_or(Value::Null),
        deadline: Instant::now() + wait,
        reply,
    });
    let answered = match sent {
        Ok(()) => match answer.recv_timeout(wait) {
            Ok(reply) => reply,
            Err(RecvTimeoutError::Timeout) => Err(format!(
                "Tempa did not answer within {} seconds.",
                wait.as_secs()
            )),
            Err(RecvTimeoutError::Disconnected) => {
                Err("Tempa stopped working on this request.".into())
            }
        },
        Err(_) => Err("Tempa is closing.".into()),
    };
    if let Some(open) = lock(registry).open.get_mut(&chat) {
        *open = open.saturating_sub(1);
    }
    answered
}

/// Sends one request to the app at `socket` and waits for its answer.
#[cfg(unix)]
pub(crate) fn call(
    socket: &Path,
    token: &str,
    chat: &ThreadId,
    tool: &str,
    args: &Value,
    wait: Duration,
) -> BridgeReply {
    let gone = || "The Tempa app isn't running, so its browser can't be used.".to_owned();
    let mut stream = std::os::unix::net::UnixStream::connect(socket).map_err(|_| gone())?;
    let mut line = json!({
        "token": token,
        "chat": chat.to_string(),
        "tool": tool,
        "args": args,
        "timeout_ms": wait.as_millis() as u64,
    })
    .to_string();
    if line.len() as u64 >= MAX_REQUEST {
        return Err("The request is too large.".into());
    }
    line.push('\n');
    // The app's own limit answers first.
    let _ = stream.set_read_timeout(Some(wait.min(MAX_WAIT) + READ_LIMIT));
    let _ = stream.set_write_timeout(Some(READ_LIMIT));
    stream.write_all(line.as_bytes()).map_err(|_| gone())?;
    let mut answer = Vec::new();
    BufReader::new(stream.take(MAX_ANSWER + 1))
        .read_until(b'\n', &mut answer)
        .map_err(|_| "Tempa did not answer in time.".to_owned())?;
    if answer.is_empty() {
        return Err("The Tempa app closed before it answered.".into());
    }
    if answer.len() as u64 > MAX_ANSWER {
        return Err("The answer was too large.".into());
    }
    let answer: Value =
        serde_json::from_slice(&answer).map_err(|_| "Tempa's answer is not valid.".to_owned())?;
    match answer.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(answer["content"].as_array().cloned().unwrap_or_default()),
    }
}

#[cfg(not(unix))]
pub(crate) fn call(
    _: &Path,
    _: &str,
    _: &ThreadId,
    _: &str,
    _: &Value,
    _: Duration,
) -> BridgeReply {
    Err("Tempa's browser tools are not supported on this system yet.".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixStream;

    /// Unix socket paths are short, so the data folder is too.
    fn folder() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("tb")
            .tempdir_in("/tmp")
            .unwrap()
    }

    /// An app that answers every call with its tool name.
    fn app(data: &Path) -> (Bridge, std::thread::JoinHandle<()>) {
        let (bridge, calls) = Bridge::listen(data).unwrap();
        let app = std::thread::spawn(move || {
            while let Ok(call) = calls.recv_blocking() {
                match call.tool.as_str() {
                    "quiet" => std::thread::sleep(Duration::from_secs(1)),
                    "dropped" => drop(call),
                    _ => {
                        let text = format!("{} {}", call.tool, call.args);
                        call.answer(Ok(vec![json!({"type": "text", "text": text})]));
                    }
                }
            }
        });
        (bridge, app)
    }

    #[test]
    fn a_session_calls_for_its_own_chat_until_it_ends() {
        let data = folder();
        let (bridge, _app) = app(data.path());
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&data.path().join("bridge")), 0o700);
        assert_eq!(mode(&bridge.socket), 0o600);

        let chat = ThreadId::from("a".to_owned());
        let other = ThreadId::from("b".to_owned());
        let session = bridge.session(&chat);
        assert!(!format!("{session:?}").contains(&session.token));
        let ask = |token: &str, chat: &ThreadId, tool: &str, wait: u64| {
            call(
                &session.socket,
                token,
                chat,
                tool,
                &json!({"x": 1}),
                Duration::from_millis(wait),
            )
        };
        let token = session.token.clone();
        let ok = ask(&token, &chat, "echo", 2000).unwrap();
        assert_eq!(ok[0]["text"], r#"echo {"x":1}"#);
        let refused = |reply: BridgeReply| reply.unwrap_err();
        assert!(refused(ask("wrong", &chat, "echo", 2000)).contains("may not"));
        assert!(refused(ask(&token, &other, "echo", 2000)).contains("may not"));
        assert!(refused(ask(&token, &chat, "quiet", 100)).contains("did not answer"));
        std::thread::sleep(Duration::from_millis(1100));
        assert!(refused(ask(&token, &chat, "dropped", 2000)).contains("stopped working"));

        let socket = session.socket.clone();
        drop(session);
        let after = call(
            &socket,
            &token,
            &chat,
            "echo",
            &json!({}),
            Duration::from_secs(2),
        );
        assert!(refused(after).contains("may not"));
    }

    #[test]
    fn oversized_requests_and_a_missing_app_are_refused() {
        let data = folder();
        let (bridge, _app) = app(data.path());
        let chat = ThreadId::from("a".to_owned());
        let session = bridge.session(&chat);
        let big = json!({"text": "x".repeat(MAX_REQUEST as usize)});
        let reply = call(
            &session.socket,
            &session.token,
            &chat,
            "echo",
            &big,
            Duration::from_secs(1),
        );
        assert!(reply.unwrap_err().contains("too large"));
        // A client that skips its own check is refused by the app too.
        let mut raw = UnixStream::connect(&session.socket).unwrap();
        let _ = raw.write_all(&vec![b'x'; MAX_REQUEST as usize + 10]);
        let mut answer = String::new();
        let _ = raw.read_to_string(&mut answer);
        assert!(
            answer.is_empty() || answer.contains("too large"),
            "{answer}"
        );

        let gone = call(
            &data.path().join("bridge/none.sock"),
            &session.token,
            &chat,
            "echo",
            &json!({}),
            Duration::from_secs(1),
        );
        assert!(gone.unwrap_err().contains("isn't running"));
    }

    #[test]
    fn one_chat_cannot_hold_more_than_its_share() {
        let data = folder();
        let (bridge, calls) = Bridge::listen(data.path()).unwrap();
        let chat = ThreadId::from("a".to_owned());
        let session = Arc::new(bridge.session(&chat));
        let waiting: Vec<_> = (0..MAX_OPEN_PER_CHAT)
            .map(|_| {
                let (session, chat) = (session.clone(), chat.clone());
                std::thread::spawn(move || {
                    let wait = Duration::from_secs(5);
                    let args = json!({});
                    call(&session.socket, &session.token, &chat, "t", &args, wait)
                })
            })
            .collect();
        let held: Vec<_> = (0..MAX_OPEN_PER_CHAT)
            .map(|_| calls.recv_blocking().unwrap())
            .collect();
        let wait = Duration::from_secs(1);
        let one_more = call(
            &session.socket,
            &session.token,
            &chat,
            "t",
            &json!({}),
            wait,
        );
        assert!(one_more.unwrap_err().contains("Too many"));
        // The app going away ends what waits.
        drop(held);
        for thread in waiting {
            assert!(thread.join().unwrap().is_err());
        }
    }
}
