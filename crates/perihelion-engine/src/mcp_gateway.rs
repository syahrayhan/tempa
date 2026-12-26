//! The gateway for the user's command servers, as T3 Code's `/mcp/up` does.
//!
//! An agent is handed `perihelion mcp-server` with a session token instead of
//! the server's command. That relay connects to the app's [bridge](crate::bridge)
//! and pipes JSON-RPC; the app starts the server at the first call, one per
//! session, and ends it with everything it started when the agent goes, the
//! server is changed or switched off, or the app quits. The tool list is kept
//! and shown before the server runs.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use perihelion_acp::McpServerSpec;
use perihelion_core::{Item, ItemId, ThreadId};
use serde_json::{Value, json};

use crate::bridge::{SOCKET_ENV, TOKEN_ENV};
use crate::engine::{AgentChoice, Engine};
use crate::mcp_config::McpLaunch;
use crate::settings::McpServerConfig;

/// Environment of the relay that names the server it stands for.
pub(crate) const GATEWAY_ENV: &str = "PERIHELION_GATEWAY";

/// Longest JSON-RPC line either side may send.
const MAX_LINE: u64 = 8 * 1024 * 1024;
/// How long a server gets to answer its handshake.
const START_LIMIT: Duration = Duration::from_secs(30);
/// How long an app waits for the server's answer.
const APP_LIMIT: Duration = Duration::from_secs(120);
/// How often a connection looks at its server and the settings.
const TICK: Duration = Duration::from_millis(500);
/// A kept tool list older than this is not used.
const CATALOG_MAX_AGE: u64 = 4 * 60 * 60;
/// A kept list older than this is read again, or later if the server asks.
const CATALOG_TTL: u64 = 15 * 60;

/// The message a failed start answers every call with.
const FAILED: &str = "MCP server failed to start or timed out. Choose \u{201c}Restart agent \
                      session\u{201d} in the command palette or start a new thread.";
const STOPPED: &str = "MCP server stopped during the call. The next call starts a new process.";
const CHANGED: &str = "This MCP server was changed or switched off. Choose \u{201c}Restart agent \
                       session\u{201d} in the command palette or start a new thread.";

/// One command server a session may reach.
#[derive(Clone)]
pub(crate) struct Route {
    /// As the session starts it, references and secrets filled in.
    pub spec: McpServerSpec,
    /// The settings it was read from; a change ends the route.
    pub config: McpServerConfig,
    pub provider: String,
    pub project: String,
}

/// The server processes running now, to end them with the app.
#[derive(Default)]
pub(crate) struct Running {
    /// Connection number to process id and start time.
    servers: Mutex<HashMap<u64, (u32, String)>>,
    /// Sign-in notices not shown yet, and the runs they were added to.
    notices: Mutex<Vec<Item>>,
    said: Mutex<HashSet<(String, String)>>,
    /// The connections the apps shown in this run of Perihelion call through.
    apps: Mutex<HashMap<ItemId, Arc<apps::Link>>>,
    closed: std::sync::atomic::AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Ends the server `pid` and everything it started. `started` is checked before
/// each signal, so a number that now means another process is left alone.
fn end_tree(pid: u32, started: &str) {
    signal_group(pid, Signal::Interrupt);
    let _ = perihelion_acp::processes::stop_process(pid, started);
    // Whatever outlived its parent is still in the server's process group.
    signal_group(pid, Signal::Kill);
}

#[derive(Clone, Copy)]
enum Signal {
    Interrupt,
    Terminate,
    Kill,
}

#[cfg(unix)]
fn signal_group(leader: u32, signal: Signal) {
    use rustix::process::{Pid, Signal as Sig, kill_process_group};
    let signal = match signal {
        Signal::Interrupt => Sig::INT,
        Signal::Terminate => Sig::TERM,
        Signal::Kill => Sig::KILL,
    };
    // Group 0 and 1 would be Perihelion's own and everyone's.
    if let Some(group) = i32::try_from(leader).ok().filter(|pid| *pid > 1)
        && let Some(group) = Pid::from_raw(group)
    {
        let _ = kill_process_group(group, signal);
    }
}

#[cfg(not(unix))]
fn signal_group(_: u32, _: Signal) {}

/// Where the processes this app started for servers are noted, for the next
/// start to end after a crash.
fn records(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp-processes")
}

impl Engine {
    /// Ends the server processes an earlier run left behind. Blocking.
    pub fn sweep_mcp_processes(&self) {
        let Ok(entries) = std::fs::read_dir(records(&self.inner.data_dir)) else {
            return;
        };
        let boot = perihelion_acp::processes::started_at(1);
        for entry in entries.flatten() {
            let path = entry.path();
            let pid = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.parse::<u32>().ok());
            let noted = std::fs::read_to_string(&path).unwrap_or_default();
            let (started, noted_boot) = noted.split_once('\n').unwrap_or((&noted, ""));
            // After a restart of the machine the numbers mean other processes.
            if let Some(pid) = pid
                && boot.as_deref() == Some(noted_boot)
                && perihelion_acp::processes::started_at(pid).is_none_or(|now| now == started)
            {
                // A gone leader's number is not reused while its group lives.
                signal_group(pid, Signal::Terminate);
                std::thread::sleep(Duration::from_millis(500));
                signal_group(pid, Signal::Kill);
            }
            let _ = std::fs::remove_file(path);
        }
    }

    /// Ends every server process the gateway started, as the app quits. Blocking.
    pub fn stop_mcp_servers(&self) {
        self.inner.gateway.closed.store(true, Ordering::SeqCst);
        let servers: Vec<(u32, String)> = lock(&self.inner.gateway.servers)
            .drain()
            .map(|(_, server)| server)
            .collect();
        std::thread::scope(|scope| {
            for (pid, started) in &servers {
                scope.spawn(move || {
                    end_tree(*pid, started);
                    let _ =
                        std::fs::remove_file(records(&self.inner.data_dir).join(pid.to_string()));
                });
            }
        });
    }

    /// Points the command servers of `launch`, a session of `chat`, and the URL
    /// servers Perihelion signed in, at the gateway. Where it can't serve, the
    /// agent keeps what it had. Reads the Keychain: call off the UI thread.
    pub fn offer_gateway(
        &self,
        launch: &mut McpLaunch,
        chat: &ThreadId,
        choice: &AgentChoice,
        workdir: &Path,
    ) {
        let Some(own) = self.builtin_mcp() else {
            return;
        };
        let theirs = |server: &McpServerSpec| {
            !crate::linked::same_server(server, &own)
                && !server.env.iter().any(|(name, _)| name == GATEWAY_ENV)
        };
        if !launch.servers.iter().any(theirs) {
            return;
        }
        let Ok(thread) = self.thread_of(chat) else {
            return;
        };
        let configs = self.mcp_servers_of(&thread.project_id);
        let keeps_commands = agent_starts_servers_itself(choice, workdir);
        let mut session = None;
        for server in launch.servers.iter_mut().filter(|server| theirs(server)) {
            let Some(config) = configs.iter().find(|c| c.name == server.name) else {
                continue;
            };
            let has_own_key = server
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
            if server.url.is_empty() {
                if keeps_commands {
                    continue;
                }
            } else if server.sse || has_own_key {
                continue;
            } else if !self.mcp_signed_in(config) {
                self.look_for_sign_in(chat, config);
                continue;
            }
            if session.is_none() {
                let Some(bridge) = self.ensure_bridge() else {
                    return;
                };
                session = Some(match &launch.bridge {
                    Some(session) if session.chat == *chat => session.clone(),
                    _ => Arc::new(bridge.gateway_session(chat)),
                });
            }
            let Some(session) = &session else {
                continue;
            };
            session.route(Route {
                spec: server.clone(),
                config: config.clone(),
                provider: choice.provider_scope(),
                project: thread.project_id.to_string(),
            });
            let mut env = own.env.clone();
            env.extend([
                (GATEWAY_ENV.to_owned(), server.name.clone()),
                (
                    SOCKET_ENV.to_owned(),
                    session.socket.to_string_lossy().into_owned(),
                ),
                (TOKEN_ENV.to_owned(), session.token.clone()),
            ]);
            *server = McpServerSpec {
                name: server.name.clone(),
                command: own.command.clone(),
                args: own.args.clone(),
                env,
                ..McpServerSpec::default()
            };
        }
        if session.is_some() {
            launch.bridge = session;
        }
    }

    /// Asks a URL server, off this thread, whether it wants a sign-in, and
    /// says so in the chat.
    fn look_for_sign_in(&self, chat: &ThreadId, server: &McpServerConfig) {
        let (engine, chat, server) = (self.clone(), chat.clone(), server.clone());
        std::thread::spawn(move || {
            if engine.mcp_needs_sign_in(&server) {
                engine.announce_mcp_sign_in(&chat, &server.name);
            }
        });
    }

    /// A notice with "Sign in" in the chat, once per run, unless the user
    /// closed this server's before.
    pub(crate) fn announce_mcp_sign_in(&self, chat: &ThreadId, server: &str) {
        let dismissed = self
            .settings()
            .is_ok_and(|s| s.dismissed_mcp_sign_ins.iter().any(|name| name == server));
        if dismissed {
            return;
        }
        let text = format!("Sign in to {server} in Perihelion for the agent to use it.");
        let detail = json!({"mcp_sign_in": server});
        let mut said = lock(&self.inner.gateway.said);
        match self.store().insert_run_marker(chat, &text, detail, |run| {
            said.insert((run.to_owned(), server.to_owned()))
        }) {
            Ok(Some(item)) => lock(&self.inner.gateway.notices).push(item),
            Ok(None) => {}
            Err(error) => log::warn!("could not add the sign-in notice: {error}"),
        }
    }

    /// The notices added since the last call, for the window to show.
    pub fn take_mcp_notices(&self) -> Vec<Item> {
        std::mem::take(&mut lock(&self.inner.gateway.notices))
    }

    /// Stops the notices of `server`, after the user closed one.
    pub fn dismiss_mcp_sign_in(&self, server: &str) -> crate::Result<crate::AppSettings> {
        self.update_settings(|settings| {
            if !settings.dismissed_mcp_sign_ins.iter().any(|n| n == server) {
                settings.dismissed_mcp_sign_ins.push(server.to_owned());
            }
        })
    }

    /// Whether `route` is still what the settings give the chat's project.
    fn still_allowed(&self, chat: &ThreadId, route: &Route) -> bool {
        self.thread_of(chat).is_ok_and(|thread| {
            self.mcp_servers_of(&thread.project_id)
                .iter()
                .any(|server| server.enabled && *server == route.config)
        })
    }
}

/// Whether an administrator's rules match servers by their command, which the
/// relay would change.
fn agent_starts_servers_itself(choice: &AgentChoice, workdir: &Path) -> bool {
    let var = |name: &str| {
        choice
            .launch
            .env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| PathBuf::from(value))
            .or_else(|| std::env::var_os(name).map(PathBuf::from))
    };
    match choice.provider.as_str() {
        "claude-code" => {
            let managed = Path::new(if cfg!(target_os = "macos") {
                "/Library/Application Support/ClaudeCode"
            } else {
                "/etc/claude-code"
            });
            let home = var("CLAUDE_CONFIG_DIR")
                .or_else(|| std::env::home_dir().map(|home| home.join(".claude")));
            managed.join("managed-mcp.json").exists()
                || [
                    Some(managed.join("managed-settings.json")),
                    home.map(|home| home.join("settings.json")),
                    Some(workdir.join(".claude/settings.json")),
                    Some(workdir.join(".claude/settings.local.json")),
                ]
                .into_iter()
                .flatten()
                .any(|file| names_mcp_rules(&file))
        }
        "codex" => [
            "/etc/codex/managed_config.toml",
            "/etc/codex/requirements.toml",
        ]
        .iter()
        .any(|file| Path::new(file).exists()),
        _ => false,
    }
}

fn names_mcp_rules(file: &Path) -> bool {
    let small = std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.len() <= MAX_LINE);
    small
        && std::fs::read_to_string(file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|settings| {
                ["allowedMcpServers", "deniedMcpServers", "managedMcpServers"]
                    .iter()
                    .any(|key| settings.get(key).is_some())
            })
}

/// The relay, when this `mcp-server` process was handed to an agent in place
/// of a server: its exit code.
pub fn run_relay_from_env() -> Option<i32> {
    let name = std::env::var(GATEWAY_ENV).ok()?;
    #[cfg(unix)]
    {
        let socket = std::env::var_os(SOCKET_ENV)?;
        let token = std::env::var(TOKEN_ENV).unwrap_or_default();
        let env: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let cwd = std::env::current_dir().unwrap_or_default();
        let hello = json!({"gateway": name, "token": token, "cwd": cwd, "env": env});
        let stdin = std::io::stdin();
        Some(i32::from(
            relay(Path::new(&socket), &hello, stdin, std::io::stdout()).is_err(),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        Some(1)
    }
}

#[cfg(unix)]
fn relay(
    socket: &Path,
    hello: &Value,
    mut input: impl Read + Send + 'static,
    mut output: impl Write,
) -> std::io::Result<()> {
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    let mut to_app = stream.try_clone()?;
    writeln!(to_app, "{hello}")?;
    let mut from_app = BufReader::new(stream);
    let mut line = Vec::new();
    // The app's word that it takes this connection.
    if from_app.read_until(b'\n', &mut line)? == 0 {
        return Err(std::io::ErrorKind::ConnectionRefused.into());
    }
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut input, &mut to_app);
        // The agent is done: the app ends the server and closes its side.
        let _ = to_app.shutdown(std::net::Shutdown::Write);
    });
    loop {
        line.clear();
        if from_app.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        output.write_all(&line)?;
        output.flush()?;
    }
}

enum Event {
    Agent(Value),
    AgentGone,
    Server(u64, Value),
    ServerGone(u64),
    /// A request of an app of this server, and where its reply goes.
    Host(Value, SyncSender<Value>),
}

/// Reads JSON-RPC lines into `events` until the end, a line that is too long,
/// or a connection that is gone.
fn read_lines(input: impl Read, events: &SyncSender<Event>, event: impl Fn(Value) -> Event) {
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut input).take(MAX_LINE + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) if line.len() as u64 > MAX_LINE => return,
            Ok(_) => {}
        }
        // Anything that is not JSON-RPC (a server's banner) is dropped.
        if let Ok(message) = serde_json::from_slice::<Value>(&line)
            && message.is_object()
            && events.send(event(message)).is_err()
        {
            return;
        }
    }
}

struct Process {
    child: Child,
    started: String,
    input: std::sync::mpsc::Sender<String>,
    number: u64,
}

fn list_field(method: &str) -> Option<&'static str> {
    match method {
        "tools/list" => Some("tools"),
        "prompts/list" => Some("prompts"),
        "resources/list" => Some("resources"),
        "resources/templates/list" => Some("resourceTemplates"),
        _ => None,
    }
}

/// The handshake and lists of a server, kept between sessions.
#[derive(Default)]
struct Catalog {
    file: PathBuf,
    time: u64,
    handshake: Option<Value>,
    pages: BTreeMap<String, Value>,
    /// The lists this process has answered itself.
    fresh: HashSet<String>,
    /// Off once the server showed it pages its lists.
    keep: bool,
}

impl Catalog {
    fn open(file: PathBuf, use_saved: bool) -> Self {
        let saved = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|_| use_saved);
        let mut catalog = Self {
            file,
            keep: true,
            ..Self::default()
        };
        if let Some(saved) = saved {
            let time = saved["time"].as_u64().unwrap_or(0);
            if now_secs().saturating_sub(time) < CATALOG_MAX_AGE
                && saved["handshake"].is_object()
                && let Ok(pages) = serde_json::from_value(saved["pages"].clone())
            {
                catalog.time = time;
                catalog.handshake = Some(saved["handshake"].clone());
                catalog.pages = pages;
            }
        }
        catalog
    }

    /// Whether the saved lists should be read again from the server.
    fn stale(&self) -> bool {
        let hinted = self
            .handshake
            .iter()
            .chain(self.pages.values().map(|page| &page["result"]))
            .filter_map(|result| result["ttlMs"].as_u64())
            .min()
            .map_or(CATALOG_TTL, |ms| (ms / 1000).max(CATALOG_TTL));
        now_secs().saturating_sub(self.time) >= hinted
    }

    fn forget(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }

    /// Notes the server's answer to `method`, and saves what it can.
    fn record(&mut self, method: &str, paged: bool, reply: &Value) {
        let Some(field) = list_field(method) else {
            return;
        };
        let (result, error) = (&reply["result"], &reply["error"]);
        // A cursor is only good in the process that made it, and with no tool to
        // call a later session could never start the server.
        if paged
            || !result["nextCursor"].is_null()
            || (method == "tools/list" && result["tools"].as_array().is_some_and(Vec::is_empty))
        {
            self.keep = false;
            self.pages.clear();
            return self.forget();
        }
        let page = if error.is_null() && result[field].is_array() {
            json!({"result": result})
        } else if error["code"] == -32601 {
            json!({"error": error})
        } else {
            return;
        };
        self.pages.insert(method.to_owned(), page);
        self.fresh.insert(method.to_owned());
    }

    fn save(&mut self, secrets: &[String]) {
        let Some(handshake) = self.handshake.as_ref().filter(|_| self.keep) else {
            return;
        };
        if self.pages.is_empty() {
            return;
        }
        // Lists that were not read again keep their age.
        if self.pages.keys().all(|method| self.fresh.contains(method)) {
            self.time = now_secs();
        }
        let text =
            json!({"time": self.time, "handshake": handshake, "pages": self.pages}).to_string();
        let exposes = secrets.iter().any(|secret| {
            let quoted = Value::String(secret.clone()).to_string();
            text.contains(&quoted[1..quoted.len() - 1])
        });
        if exposes {
            return self.forget();
        }
        if let Err(error) = write_private(&self.file, &text) {
            log::warn!("could not keep a server's tool list: {error}");
        }
    }
}

/// Writes `text` for this user alone, whole or not at all.
fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    let folder = file.parent().unwrap_or(Path::new("."));
    let temp = file.with_extension(uuid::Uuid::new_v4().simple().to_string());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(folder)?;
    options.open(&temp)?.write_all(text.as_bytes())?;
    std::fs::rename(temp, file)
}

/// The values of `spec` and `env` that a kept list must not hold.
fn secrets_of(spec: &McpServerSpec, env: &BTreeMap<String, String>) -> Vec<String> {
    let named = |name: &str| {
        let name = name.to_ascii_uppercase();
        ["TOKEN", "KEY", "PASSWORD", "SECRET", "AUTH", "DSN", "URL"]
            .iter()
            .any(|end| name.ends_with(end))
    };
    let from_args =
        spec.args
            .iter()
            .enumerate()
            .filter_map(|(ix, arg)| match arg.split_once('=') {
                Some((name, value)) => named(name).then(|| value.to_owned()),
                None => (arg.starts_with('-') && named(arg))
                    .then(|| spec.args.get(ix + 1).cloned())
                    .flatten(),
            });
    spec.env
        .iter()
        .map(|(_, value)| value.clone())
        .chain(
            env.iter()
                .filter(|(name, value)| {
                    named(name) && (!name.ends_with("URL") || value.contains('@'))
                })
                .map(|(_, value)| value.clone()),
        )
        .chain(from_args)
        .filter(|value| {
            let trivial = ["true", "false", "debug", "info", "warn", "error", "trace"];
            value.len() >= 4 && !trivial.contains(&value.to_ascii_lowercase().as_str())
        })
        .collect()
}

/// One agent's connection to one server.
struct Connection {
    engine: Engine,
    chat: ThreadId,
    route: Route,
    number: u64,
    env: BTreeMap<String, String>,
    cwd: PathBuf,
    events: SyncSender<Event>,
    inbox: Receiver<Event>,
    /// What arrived while the server was starting.
    waiting: VecDeque<Event>,
    output: Box<dyn Write>,
    /// The agent's `initialize`, replayed to a server started later.
    hello: Option<Value>,
    catalog: Catalog,
    server: Option<Process>,
    failed: bool,
    allowed: bool,
    /// Requests the server owes an answer: its id as text to the request.
    asked: HashMap<String, Value>,
    /// Lists answered from the catalog, to read again once the server runs.
    served: BTreeMap<String, Value>,
    secrets: Vec<String>,
    starts: u64,
    /// The tools listed so far, for the apps.
    tools: apps::Tools,
    /// Requests of apps the server owes an answer.
    host: HashMap<String, SyncSender<Value>>,
    /// Calls whose page is being read.
    pages: HashMap<String, apps::Call>,
    /// Numbers the requests Perihelion itself sends.
    own: u64,
}

const INIT: &str = "perihelion:init";
const REFRESH: &str = "perihelion:refresh:";
const HOST: &str = "perihelion:app:";
const PAGE: &str = "perihelion:page:";

/// Serves one agent's relay until it goes.
pub(crate) fn serve(
    engine: Engine,
    chat: ThreadId,
    route: Route,
    env: BTreeMap<String, String>,
    cwd: PathBuf,
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
) {
    if !route.spec.url.is_empty() {
        return remote::serve(engine, chat, route, input, output);
    }
    static NUMBERS: AtomicU64 = AtomicU64::new(1);
    let (events, inbox) = sync_channel(64);
    let agent = events.clone();
    std::thread::spawn(move || {
        read_lines(input, &agent, Event::Agent);
        let _ = agent.send(Event::AgentGone);
    });
    let mut env = env;
    for own in [
        GATEWAY_ENV,
        SOCKET_ENV,
        TOKEN_ENV,
        crate::AGENT_MCP_ENV,
        "PERIHELION_DATA_DIR",
    ] {
        env.remove(own);
    }
    let key = json!([
        route.provider,
        route.project,
        route.spec.name,
        route.spec.command,
        route.spec.args,
        route.spec.env,
    ])
    .to_string();
    let file = engine
        .inner
        .data_dir
        .join("mcp-catalog")
        .join(format!("{}.json", crate::sha256::hex(key.as_bytes())));
    let catalog = Catalog::open(file, !route.config.eager);
    let secrets = secrets_of(&route.spec, &env);
    let mut connection = Connection {
        engine,
        chat,
        route,
        number: NUMBERS.fetch_add(1, Ordering::SeqCst),
        env,
        cwd,
        events,
        inbox,
        waiting: VecDeque::new(),
        output: Box::new(output),
        hello: None,
        catalog,
        server: None,
        failed: false,
        allowed: true,
        asked: HashMap::new(),
        served: BTreeMap::new(),
        secrets,
        starts: 0,
        tools: apps::Tools::default(),
        host: HashMap::new(),
        pages: HashMap::new(),
        own: 0,
    };
    if let Some(list) = connection.catalog.pages.get("tools/list") {
        apps::learn(&connection.tools, &list["result"]);
    }
    connection.run();
    connection.stop();
}

impl Connection {
    fn run(&mut self) {
        let mut looked = Instant::now();
        loop {
            if let Some(event) = self.waiting.pop_front() {
                match event {
                    Event::Agent(message) => self.hear_agent(message),
                    Event::Host(request, reply) => self.hear_app(request, reply),
                    Event::AgentGone => return,
                    _ => {}
                }
                continue;
            }
            match self.inbox.recv_timeout(TICK) {
                Ok(Event::Agent(message)) => self.hear_agent(message),
                Ok(Event::Host(request, reply)) => self.hear_app(request, reply),
                Ok(Event::AgentGone) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Event::Server(number, message)) => self.hear_server(number, message),
                Ok(Event::ServerGone(number)) => {
                    if self.server.as_ref().is_some_and(|s| s.number == number) {
                        self.lost();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if looked.elapsed() >= TICK * 4 {
                looked = Instant::now();
                self.check();
                // A helper can hold the output open after the server left.
                if self
                    .server
                    .as_mut()
                    .is_some_and(|s| !matches!(s.child.try_wait(), Ok(None)))
                {
                    self.lost();
                }
            }
        }
    }

    /// Ends the server of a route the settings no longer give.
    fn check(&mut self) {
        let allowed = self.engine.still_allowed(&self.chat, &self.route);
        if self.allowed && !allowed {
            self.fail_asked(CHANGED);
            self.stop();
        }
        self.allowed = allowed;
    }

    fn lost(&mut self) {
        self.fail_asked(STOPPED);
        self.stop();
    }

    fn stop(&mut self) {
        // The apps' requests end with the process that got them.
        self.host.clear();
        self.pages.clear();
        let Some(mut server) = self.server.take() else {
            return;
        };
        let pid = server.child.id();
        // Its stdin closes: the polite way out.
        drop(server.input);
        end_tree(pid, &server.started);
        let _ = server.child.kill();
        let _ = server.child.wait();
        lock(&self.engine.inner.gateway.servers).remove(&self.number);
        let _ = std::fs::remove_file(records(&self.engine.inner.data_dir).join(pid.to_string()));
    }

    fn reply(&mut self, message: &Value) {
        // A broken pipe shows up as the reader's end.
        let _ = writeln!(self.output, "{message}").and_then(|()| self.output.flush());
    }

    fn error(&mut self, id: &Value, message: &str) {
        self.reply(&json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32000, "message": message}}));
    }

    fn fail_asked(&mut self, message: &str) {
        for (key, request) in std::mem::take(&mut self.asked) {
            if !key.contains(REFRESH) {
                self.error(&request["id"], message);
            }
        }
    }

    fn send(&mut self, message: &Value) {
        if let Some(server) = &self.server {
            let _ = server.input.send(format!("{message}\n"));
        }
    }

    /// Sends `request` and notes that an answer is owed.
    fn forward(&mut self, request: Value) {
        self.send(&request);
        self.asked.insert(request["id"].to_string(), request);
    }

    /// Sends an app's request on; its reply goes back to the app, not the agent.
    fn hear_app(&mut self, mut request: Value, reply: SyncSender<Value>) {
        if !self.allowed || !self.engine.still_allowed(&self.chat, &self.route) || !self.ensure() {
            return;
        }
        self.own += 1;
        let id = format!("{HOST}{}", self.own);
        request["jsonrpc"] = json!("2.0");
        request["id"] = json!(id);
        self.host.insert(id, reply);
        self.send(&request);
    }

    /// Reads the page of a call whose tool has one.
    fn look_for_page(&mut self, request: &Value, reply: &Value) {
        let Some(call) = apps::Call::with_page(&self.tools, request, reply) else {
            return;
        };
        self.own += 1;
        let id = format!("{PAGE}{}", self.own);
        let mut read = call.read_page();
        read["id"] = json!(id);
        self.pages.insert(id, call);
        self.send(&read);
    }

    fn show_page(&mut self, call: apps::Call, reply: &Value) {
        let events = self.events.clone();
        let link = apps::Link {
            tools: self.tools.clone(),
            call: Box::new(move |request| {
                let (reply, answer) = sync_channel(1);
                events.send(Event::Host(request, reply)).ok()?;
                answer.recv_timeout(APP_LIMIT).ok()
            }),
        };
        self.engine
            .show_mcp_app(&self.chat, &self.route.config.name, call, reply, link);
    }

    fn hear_agent(&mut self, mut message: Value) {
        let method = message["method"].as_str().unwrap_or("").to_owned();
        let id = message.get("id").cloned();
        if !self.allowed || !self.engine.still_allowed(&self.chat, &self.route) {
            self.check();
            if let Some(id) = id.filter(|_| !method.is_empty()) {
                self.error(&id, CHANGED);
            }
            return;
        }
        let Some(id) = id else {
            // A server started later gets its "initialized" from the replay.
            return self.send(&message);
        };
        match method.as_str() {
            // The agent's answer to a request of the server.
            "" => self.send(&message),
            "initialize" => {
                apps::declare(&mut message);
                self.hello = Some(message.clone());
                match self.catalog.handshake.clone() {
                    Some(handshake) if !self.route.config.eager && self.server.is_none() => {
                        self.reply(&json!({"jsonrpc": "2.0", "id": id, "result": handshake}));
                    }
                    _ => {
                        if self.server.is_none() && !self.spawn() {
                            return self.error(&id, FAILED);
                        }
                        self.forward(message);
                    }
                }
            }
            "ping" if self.server.is_none() => {
                self.reply(&json!({"jsonrpc": "2.0", "id": id, "result": {}}));
            }
            _ => {
                if self.server.is_none()
                    && message["params"]["cursor"].is_null()
                    && let Some(page) = self.catalog.pages.get(&method).cloned()
                {
                    let mut reply = page;
                    if method == "tools/list" {
                        apps::learn(&self.tools, &reply["result"]);
                    }
                    reply["jsonrpc"] = json!("2.0");
                    reply["id"] = id;
                    self.served.insert(method, message);
                    return self.reply(&reply);
                }
                if !self.ensure() {
                    return self.error(&id, FAILED);
                }
                self.forward(message);
            }
        }
    }

    fn hear_server(&mut self, number: u64, message: Value) {
        if self.server.as_ref().is_none_or(|s| s.number != number) {
            return;
        }
        let method = message["method"].as_str().unwrap_or("").to_owned();
        if method.is_empty() {
            if let Some(own) = message["id"].as_str() {
                if let Some(reply) = self.host.remove(own) {
                    let _ = reply.send(message);
                    return;
                }
                if let Some(call) = self.pages.remove(own) {
                    return self.show_page(call, &message);
                }
            }
            let id = message["id"].to_string();
            let Some(request) = self.asked.remove(&id) else {
                return;
            };
            let method = request["method"].as_str().unwrap_or("").to_owned();
            if method == "initialize" && message["result"].is_object() {
                self.catalog.handshake = Some(message["result"].clone());
            }
            if list_field(&method).is_some() {
                let paged = !request["params"]["cursor"].is_null();
                self.catalog.record(&method, paged, &message);
                let owed = self
                    .asked
                    .values()
                    .any(|r| list_field(r["method"].as_str().unwrap_or("")).is_some());
                if !owed {
                    self.catalog.save(&self.secrets);
                }
            }
            if method == "tools/list" {
                apps::learn(&self.tools, &message["result"]);
            }
            if !id.contains(REFRESH) {
                self.look_for_page(&request, &message);
                self.reply(&message);
            }
            return;
        }
        if let Some(list) = method
            .strip_prefix("notifications/")
            .and_then(|m| m.strip_suffix("/list_changed"))
        {
            self.catalog
                .pages
                .retain(|page, _| !page.starts_with(&format!("{list}/")));
            self.served
                .retain(|page, _| !page.starts_with(&format!("{list}/")));
            self.catalog.forget();
        }
        self.reply(&message);
    }

    /// Starts the server process, without the handshake.
    fn spawn(&mut self) -> bool {
        if self.failed || self.engine.inner.gateway.closed.load(Ordering::SeqCst) {
            return false;
        }
        let spec = &self.route.spec;
        let mut command = Command::new(&spec.command);
        command
            .args(&spec.args)
            .env_clear()
            .envs(&self.env)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // It may hold secrets; nothing reads it.
            .stderr(Stdio::null());
        if self.cwd.is_dir() {
            command.current_dir(&self.cwd);
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                log::warn!("MCP server {} did not start: {error}", spec.name);
                self.failed = true;
                return false;
            }
        };
        let pid = child.id();
        let started = perihelion_acp::processes::started_at(pid).unwrap_or_default();
        let boot = perihelion_acp::processes::started_at(1).unwrap_or_default();
        if let Err(error) = write_private(
            &records(&self.engine.inner.data_dir).join(pid.to_string()),
            &format!("{started}\n{boot}"),
        ) {
            log::warn!("could not note a server process: {error}");
        }
        lock(&self.engine.inner.gateway.servers).insert(self.number, (pid, started.clone()));
        let (input, lines) = channel::<String>();
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                for line in lines {
                    if stdin.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                }
            });
        }
        self.starts += 1;
        let number = self.starts;
        if let Some(stdout) = child.stdout.take() {
            let events = self.events.clone();
            std::thread::spawn(move || {
                read_lines(stdout, &events, |message| Event::Server(number, message));
                let _ = events.send(Event::ServerGone(number));
            });
        }
        self.server = Some(Process {
            child,
            started,
            input,
            number,
        });
        true
    }

    /// A running server that has had its handshake.
    fn ensure(&mut self) -> bool {
        if self.server.is_some() {
            return true;
        }
        let Some(mut hello) = self.hello.clone() else {
            return false;
        };
        if !self.spawn() {
            return false;
        }
        hello["id"] = json!(INIT);
        self.send(&hello);
        let deadline = Instant::now() + START_LIMIT;
        let number = self.starts;
        let handshake = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.inbox.recv_timeout(left.min(TICK)) {
                Ok(Event::Server(n, message)) if n == number && message["id"] == INIT => {
                    break message.get("result").cloned();
                }
                Ok(Event::Server(n, message)) if n == number => {
                    if message.get("method").is_some() {
                        self.reply(&message);
                    }
                }
                Ok(Event::ServerGone(n)) if n == number => break None,
                Ok(event @ (Event::Agent(_) | Event::Host(..))) => self.waiting.push_back(event),
                Ok(Event::AgentGone) => {
                    self.waiting.push_front(Event::AgentGone);
                    break None;
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break None,
            }
            if left.is_zero() {
                break None;
            }
        };
        let Some(handshake) = handshake else {
            self.failed = true;
            self.catalog.forget();
            self.stop();
            return false;
        };
        let stale = self.catalog.stale();
        self.catalog.handshake = Some(handshake);
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        if stale {
            for (method, mut request) in self.served.clone() {
                request["id"] = json!(format!("{REFRESH}{method}"));
                self.forward(request);
            }
        }
        true
    }
}

pub(crate) mod apps;
mod remote;
#[cfg(all(test, unix))]
mod tests;
