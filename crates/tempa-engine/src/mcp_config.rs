//! The user's MCP servers: saving them, and turning them into what an agent
//! session is given.

use tempa_acp::McpServerSpec;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::secrets::{EnvVar, VarKind};
use crate::settings::{AppSettings, McpServerConfig};

fn env_scope(id: &str) -> String {
    format!("mcp/{id}/env")
}

fn header_scope(id: &str) -> String {
    format!("mcp/{id}/header")
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `value` only points at an environment variable, alone or after an
/// auth scheme, so it holds no secret of its own.
pub(crate) fn is_reference(value: &str) -> bool {
    let rest = ["Bearer ", "Basic ", "Token "]
        .iter()
        .find_map(|scheme| value.strip_prefix(scheme))
        .unwrap_or(value);
    rest.strip_prefix("${")
        .and_then(|r| r.strip_suffix('}'))
        .is_some_and(|inner| {
            let inner = inner.strip_prefix("env:").unwrap_or(inner);
            // A fallback could itself be the secret; only an empty one is safe.
            is_name(inner.strip_suffix(":-").unwrap_or(inner))
        })
}

/// `text` with `${NAME}`, `${NAME:-default}` and `${env:NAME}` filled in.
/// The error is the first name that is not set and has no default.
fn expand(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> std::result::Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[at..]);
            return Ok(out);
        };
        let inner = &after[..end];
        let inner = inner.strip_prefix("env:").unwrap_or(inner);
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        if is_name(name) {
            match lookup(name).filter(|v| !v.is_empty()) {
                Some(value) => out.push_str(&value),
                None => out.push_str(default.ok_or_else(|| name.to_owned())?),
            }
        } else {
            // Not a reference (a shell snippet, say): leave it as written.
            out.push_str(&rest[at..at + 3 + end]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The variable as the app or the user's login shell has it.
fn environment(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| tempa_acp::login_var(name))
}

/// What the enabled servers come to for one session.
#[derive(Default)]
pub struct McpLaunch {
    pub servers: Vec<McpServerSpec>,
    /// Why a server was left out, in words for the user.
    pub problems: Vec<String>,
}

impl Engine {
    /// Adds `server`, or replaces the one with its id. Sensitive values and
    /// header values that are not plain references go to the secret store.
    pub fn save_mcp_server(&self, mut server: McpServerConfig) -> Result<AppSettings> {
        server.name = server.name.trim().to_owned();
        server.command = server.command.trim().to_owned();
        server.url = server.url.trim().to_owned();
        if server.name.is_empty() {
            return Err(Error::Invalid("Enter a server name.".into()));
        }
        if server.url.is_empty() {
            if server.command.is_empty() {
                return Err(Error::Invalid("Enter a command or a URL.".into()));
            }
            server.headers.clear();
        } else {
            if !(server.url.starts_with("http://") || server.url.starts_with("https://")) {
                return Err(Error::Invalid(
                    "The URL must start with http:// or https://.".into(),
                ));
            }
            server.command.clear();
            server.args.clear();
            server.env.clear();
        }
        for var in &mut server.env {
            var.sensitive &= !is_reference(&var.value);
        }
        for header in &mut server.headers {
            header.sensitive = !is_reference(&header.value);
        }

        let mut settings = self.settings()?;
        let old = settings.mcp_servers.iter().find(|m| m.id == server.id);
        let old_env = old.map(|m| m.env.clone()).unwrap_or_default();
        let old_headers = old.map(|m| m.headers.clone()).unwrap_or_default();
        let (env_scope, header_scope) = (env_scope(&server.id), header_scope(&server.id));
        server.env = self.store_vars(&env_scope, VarKind::Env, &old_env, server.env)?;
        server.headers =
            self.store_vars(&header_scope, VarKind::Header, &old_headers, server.headers)?;
        let (new_env, new_headers) = (server.env.clone(), server.headers.clone());
        settings.mcp_servers.retain(|m| m.id != server.id);
        settings.mcp_servers.push(server);
        self.save_settings(&settings)?;
        self.drop_secrets(&env_scope, &old_env, &new_env);
        self.drop_secrets(&header_scope, &old_headers, &new_headers);
        Ok(settings)
    }

    /// Removes the server and its saved secrets.
    pub fn remove_mcp_server(&self, id: &str) -> Result<AppSettings> {
        let mut settings = self.settings()?;
        let old = settings.mcp_servers.iter().find(|m| m.id == id).cloned();
        settings.mcp_servers.retain(|m| m.id != id);
        self.save_settings(&settings)?;
        if let Some(old) = old {
            self.drop_secrets(&env_scope(id), &old.env, &[]);
            self.drop_secrets(&header_scope(id), &old.headers, &[]);
        }
        Ok(settings)
    }

    fn mcp_spec(
        &self,
        server: &McpServerConfig,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> std::result::Result<McpServerSpec, String> {
        let fill = |text: &str| {
            expand(text, lookup).map_err(|name| format!("environment variable {name} is not set"))
        };
        let pairs = |scope: String, vars: &[EnvVar]| {
            self.load_vars(&scope, vars)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|(name, value)| Ok((name, fill(&value)?)))
                .collect::<std::result::Result<Vec<_>, String>>()
        };
        Ok(McpServerSpec {
            name: server.name.clone(),
            command: fill(&server.command)?,
            args: server
                .args
                .iter()
                .map(|a| fill(a))
                .collect::<std::result::Result<_, _>>()?,
            env: pairs(env_scope(&server.id), &server.env)?,
            url: fill(&server.url)?,
            sse: server.sse,
            headers: pairs(header_scope(&server.id), &server.headers)?,
        })
    }

    fn mcp_launch_with(&self, lookup: &dyn Fn(&str) -> Option<String>) -> McpLaunch {
        let Ok(settings) = self.settings() else {
            return McpLaunch::default();
        };
        let mut launch = McpLaunch::default();
        for server in settings.mcp_servers.iter().filter(|m| m.enabled) {
            match self.mcp_spec(server, lookup) {
                Ok(spec) => launch.servers.push(spec),
                Err(why) => launch
                    .problems
                    .push(format!("MCP server {} was left out: {why}.", server.name)),
            }
        }
        if settings.share_chats_with_agents || settings.agents_manage_chats {
            launch.servers.extend(self.builtin_mcp());
        }
        launch
    }

    /// The enabled MCP servers for a new session, with `${NAME}` references
    /// and secrets filled in. Reads the Keychain and may start the login
    /// shell, so call it off the UI thread; never save or log the result.
    pub fn mcp_launch(&self) -> McpLaunch {
        self.mcp_launch_with(&environment)
    }

    /// [`Engine::mcp_launch`] without the reasons for what was left out.
    pub fn enabled_mcp_specs(&self) -> Vec<McpServerSpec> {
        let launch = self.mcp_launch();
        for problem in &launch.problems {
            log::warn!("{problem}");
        }
        launch.servers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str, value: &str, sensitive: bool) -> EnvVar {
        EnvVar {
            name: name.into(),
            value: value.into(),
            sensitive,
        }
    }

    fn server(id: &str) -> McpServerConfig {
        McpServerConfig {
            id: id.into(),
            name: id.into(),
            enabled: true,
            ..McpServerConfig::default()
        }
    }

    fn lookup(name: &str) -> Option<String> {
        (name == "TOKEN").then(|| "t0ken".to_owned())
    }

    #[test]
    fn references_are_filled_in_or_name_what_is_missing() {
        assert_eq!(
            expand("a ${TOKEN} ${env:TOKEN} ${NO:-d} ${x y} ${", &lookup).unwrap(),
            "a t0ken t0ken d ${x y} ${"
        );
        assert_eq!(expand("${MISSING}", &lookup).unwrap_err(), "MISSING");
        assert!(is_reference("Bearer ${TOKEN}") && is_reference("${env:A:-}"));
        for secret in ["sk-1", "${A:-sk-1}", "x${A}", "Bearer abc"] {
            assert!(!is_reference(secret), "{secret}");
        }
    }

    #[test]
    fn a_url_server_keeps_header_secrets_out_of_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut web = server("web");
        web.url = "https://example.test/mcp".into();
        web.headers = vec![
            var("Authorization", "Bearer very-secret", false),
            var("X-Ref", "${TOKEN}", true),
        ];
        engine.save_mcp_server(web).unwrap();
        let saved = engine.store().get_setting("app_settings").unwrap().unwrap();
        assert!(!saved.contains("very-secret"), "{saved}");
        assert!(saved.contains("${TOKEN}"));

        let launch = engine.mcp_launch_with(&lookup);
        assert!(launch.problems.is_empty());
        assert_eq!(
            launch.servers[0].headers,
            [
                ("Authorization".to_owned(), "Bearer very-secret".to_owned()),
                ("X-Ref".to_owned(), "t0ken".to_owned()),
            ]
        );
        assert!(!format!("{:?}", launch.servers).contains("very-secret"));

        let kept = engine.settings().unwrap().mcp_servers[0].headers.clone();
        engine.remove_mcp_server("web").unwrap();
        assert!(engine.load_vars("mcp/web/header", &kept).is_err());
    }

    #[test]
    fn a_server_naming_an_unset_variable_is_left_out_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut broken = server("broken");
        broken.command = "run".into();
        broken.args = vec!["--key=${NOPE}".into()];
        let mut fine = server("fine");
        fine.command = "${TOKEN}".into();
        fine.env = vec![var("K", "${TOKEN}", true)];
        let mut off = server("off");
        off.command = "${NOPE}".into();
        off.enabled = false;
        for s in [broken, fine, off] {
            engine.save_mcp_server(s).unwrap();
        }
        let launch = engine.mcp_launch_with(&lookup);
        assert_eq!(launch.servers.len(), 1);
        assert_eq!(launch.servers[0].command, "t0ken");
        assert_eq!(launch.servers[0].env[0].1, "t0ken");
        assert_eq!(
            launch.problems,
            ["MCP server broken was left out: environment variable NOPE is not set."]
        );
    }

    #[test]
    fn saving_refuses_a_server_that_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert!(engine.save_mcp_server(server("a")).is_err());
        let mut bad = server("a");
        bad.url = "file:///etc".into();
        assert!(engine.save_mcp_server(bad).is_err());
        let mut inject = server("a");
        inject.url = "http://h".into();
        inject.headers = vec![var("X", "a\r\nY: b", false)];
        assert!(engine.save_mcp_server(inject).is_err());
        assert!(engine.settings().unwrap().mcp_servers.is_empty());
    }
}
