//! Agents a project turns on or off for itself. Off is in its defaults; on,
//! for an agent Settings turns off, is kept apart, so that an older Perihelion
//! saving the defaults cannot lose it.

use std::collections::BTreeSet;

use perihelion_core::ProjectId;

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::project_defaults::project_key;
use crate::settings::{AppSettings, CustomProviderConfig};

/// Whether Settings turns `agent` off.
pub(crate) fn off_for_all(
    settings: &AppSettings,
    custom: &[CustomProviderConfig],
    agent: &AgentChoice,
) -> bool {
    settings.is_off(&agent.provider_scope())
        || custom.iter().any(|c| c.id == agent.provider && !c.enabled)
}

fn key(id: &ProjectId) -> String {
    format!("project_agents_on:{id}")
}

impl Engine {
    /// The providers the project turns on although Settings turns them off. A
    /// damaged entry is dropped alone.
    pub fn project_agents_on(&self, id: &ProjectId) -> BTreeSet<String> {
        let saved = self.store().get_setting(&key(id)).ok().flatten();
        saved
            .and_then(|v| serde_json::from_str::<Vec<serde_json::Value>>(&v).ok())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    }

    /// Deletes what a removed project chose for itself. Its MCP servers are
    /// only switched off: [`Engine::forget_project_servers`] removes them.
    pub(crate) fn forget_project_choices(&self, project: &ProjectId) -> Result<()> {
        self.store().delete_setting(&key(project))?;
        self.store().delete_setting(&project_key(project))?;
        self.stop_project_servers(project)
    }

    /// The agents to choose from in a chat of `project`.
    pub fn agents_in(&self, project: &ProjectId) -> Vec<AgentChoice> {
        self.agents_for(project, self.workspace_agents())
    }

    /// `agents`, each enabled as a chat of `project` may use it, whatever
    /// another project had turned on in the list.
    pub fn agents_for(
        &self,
        project: &ProjectId,
        mut agents: Vec<AgentChoice>,
    ) -> Vec<AgentChoice> {
        let on = self.project_agents_on(project);
        let settings = self.settings().unwrap_or_default();
        let custom = self.custom_providers().unwrap_or_default();
        for agent in &mut agents {
            let enabled = (on.contains(&agent.provider) || !off_for_all(&settings, &custom, agent))
                && self.policy_allows_provider(&agent.provider);
            if enabled != agent.enabled {
                agent.enabled = enabled;
                agent.available = enabled && perihelion_acp::is_available(&agent.launch);
            }
        }
        agents
    }

    /// Turns `provider` on or off for `project` alone. A turn that runs
    /// finishes; [`Engine::check_agent_on`] refuses the next one.
    ///
    /// # Errors
    /// When the project is gone, or the value cannot be saved.
    pub fn set_project_agent(&self, project: &ProjectId, provider: &str, on: bool) -> Result<()> {
        let mut defaults = self.project_defaults(project)?;
        defaults.disabled_providers.retain(|id| id != provider);
        if !on {
            defaults.disabled_providers.push(provider.to_owned());
        }
        self.save_project_defaults(project, &defaults)?;
        let mut kept = self.project_agents_on(project);
        kept.remove(provider);
        // Only an agent that is off everywhere needs to be turned on here.
        let off_everywhere = |agents: Vec<AgentChoice>| {
            let mut of = agents.iter().filter(|a| a.provider == provider).peekable();
            of.peek().is_some() && of.all(|a| !a.enabled)
        };
        if on && off_everywhere(self.workspace_agents()) && self.policy_allows_provider(provider) {
            kept.insert(provider.to_owned());
        }
        if kept.is_empty() {
            self.store().delete_setting(&key(project))?;
        } else {
            let value = serde_json::to_string(&kept)
                .map_err(|_| Error::Invalid("Couldn't serialize project agents".into()))?;
            self.store().set_setting(&key(project), &value)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EnvVar, Isolation, McpServerConfig};

    #[test]
    fn a_removed_project_takes_its_servers_their_secrets_and_its_choices() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("one");
        std::fs::create_dir_all(&folder).unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(&folder).unwrap().id;
        for (name, token) in [("clean", "t0ken"), ("stuck", crate::secrets::FAIL_DELETE)] {
            engine
                .save_mcp_server(McpServerConfig {
                    name: name.into(),
                    command: "tool".into(),
                    enabled: true,
                    project: Some(id.to_string()),
                    env: vec![EnvVar {
                        name: "TOKEN".into(),
                        value: token.into(),
                        sensitive: true,
                        ..EnvVar::default()
                    }],
                    ..McpServerConfig::default()
                })
                .unwrap();
        }
        engine.set_instance_enabled("codex", false).unwrap();
        engine.set_project_agent(&id, "codex", true).unwrap();
        engine
            .set_project_agent(&id, "perihelion-demo", false)
            .unwrap();
        assert_eq!(engine.fake_secret_count(), 2);

        engine.remove_project(&id).unwrap();
        let servers = engine.settings().unwrap().mcp_servers;
        assert!(servers.iter().all(|server| !server.enabled));
        engine.forget_project_servers(&id).unwrap();

        assert!(engine.projects().unwrap().is_empty());
        for gone in [key(&id), project_key(&id)] {
            assert!(engine.store().get_setting(&gone).unwrap().is_none());
        }
        // Only the server whose secret is still there stays, switched off.
        let left = engine.settings().unwrap().mcp_servers;
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].name.as_str(), left[0].enabled), ("stuck", false));
        assert_eq!(engine.fake_secret_count(), 1);
    }

    #[test]
    fn a_project_turns_an_agent_off_or_on_without_touching_another() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| dir.path().join(name));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let [a, b] = [&one, &two].map(|at| engine.add_project(at).unwrap().id);
        let chat = engine
            .create_thread(&a, "t", Isolation::ProjectRoot)
            .unwrap();
        let demo = |agents: Vec<AgentChoice>| {
            agents
                .into_iter()
                .find(|x| x.provider == "perihelion-demo")
                .unwrap()
        };
        let choice = demo(engine.workspace_agents());

        engine
            .set_project_agent(&a, "perihelion-demo", false)
            .unwrap();
        let refused = engine.begin_turn(&chat.id, &choice, "no", false);
        assert!(refused.unwrap_err().to_string().contains("turned off"));
        assert!(engine.providers_off(&b).unwrap().is_empty());
        engine
            .set_project_agent(&a, "perihelion-demo", true)
            .unwrap();
        assert!(engine.providers_off(&a).unwrap().is_empty());
        assert!(engine.project_agents_on(&a).is_empty());

        // Off in Settings, on in one project.
        engine.set_instance_enabled("codex", false).unwrap();
        let codex =
            |agents: Vec<AgentChoice>| agents.into_iter().find(|x| x.provider == "codex").unwrap();
        engine.set_project_agent(&a, "codex", true).unwrap();
        assert!(codex(engine.agents_in(&a)).enabled);
        assert!(!codex(engine.agents_in(&b)).enabled);
        assert!(!codex(engine.workspace_agents()).enabled);
        // Another project's chat is refused, even with the choice of this one.
        let other = engine
            .create_thread(&b, "t", Isolation::ProjectRoot)
            .unwrap();
        let on_here = codex(engine.agents_in(&a));
        engine.check_agent_on(&chat.id, &on_here).unwrap();
        let refused = engine.begin_turn(&other.id, &on_here, "no", false);
        assert!(refused.unwrap_err().to_string().contains("is disabled"));
        // And a list that already turned it on is put right for that project.
        assert!(!codex(engine.agents_for(&b, engine.agents_in(&a))).enabled);
        engine.set_project_agent(&a, "codex", false).unwrap();
        assert!(!codex(engine.agents_in(&a)).enabled);
    }

    #[test]
    fn a_projects_new_server_is_not_off_because_a_global_one_of_that_name_was() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(dir.path()).unwrap().id;
        let mut own = engine.project_defaults(&id).unwrap();
        own.mcp_enabled.insert("tracker".into(), false);
        engine.save_project_defaults(&id, &own).unwrap();
        engine
            .save_mcp_server(McpServerConfig {
                name: "tracker".into(),
                command: "tool".into(),
                enabled: true,
                project: Some(id.to_string()),
                ..McpServerConfig::default()
            })
            .unwrap();
        assert!(engine.mcp_servers_of(&id)[0].enabled);
    }
}
