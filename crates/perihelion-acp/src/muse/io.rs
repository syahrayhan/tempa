//! The adapter's pipes and the `muse serve` process.

use std::collections::VecDeque;
use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::hash::BuildHasher;
use std::io::{BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{Adapter, Effect};
use crate::connection::read_rpc_line;

/// Longest line read from the client, as the client's own limit.
const MAX_CLIENT_LINE: usize = 32 * 1024 * 1024;
/// Longest line read from Muse, as its SDK's frame limit.
const MAX_MUSE_LINE: usize = 10 * 1024 * 1024;
/// How long Muse gets to leave by itself; the client kills the adapter after
/// 1.5 seconds.
const LEAVE_GRACE: Duration = Duration::from_millis(500);
/// How often the loop looks at the clock when nothing is due sooner.
const IDLE: Duration = Duration::from_millis(500);

/// A UUIDv7, which Muse wants for command and session ids.
pub(super) fn uuid_v7() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    // The standard library's per-process random keys; an id is no secret.
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let (a, b) = (
        RandomState::new().hash_one(count),
        RandomState::new().hash_one(count),
    );
    format!(
        "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
        (ms >> 16) & 0xffff_ffff,
        ms & 0xffff,
        a & 0xfff,
        0x8000 | (b >> 48) & 0x3fff,
        b & 0xffff_ffff_ffff,
    )
}

enum Input {
    /// A line of the client; `None` once it closed the pipe.
    Client(Option<String>),
    /// A line of the Muse with this number; `None` once it closed its output.
    Muse(u64, Option<String>),
}

struct Server {
    child: Child,
    input: Sender<String>,
    last_error: Arc<Mutex<String>>,
}

impl Server {
    fn start(
        program: &OsStr,
        extra: &[OsString],
        full_access: bool,
        number: u64,
        events: Sender<Input>,
    ) -> Result<Self, String> {
        let missing =
            "Muse Code CLI (`muse`) was not found. Install Muse Code and run `muse login`.";
        let path = program
            .to_str()
            .and_then(crate::resolve_program)
            .unwrap_or_else(|| program.into());
        let mut command = Command::new(path);
        command.args(["serve", "--trust-workspace"]);
        if full_access {
            command.arg("--disable-sandbox");
        }
        command
            .args(extra)
            .env("MUSE_NO_AUTO_UPDATE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().map_err(|_| missing.to_owned())?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err("Muse could not be started".into());
        };
        // A writer of its own: a Muse that stops reading must not stop the loop.
        let (input, lines) = mpsc::channel::<String>();
        thread::spawn(move || {
            for line in lines {
                if writeln!(stdin, "{line}")
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(line) = read_rpc_line(&mut reader, MAX_MUSE_LINE) {
                if events.send(Input::Muse(number, Some(line))).is_err() {
                    return;
                }
            }
            let _ = events.send(Input::Muse(number, None));
        });
        let last_error = Arc::new(Mutex::new(String::new()));
        let kept = last_error.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            while let Some(line) = read_rpc_line(&mut reader, 64 * 1024) {
                if !line.trim().is_empty() {
                    *kept.lock().unwrap_or_else(PoisonError::into_inner) =
                        super::items::cut(line.trim(), 500, false).to_owned();
                }
            }
        });
        Ok(Self {
            child,
            input,
            last_error,
        })
    }

    /// Why Muse's output ended.
    fn gone(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_millis(200);
        let status = loop {
            match self.child.try_wait() {
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Ok(status) => break status,
                Err(_) => break None,
            }
        };
        let status = status.map_or_else(|| "output closed".to_owned(), |s| s.to_string());
        let said = self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match said.is_empty() {
            true => format!("Muse exited unexpectedly ({status})."),
            false => format!("Muse exited unexpectedly ({status}): {said}"),
        }
    }

    /// Ends Muse and what it started. With `grace`, Muse may leave by itself
    /// first.
    fn stop(self, grace: Duration) {
        let Self {
            mut child, input, ..
        } = self;
        // Before Muse goes: its children would be nobody's afterwards. Some
        // commands run in groups of their own.
        let started: Vec<u32> = crate::processes::child_processes()
            .unwrap_or_default()
            .iter()
            .map(|p| p.pid)
            .collect();
        drop(input);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(10));
        }
        #[cfg(unix)]
        {
            crate::shell_env::kill_group(child.id());
            if !started.is_empty() {
                let _ = Command::new("kill")
                    .arg("-KILL")
                    .args(started.iter().map(u32::to_string))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct Pipes {
    program: OsString,
    extra: Vec<OsString>,
    server: Option<Server>,
    number: u64,
    events: Sender<Input>,
}

impl Pipes {
    /// Carries out the adapter's effects; false once the client is gone.
    fn apply(&mut self, adapter: &mut Adapter, effects: Vec<Effect>) -> bool {
        let mut queue = VecDeque::from(effects);
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Client(message) => {
                    let mut out = std::io::stdout().lock();
                    if writeln!(out, "{message}")
                        .and_then(|()| out.flush())
                        .is_err()
                    {
                        return false;
                    }
                }
                Effect::Muse(message) => {
                    if let Some(server) = &self.server {
                        // A Muse that is gone says so through its output.
                        let _ = server.input.send(message.to_string());
                    }
                }
                Effect::Spawn { full_access } => {
                    self.number += 1;
                    match Server::start(
                        &self.program,
                        &self.extra,
                        full_access,
                        self.number,
                        self.events.clone(),
                    ) {
                        Ok(server) => self.server = Some(server),
                        Err(reason) => {
                            // What was meant for it is dropped.
                            queue = adapter.muse_closed(&reason, Instant::now()).into();
                        }
                    }
                }
                Effect::Kill => {
                    if let Some(server) = self.server.take() {
                        server.stop(Duration::ZERO);
                    }
                }
            }
        }
        true
    }
}

/// Runs the adapter on this process's pipes until the client closes them.
/// `args` are the `muse` program and further arguments for `muse serve`.
pub fn run(args: &[OsString]) -> i32 {
    let Some((program, extra)) = args.split_first() else {
        eprintln!("usage: agent-adapter muse <muse program> [muse serve arguments]");
        return 2;
    };
    let (events, inbox) = mpsc::channel();
    let client = events.clone();
    thread::spawn(move || {
        let mut reader = BufReader::new(std::io::stdin());
        while let Some(line) = read_rpc_line(&mut reader, MAX_CLIENT_LINE) {
            if client.send(Input::Client(Some(line))).is_err() {
                return;
            }
        }
        let _ = client.send(Input::Client(None));
    });
    let mut pipes = Pipes {
        program: program.clone(),
        extra: extra.to_vec(),
        server: None,
        number: 0,
        events,
    };
    let mut adapter = Adapter::default();
    loop {
        let wait = adapter.next_deadline().map_or(IDLE, |due| {
            due.saturating_duration_since(Instant::now()).min(IDLE)
        });
        let input = inbox.recv_timeout(wait);
        let now = Instant::now();
        let effects = match input {
            Ok(Input::Client(Some(line))) => adapter.client_line(&line, now),
            Ok(Input::Client(None)) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Input::Muse(number, line)) => match &mut pipes.server {
                Some(server) if number == pipes.number => match line {
                    Some(line) => adapter.muse_line(&line, now),
                    None => {
                        let reason = server.gone();
                        adapter.muse_closed(&reason, now)
                    }
                },
                // From a Muse that was replaced.
                _ => Vec::new(),
            },
            Err(RecvTimeoutError::Timeout) => Vec::new(),
        };
        if !pipes.apply(&mut adapter, effects) {
            break;
        }
        // A busy stream must not hold back what is due.
        if adapter.next_deadline().is_some_and(|due| due <= now) {
            let effects = adapter.tick(now);
            if !pipes.apply(&mut adapter, effects) {
                break;
            }
        }
    }
    if let Some(server) = pipes.server.take() {
        server.stop(LEAVE_GRACE);
    }
    0
}
