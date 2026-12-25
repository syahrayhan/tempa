//! Shared helpers for the end-to-end tests against `perihelion-mock-agent`.

#![allow(dead_code)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use async_channel::{Receiver, TryRecvError};
use perihelion_acp::{AgentConnection, AgentEvent, AgentLaunch, ClientOptions};

/// Upper bound for waiting on any event; a hung test fails instead of blocking.
pub const TIMEOUT: Duration = Duration::from_secs(20);

pub fn mock_agent_launch(env: &[(&str, &str)]) -> AgentLaunch {
    AgentLaunch {
        name: "mock".to_owned(),
        program: env!("CARGO_BIN_EXE_perihelion-mock-agent").to_owned(),
        args: Vec::new(),
        env: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        env_remove: Vec::new(),
    }
}

pub struct Harness {
    pub conn: AgentConnection,
    pub rx: Receiver<AgentEvent>,
    /// Outer temp dir; removed on drop.
    pub _outer: tempfile::TempDir,
    /// Workspace directory (a child of the outer temp dir).
    pub cwd: PathBuf,
    /// Events seen so far, for failure messages.
    pub seen: Vec<AgentEvent>,
    /// `SessionConfig` that preceded the last `SessionStarted`, if any.
    pub session_config: Option<(String, perihelion_acp::SessionConfig)>,
}

impl Harness {
    pub fn start() -> Self {
        Self::start_with(&[], ClientOptions::default())
    }

    pub fn start_with(env: &[(&str, &str)], options: ClientOptions) -> Self {
        Self::start_launch(mock_agent_launch(env), options)
    }

    pub fn start_launch(launch: AgentLaunch, options: ClientOptions) -> Self {
        let outer = tempfile::tempdir().expect("tempdir");
        let cwd = outer.path().join("workspace");
        std::fs::create_dir(&cwd).expect("workspace dir");
        let (conn, rx) =
            AgentConnection::spawn(launch, cwd.clone(), options).expect("spawn mock agent");
        Self {
            conn,
            rx,
            _outer: outer,
            cwd,
            seen: Vec::new(),
            session_config: None,
        }
    }

    /// Next non-stderr event, or panic after [`TIMEOUT`].
    pub fn next_event(&mut self) -> AgentEvent {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.rx.try_recv() {
                Ok(AgentEvent::Stderr { .. }) => {}
                Ok(event) => {
                    self.seen.push(event.clone());
                    return event;
                }
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryRecvError::Empty) => {
                    panic!("timed out waiting for an event; seen: {:#?}", self.seen)
                }
                Err(TryRecvError::Closed) => panic!("event channel closed; seen: {:#?}", self.seen),
            }
        }
    }

    /// Collect events up to and including the first one matching `stop`.
    pub fn collect_until(&mut self, stop: impl Fn(&AgentEvent) -> bool) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        loop {
            let event = self.next_event();
            let done = stop(&event);
            events.push(event);
            if done {
                return events;
            }
        }
    }

    /// Open a session in the workspace and return its id.
    pub fn new_session(&mut self) -> String {
        self.conn
            .new_session(self.cwd.clone())
            .expect("new_session");
        self.session_config = None;
        loop {
            match self.next_event() {
                AgentEvent::SessionConfig { session_id, config } => {
                    self.session_config = Some((session_id, config));
                }
                AgentEvent::SessionStarted { session_id } => return session_id,
                other => panic!("expected SessionConfig or SessionStarted, got {other:?}"),
            }
        }
    }

    /// Consume the leading `Initialized` event, then open a session.
    pub fn new_session_after_init(&mut self) -> String {
        match self.next_event() {
            AgentEvent::Initialized { .. } => {}
            other => panic!("expected Initialized, got {other:?}"),
        }
        self.new_session()
    }

    /// Run one prompt to completion, returning its events.
    pub fn run_prompt(&mut self, session_id: &str, text: &str) -> Vec<AgentEvent> {
        self.conn.prompt(session_id, text).expect("prompt");
        self.collect_until(|e| matches!(e, AgentEvent::PromptFinished { .. }))
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.conn.shutdown();
    }
}

pub fn message_text(events: &[AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

pub fn stop_reason(events: &[AgentEvent]) -> &str {
    match events.last() {
        Some(AgentEvent::PromptFinished { stop_reason, .. }) => stop_reason,
        other => panic!("expected PromptFinished last, got {other:?}"),
    }
}
