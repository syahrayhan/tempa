//! Agent Client Protocol (ACP) client for Tempa.
//!
//! [`AgentConnection::spawn`] launches a coding agent CLI as a subprocess and
//! speaks newline-delimited JSON-RPC 2.0 over its stdio. The handle is
//! cloneable, `Send + Sync` and never blocks (after the initial handshake);
//! everything the agent does arrives as an [`AgentEvent`] on an
//! [`async_channel::Receiver`], so it plugs into any executor. No async runtime
//! is used or required: the client runs on a few plain threads.
//!
//! ```no_run
//! use tempa_acp::{AgentConnection, AgentEvent, ClientOptions, mock_launch};
//!
//! let cwd = std::env::current_dir().unwrap();
//! let (conn, events) = AgentConnection::spawn(mock_launch(), cwd.clone(), ClientOptions::default())?;
//! conn.new_session(cwd)?;
//! while let Ok(event) = events.recv_blocking() {
//!     match event {
//!         AgentEvent::SessionStarted { session_id } => {
//!             conn.prompt(&session_id, "hello")?;
//!         }
//!         AgentEvent::MessageChunk { text, .. } => print!("{text}"),
//!         AgentEvent::PromptFinished { .. } => conn.shutdown(),
//!         _ => {}
//!     }
//! }
//! # Ok::<(), tempa_acp::AcpError>(())
//! ```
//!
//! The crate also ships `tempa-mock-agent`, a scripted offline agent used for
//! tests and as a demo agent; see [`mock_launch`].

mod account_quota;
pub use account_quota::{
    AccountQuotaError, AccountQuotaMeter, AccountQuotaPool, AccountQuotaSnapshot,
};
pub mod antigravity_scope;
mod auth;
mod connection;
mod error;
mod event;
mod fsops;
mod launch;
pub mod provider_release;
mod shell_env;
mod wire;

pub use antigravity_scope::{
    AntigravityLoginAttempt, ISOLATION_REAUTH_REQUIRED, ISOLATION_UNAVAILABLE,
    antigravity_profile_contracts_available, antigravity_profile_supported,
    verified_antigravity_launch,
};
pub use auth::{
    AuthMode, AuthStatus, CliCommand, CliLoginMethod, Profile, isolate, login_command,
    login_command_with_method, logout, logout_command, prepare_profile, status,
};
pub use connection::{
    AgentConnection, ClientOptions, LIST_PAGES, SessionRestore, WeakAgentProcess,
};
pub use error::{AcpError, Result};
pub use event::{
    AgentEvent, AgentSessionInfo, AuthMethod, ConfigOption, ConfigSelectOption, McpServerSpec,
    ModeOption, ModelOption, PermissionDecision, PermissionKind, PermissionOption, PlanEntry,
    PlanStatus, PromptBlock, SessionConfig, TerminalAuth, ToolDiff, ToolKind, ToolStatus,
    UsageCost,
};
pub use launch::{
    AgentLaunch, AgentPreset, PresetModel, PresetOption, is_available, is_preset_available,
    mock_launch, presets,
};
pub use shell_env::{login_path, resolve_program};
