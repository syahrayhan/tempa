//! The bridge from Perihelion's MCP server, a process the agent starts, to the running
//! app: one request with chat, tool, arguments and deadline, one answer.
//!
//! It is a Unix domain socket in a folder of the data folder that only this
//! user can open. Every agent session gets a random token in the environment of
//! its MCP server; the app checks token and chat on each request, and the token
//! is worth nothing once the session's [`BridgeSession`] is dropped.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use perihelion_core::ThreadId;
use serde_json::{Value, json};

/// Environment of the MCP server that names the socket.
pub(crate) const SOCKET_ENV: &str = "PERIHELION_BRIDGE_SOCKET";
/// Environment of the MCP server that carries the session's token.
pub(crate) const TOKEN_ENV: &str = "PERIHELION_BRIDGE_TOKEN";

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
/// Bytes a socket's path may have, the shortest of the systems'.
#[cfg(unix)]
const SOCKET_PATH_LIMIT: usize = 104;
#[cfg(unix)]
const NO_WINDOW: &str = "Perihelion has no window open, so its browser can't be used. Ask the user \
                         to open the Perihelion window.";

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
    stopped: Arc<AtomicBool>,
}

impl BridgeCall {
    /// Set once the user stops the turn or the agent's session ends.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stopped.clone()
    }

    pub fn answer(self, reply: BridgeReply) {
        let _ = self.reply.try_send(reply);
    }
}

#[derive(Default)]
struct Registry {
    /// Token to the chat of its session.
    tokens: HashMap<String, ThreadId>,
    /// Open requests per chat: the token that sent each, and its stop flag.
    open: HashMap<ThreadId, Vec<(String, Arc<AtomicBool>)>>,
    /// Where requests go, the newest last. One per window of the app.
    listeners: Vec<async_channel::Sender<BridgeCall>>,
}

impl Registry {
    /// Stops the open requests of `chat`, or only those `token` sent.
    fn stop(&self, chat: &ThreadId, token: Option<&str>) {
        for (sent_by, stopped) in self.open.get(chat).into_iter().flatten() {
            if token.is_none_or(|token| token == sent_by) {
                stopped.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Hands `call` to the newest window still listening, or answers that
    /// there is none.
    fn send(&mut self, mut call: BridgeCall) {
        while let Some(listener) = self.listeners.last() {
            match listener.try_send(call) {
                Ok(()) => return,
                Err(unsent) => {
                    call = unsent.into_inner();
                    self.listeners.pop();
                }
            }
        }
        call.answer(Err(NO_WINDOW.into()));
    }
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

/// The requests one window answers. Those still unread when it goes are handed
/// on, so none waits for a window that is gone.
pub struct BridgeCalls {
    inbox: async_channel::Receiver<BridgeCall>,
    registry: Shared,
}

impl BridgeCalls {
    pub async fn recv(&self) -> Result<BridgeCall, async_channel::RecvError> {
        self.inbox.recv().await
    }

    #[cfg(test)]
    pub(crate) fn recv_blocking(&self) -> Result<BridgeCall, async_channel::RecvError> {
        self.inbox.recv_blocking()
    }
}

impl Drop for BridgeCalls {
    fn drop(&mut self) {
        // Under the lock, so nothing is queued between closing and draining.
        let mut registry = lock(&self.registry);
        self.inbox.close();
        while let Ok(call) = self.inbox.try_recv() {
            registry.send(call);
        }
    }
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
        let mut registry = lock(&self.registry);
        registry.tokens.remove(&self.token);
        registry.stop(&self.chat, Some(&self.token));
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

    /// Takes the requests over from whoever had them. When the returned value
    /// is dropped, the one before it gets them again.
    pub(crate) fn calls(&self) -> BridgeCalls {
        let (calls, inbox) = async_channel::unbounded();
        let mut registry = lock(&self.registry);
        registry.listeners.retain(|listener| !listener.is_closed());
        registry.listeners.push(calls);
        BridgeCalls {
            inbox,
            registry: self.registry.clone(),
        }
    }

    pub(crate) fn stop(&self, chat: &ThreadId) {
        lock(&self.registry).stop(chat, None);
    }

    /// Listens in `data_dir/bridge`, or in the temporary folder when that path
    /// is too long for a socket.
    #[cfg(unix)]
    pub fn listen(data_dir: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        use std::os::unix::net::{UnixListener, UnixStream};

        // One socket per run, so two apps on one data folder do not take each other's.
        let name = format!("{}.sock", std::process::id());
        let mut dir = data_dir.join("bridge");
        if dir.join(&name).as_os_str().len() >= SOCKET_PATH_LIMIT {
            dir = std::env::temp_dir().join("perihelion-bridge");
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        // Someone else's link in a shared temporary folder is not followed.
        if !std::fs::symlink_metadata(&dir)?.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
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
        let socket = dir.join(name);
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;

        let registry = Shared::default();
        let shared = registry.clone();
        let connections = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("perihelion-bridge".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    if connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        connections.fetch_sub(1, Ordering::SeqCst);
                        continue;
                    }
                    let shared = shared.clone();
                    let open = connections.clone();
                    std::thread::spawn(move || {
                        serve(&stream, &shared);
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            })?;
        Ok(Self { socket, registry })
    }

    #[cfg(not(unix))]
    pub fn listen(_: &Path) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(unix)]
fn serve(stream: &std::os::unix::net::UnixStream, registry: &Shared) {
    let _ = stream.set_write_timeout(Some(READ_LIMIT));
    let reply = handle(stream, registry);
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

/// The request's one line. The limit is for all of it, so a client that drips
/// bytes cannot hold a connection.
#[cfg(unix)]
pub(crate) fn first_line(
    mut stream: &std::os::unix::net::UnixStream,
    max: u64,
) -> Result<Vec<u8>, String> {
    let unread = || "The request could not be read.".to_owned();
    let deadline = Instant::now() + READ_LIMIT;
    let mut line = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(unread());
        }
        let _ = stream.set_read_timeout(Some(left));
        let read = stream.read(&mut chunk).map_err(|_| unread())?;
        let end = chunk[..read].iter().position(|byte| *byte == b'\n');
        line.extend_from_slice(&chunk[..end.unwrap_or(read)]);
        if line.len() as u64 > max {
            return Err("The request is too large.".into());
        }
        if end.is_some() || read == 0 {
            return Ok(line);
        }
    }
}

#[cfg(unix)]
fn handle(stream: &std::os::unix::net::UnixStream, registry: &Shared) -> BridgeReply {
    let line = first_line(stream, MAX_REQUEST)?;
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
    let token = text("token").to_owned();
    let stopped = Arc::new(AtomicBool::new(false));
    let (reply, answer) = sync_channel(1);
    {
        let mut registry = lock(registry);
        if registry.tokens.get(&token) != Some(&chat) {
            return Err(
                "This agent session may not use the browser. Start a new session of this chat."
                    .into(),
            );
        }
        let open = registry.open.entry(chat.clone()).or_default();
        if open.len() >= MAX_OPEN_PER_CHAT {
            return Err("Too many browser requests are open. Wait for one to finish.".into());
        }
        open.push((token, stopped.clone()));
        registry.send(BridgeCall {
            chat: chat.clone(),
            tool,
            args: request.get("args").cloned().unwrap_or(Value::Null),
            deadline: Instant::now() + wait,
            reply,
            stopped: stopped.clone(),
        });
    }
    let answered = match answer.recv_timeout(wait) {
        Ok(reply) => reply,
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "Perihelion did not answer within {} seconds.",
            wait.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => {
            Err("Perihelion stopped working on this request.".into())
        }
    };
    if let Some(open) = lock(registry).open.get_mut(&chat) {
        open.retain(|(_, flag)| !Arc::ptr_eq(flag, &stopped));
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
    let gone = || "The Perihelion app isn't running, so its browser can't be used.".to_owned();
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
        .map_err(|_| "Perihelion did not answer in time.".to_owned())?;
    if answer.is_empty() {
        return Err("The Perihelion app closed before it answered.".into());
    }
    if answer.len() as u64 > MAX_ANSWER {
        return Err("The answer was too large.".into());
    }
    let answer: Value = serde_json::from_slice(&answer)
        .map_err(|_| "Perihelion's answer is not valid.".to_owned())?;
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
    Err("Perihelion's browser tools are not supported on this system yet.".into())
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
        let bridge = Bridge::listen(data).unwrap();
        let calls = bridge.calls();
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
        let bridge = Bridge::listen(data.path()).unwrap();
        let calls = bridge.calls();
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

    /// Sends one `echo` for `session` from another thread.
    fn ask_later(session: &Arc<BridgeSession>) -> std::thread::JoinHandle<BridgeReply> {
        let session = session.clone();
        std::thread::spawn(move || {
            let wait = Duration::from_secs(5);
            let args = json!({});
            call(
                &session.socket,
                &session.token,
                &session.chat,
                "echo",
                &args,
                wait,
            )
        })
    }

    #[test]
    fn the_newest_window_answers_and_the_one_before_takes_over() {
        let data = folder();
        let bridge = Bridge::listen(data.path()).unwrap();
        let session = Arc::new(bridge.session(&ThreadId::from("a".to_owned())));
        let answer = |inbox: &BridgeCalls| {
            let asked = ask_later(&session);
            inbox.recv_blocking().unwrap().answer(Ok(Vec::new()));
            assert!(asked.join().unwrap().is_ok());
        };
        let none = || ask_later(&session).join().unwrap().unwrap_err();
        assert_eq!(none(), NO_WINDOW);
        let first = bridge.calls();
        answer(&first);
        let second = bridge.calls();
        answer(&second);
        assert!(first.inbox.is_empty(), "one answers");
        drop(second);
        answer(&first);
        drop(first);
        assert_eq!(none(), NO_WINDOW);
        answer(&bridge.calls());
    }

    #[test]
    fn a_request_still_queued_when_its_window_closes_is_not_left_waiting() {
        let data = folder();
        let bridge = Bridge::listen(data.path()).unwrap();
        let session = Arc::new(bridge.session(&ThreadId::from("a".to_owned())));
        let queued = |window: &BridgeCalls| {
            let asked = ask_later(&session);
            while window.inbox.is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            asked
        };
        let first = bridge.calls();
        let second = bridge.calls();
        let asked = queued(&second);
        drop(second);
        first.recv_blocking().unwrap().answer(Ok(Vec::new()));
        assert!(asked.join().unwrap().is_ok(), "the window behind answers");
        let asked = queued(&first);
        drop(first);
        assert_eq!(asked.join().unwrap().unwrap_err(), NO_WINDOW);
    }

    #[test]
    fn stop_and_the_end_of_the_session_reach_the_open_requests() {
        let data = folder();
        let bridge = Bridge::listen(data.path()).unwrap();
        let inbox = bridge.calls();
        let chat = ThreadId::from("a".to_owned());
        let session = Arc::new(bridge.session(&chat));
        let asked = ask_later(&session);
        let call = inbox.recv_blocking().unwrap();
        let stopped = call.stop_flag();
        bridge.stop(&ThreadId::from("b".to_owned()));
        assert!(!stopped.load(Ordering::SeqCst), "another chat");
        bridge.stop(&chat);
        assert!(stopped.load(Ordering::SeqCst));
        call.answer(Err("stopped".into()));
        assert!(asked.join().unwrap().is_err());

        // A second session ending leaves the first one's requests alone.
        let asked = ask_later(&session);
        let call = inbox.recv_blocking().unwrap();
        let stopped = call.stop_flag();
        drop(bridge.session(&chat));
        assert!(
            !stopped.load(Ordering::SeqCst),
            "a later request, another session"
        );
        lock(&bridge.registry).stop(&chat, Some(&session.token));
        assert!(stopped.load(Ordering::SeqCst));
        call.answer(Err("stopped".into()));
        assert!(asked.join().unwrap().is_err());
    }

    #[test]
    fn a_client_that_drips_its_request_is_cut_off() {
        let data = folder();
        let bridge = Bridge::listen(data.path()).unwrap();
        let mut raw = UnixStream::connect(&bridge.socket).unwrap();
        let started = Instant::now();
        let mut writer = raw.try_clone().unwrap();
        std::thread::spawn(move || {
            while writer.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let mut answer = String::new();
        let _ = raw.read_to_string(&mut answer);
        assert!(answer.contains("could not be read"), "{answer}");
        assert!(started.elapsed() < READ_LIMIT + Duration::from_secs(3));
    }

    #[test]
    fn a_data_folder_too_deep_for_a_socket_uses_the_temporary_folder() {
        let data = folder();
        let deep = data.path().join("d".repeat(SOCKET_PATH_LIMIT));
        std::fs::create_dir(&deep).unwrap();
        let bridge = Bridge::listen(&deep).unwrap();
        assert!(!bridge.socket.starts_with(&deep));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(bridge.socket.parent().unwrap()), 0o700);
        assert_eq!(mode(&bridge.socket), 0o600);
    }
}
