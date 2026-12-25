//! Shared helpers for the end-to-end tests against the bundled mock agent.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_channel::{Receiver, TryRecvError};
use perihelion_acp::{AgentConnection, AgentEvent, AgentLaunch, PermissionDecision};
use perihelion_core::{Item, ItemKind, Project, Thread};
use perihelion_engine::{AgentChoice, Engine, Isolation, ItemChange, TurnPlan};

/// Upper bound for waiting on agent events; a hung test fails instead of blocking.
pub const TIMEOUT: Duration = Duration::from_secs(30);

const MOCK_NAME: &str = "perihelion-mock-agent";

/// The mock agent binary.
///
/// `perihelion_acp::mock_launch()` looks next to the test executable, which only
/// works for the classic target layout (`<target>/debug/deps/<test>`); newer
/// cargo layouts put test executables deeper (`<target>/debug/build/...`).
/// So the helper tries, in order:
///
/// 1. `perihelion_acp::mock_launch()`;
/// 2. every ancestor directory of the test executable (this finds
///    `<target>/debug/perihelion-mock-agent` in any layout);
/// 3. building it with `cargo build -p perihelion-acp --bins` into the target
///    directory the test executable lives in, then step 2 again;
/// 4. any older build in `<workspace>/target/*/debug`.
pub fn mock_launch() -> AgentLaunch {
    static LAUNCH: OnceLock<AgentLaunch> = OnceLock::new();
    LAUNCH.get_or_init(locate_mock).clone()
}

fn launch_at(program: &Path) -> AgentLaunch {
    AgentLaunch {
        program: program.to_string_lossy().into_owned(),
        ..perihelion_acp::mock_launch()
    }
}

fn beside_ancestors(exe: &Path) -> Option<PathBuf> {
    let name = format!("{MOCK_NAME}{}", std::env::consts::EXE_SUFFIX);
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
}

fn locate_mock() -> AgentLaunch {
    let launch = perihelion_acp::mock_launch();
    if perihelion_acp::is_available(&launch) {
        return launch;
    }
    let exe = std::env::current_exe().expect("current exe");
    if let Some(found) = beside_ancestors(&exe) {
        return launch_at(&found);
    }
    // The profile directory (`debug`) is an ancestor of the test executable
    // and its parent is the target directory, whatever `--target-dir` said.
    let target_dir = exe
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|n| n == "debug" || n == "release")
        })
        .and_then(Path::parent);
    if let Some(target_dir) = target_dir {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = Command::new(cargo)
            .args(["build", "-p", "perihelion-acp", "--bins", "--target-dir"])
            .arg(target_dir)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status();
        eprintln!(
            "built the mock agent into {}: {status:?}",
            target_dir.display()
        );
        if let Some(found) = beside_ancestors(&exe) {
            return launch_at(&found);
        }
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let found = std::fs::read_dir(&target)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("debug").join(MOCK_NAME))
        .find(|path| path.is_file())
        .expect("the mock agent is not built: run `cargo build -p perihelion-acp --bins`");
    launch_at(&found)
}

/// The two offline demo agents, pointed at the located mock binary and made
/// fast (the mock sleeps between chunks).
pub fn demo_choices(engine: &Engine) -> (AgentChoice, AgentChoice) {
    let mut agents = engine.agents().into_iter();
    let (mut a, mut b) = (agents.next().unwrap(), agents.next().unwrap());
    for choice in [&mut a, &mut b] {
        choice.launch = mock_launch();
        choice
            .launch
            .env
            .push(("PERIHELION_MOCK_DELAY_MS".to_owned(), "2".to_owned()));
        choice.available = true;
    }
    (a, b)
}

/// An engine over a temp dir with the demo project.
pub struct Fixture {
    pub _tmp: tempfile::TempDir,
    pub data_dir: PathBuf,
    pub engine: Engine,
    pub project: Project,
    pub project_dir: PathBuf,
    pub a: AgentChoice,
    pub b: AgentChoice,
}

impl Fixture {
    pub fn new() -> Fixture {
        let tmp = tempfile::tempdir().expect("tempdir");
        let data_dir = tmp.path().join("data");
        let engine = Engine::in_memory(&data_dir).expect("engine");
        let project_dir = tmp.path().join("demo");
        let project = engine
            .create_demo_project(&project_dir)
            .expect("demo project");
        let (a, b) = demo_choices(&engine);
        Fixture {
            _tmp: tmp,
            data_dir,
            engine,
            project,
            project_dir,
            a,
            b,
        }
    }

    pub fn thread(&self, title: &str, isolation: Isolation) -> Thread {
        self.engine
            .create_thread(&self.project.id, title, isolation)
            .expect("thread")
    }

    pub fn driver(&self) -> Driver {
        Driver {
            engine: self.engine.clone(),
            conns: HashMap::new(),
            last_restore: None,
        }
    }
}

/// The outcome of [`Driver::turn`].
pub struct TurnResult {
    pub plan: TurnPlan,
    pub changes: Vec<ItemChange>,
    pub events: Vec<AgentEvent>,
    /// Statuses of the thread seen right after each permission request.
    pub status_at_permission: Vec<perihelion_core::ThreadStatus>,
}

/// How [`Driver::turn`] answers permission requests.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Reject,
}

/// Runs turns the way the desktop app does, one agent process per provider.
pub struct Driver {
    pub engine: Engine,
    conns: HashMap<String, (AgentConnection, Receiver<AgentEvent>)>,
    /// How the last (re)connection brought the native session back, if it did.
    pub last_restore: Option<perihelion_acp::SessionRestore>,
}

impl Driver {
    /// Whether this provider's agent process is running.
    pub fn alive(&self, choice: &AgentChoice) -> bool {
        self.conns.contains_key(&choice.provider)
    }

    /// Kills the provider's agent process, as if it had crashed.
    pub fn kill(&mut self, choice: &AgentChoice) {
        if let Some((conn, _)) = self.conns.remove(&choice.provider) {
            conn.shutdown();
        }
    }

    /// Starts the provider's agent when it isn't running and tries to bring
    /// the thread's stored native session back, as the desktop app does.
    /// Returns whether the native session is alive for `begin_turn`.
    fn ensure_connected(&mut self, thread: &Thread, choice: &AgentChoice, workdir: &Path) -> bool {
        if self.alive(choice) {
            return true;
        }
        let pair = self.engine.connect(choice, workdir).expect("connect");
        let restored = self
            .engine
            .restore_native_session(&thread.id, choice, &pair.0, workdir, &mut None);
        self.last_restore = restored;
        self.conns.insert(choice.provider.clone(), pair);
        restored.is_some()
    }

    pub fn connection(&self, choice: &AgentChoice) -> &AgentConnection {
        &self.conns[&choice.provider].0
    }

    pub fn turn(&mut self, thread: &Thread, choice: &AgentChoice, text: &str) -> TurnResult {
        self.turn_with(thread, choice, text, Answer::Allow)
    }

    /// One full turn: plan, connect, prompt and record until the run ends.
    pub fn turn_with(
        &mut self,
        thread: &Thread,
        choice: &AgentChoice,
        text: &str,
        answer: Answer,
    ) -> TurnResult {
        let workdir = self.engine.workdir(thread).expect("workdir");
        let alive = self.ensure_connected(thread, choice, &workdir);
        let plan = self
            .engine
            .begin_turn(&thread.id, choice, text, alive)
            .expect("begin_turn");
        let (conn, rx) = &self.conns[&choice.provider];
        let mut recorder = self.engine.recorder(&plan);
        if plan.needs_new_native_session {
            conn.new_session(workdir.clone()).expect("new_session");
        } else {
            let native = plan
                .session
                .native_session_id
                .as_deref()
                .expect("native id");
            conn.prompt(native, &plan.prompt_text).expect("prompt");
        }

        let mut changes = Vec::new();
        let mut events = Vec::new();
        let mut status_at_permission = Vec::new();
        let deadline = Instant::now() + TIMEOUT;
        while !recorder.is_finished() {
            let event = match rx.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(TryRecvError::Empty) => panic!("timed out; events so far: {events:#?}"),
                Err(TryRecvError::Closed) => {
                    recorder.finish_if_needed();
                    break;
                }
            };
            changes.extend(recorder.apply(&event));
            match &event {
                AgentEvent::SessionStarted { session_id } if plan.needs_new_native_session => {
                    conn.prompt(session_id, &plan.prompt_text).expect("prompt");
                }
                AgentEvent::PermissionRequest { request_id, .. } => {
                    assert!(recorder.pending_permission().is_some());
                    let thread_now = self.engine.store().get_thread(&thread.id).unwrap().unwrap();
                    status_at_permission.push(thread_now.status);
                    let option = match answer {
                        Answer::Allow => "allow",
                        Answer::Reject => "reject",
                    };
                    conn.respond_permission(
                        request_id,
                        PermissionDecision::Selected(option.into()),
                    )
                    .expect("respond");
                }
                _ => {}
            }
            events.push(event);
        }
        TurnResult {
            plan,
            changes,
            events,
            status_at_permission,
        }
    }

    /// Starts a turn, waits for the first assistant text, then cancels.
    pub fn cancelled_turn(
        &mut self,
        thread: &Thread,
        choice: &AgentChoice,
        text: &str,
    ) -> TurnResult {
        let workdir = self.engine.workdir(thread).unwrap();
        let alive = self.ensure_connected(thread, choice, &workdir);
        let plan = self
            .engine
            .begin_turn(&thread.id, choice, text, alive)
            .expect("begin_turn");
        let (conn, rx) = &self.conns[&choice.provider];
        let mut recorder = self.engine.recorder(&plan);
        conn.new_session(workdir).unwrap();
        let (mut changes, mut events) = (Vec::new(), Vec::new());
        let mut cancelled = false;
        let deadline = Instant::now() + TIMEOUT;
        while !recorder.is_finished() {
            let Ok(event) = rx.try_recv() else {
                assert!(Instant::now() < deadline, "timed out");
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            changes.extend(recorder.apply(&event));
            match &event {
                AgentEvent::SessionStarted { session_id } => {
                    conn.prompt(session_id, &plan.prompt_text).unwrap();
                }
                AgentEvent::MessageChunk { session_id, .. } if !cancelled => {
                    cancelled = true;
                    conn.cancel(session_id).unwrap();
                }
                _ => {}
            }
            events.push(event);
        }
        TurnResult {
            plan,
            changes,
            events,
            status_at_permission: Vec::new(),
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        for (conn, _) in self.conns.values() {
            conn.shutdown();
        }
    }
}

/// Items of a kind, in order.
pub fn of_kind(items: &[Item], kind: ItemKind) -> Vec<&Item> {
    items.iter().filter(|item| item.kind == kind).collect()
}

/// Runs git in `dir` (a temp directory) and returns its trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
