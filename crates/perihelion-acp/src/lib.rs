//! Agent Client Protocol (ACP) client for Perihelion.
//!
//! [`AgentConnection::spawn`] launches a coding agent CLI as a subprocess and
//! speaks newline-delimited JSON-RPC 2.0 over its stdio. The handle is
//! cloneable, `Send + Sync` and never blocks (after the initial handshake);
//! everything the agent does arrives as an [`AgentEvent`] on an
//! [`async_channel::Receiver`], so it plugs into any executor. No async runtime
//! is used or required: the client runs on a few plain threads.
//!
//! ```no_run
//! use perihelion_acp::{AgentConnection, AgentEvent, ClientOptions, mock_launch};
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
//! # Ok::<(), perihelion_acp::AcpError>(())
//! ```
//!
//! The crate also ships `perihelion-mock-agent`, a scripted offline agent used for
//! tests and as a demo agent; see [`mock_launch`].

mod account_quota;
pub mod app_release;
pub use account_quota::{
    AccountQuotaError, AccountQuotaMeter, AccountQuotaPool, AccountQuotaSnapshot,
};
pub mod auth;
mod connection;
mod elicitation;
mod error;
mod event;
mod fsops;
mod launch;
pub mod muse;
pub mod processes;
pub mod provider_release;
mod shell_env;
mod wire;

pub use auth::{
    ANTIGRAVITY_METHODS, AntigravitySignIn, AuthMode, AuthStatus, CliCommand, Profile,
    antigravity_enterprise_through_google, antigravity_settings_file, antigravity_sign_in,
    codex_api_key_login, forget_antigravity_token, isolate, isolation_vars, login_command, logout,
    logout_command, named_account_denied, prepare_profile, restore_antigravity_settings,
    set_antigravity_sign_in, status,
};
pub use connection::{
    AgentConnection, ClientOptions, LIST_PAGES, SessionRestore, WeakAgentProcess, launch_output,
};
pub use elicitation::{
    Answer, Answers, Elicitation, Form, Link, Question, QuestionKind, QuestionOption,
};
pub use error::{AcpError, Result};
pub use event::{
    AgentCommand, AgentEvent, AgentSessionInfo, AuthMethod, ConfigOption, ConfigSelectOption,
    McpServerSpec, ModeOption, ModelOption, PermissionDecision, PermissionKind, PermissionOption,
    PlanEntry, PlanStatus, PromptBlock, SessionConfig, SubagentState, TerminalAuth, ToolDiff,
    ToolKind, ToolStatus, UsageCost,
};
pub use fsops::{is_protected_path, path_in_folders};
pub use launch::{
    AgentLaunch, AgentPreset, PresetModel, PresetOption, is_available, is_preset_available,
    mock_launch, presets,
};
pub use shell_env::{Cancel, login_path, login_vars, resolve_program, resolve_program_nowait};
