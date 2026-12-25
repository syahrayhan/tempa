//! Bringing an agent's own earlier sessions into Perihelion.
//!
//! Agents that advertise `session/list` report the sessions they keep, for
//! example ones started in their own CLI. Importing one makes a Perihelion thread
//! that remembers the agent's session id, so the next turn brings it back
//! through `session/resume` or `session/load` and the agent keeps all it knew.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use perihelion_acp::AgentSessionInfo;
use perihelion_core::{ProjectId, ProviderSession, ProviderSessionId, Thread, now_ms};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::threads::Isolation;

/// How long one `session/list` page may take.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// One of the agent's sessions that can be imported into a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportableSession {
    /// Which profile supplied this listing. A result cannot be imported under another.
    pub provider_scope: String,
    /// What the agent reported.
    pub info: AgentSessionInfo,
    /// Whether a thread of the project already holds this session.
    pub imported: bool,
}

impl ImportableSession {
    /// The title the imported thread gets.
    pub fn thread_title(&self, agent_label: &str) -> String {
        match &self.info.title {
            Some(title) => title.trim().chars().take(80).collect(),
            None => format!("{agent_label} session"),
        }
    }
}

impl Engine {
    /// Starts `choice` in the project folder and asks it for the sessions it
    /// kept there (`session/list`). Sessions a thread of the project already
    /// holds are marked [`ImportableSession::imported`]. The agent process is
    /// stopped again before this returns.
    ///
    /// Blocks while the agent starts and answers, so call it off the UI
    /// thread. Fails when the agent cannot list its sessions.
    pub fn importable_sessions(
        &self,
        project_id: &ProjectId,
        choice: &AgentChoice,
    ) -> Result<Vec<ImportableSession>> {
        let project = self.project_of(project_id)?;
        let root = Path::new(&project.root_path);
        let (connection, _events) = self.connect(choice, root)?;
        let listed = if connection.can_list_sessions() {
            connection
                .list_sessions(Some(root.to_path_buf()), LIST_TIMEOUT)
                .map_err(Error::from)
        } else {
            Err(Error::Invalid(format!(
                "{} can't list its earlier sessions.",
                choice.label
            )))
        };
        connection.shutdown();
        let held = self.held_native_sessions(project_id, choice)?;
        Ok(listed?
            .into_iter()
            .map(|info| ImportableSession {
                provider_scope: choice.provider_scope(),
                imported: held.contains(&info.session_id),
                info,
            })
            .collect())
    }

    /// Makes a thread in the project folder that holds `session` as the
    /// native session of `choice`. The next turn with `choice` brings the
    /// session back, so only the new message is sent. Importing a session a
    /// thread already holds is refused.
    pub fn import_session(
        &self,
        project_id: &ProjectId,
        choice: &AgentChoice,
        session: &ImportableSession,
    ) -> Result<Thread> {
        self.ensure_current_account(choice)?;
        if session.provider_scope != choice.provider_scope() {
            return Err(Error::Invalid(
                "The selected account changed; refresh the session list.".into(),
            ));
        }
        let native = session.info.session_id.trim();
        if native.is_empty() {
            return Err(Error::Invalid(
                "the agent reported an empty session id".into(),
            ));
        }
        if self
            .held_native_sessions(project_id, choice)?
            .contains(native)
        {
            return Err(Error::Invalid(
                "a chat in this project already holds that session".into(),
            ));
        }
        let title = session.thread_title(&choice.label);
        let thread = self.create_thread(project_id, &title, Isolation::ProjectRoot)?;
        let provider_session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
            provider: choice.provider.clone(),
            account_id: choice.account_id().map(str::to_owned),
            model: choice.model.clone(),
            native_session_id: Some(native.to_owned()),
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: now_ms(),
        };
        let store = &self.inner.store;
        store.upsert_session(&provider_session)?;
        Ok(store.modify_thread(&thread.id, |thread| {
            thread.active_session_id = Some(provider_session.id);
            thread.updated_at = now_ms();
        })?)
    }

    /// Native session ids of `provider` held by any thread of the project,
    /// archived ones included.
    fn held_native_sessions(
        &self,
        project_id: &ProjectId,
        choice: &AgentChoice,
    ) -> Result<HashSet<String>> {
        let store = &self.inner.store;
        let mut held = HashSet::new();
        for thread in store.list_threads(project_id)? {
            for session in store.list_sessions(&thread.id)? {
                if session.provider == choice.provider
                    && session.account_id.as_deref() == choice.account_id()
                    && let Some(native) = session.native_session_id
                {
                    held.insert(native);
                }
            }
        }
        Ok(held)
    }
}
