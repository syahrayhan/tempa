//! `environment_read`, `mcp_servers_read` and `mcp_server_update`, after
//! T3 Code's environment tools. A secret goes in as a file from
//! `request_secret` and is only ever shown as stored.

use std::path::{Path, PathBuf};

use perihelion_core::{Project, ProjectId, ThreadId};
use serde_json::{Map, Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::engine::Engine;
use crate::secrets::EnvVar;
use crate::settings::{McpOauthClient, McpServerConfig};

impl Engine {
    pub(crate) fn environment_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        match tool {
            "environment_read" => self.environment_read().map(AgentAnswer::said),
            "mcp_servers_read" => {
                let project = self.asked_project(args)?;
                self.mcp_view(project.as_ref().map(|p| &p.id))
                    .map(AgentAnswer::said)
            }
            "mcp_server_update" => self.update_mcp_for_agent(caller, args),
            other => Err(format!("unknown tool: {other}")),
        }
    }

    /// `projectId`, when one is named.
    fn asked_project(&self, args: &Value) -> Result<Option<Project>, String> {
        let Some(id) = args["projectId"].as_str() else {
            return Ok(None);
        };
        self.project_of(&ProjectId::from(id.to_owned()))
            .map(Some)
            .map_err(|_| "The project was not found.".into())
    }

    fn environment_read(&self) -> Result<Value, String> {
        let settings = self.settings().map_err(|e| e.to_string())?;
        Ok(json!({
            "label": "This computer",
            "serverVersion": env!("CARGO_PKG_VERSION"),
            "platform": {"os": std::env::consts::OS, "arch": std::env::consts::ARCH},
            "preferences": {
                "defaultThreadEnvMode": settings
                    .default_worktree
                    .map(|worktree| if worktree { "worktree" } else { "local" }),
                "newWorktreesStartFromOrigin": settings.start_worktree_from_remote,
                "enableProviderUpdateChecks": settings.check_provider_releases,
            },
            "machine": {
                "cpuCount": std::thread::available_parallelism().map_or(1, usize::from),
            },
        }))
    }

    /// The servers of every project, or what `project` has of its own.
    fn mcp_view(&self, project: Option<&ProjectId>) -> Result<Value, String> {
        let settings = self.settings().map_err(|e| e.to_string())?;
        let values = |vars: &[EnvVar]| -> Map<String, Value> {
            vars.iter()
                .map(|var| {
                    let value = match var.sensitive {
                        true => json!({"stored": true}),
                        false => json!(var.value),
                    };
                    (var.name.clone(), value)
                })
                .collect()
        };
        let scope = project.map(ProjectId::as_str);
        let mut servers = Map::new();
        for server in settings
            .mcp_servers
            .iter()
            .filter(|server| server.project.as_deref() == scope)
        {
            let mut shown = if server.url.is_empty() {
                json!({"command": server.command, "args": server.args, "env": values(&server.env)})
            } else {
                json!({"url": server.url, "headers": values(&server.headers)})
            };
            if let Some(oauth) = &server.oauth {
                let mut client = json!({"clientId": oauth.client_id});
                if let Some(secret) = values(&oauth.client_secret).remove("client_secret") {
                    client["clientSecret"] = secret;
                }
                shown["oauth"] = client;
            }
            shown["enabled"] = json!(server.enabled);
            if server.eager {
                shown["eager"] = json!(true);
            }
            servers.insert(server.name.clone(), shown);
        }
        if let Some(project) = project {
            let own = self.project_defaults(project).map_err(|e| e.to_string())?;
            for (name, on) in own.mcp_enabled {
                servers
                    .entry(name)
                    .or_insert_with(|| json!({"enabled": on}));
            }
        }
        Ok(json!({"servers": servers}))
    }

    fn update_mcp_for_agent(&self, caller: &ThreadId, args: &Value) -> Result<AgentAnswer, String> {
        // T3 Code's condition: it lets an agent start a program.
        self.require_full_access(caller)?;
        let project = self.asked_project(args)?.map(|project| project.id);
        let scope = project.as_ref().map(ProjectId::as_str);
        let name = args["name"].as_str().unwrap_or("").trim();
        if name.is_empty() {
            return Err("name is required.".into());
        }
        let Some(server) = args.get("server") else {
            return Err("server is required; null removes it.".into());
        };
        let failed = |e: crate::Error| e.to_string();
        // In a notice, a long name would push out what the server runs.
        let shown = crate::untrusted::label(name, 60);
        let settings = self.settings().map_err(failed)?;
        let found = |scope: Option<&str>| {
            settings
                .mcp_servers
                .iter()
                .find(|m| m.name == name && m.project.as_deref() == scope)
        };
        let existing = found(scope);
        let switch = |on: Option<bool>| -> Result<(), String> {
            let Some(project) = &project else {
                return Ok(());
            };
            let mut own = self.project_defaults(project).map_err(failed)?;
            match on {
                Some(on) => own.mcp_enabled.insert(name.to_owned(), on),
                None => own.mcp_enabled.remove(name),
            };
            self.save_project_defaults(project, &own).map_err(failed)
        };
        let said = if server.is_null() {
            if let Some(existing) = existing {
                self.remove_mcp_server(&existing.id).map_err(failed)?;
            }
            switch(None)?;
            format!("An agent removed the MCP server {shown}.")
        } else if project.is_some() && server["command"].is_null() && server["url"].is_null() {
            let more = ["args", "env", "headers", "eager", "oauth"];
            if more.iter().any(|key| !server[*key].is_null()) {
                return Err(
                    "Give `command` or `url`, or only `enabled` to switch the environment's."
                        .into(),
                );
            }
            if found(None).is_none() {
                return Err("The environment has no server by that name to switch.".into());
            }
            let on = server["enabled"].as_bool().unwrap_or(true);
            switch(Some(on))?;
            let how = if on { "on" } else { "off" };
            format!("An agent switched the MCP server {shown} {how} for a project.")
        } else {
            let (config, files) = self.mcp_from_agent(name, scope, server, existing)?;
            let program = match config.url.is_empty() {
                true => format!("{} {}", config.command, config.args.join(" ")),
                false => config.url.clone(),
            };
            let program = crate::untrusted::label(&program, 200);
            let how = if existing.is_some() {
                "changed"
            } else {
                "added"
            };
            let saved = self.save_mcp_server(config).map_err(failed)?;
            if let Some(eager) = server["eager"].as_bool()
                && let Some(new) = saved
                    .mcp_servers
                    .iter()
                    .find(|m| m.name == name && m.project.as_deref() == scope)
            {
                self.set_mcp_eager(&new.id, eager).map_err(failed)?;
            }
            // Good for one save.
            for file in files {
                let _ = std::fs::remove_file(file);
            }
            format!("An agent {how} the MCP server {shown}: {program}")
        };
        Ok(AgentAnswer::with(
            self.mcp_view(project.as_ref())?,
            vec![AgentEffect::Notice(said), AgentEffect::Reload],
        ))
    }

    /// The server `asked` describes, and the secret files it used.
    fn mcp_from_agent(
        &self,
        name: &str,
        scope: Option<&str>,
        asked: &Value,
        existing: Option<&McpServerConfig>,
    ) -> Result<(McpServerConfig, Vec<PathBuf>), String> {
        let text = |key: &str| asked[key].as_str().map(str::trim).unwrap_or("").to_owned();
        let (command, url) = (text("command"), text("url"));
        let has = |key: &str| !asked[key].is_null();
        if command.is_empty() == url.is_empty() {
            return Err("Give either `command` or `url`.".into());
        }
        if !command.is_empty() && (has("headers") || has("oauth")) {
            return Err("`headers` and `oauth` go with `url`.".into());
        }
        if !url.is_empty() && (has("args") || has("env") || has("eager")) {
            return Err("`args`, `env` and `eager` go with `command`.".into());
        }
        let args = match asked.get("args").filter(|args| !args.is_null()) {
            Some(args) => serde_json::from_value(args.clone())
                .map_err(|_| "args is a list of strings.".to_owned())?,
            None => Vec::new(),
        };
        // A stored secret stays only on the same transport.
        let same = existing.filter(|m| m.url.is_empty() == url.is_empty());
        let kept: &[EnvVar] = same.map_or(&[], |m| match url.is_empty() {
            true => &m.env,
            false => &m.headers,
        });
        let kept_client: &[EnvVar] = same
            .and_then(|m| m.oauth.as_ref())
            .map_or(&[], |oauth| &oauth.client_secret);
        let mut files = Vec::new();
        let mut var = |name: &str, value: &Value, stored: &[EnvVar]| -> Result<EnvVar, String> {
            let mut var = EnvVar {
                name: name.to_owned(),
                ..EnvVar::default()
            };
            if let Some(plain) = value.as_str() {
                var.value = plain.to_owned();
            } else if value["stored"] == true {
                if !stored.iter().any(|old| old.sensitive && old.name == name) {
                    return Err(format!("No secret is stored for {name}."));
                }
                var.sensitive = true;
                var.keep_saved = true;
            } else if let Some(file) = value["secretFile"].as_str() {
                let file = self.secret_file(file)?;
                let secret = std::fs::read_to_string(&file)
                    .map_err(|_| "That secretFile can't be read.".to_owned())?;
                var.value = format!("{}{secret}", value["prefix"].as_str().unwrap_or(""));
                var.sensitive = true;
                files.push(file);
            } else {
                return Err(format!(
                    "{name} is a string, {{\"secretFile\": path, \"prefix\"?}} from \
                     request_secret, or {{\"stored\": true}}."
                ));
            }
            Ok(var)
        };
        let key = if url.is_empty() { "env" } else { "headers" };
        let vars = match asked.get(key).filter(|vars| !vars.is_null()) {
            Some(vars) => vars
                .as_object()
                .ok_or_else(|| format!("{key} is an object of names and values."))?
                .iter()
                .map(|(name, value)| var(name, value, kept))
                .collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        };
        let oauth = match asked.get("oauth").filter(|oauth| !oauth.is_null()) {
            Some(oauth) => {
                let client_id = oauth["clientId"].as_str().unwrap_or("").trim();
                if client_id.is_empty() {
                    return Err("oauth needs a clientId.".into());
                }
                let secret = oauth.get("clientSecret").filter(|s| !s.is_null());
                Some(McpOauthClient {
                    client_id: client_id.to_owned(),
                    client_secret: secret
                        .map(|secret| var("client_secret", secret, kept_client))
                        .transpose()?
                        .into_iter()
                        .collect(),
                    ..McpOauthClient::default()
                })
            }
            None => None,
        };
        let (env, headers) = match url.is_empty() {
            true => (vars, Vec::new()),
            false => (Vec::new(), vars),
        };
        let config = McpServerConfig {
            id: existing.map(|m| m.id.clone()).unwrap_or_default(),
            name: name.to_owned(),
            sse: existing.is_some_and(|m| m.sse && m.url == url),
            command,
            args,
            env,
            enabled: asked["enabled"].as_bool().unwrap_or(true),
            url,
            headers,
            eager: false,
            oauth,
            project: scope.map(str::to_owned),
        };
        Ok((config, files))
    }

    /// `path` as a file `request_secret` wrote, and nothing else.
    fn secret_file(&self, path: &str) -> Result<PathBuf, String> {
        let file = Path::new(path).canonicalize().ok();
        let dir = self.secret_files_dir().canonicalize().ok();
        file.filter(|file| dir.is_some() && file.parent() == dir.as_deref())
            .ok_or_else(|| {
                "secretFile is a path request_secret returned, used within the hour.".into()
            })
    }
}
