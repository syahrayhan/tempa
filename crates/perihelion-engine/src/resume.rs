//! Bringing a thread's native agent session back after its agent process
//! restarted (the app was reopened, the agent crashed or was stopped).
//!
//! Without this, a restarted agent remembers nothing and the next turn hands
//! the whole thread over again. When the agent advertises `session/resume`
//! (or, failing that, `session/load`), the stored native session is restored
//! instead and the turn only carries what the agent has not seen yet.

use std::path::Path;
use std::time::Duration;

use perihelion_acp::{AgentConnection, SessionRestore};
use perihelion_core::ThreadId;

use crate::engine::{AgentChoice, Engine};
use crate::error::Result;
use crate::mcp_config::McpLaunch;

/// How long one restore attempt may take. `session/load` replays the whole
/// conversation before it answers, so this is generous.
pub const RESTORE_TIMEOUT: Duration = Duration::from_secs(60);

impl Engine {
    /// The native session id stored for `choice` (provider and model) in
    /// `thread_id`, if any.
    pub fn stored_native_session(
        &self,
        thread_id: &ThreadId,
        choice: &AgentChoice,
    ) -> Result<Option<String>> {
        self.ensure_current_account(choice)?;
        Ok(self
            .inner
            .store
            .find_session(
                thread_id,
                &choice.provider,
                &choice.model,
                choice.account_id(),
            )?
            .and_then(|session| session.native_session_id))
    }

    /// On a freshly started `connection`, brings back the native session
    /// stored for `choice` in `thread_id`, handing it the enabled MCP servers.
    /// They are read into `mcp` when needed, for the caller to reuse.
    ///
    /// Returns how it came back, or `None` when there was nothing to restore,
    /// the agent supports neither method, or the agent refused (the reason is
    /// logged). Pass `native_alive = true` to [`Engine::begin_turn`] exactly
    /// when this returns `Some`; otherwise the turn opens a new native session
    /// and hands the thread over as before.
    ///
    /// Blocks (up to [`RESTORE_TIMEOUT`] per attempt), so call it off the UI
    /// thread. On success the session's `SessionConfig` and `SessionStarted`
    /// events are already queued on the connection's event channel.
    pub fn restore_native_session(
        &self,
        thread_id: &ThreadId,
        choice: &AgentChoice,
        connection: &AgentConnection,
        workdir: &Path,
        mcp: &mut Option<McpLaunch>,
    ) -> Option<SessionRestore> {
        if !connection.can_resume_session() && !connection.can_load_session() {
            return None;
        }
        let native = match self.stored_native_session(thread_id, choice) {
            Ok(Some(native)) => native,
            Ok(None) => return None,
            Err(error) => {
                log::warn!("could not read the stored session of {thread_id}: {error}");
                return None;
            }
        };
        let launch = mcp.get_or_insert_with(|| self.mcp_launch_of_chat(thread_id));
        self.offer_gateway(launch, thread_id, choice, workdir);
        self.offer_forge_tools(&mut launch.servers, thread_id);
        self.offer_browser_tools(launch, thread_id);
        self.offer_device_tools(launch, thread_id);
        self.offer_html_render(&mut launch.servers);
        self.offer_secret_requests(launch, thread_id);
        self.name_caller_chat(&mut launch.servers, thread_id);
        match connection.restore_session(
            &native,
            workdir.to_path_buf(),
            &launch.servers,
            RESTORE_TIMEOUT,
        ) {
            Ok(how) => {
                log::info!("restored {} session {native} ({how:?})", choice.provider);
                Some(how)
            }
            Err(error) => {
                log::warn!(
                    "could not restore {} session {native}, starting a new one: {error}",
                    choice.provider
                );
                None
            }
        }
    }
}
