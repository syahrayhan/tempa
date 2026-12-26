//! The user's MCP servers: saving them, and turning them into what an agent
//! session is given.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use perihelion_acp::McpServerSpec;
use perihelion_core::{ProjectId, ThreadId};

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

pub(crate) fn oauth_scope(id: &str) -> String {
    format!("mcp/{id}/oauth")
}

/// A saved value with its `${NAME}` references filled in.
pub(crate) fn fill_from_environment(value: &str) -> std::result::Result<String, String> {
    let mut names = BTreeSet::new();
    referenced(
        &McpServerSpec {
            command: value.to_owned(),
            ..McpServerSpec::default()
        },
        &mut names,
    );
    let values = environment(&names);
    expand(value, &|name| values.get(name).cloned())
        .map_err(|name| format!("environment variable {name} is not set"))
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

/// Perihelion's own server is told apart by its name in approvals and in the
/// tools an agent lists, so no server of the user's takes it, in any letters.
fn is_reserved_name(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(crate::MCP_SERVER_NAME)
}

fn reserved(name: &str) -> String {
    format!("The name {name} is Perihelion's own. Rename the server.")
}

/// The saved server that saving one called `name` replaces.
pub fn replaced_by<'a>(
    servers: &'a [McpServerConfig],
    name: &str,
    project: Option<&str>,
) -> Option<&'a McpServerConfig> {
    let name = name.trim();
    servers
        .iter()
        .find(|m| m.name == name && m.project.as_deref() == project)
}

/// An id not in `taken`, readable where the name allows.
pub(crate) fn new_id(taken: &[&str], prefix: &str, unnamed: &str, name: &str) -> String {
    let slug = name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = match slug.as_str() {
        "" => format!("{prefix}-{unnamed}"),
        slug => format!("{prefix}-{slug}"),
    };
    std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|id| !taken.contains(&id.as_str()))
        .unwrap_or(base)
}

/// The variables as the app or the user's login shell has them. The shell is
/// started once, for all the names the app doesn't have.
fn environment(names: &BTreeSet<String>) -> HashMap<String, String> {
    let mut found: HashMap<String, String> = names
        .iter()
        .filter_map(|name| Some((name.clone(), std::env::var(name).ok()?)))
        .filter(|(_, value)| !value.is_empty())
        .collect();
    let missing: Vec<&str> = names
        .iter()
        .filter(|name| !found.contains_key(*name))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        found.extend(perihelion_acp::login_vars(&missing));
    }
    found
}

/// Every variable `spec` refers to.
fn referenced(spec: &McpServerSpec, names: &mut BTreeSet<String>) {
    let names = RefCell::new(names);
    let record = |name: &str| {
        names.borrow_mut().insert(name.to_owned());
        // Anything but empty: `expand` reads empty as unset and would stop.
        Some("x".to_owned())
    };
    let pairs = spec.env.iter().chain(&spec.headers).map(|(_, value)| value);
    for text in [&spec.command, &spec.url]
        .into_iter()
        .chain(&spec.args)
        .chain(pairs)
    {
        // Only the names matter here; a missing value is reported on filling.
        let _ = expand(text, &record);
    }
}

/// `spec` with its references filled in, ready to hand to an agent.
fn filled(
    mut spec: McpServerSpec,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> std::result::Result<McpServerSpec, String> {
    let fill = |text: &mut String| {
        *text = expand(text, lookup)
            .map_err(|name| format!("environment variable {name} is not set"))?;
        Ok::<_, String>(())
    };
    fill(&mut spec.command)?;
    fill(&mut spec.url)?;
    spec.args.iter_mut().try_for_each(fill)?;
    spec.env.iter_mut().try_for_each(|(_, v)| fill(v))?;
    for (name, value) in &mut spec.headers {
        fill(value)?;
        // A variable can bring in what the saved value was checked against.
        if value.contains(['\r', '\n', '\0']) {
            return Err(format!(
                "header {name} has characters that can't be sent once its variables are filled in"
            ));
        }
    }
    Ok(spec)
}

/// What the enabled servers come to for one session.
#[derive(Default)]
pub struct McpLaunch {
    pub servers: Vec<McpServerSpec>,
    /// Why a server was left out, in words for the user.
    pub problems: Vec<String>,
    /// The session's right to use the browser; dropping it takes it away.
    pub bridge: Option<std::sync::Arc<crate::BridgeSession>>,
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
        if is_reserved_name(&server.name) {
            return Err(Error::Invalid(reserved(&server.name)));
        }
        if server.url.is_empty() {
            if server.command.is_empty() {
                return Err(Error::Invalid("Enter a command or a URL.".into()));
            }
            server.headers.clear();
            server.oauth = None;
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
        if let Some(oauth) = &mut server.oauth {
            oauth.client_id = oauth.client_id.trim().to_owned();
            oauth
                .client_secret
                .retain(|v| v.keep_saved || !v.value.is_empty());
            oauth.client_secret.truncate(1);
            for secret in &mut oauth.client_secret {
                secret.name = "client_secret".into();
                secret.sensitive = !is_reference(&secret.value);
            }
            for address in [&oauth.issuer, &oauth.token_endpoint] {
                if !address.trim().is_empty() && crate::mcp_oauth::destination(address).is_none() {
                    return Err(Error::Invalid(
                        "An OAuth address must start with https://, or http:// for this computer."
                            .into(),
                    ));
                }
            }
        }
        server.oauth = server.oauth.filter(|o| !o.client_id.is_empty());

        // The Keychain work comes first: it may wait on a prompt, and settings
        // changed meanwhile must not be overwritten.
        let _secrets = self.secrets_write();
        let servers = self.settings()?.mcp_servers;
        if server.id.is_empty() {
            server.id = match replaced_by(&servers, &server.name, server.project.as_deref()) {
                Some(same) => same.id.clone(),
                None => {
                    let taken: Vec<&str> = servers.iter().map(|m| m.id.as_str()).collect();
                    new_id(&taken, "mcp", "server", &server.name)
                }
            };
        }
        let old = servers.iter().find(|m| m.id == server.id);
        // Set by its own switch, not by the form that replaces a server.
        server.eager = old.is_some_and(|m| m.eager);
        // A saved secret was entered for one destination; never send it to another.
        let moved = old.is_some_and(|m| {
            (&m.url, &m.command, &m.args) != (&server.url, &server.command, &server.args)
        });
        let secret_of = |m: &McpServerConfig| {
            m.oauth
                .as_ref()
                .map_or_else(Vec::new, |o| o.client_secret.clone())
        };
        if moved
            && let Some(var) = server
                .env
                .iter()
                .chain(&server.headers)
                .chain(server.oauth.iter().flat_map(|o| &o.client_secret))
                .find(|v| v.keep_saved && v.value.is_empty())
        {
            return Err(Error::Invalid(format!(
                "The URL or command changed. Enter a value for {} again.",
                var.name
            )));
        }
        let old_env = old.map(|m| m.env.clone()).unwrap_or_default();
        let old_headers = old.map(|m| m.headers.clone()).unwrap_or_default();
        let (env_scope, header_scope) = (env_scope(&server.id), header_scope(&server.id));
        server.env = self.store_vars(&env_scope, VarKind::Env, &old_env, server.env)?;
        let new_env = server.env.clone();
        let stored = self.store_vars(
            &header_scope,
            VarKind::Header,
            &old_headers,
            server.headers.clone(),
        );
        server.headers = match stored {
            Ok(headers) => headers,
            Err(error) => {
                self.drop_secrets(&env_scope, &new_env, &old_env);
                return Err(error);
            }
        };
        let new_headers = server.headers.clone();
        let old_secret = old.map(secret_of).unwrap_or_default();
        let oauth_scope = oauth_scope(&server.id);
        let stored = self.store_vars(&oauth_scope, VarKind::Env, &old_secret, secret_of(&server));
        let new_secret = match stored {
            Ok(secret) => secret,
            Err(error) => {
                self.drop_secrets(&env_scope, &new_env, &old_env);
                self.drop_secrets(&header_scope, &new_headers, &old_headers);
                return Err(error);
            }
        };
        if let Some(oauth) = &mut server.oauth {
            oauth.client_secret.clone_from(&new_secret);
        }
        // A new or renamed server of one project does not take over the switch
        // the project set for a global server of that name.
        let added = (old.is_none_or(|m| m.name != server.name))
            .then(|| {
                Some((
                    ProjectId::from(server.project.clone()?),
                    server.name.clone(),
                ))
            })
            .flatten();
        // A sign-in is for one address.
        let left_behind = old.filter(|m| !m.url.is_empty() && m.url != server.url);
        let saved = self.update_settings(|s| {
            s.mcp_servers.retain(|m| m.id != server.id);
            s.mcp_servers.push(server);
        });
        let settings = match saved {
            Ok(settings) => settings,
            Err(error) => {
                self.drop_secrets(&env_scope, &new_env, &old_env);
                self.drop_secrets(&header_scope, &new_headers, &old_headers);
                self.drop_secrets(&oauth_scope, &new_secret, &old_secret);
                return Err(error);
            }
        };
        if let Some((project, name)) = added
            && let Ok(mut own) = self.project_defaults(&project)
            && own.mcp_enabled.remove(&name).is_some()
        {
            self.save_project_defaults(&project, &own)?;
        }
        self.drop_secrets(&env_scope, &old_env, &new_env);
        self.drop_secrets(&header_scope, &old_headers, &new_headers);
        self.drop_secrets(&oauth_scope, &old_secret, &new_secret);
        if let Some(old) = left_behind
            && let Err(error) = self.forget_sign_in(old)
        {
            log::warn!("{error}");
        }
        self.forget_old_plain_text(&[new_env, new_headers, new_secret].concat());
        Ok(settings)
    }

    /// Turns one server on or off, leaving the others as they are saved.
    pub fn set_mcp_enabled(&self, id: &str, on: bool) -> Result<AppSettings> {
        self.update_settings(|s| {
            if let Some(server) = s.mcp_servers.iter_mut().find(|m| m.id == id) {
                server.enabled = on;
            }
        })
    }

    /// Starts a command server with every session, or at its first use.
    pub fn set_mcp_eager(&self, id: &str, eager: bool) -> Result<AppSettings> {
        self.update_settings(|s| {
            if let Some(server) = s.mcp_servers.iter_mut().find(|m| m.id == id) {
                server.eager = eager;
            }
        })
    }

    /// The servers of `project` as Settings has them: those of every project and its
    /// own, which replace one of the same name.
    pub fn mcp_project_servers(&self, project: &ProjectId) -> Vec<McpServerConfig> {
        let Ok(settings) = self.settings() else {
            return Vec::new();
        };
        let own = |s: &McpServerConfig| s.project.as_deref() == Some(project.as_str());
        let replaced: BTreeSet<String> = settings
            .mcp_servers
            .iter()
            .filter(|s| own(s))
            .map(|s| s.name.clone())
            .collect();
        settings
            .mcp_servers
            .into_iter()
            .filter(|s| own(s) || s.project.is_none() && !replaced.contains(&s.name))
            .collect()
    }

    /// [`Engine::mcp_project_servers`], each switched as the project says.
    pub fn mcp_servers_of(&self, project: &ProjectId) -> Vec<McpServerConfig> {
        let switched = self
            .project_defaults(project)
            .unwrap_or_default()
            .mcp_enabled;
        self.mcp_project_servers(project)
            .into_iter()
            .map(|mut server| {
                if let Some(on) = switched.get(&server.name) {
                    server.enabled = *on;
                }
                server
            })
            .collect()
    }

    /// Removes the server and its saved secrets.
    pub fn remove_mcp_server(&self, id: &str) -> Result<AppSettings> {
        let _secrets = self.secrets_write();
        let mut old = None;
        let settings = self.update_settings(|s| {
            old = s.mcp_servers.iter().find(|m| m.id == id).cloned();
            s.mcp_servers.retain(|m| m.id != id);
        })?;
        if let Some(old) = old {
            self.drop_secrets(&env_scope(id), &old.env, &[]);
            self.drop_secrets(&header_scope(id), &old.headers, &[]);
            if let Some(oauth) = &old.oauth {
                self.drop_secrets(&oauth_scope(id), &oauth.client_secret, &[]);
            }
            if let Err(error) = self.forget_sign_in(&old) {
                log::warn!("{error}");
            }
        }
        Ok(settings)
    }

    /// Signs out of a server that is gone, unless another one shares its
    /// sign-in, which goes by name and address.
    fn forget_sign_in(&self, old: &McpServerConfig) -> std::result::Result<(), String> {
        let shares = |s: &McpServerConfig| s.id != old.id && s.name == old.name && s.url == old.url;
        let shared = || {
            self.settings()
                .is_ok_and(|s| s.mcp_servers.iter().any(shares))
        };
        if old.url.is_empty() || shared() {
            return Ok(());
        }
        self.sign_out_mcp(old)
    }

    /// Switches off the servers a removed project added.
    pub(crate) fn stop_project_servers(&self, project: &ProjectId) -> Result<()> {
        self.update_settings(|s| {
            let own = |m: &&mut McpServerConfig| m.project.as_deref() == Some(project.as_str());
            for server in s.mcp_servers.iter_mut().filter(own) {
                server.enabled = false;
            }
        })?;
        Ok(())
    }

    /// Removes the servers a removed project added, with their secrets. One
    /// whose secret cannot be removed stays listed, switched off, as the note
    /// of what is left: removing it there tries again. Blocking: it waits for
    /// a sign-in that is being renewed.
    pub fn forget_project_servers(&self, project: &ProjectId) -> Result<()> {
        let own = |s: &McpServerConfig| s.project.as_deref() == Some(project.as_str());
        let mut servers = self.settings()?.mcp_servers;
        servers.retain(own);
        // Before the lock, which a save of any secret needs too.
        let signed_out: Vec<_> = servers.iter().map(|s| self.forget_sign_in(s)).collect();
        let _secrets = self.secrets_write();
        let mut gone = Vec::new();
        for (server, signed_out) in servers.iter().zip(signed_out) {
            let oauth = server.oauth.as_ref().map(|o| &o.client_secret[..]);
            let removed = self
                .delete_secrets(&env_scope(&server.id), &server.env)
                .and_then(|()| self.delete_secrets(&header_scope(&server.id), &server.headers))
                .and_then(|()| {
                    self.delete_secrets(&oauth_scope(&server.id), oauth.unwrap_or_default())
                })
                .map_err(|error| error.to_string())
                .and(signed_out);
            match removed {
                Ok(()) => gone.push(server.id.clone()),
                Err(error) => log::warn!("MCP server {} stays listed: {error}", server.name),
            }
        }
        self.update_settings(|s| s.mcp_servers.retain(|m| !gone.contains(&m.id)))?;
        Ok(())
    }

    /// `server` as saved, its secrets read; references are not filled in yet.
    fn mcp_spec(&self, server: &McpServerConfig) -> std::result::Result<McpServerSpec, String> {
        let load = |scope: String, vars: &[EnvVar]| {
            self.load_vars(&scope, vars).map_err(|e| e.to_string())
        };
        Ok(McpServerSpec {
            name: server.name.clone(),
            command: server.command.clone(),
            args: server.args.clone(),
            env: load(env_scope(&server.id), &server.env)?,
            url: server.url.clone(),
            sse: server.sse,
            headers: load(header_scope(&server.id), &server.headers)?,
        })
    }

    fn mcp_launch_with(
        &self,
        project: Option<&ProjectId>,
        resolve: &dyn Fn(&BTreeSet<String>) -> HashMap<String, String>,
    ) -> McpLaunch {
        // So a save can't replace the entries between reading rows and values.
        let secrets = self.secrets_write();
        let Ok(settings) = self.settings() else {
            return McpLaunch::default();
        };
        let mut launch = McpLaunch::default();
        let servers = match project {
            Some(project) => self.mcp_servers_of(project),
            None => settings
                .mcp_servers
                .iter()
                .filter(|m| m.project.is_none())
                .cloned()
                .collect(),
        };
        // One saved before the name was reserved.
        for server in servers
            .iter()
            .filter(|m| m.enabled && is_reserved_name(&m.name))
        {
            let why = reserved(&server.name);
            launch
                .problems
                .push(format!("MCP server {} was left out: {why}", server.name));
        }
        let loaded: Vec<_> = servers
            .iter()
            .filter(|m| m.enabled && !is_reserved_name(&m.name))
            .map(|server| (&server.name, self.mcp_spec(server)))
            .collect();
        // Reading the login shell below can be slow.
        drop(secrets);
        let mut names = BTreeSet::new();
        for spec in loaded.iter().filter_map(|(_, spec)| spec.as_ref().ok()) {
            referenced(spec, &mut names);
        }
        let values = resolve(&names);
        let lookup = |name: &str| values.get(name).cloned();
        for (name, spec) in loaded {
            match spec.and_then(|spec| filled(spec, &lookup)) {
                Ok(spec) => launch.servers.push(spec),
                Err(why) => launch
                    .problems
                    .push(format!("MCP server {name} was left out: {why}.")),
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
        self.mcp_launch_with(None, &environment)
    }

    /// [`Engine::mcp_launch`] for a session of `chat`: its project's servers.
    pub fn mcp_launch_of_chat(&self, chat: &ThreadId) -> McpLaunch {
        let project = self.thread_of(chat).ok().map(|thread| thread.project_id);
        self.mcp_launch_with(project.as_ref(), &environment)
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
            ..EnvVar::default()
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

    fn resolve(names: &BTreeSet<String>) -> HashMap<String, String> {
        names
            .iter()
            .filter_map(|name| Some((name.clone(), lookup(name)?)))
            .collect()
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
    fn two_references_in_one_value_are_both_resolved() {
        let spec = McpServerSpec {
            command: "${A}-${B}".into(),
            url: "https://${C}/${D}/mcp".into(),
            args: vec!["${E}:${F}".into()],
            env: vec![("K".into(), "${G}${H}".into())],
            headers: vec![("X".into(), "${I} ${J}".into())],
            ..McpServerSpec::default()
        };
        let mut names = BTreeSet::new();
        referenced(&spec, &mut names);
        assert_eq!(names.into_iter().collect::<String>(), "ABCDEFGHIJ");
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

        let launch = engine.mcp_launch_with(None, &resolve);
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
        let launch = engine.mcp_launch_with(None, &resolve);
        assert_eq!(launch.servers.len(), 1);
        assert_eq!(launch.servers[0].command, "t0ken");
        assert_eq!(launch.servers[0].env[0].1, "t0ken");
        assert_eq!(
            launch.problems,
            ["MCP server broken was left out: environment variable NOPE is not set."]
        );
    }

    #[test]
    fn a_saved_secret_never_follows_a_server_to_a_new_destination() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut web = server("web");
        web.url = "https://good.test/mcp".into();
        web.headers = vec![var("Authorization", "Bearer very-secret", true)];
        engine.save_mcp_server(web.clone()).unwrap();

        // A blank value is not "keep", on the same URL or another.
        web.headers = vec![var("Authorization", "", true)];
        assert!(engine.save_mcp_server(web.clone()).is_err());
        web.url = "https://other.test/mcp".into();
        assert!(engine.save_mcp_server(web.clone()).is_err());
        // Nor may the form's "keep" cross to another destination.
        web.headers[0].keep_saved = true;
        assert!(engine.save_mcp_server(web.clone()).is_err());
        assert_eq!(engine.mcp_launch().servers[0].url, "https://good.test/mcp");
        web.url = "https://good.test/mcp".into();
        engine.save_mcp_server(web).unwrap();
        assert_eq!(
            engine.mcp_launch().servers[0].headers[0].1,
            "Bearer very-secret"
        );
    }

    #[test]
    fn every_new_server_gets_its_own_id_and_a_known_name_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        for name in ["\u{65e5}\u{672c}", "\u{4e2d}\u{6587}", "A b", "a-b", "A b "] {
            let mut new = server("");
            new.name = name.into();
            new.command = "run".into();
            engine.save_mcp_server(new).unwrap();
        }
        let ids: Vec<String> = engine
            .settings()
            .unwrap()
            .mcp_servers
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["mcp-server", "mcp-server-2", "mcp-a-b-2", "mcp-a-b"]);
    }

    #[test]
    fn variables_are_resolved_in_one_go_and_checked_again_in_headers() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        for (id, reference) in [("a", "${ONE}"), ("b", "${TWO}")] {
            let mut web = server(id);
            web.url = "https://example.test/mcp".into();
            web.headers = vec![var("X-Key", reference, false)];
            engine.save_mcp_server(web).unwrap();
        }
        let calls = RefCell::new(Vec::new());
        let launch = engine.mcp_launch_with(None, &|names| {
            calls.borrow_mut().push(names.clone());
            HashMap::from([
                ("ONE".to_owned(), "fine".to_owned()),
                ("TWO".to_owned(), "very-secret\r\nY: z".to_owned()),
            ])
        });
        assert_eq!(
            calls.into_inner(),
            [["ONE", "TWO"].map(String::from).into()]
        );
        assert_eq!(launch.servers.len(), 1);
        assert_eq!(
            launch.problems,
            [
                "MCP server b was left out: header X-Key has characters that can't be sent once its variables are filled in."
            ]
        );
    }

    #[test]
    fn a_failed_server_save_keeps_the_old_secret_and_no_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut run = server("run");
        run.command = "run".into();
        run.env = vec![var("A", "old", true)];
        engine.save_mcp_server(run.clone()).unwrap();
        let header = |value: &str| var("X", value, true);

        run.env = vec![var("A", "new", true)];
        run.args = vec![crate::settings::FAIL_SETTINGS_WRITE.into()];
        assert!(engine.save_mcp_server(run.clone()).is_err());
        assert_eq!(engine.mcp_launch().servers[0].env[0].1, "old");
        assert_eq!(engine.fake_secret_count(), 1);

        // A new server's first secret is not left behind either.
        let mut web = server("web");
        web.url = "https://example.test/mcp".into();
        web.headers = vec![
            header("first"),
            var("Y", crate::secrets::tests::FAIL_WRITE, true),
        ];
        assert!(engine.save_mcp_server(web).is_err());
        assert_eq!(engine.fake_secret_count(), 1);
    }

    #[test]
    fn switching_one_server_does_not_bring_back_a_removed_one() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        for id in ["x", "y"] {
            let mut new = server(id);
            new.command = "run".into();
            engine.save_mcp_server(new).unwrap();
        }
        let stale = engine.settings().unwrap();
        engine.remove_mcp_server("x").unwrap();
        let saved = engine.set_mcp_enabled("y", false).unwrap();
        assert_eq!(saved.mcp_servers.len(), 1);
        assert!(!saved.mcp_servers[0].enabled);

        // Nor does saving a whole copy that was read before.
        let mut edited = stale.clone();
        edited.font_size += 1;
        edited.mcp_servers[1].command = "other".into();
        let merged = crate::settings::merge_settings(&stale, &edited, &saved);
        assert_eq!(merged.mcp_servers, saved.mcp_servers);
        assert_eq!(merged.font_size, edited.font_size);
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

    #[test]
    fn a_project_gets_its_own_servers_and_its_own_switches() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let project = engine
            .create_demo_project(&dir.path().join("demo"))
            .unwrap();
        let chat = engine
            .create_thread(&project.id, "Tools", crate::Isolation::ProjectRoot)
            .unwrap()
            .id;
        let add = |name: &str, command: &str, only: Option<&ProjectId>| {
            engine
                .save_mcp_server(McpServerConfig {
                    name: name.into(),
                    command: command.into(),
                    enabled: true,
                    project: only.map(ToString::to_string),
                    ..McpServerConfig::default()
                })
                .unwrap();
        };
        add("tracker", "everywhere", None);
        add("search", "everywhere", None);
        add("tracker", "here", Some(&project.id));
        add("local", "here", Some(&project.id));
        let commands = |launch: McpLaunch| {
            let mut found: Vec<_> = launch
                .servers
                .into_iter()
                .map(|s| (s.name, s.command))
                .collect();
            found.sort();
            found
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            commands(engine.mcp_launch()),
            [pair("search", "everywhere"), pair("tracker", "everywhere")]
        );
        assert_eq!(
            commands(engine.mcp_launch_of_chat(&chat)),
            [
                pair("local", "here"),
                pair("search", "everywhere"),
                pair("tracker", "here")
            ]
        );
        let mut defaults = engine.project_defaults(&project.id).unwrap();
        defaults.mcp_enabled.insert("search".into(), false);
        engine
            .save_project_defaults(&project.id, &defaults)
            .unwrap();
        assert_eq!(
            commands(engine.mcp_launch_of_chat(&chat)),
            [pair("local", "here"), pair("tracker", "here")]
        );
        assert_eq!(engine.mcp_launch().servers.len(), 2);
    }
}
