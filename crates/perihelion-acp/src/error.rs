//! Error type returned by the connection API.

use std::path::PathBuf;

/// Errors returned by [`crate::AgentConnection`] methods.
///
/// Failures that happen later, on the agent side, are reported as
/// [`crate::AgentEvent::Error`] instead.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    /// The agent process could not be started.
    #[error("failed to start agent `{program}`: {source}")]
    Spawn {
        /// The program that was executed.
        program: String,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// The `initialize` handshake failed, timed out or the agent exited first.
    #[error("agent initialization failed: {0}")]
    Initialize(String),
    /// The connection is shut down or the agent has exited.
    #[error("the agent connection is closed")]
    Closed,
    /// `load_session` was called but the agent did not advertise `loadSession`.
    #[error("the agent does not support loading sessions")]
    LoadSessionUnsupported,
    /// `resume_session` was called but the agent did not advertise
    /// `sessionCapabilities.resume`.
    #[error("the agent does not support resuming sessions")]
    ResumeSessionUnsupported,
    /// `list_sessions` was called but the agent did not advertise
    /// `sessionCapabilities.list`.
    #[error("the agent does not list its sessions")]
    ListSessionsUnsupported,
    /// `session/list` failed or timed out.
    #[error("could not list the agent's sessions: {0}")]
    ListSessions(String),
    /// [`crate::AgentConnection::restore_session`] could not bring the
    /// session back: the agent refused, timed out or supports neither method.
    #[error("could not restore the agent session: {0}")]
    SessionRestore(String),
    /// The permission request id is unknown or was already answered.
    #[error("unknown or already answered permission request `{0}`")]
    UnknownPermissionRequest(String),
    /// The question was already answered, or the agent took it back.
    #[error("the agent no longer waits for this answer")]
    UnknownQuestion,
    /// A required answer is missing or does not fit its field.
    #[error("answer each question before sending")]
    IncompleteAnswer,
    /// A working directory could not be resolved.
    #[error("invalid working directory `{path}`: {source}")]
    InvalidCwd {
        /// The directory that was passed in.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, AcpError>;
