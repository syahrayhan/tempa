//! What the Welcome page reads from, and asks of, the sign-in panel. Signing in
//! stays here; the page only draws.

use super::*;

/// How far an agent is from being usable, as the Welcome page shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WelcomeState {
    Checking,
    NotInstalled,
    /// Its CLI is here, but the adapter needs `npx` (Node.js) to start.
    NeedsNode,
    Off,
    SignedOut,
    /// Installed, and the CLI has no way to say whether it is signed in.
    Installed,
    Ready,
}

impl WelcomeState {
    /// Whether a chat can start on it.
    pub(crate) fn usable(self) -> bool {
        matches!(self, Self::Ready | Self::Installed)
    }
}

/// One agent the Welcome page lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WelcomeAgent {
    pub id: String,
    pub label: String,
    pub state: WelcomeState,
}

fn has_status_command(id: &str) -> bool {
    matches!(
        id,
        "claude-code" | "antigravity" | "codex" | "kiro" | "cursor" | "opencode"
    )
}

impl SettingsView {
    /// Every built-in agent, in the engine's order.
    pub(crate) fn welcome_agents(&self) -> Vec<WelcomeAgent> {
        self.agents
            .iter()
            .filter(|agent| !agent.offline)
            .map(|agent| WelcomeAgent {
                id: agent.id.clone(),
                label: agent.label.clone(),
                state: self.welcome_state(agent),
            })
            .collect()
    }

    fn welcome_state(&self, agent: &AgentChoice) -> WelcomeState {
        if !agent.enabled {
            return WelcomeState::Off;
        }
        let facts = self.agent_facts(agent);
        let probe = self.auth.get(&facts.key);
        if probe.is_some_and(|p| p.cli.is_none()) {
            return WelcomeState::NotInstalled;
        }
        let account_keys: Vec<String> = facts
            .accounts
            .iter()
            .map(|account| auth_key(&agent.id, Some(&account.id)))
            .collect();
        let signed_in = (!facts.managed && is_signed_in(facts.status.as_ref()))
            || account_keys
                .iter()
                .any(|key| is_signed_in(self.auth.get(key).map(|p| &p.status)));
        if probe.is_none() {
            return WelcomeState::Checking;
        }
        if !agent.available {
            return WelcomeState::NeedsNode;
        }
        if signed_in {
            WelcomeState::Ready
        } else if facts.is_probing || account_keys.iter().any(|k| self.probing.contains(k)) {
            WelcomeState::Checking
        } else if !has_status_command(&agent.id)
            && matches!(facts.status, Some(AuthStatus::Unknown { .. }))
        {
            WelcomeState::Installed
        } else {
            WelcomeState::SignedOut
        }
    }

    /// Reads installed CLIs and their logins again, after an install.
    pub(crate) fn welcome_recheck(&mut self, cx: &mut Context<Self>) {
        self.refresh_agents();
        // Tests answer for the probes: they would run this computer's CLIs.
        if !cfg!(test) {
            self.probe_all_auth(cx);
        }
        cx.notify();
    }

    /// Starts the sign-in of agent `id`, adding its first account where the
    /// agent only runs on Perihelion's accounts.
    pub(crate) fn welcome_sign_in(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agents.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        let facts = self.agent_facts(&agent);
        if facts.managed {
            match facts.accounts.first().cloned() {
                None => self.add_account(id, window, cx),
                Some(account) if supported_named_provider(id) => {
                    self.start_supported_login(id, Some(account), None, window, cx)
                }
                Some(account) => {
                    if let (Some(target), Some(cli)) =
                        (self.account_target(&account), self.known_cli(id))
                    {
                        self.sign_in(target, &cli, window, cx);
                    }
                }
            }
        } else if let Some(login) = facts.login {
            self.open_cli_terminal(facts.target, login, window, cx);
        } else if facts.multi_account {
            self.add_account(id, window, cx);
        } else {
            self.notice = Some("This provider has no CLI sign-in.".into());
        }
        cx.notify();
    }

    /// Ends the sign-in of agent `id`, if it is the one running.
    pub(crate) fn welcome_cancel_sign_in(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .auth_terminal_target
            .as_ref()
            .is_some_and(|target| target.provider == id)
        {
            self.cancel_auth_terminal(cx);
        }
    }

    pub(crate) fn welcome_turn_on(&mut self, id: &str, cx: &mut Context<Self>) {
        self.set_enabled(id, id, true, cx);
    }

    /// The guided sign-in card and the agent it signs in.
    pub(crate) fn welcome_sign_in_card(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<(String, AnyElement)> {
        let provider = self.auth_terminal_target.as_ref()?.provider.clone();
        let look = self.look(cx);
        Some((provider, self.render_active_auth_terminal(&look, cx)?))
    }

    /// The agent's full row from Settings → Providers: accounts, other ways to
    /// sign in and what went wrong.
    pub(crate) fn welcome_agent_row(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let agent = self.agents.iter().find(|a| a.id == id)?;
        let look = self.look(cx);
        Some(card(&look, vec![self.render_agent_row(agent, &look, cx)]))
    }

    /// The last thing the panel said, such as why a sign-in did not start.
    pub(crate) fn welcome_message(&self) -> Option<SharedString> {
        self.notice.clone().or_else(|| self.status.clone())
    }
}

#[cfg(test)]
impl SettingsView {
    /// The sign-in panel as it is made, with no probe of this computer.
    pub(crate) fn test_sign_in_panel(
        engine: perihelion_engine::Engine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            sign_in_only: true,
            ..Self::new_unprobed(engine, None, window, cx)
        };
        view.refresh_agents();
        view
    }

    /// Answers as the probe of an installed, signed-out `id` would, `cli`
    /// standing in for the vendor's program.
    pub(crate) fn test_probed_signed_out(
        &mut self,
        id: &str,
        cli: PathBuf,
        cx: &mut Context<Self>,
    ) {
        for agent in self.agents.iter_mut().filter(|agent| agent.id == id) {
            agent.available = true;
        }
        let status = AuthStatus::SignedOut;
        let cli = Some(cli);
        self.auth.insert(id.to_owned(), AuthProbe { cli, status });
        cx.notify();
    }

    /// Whether a sign-in terminal is open or on its way.
    pub(crate) fn test_signing_in(&self) -> bool {
        self.auth_terminal.is_some() || self.auth_terminal_target.is_some()
    }
}
