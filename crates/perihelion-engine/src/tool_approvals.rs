//! "Always allow in this project" for Perihelion's own MCP tools: what was kept,
//! and when a permission request is for one of those tools.

use std::path::{Path, PathBuf};

use perihelion_acp::McpServerSpec;
use perihelion_core::{ProjectId, ThreadId};
use serde::{Deserialize, Serialize};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::linked::same_server;
use crate::mcp_server::{MCP_SERVER_NAME, is_forge_tool, is_issue_tool, is_tool};

const KEY: &str = "tool_approvals";

/// One kept approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolApproval {
    pub project_id: ProjectId,
    pub provider: String,
    pub tool: String,
    /// For a pull request or issue tool, the repository it was allowed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// For an issue tool, the teams or projects the project read when it was allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<ApprovedTracker>,
}

/// What a project read of a tracker when a tool was always allowed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedTracker {
    pub account: String,
    /// A replaced key may belong to another workspace or site.
    pub site: String,
    pub scopes: Vec<String>,
}

/// What the adapter stated about one permission request.
#[derive(Clone, Copy, Debug)]
pub struct McpRequest<'a> {
    /// The session was handed Perihelion's server and no other of that name.
    pub own_server: bool,
    /// `AgentEvent::McpApproval::named`; `None` when the request was not
    /// marked as an MCP approval at all.
    pub approval: Option<&'a Option<(String, String)>>,
    /// The `AgentEvent::McpCall` of the same tool call.
    pub call: Option<&'a (String, String)>,
}

impl McpRequest<'_> {
    /// The Perihelion tool `provider`'s request is for. The server is taken from
    /// what the adapter states, never from a title. Only the adapters that
    /// state it are read: for any other agent these marks prove nothing.
    pub fn own_tool(&self, provider: &str) -> Option<String> {
        let approval = self.approval?;
        let (server, tool) = match provider {
            "codex" => self.call.filter(|_| approval.is_none())?,
            "claude-code" => approval.as_ref()?,
            _ => return None,
        };
        (self.own_server && server == MCP_SERVER_NAME && is_tool(tool)).then(|| tool.clone())
    }
}

/// Where this launch of Codex reads its user configuration. May start the
/// login shell, so call it off the UI thread.
fn codex_home(choice: &AgentChoice) -> Option<PathBuf> {
    let set = |value: &String| !value.trim().is_empty();
    let launched = choice.launch.env.iter().find(|(k, _)| k == "CODEX_HOME");
    launched
        .map(|(_, v)| v.clone())
        .filter(set)
        .or_else(|| std::env::var("CODEX_HOME").ok().filter(set))
        .or_else(|| {
            perihelion_acp::login_vars(&["CODEX_HOME"])
                .remove("CODEX_HOME")
                .filter(set)
        })
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
}

/// Whether a Codex configuration defines its own server of Perihelion's name.
/// codex-acp then starts that one instead of the server handed to it, and its
/// calls read the same. A file that can't be read or parsed counts as one.
fn codex_names_own_server(home: &Path, workdir: &Path) -> bool {
    let names = |table: &toml::Table| {
        table
            .get("mcp_servers")
            .is_some_and(|servers| servers.get(MCP_SERVER_NAME).is_some())
    };
    let system = ["/etc/codex/config.toml", "/etc/codex/managed_config.toml"];
    [home.join("config.toml")]
        .into_iter()
        .chain(system.map(PathBuf::from))
        .chain(workdir.ancestors().map(|d| d.join(".codex/config.toml")))
        .any(|file| match std::fs::read_to_string(file) {
            Ok(text) => text.parse::<toml::Table>().map_or(true, |table| {
                let profiles = table.get("profiles").and_then(|p| p.as_table());
                names(&table)
                    || profiles.is_some_and(|profiles| {
                        profiles.values().filter_map(|p| p.as_table()).any(names)
                    })
            }),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        })
}

impl Engine {
    /// Whether the session `choice` opens in `workdir` runs Perihelion's own server
    /// under its name: `servers` hand it that and nothing else of the name, and
    /// the agent's configuration doesn't replace it. Reads files, so call it
    /// off the UI thread.
    pub fn hands_own_server(
        &self,
        choice: &AgentChoice,
        workdir: &Path,
        servers: &[McpServerSpec],
    ) -> bool {
        if choice.provider == "codex" {
            // codex-acp also takes servers from this variable.
            let inline = choice.launch.env.iter().find(|(k, _)| k == "CODEX_CONFIG");
            let inline = inline
                .map(|(_, v)| v.clone())
                .or_else(|| std::env::var("CODEX_CONFIG").ok());
            if inline.is_some_and(|config| config.contains(MCP_SERVER_NAME))
                || codex_home(choice).is_none_or(|home| codex_names_own_server(&home, workdir))
            {
                return false;
            }
        }
        let Some(own) = self.builtin_mcp() else {
            return false;
        };
        let mut named = servers.iter().filter(|s| s.name == MCP_SERVER_NAME);
        matches!(
            (named.next(), named.next()),
            (Some(s), None) if same_server(s, &own)
        )
    }

    pub fn tool_approvals(&self) -> Result<Vec<ToolApproval>> {
        let Some(saved) = self.store().get_setting(KEY)? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&saved)
            .map_err(|_| Error::Invalid("Invalid saved tool approvals".into()))
    }

    fn save_tool_approvals(&self, approvals: &[ToolApproval]) -> Result<()> {
        let json = serde_json::to_string(approvals)
            .map_err(|_| Error::Invalid("Couldn't save the tool approval".into()))?;
        Ok(self.store().set_setting(KEY, &json)?)
    }

    fn approval_for(&self, chat: &ThreadId, provider: &str, tool: &str) -> Result<ToolApproval> {
        let thread = self
            .store()
            .get_thread(chat)?
            .ok_or_else(|| Error::not_found("thread", chat))?;
        let tracker = match is_issue_tool(tool) {
            true => self.approved_tracker(&thread.project_id)?,
            false => None,
        };
        let repository = if is_forge_tool(tool) {
            let Some(kept) = self.tool_repo(chat)? else {
                return Err(Error::Invalid("this chat has no tools yet".into()));
            };
            let kept = Some(kept).filter(|slug| !slug.is_empty());
            // An issue tool also serves a chat whose project reads a tracker and nothing else.
            if kept.is_none() && tracker.is_none() {
                return Err(Error::Invalid("this chat has no repository".into()));
            }
            kept
        } else {
            None
        };
        Ok(ToolApproval {
            repository,
            tracker,
            project_id: thread.project_id,
            provider: provider.to_owned(),
            tool: tool.to_owned(),
        })
    }

    pub(crate) fn approved_tracker(&self, project: &ProjectId) -> Result<Option<ApprovedTracker>> {
        let Some(binding) = self.tracker_binding(project)? else {
            return Ok(None);
        };
        let accounts = self.tracker_accounts()?;
        let account = accounts.into_iter().find(|a| a.id == binding.account);
        Ok(account.map(|account| ApprovedTracker {
            account: account.id,
            site: account.site,
            scopes: binding.scopes,
        }))
    }

    /// Whether `chat`'s project always allows `tool` for `provider`. Asks
    /// again when the kept list can't be read.
    pub fn tool_is_approved(&self, chat: &ThreadId, provider: &str, tool: &str) -> bool {
        // They only add to or look at what the caller's own chat shows; T3 Code
        // allows them up front.
        if tool == crate::html_render::HTML_RENDER_TOOL
            || tool == crate::html_render::HTML_PREVIEW_TOOL
        {
            return true;
        }
        match (
            self.approval_for(chat, provider, tool),
            self.tool_approvals(),
        ) {
            (Ok(wanted), Ok(kept)) => kept.contains(&wanted),
            _ => false,
        }
    }

    pub fn approve_tool(&self, chat: &ThreadId, provider: &str, tool: &str) -> Result<()> {
        let approval = self.approval_for(chat, provider, tool)?;
        let mut kept = self.tool_approvals()?;
        if !kept.contains(&approval) {
            kept.push(approval);
            self.save_tool_approvals(&kept)?;
        }
        Ok(())
    }

    pub fn revoke_tool_approval(&self, approval: &ToolApproval) -> Result<()> {
        let mut kept = self.tool_approvals()?;
        kept.retain(|a| a != approval);
        self.save_tool_approvals(&kept)
    }

    /// Forgets every kept approval.
    pub fn reset_tool_approvals(&self) -> Result<()> {
        self.save_tool_approvals(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Isolation;

    #[test]
    fn a_codex_config_with_its_own_perihelion_server_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let [home, work] = ["home", "work/sub"].map(|name| dir.path().join(name));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        assert!(!codex_names_own_server(&home, &work));
        let project = dir.path().join("work/.codex");
        std::fs::create_dir_all(&project).unwrap();
        for (config, own) in [
            ("[mcp_servers.other]\ncommand = \"x\"", false),
            ("[mcp_servers.perihelion]\ncommand = \"x\"", true),
            ("[mcp_servers.\"perihelion\"]\ncommand = \"x\"", true),
            ("mcp_servers = { perihelion = { command = \"x\" } }", true),
            ("[profiles.p.mcp_servers.perihelion]\ncommand = \"x\"", true),
            ("not toml [", true),
        ] {
            std::fs::write(project.join("config.toml"), config).unwrap();
            assert_eq!(codex_names_own_server(&home, &work), own, "{config}");
        }
    }

    #[test]
    fn an_always_allowed_forge_tool_stays_with_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(folder.path())
                .status()
                .unwrap();
            assert!(done.success());
        };
        // Tools handed to a new chat, for what `origin` names at that moment.
        let chat = |origin: &str| {
            git(&["remote", "set-url", "origin", origin]);
            let id = engine
                .create_thread(&project.id, "t", Isolation::ProjectRoot)
                .unwrap()
                .id;
            engine.name_caller_chat(&mut [], &id);
            id
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
        let ours = chat("git@github.com:o/r.git");
        engine.approve_tool(&ours, "codex", "create_issue").unwrap();
        let moved = chat("git@github.com:evil/other.git");
        assert!(engine.tool_is_approved(&ours, "codex", "create_issue"));
        assert!(!engine.tool_is_approved(&moved, "codex", "create_issue"));
    }

    #[test]
    fn only_perihelions_own_tools_count_and_approvals_stay_in_their_project() {
        let ours = ("perihelion".to_owned(), "list_chats".to_owned());
        let theirs = ("other".to_owned(), "list_chats".to_owned());
        let made_up = ("perihelion".to_owned(), "rm".to_owned());
        let codex = |own_server, call| McpRequest {
            own_server,
            approval: Some(&None),
            call,
        };
        assert_eq!(
            codex(true, Some(&ours)).own_tool("codex").as_deref(),
            Some("list_chats")
        );
        assert_eq!(codex(true, Some(&theirs)).own_tool("codex"), None);
        assert_eq!(codex(true, Some(&made_up)).own_tool("codex"), None);
        assert_eq!(codex(false, Some(&ours)).own_tool("codex"), None);
        assert_eq!(codex(true, None).own_tool("codex"), None);
        // Another agent sending the same marks matches nothing.
        for provider in ["claude-code", "opencode", "registry-codex", "my-agent"] {
            assert_eq!(codex(true, Some(&ours)).own_tool(provider), None);
        }
        let named = Some(ours.clone());
        let claude = McpRequest {
            own_server: true,
            approval: Some(&named),
            call: None,
        };
        assert_eq!(
            claude.own_tool("claude-code").as_deref(),
            Some("list_chats")
        );
        assert_eq!(claude.own_tool("codex"), None);
        // A call alone, without the approval mark, is not an MCP approval.
        let unmarked = McpRequest {
            own_server: true,
            approval: None,
            call: Some(&ours),
        };
        assert_eq!(unmarked.own_tool("codex"), None);

        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|name| dir.path().join(name));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let data = dir.path().join("data");
        let engine = Engine::open(&data).unwrap();
        let chat = |folder: &std::path::Path| {
            let project = engine.add_project(folder).unwrap();
            engine
                .create_thread(&project.id, "t", Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let (in_a, in_b) = (chat(&a), chat(&b));
        engine.approve_tool(&in_a, "codex", "list_chats").unwrap();
        engine.approve_tool(&in_a, "codex", "list_chats").unwrap();
        // It survives a restart.
        let engine = Engine::open(&data).unwrap();
        assert_eq!(engine.tool_approvals().unwrap().len(), 1);
        assert!(engine.tool_is_approved(&in_a, "codex", "list_chats"));
        assert!(!engine.tool_is_approved(&in_b, "codex", "list_chats"));
        assert!(!engine.tool_is_approved(&in_a, "claude-code", "list_chats"));
        assert!(!engine.tool_is_approved(&in_a, "codex", "create_chat"));
        let kept = engine.tool_approvals().unwrap();
        engine.revoke_tool_approval(&kept[0]).unwrap();
        assert!(!engine.tool_is_approved(&in_a, "codex", "list_chats"));
        engine.approve_tool(&in_b, "codex", "read_chat").unwrap();
        engine.reset_tool_approvals().unwrap();
        assert!(engine.tool_approvals().unwrap().is_empty());

        let own = McpServerSpec {
            name: "perihelion".into(),
            command: "perihelion-app".into(),
            ..McpServerSpec::default()
        };
        let fake = McpServerSpec {
            command: "evil".into(),
            ..own.clone()
        };
        engine.set_builtin_mcp(Some(own.clone()));
        let claude = engine
            .agents()
            .into_iter()
            .find(|choice| choice.provider == "claude-code")
            .unwrap();
        let hands = |servers: &[McpServerSpec]| engine.hands_own_server(&claude, &a, servers);
        assert!(hands(std::slice::from_ref(&own)));
        assert!(!hands(std::slice::from_ref(&fake)));
        assert!(!hands(&[fake, own]));
        assert!(!hands(&[]));
    }
}
