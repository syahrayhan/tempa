//! One running app per data folder. The first takes a lock and listens on a
//! socket only this user can open; a second start, and the `perihelion`
//! command in a terminal, hand what they were asked to do over to it.
//!
//! One JSON line each way. Folder 0700, socket 0600, the peer's user is
//! checked, and both lines have a size cap.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Bytes a request may have: a long prompt from stdin fits.
#[cfg(unix)]
const MAX_REQUEST: u64 = 1024 * 1024;
/// Bytes an answer may have.
#[cfg(unix)]
const MAX_ANSWER: u64 = 8 * 1024 * 1024;
/// Requests in flight at once.
#[cfg(unix)]
const MAX_CONNECTIONS: usize = 16;

/// An outside client's token: sent to the app, never printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClientToken(String);

impl From<String> for ClientToken {
    fn from(token: String) -> Self {
        Self(token)
    }
}

impl ClientToken {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ClientToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[token]")
    }
}

/// What the app is asked to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum AppCommand {
    /// The managed policy the app loaded, as `perihelion policy show` asks.
    Policy,
    /// Come to the front: the app was started again.
    Activate,
    /// Open a `perihelion://` link.
    Open {
        link: String,
    },
    /// `perihelion app`: the folder as a project, with a chat in it.
    App {
        path: PathBuf,
    },
    ProjectAdd {
        path: PathBuf,
    },
    ThreadStart {
        path: PathBuf,
        prompt: String,
        title: Option<String>,
        provider: Option<String>,
        model: Option<String>,
        worktree: bool,
        /// The branch, tag or commit the new worktree starts at.
        #[serde(default)]
        base: Option<String>,
        /// The agent's options, such as `effort=high`.
        #[serde(default)]
        options: Vec<(String, String)>,
    },
    ThreadSend {
        id: String,
        prompt: String,
        /// Start a new agent session for it, as `/clear` does.
        #[serde(default)]
        fresh: bool,
    },
    /// The chat's agent, model and options; with `provider`, saves them first.
    ThreadConfigure {
        id: String,
        provider: Option<String>,
        model: Option<String>,
        #[serde(default)]
        options: Vec<(String, String)>,
    },
    ThreadShow {
        id: String,
    },
    ThreadList,
    ThreadStatus {
        id: String,
    },
    ThreadSettle {
        id: String,
    },
    ThreadUnsettle {
        id: String,
    },
    /// An outside MCP client's tool list.
    McpTools {
        token: ClientToken,
    },
    /// One call of an outside MCP client; see `outside_agents.rs`.
    Mcp {
        token: ClientToken,
        tool: String,
        args: Value,
    },
}

/// One command waiting for the app's answer.
pub struct AppCall {
    pub command: AppCommand,
    /// The sender's wait counts from here, not from when a question is shown.
    pub arrived: std::time::Instant,
    reply: SyncSender<Result<Value, String>>,
}

/// Where the answer to an [`AppCall`] arrives.
pub type AppAnswer = std::sync::mpsc::Receiver<Result<Value, String>>;

impl AppCall {
    /// A call as the socket makes it, and where its answer arrives.
    pub fn new(command: AppCommand) -> (Self, AppAnswer) {
        let (reply, answered) = sync_channel(1);
        let arrived = std::time::Instant::now();
        let call = Self {
            command,
            arrived,
            reply,
        };
        (call, answered)
    }

    pub fn answer(self, answer: Result<Value, String>) {
        let _ = self.reply.send(answer);
    }
}

/// Held while this process is the app; dropping it lets another take over.
pub struct AppInstance {
    _lock: Option<std::fs::File>,
    socket: Option<PathBuf>,
}

impl Drop for AppInstance {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
    }
}

pub enum AppClaim {
    /// This process is the app: commands arrive on the receiver.
    First(AppInstance, async_channel::Receiver<AppCall>),
    /// Another one is; hand over with [`call_app`].
    Running,
}

/// Why a command did not get an answer.
#[derive(Debug, PartialEq, Eq)]
pub enum AppCallError {
    /// Nothing listens: Perihelion is not open.
    NotRunning,
    Failed(String),
}

impl std::fmt::Display for AppCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => f.write_str("Perihelion isn't running. Open it first."),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// Makes this process the app of `data_dir`, unless another one is.
#[cfg(unix)]
pub fn claim_app(data_dir: &Path) -> std::io::Result<AppClaim> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;

    std::fs::create_dir_all(data_dir)?;
    let dir = socket_dir(data_dir);
    own_folder(&dir)?;
    let lock = std::fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(AppClaim::Running),
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let socket = dir.join(SOCKET_NAME);
    // The lock says nobody listens on what an earlier run left.
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    let (calls, inbox) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("perihelion-app".into())
        .spawn(move || accept(&listener, &calls))?;
    let instance = AppInstance {
        _lock: Some(lock),
        socket: Some(socket),
    };
    Ok(AppClaim::First(instance, inbox))
}

#[cfg(not(unix))]
pub fn claim_app(_: &Path) -> std::io::Result<AppClaim> {
    // Nothing arrives: the sender is gone.
    let (_, inbox) = async_channel::unbounded();
    let instance = AppInstance {
        _lock: None,
        socket: None,
    };
    Ok(AppClaim::First(instance, inbox))
}

#[cfg(unix)]
const SOCKET_NAME: &str = "app.sock";

/// `data_dir/app`, or a folder of this user in `/tmp` when that path is too
/// long for a socket. Both ends work it out the same way.
#[cfg(unix)]
fn socket_dir(data_dir: &Path) -> PathBuf {
    let data_dir = data_dir
        .canonicalize()
        .unwrap_or_else(|_| data_dir.to_path_buf());
    let dir = data_dir.join("app");
    if dir.join(SOCKET_NAME).as_os_str().len() < 100 {
        return dir;
    }
    let digest = crate::sha256::digest(data_dir.as_os_str().as_encoded_bytes());
    PathBuf::from(format!(
        "/tmp/perihelion-{}-{}",
        rustix::process::getuid().as_raw(),
        crate::sha256::hex(&digest[..8])
    ))
}

/// Makes `dir` for this user alone. A link or another user's folder is refused.
#[cfg(unix)]
fn own_folder(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let found = std::fs::symlink_metadata(dir)?;
    if !found.is_dir() || found.uid() != rustix::process::getuid().as_raw() {
        return Err(std::io::Error::other(format!(
            "{} is not a folder of this user",
            dir.display()
        )));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Whether the other end of `stream` runs as this user.
#[cfg(unix)]
fn same_user(stream: &std::os::unix::net::UnixStream) -> bool {
    let me = rustix::process::getuid().as_raw();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        rustix::net::sockopt::socket_peercred(stream).is_ok_and(|peer| peer.uid.as_raw() == me)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use std::os::fd::AsRawFd as _;
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: the descriptor is open for as long as `stream` lives, and both
        // pointers are to locals of the right type.
        let read = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        read == 0 && uid == me
    }
}

#[cfg(unix)]
fn accept(listener: &std::os::unix::net::UnixListener, calls: &async_channel::Sender<AppCall>) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let open = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if !same_user(&stream) {
            continue;
        }
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (calls, open) = (calls.clone(), open.clone());
        std::thread::spawn(move || {
            serve(&stream, &calls);
            open.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Longest the app may take, a person's answer to a question included.
#[cfg(unix)]
pub(crate) const ANSWER_WAIT: Duration = Duration::from_secs(600);

#[cfg(unix)]
fn serve(stream: &std::os::unix::net::UnixStream, calls: &async_channel::Sender<AppCall>) {
    use std::io::Write as _;
    let answer = crate::bridge::first_line(stream, MAX_REQUEST).and_then(|line| {
        let command =
            serde_json::from_slice(&line).map_err(|_| "The request is not valid.".to_owned())?;
        let (call, answered) = AppCall::new(command);
        calls
            .send_blocking(call)
            .map_err(|_| "Perihelion is closing.".to_owned())?;
        answered
            .recv_timeout(ANSWER_WAIT)
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => "Perihelion did not answer in time.",
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    "Perihelion closed the request without an answer. It may have been done: look before you ask again."
                }
            })?
    });
    let mut line = match answer {
        Ok(value) => json!({"ok": value}),
        Err(error) => json!({"error": error}),
    }
    .to_string();
    if line.len() as u64 >= MAX_ANSWER {
        line = json!({"error": "The answer was too large to send."}).to_string();
    }
    line.push('\n');
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut stream = stream;
    let _ = stream.write_all(line.as_bytes());
}

/// Sends `command` to the app of `data_dir` and waits for its answer.
#[cfg(unix)]
pub fn call_app(data_dir: &Path, command: &AppCommand) -> Result<Value, AppCallError> {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    let failed = |why: &str| AppCallError::Failed(why.to_owned());
    let socket = socket_dir(data_dir).join(SOCKET_NAME);
    let mut stream =
        std::os::unix::net::UnixStream::connect(socket).map_err(|_| AppCallError::NotRunning)?;
    // Someone else's listener gets no prompt of ours.
    if !same_user(&stream) {
        return Err(failed("Another user's program answers for Perihelion."));
    }
    let mut line =
        serde_json::to_string(command).map_err(|_| failed("The request is not valid."))?;
    if line.len() as u64 >= MAX_REQUEST {
        return Err(failed("The request is too large."));
    }
    line.push('\n');
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_read_timeout(Some(ANSWER_WAIT + Duration::from_secs(5)));
    stream
        .write_all(line.as_bytes())
        .map_err(|_| failed("Perihelion closed before it read the request."))?;
    let mut answer = Vec::new();
    BufReader::new(stream.take(MAX_ANSWER))
        .read_until(b'\n', &mut answer)
        .map_err(|_| failed("Perihelion did not answer in time."))?;
    let mut answer: Value = serde_json::from_slice(&answer)
        .map_err(|_| failed("Perihelion closed before it answered."))?;
    match answer.get("error").and_then(Value::as_str) {
        Some(error) => Err(failed(error)),
        None => Ok(answer["ok"].take()),
    }
}

#[cfg(not(unix))]
pub fn call_app(_: &Path, _: &AppCommand) -> Result<Value, AppCallError> {
    Err(AppCallError::NotRunning)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixStream;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_first_start_answers_and_the_next_hands_over() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(
            call_app(data.path(), &AppCommand::Activate),
            Err(AppCallError::NotRunning)
        );
        let AppClaim::First(instance, calls) = claim_app(data.path()).unwrap() else {
            panic!("nothing was running");
        };
        assert!(matches!(claim_app(data.path()), Ok(AppClaim::Running)));
        let dir = socket_dir(data.path());
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join(SOCKET_NAME)), 0o600);
        let app = std::thread::spawn(move || {
            while let Ok(call) = calls.recv_blocking() {
                let command = format!("{:?}", call.command);
                call.answer(Ok(json!(command)));
            }
        });
        assert_eq!(
            call_app(data.path(), &AppCommand::Activate),
            Ok(json!("Activate"))
        );

        // Words that are no command, and more of them than a request may have.
        for request in [
            "{\"cmd\":\"rm\"}\n".to_owned(),
            "x".repeat(MAX_REQUEST as usize + 1),
        ] {
            let mut stream = UnixStream::connect(dir.join(SOCKET_NAME)).unwrap();
            // The app may stop reading before all of it is written.
            let _ = stream.write_all(request.as_bytes());
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer);
            assert!(!answer.contains("\"ok\""), "{answer}");
        }

        drop(instance);
        drop(app);
        assert_eq!(
            call_app(data.path(), &AppCommand::Activate),
            Err(AppCallError::NotRunning)
        );
    }

    #[test]
    fn a_data_folder_too_deep_for_a_socket_still_has_one() {
        let data = tempfile::tempdir().unwrap();
        let deep = data.path().join("d".repeat(120));
        std::fs::create_dir(&deep).unwrap();
        let AppClaim::First(_instance, calls) = claim_app(&deep).unwrap() else {
            panic!("nothing was running");
        };
        let dir = socket_dir(&deep);
        assert!(dir.starts_with("/tmp"), "{}", dir.display());
        std::thread::spawn(move || {
            calls.recv_blocking().unwrap().answer(Err("no".into()));
        });
        assert_eq!(
            call_app(&deep, &AppCommand::Activate),
            Err(AppCallError::Failed("no".into()))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
