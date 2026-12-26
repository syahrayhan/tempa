//! "Found in your agents": the MCP servers named in the agents' own config
//! files. Read only; Perihelion never writes those files.
//!
//! Environment and header values written into a file are not copied: only
//! `${NAME}` references come along, and the user enters the rest again.
//! Commands, arguments and URLs come along as written, secrets in them too.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::engine::Engine;
use crate::mcp_config::is_reference;
use crate::secrets::EnvVar;
use crate::settings::McpServerConfig;

/// One server as the config files state it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundMcpServer {
    /// Ready to save once its blank sensitive values are filled in. `id` is
    /// empty.
    pub server: McpServerConfig,
    /// The agents and files that name it.
    pub sources: Vec<String>,
    /// Settings the file has that Perihelion doesn't keep.
    pub dropped: Vec<String>,
    /// The project folders it is set up for, when no file has it for every one.
    pub project: Option<String>,
}

impl FoundMcpServer {
    /// Whether a value was left out and has to be typed again.
    pub fn needs_values(&self) -> bool {
        self.server
            .env
            .iter()
            .chain(&self.server.headers)
            .any(|v| v.sensitive && v.value.is_empty())
    }
}

/// The settings read from an entry of each shape; any other one is dropped.
const JSON_KEYS: &[&str] = &[
    "type",
    "command",
    "args",
    "env",
    "url",
    "serverUrl",
    "httpUrl",
    "headers",
    "disabled",
    "enabled",
];
const CODEX_KEYS: &[&str] = &[
    "command",
    "args",
    "env",
    "env_vars",
    "url",
    "bearer_token_env_var",
    "http_headers",
    "env_http_headers",
    "enabled",
];
const OPENCODE_KEYS: &[&str] = &[
    "type",
    "command",
    "environment",
    "url",
    "headers",
    "enabled",
];

#[derive(Clone, Copy)]
enum Format {
    /// A top-level `mcpServers` object, plus Claude's per-project ones.
    McpServers,
    Codex,
    OpenCode,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn variable(name: &str, value: &str) -> EnvVar {
    let keep = value.is_empty() || is_reference(value);
    EnvVar {
        name: name.to_owned(),
        value: if keep {
            value.to_owned()
        } else {
            String::new()
        },
        sensitive: !keep,
        ..EnvVar::default()
    }
}

/// The string entries of an object, keeping references only.
fn variables(object: Option<&Value>) -> Vec<EnvVar> {
    object
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some(variable(name.trim(), value.as_str()?)))
        .filter(|var| !var.name.is_empty())
        .collect()
}

fn entry(name: &str, entry: &Value) -> Option<McpServerConfig> {
    let mut server = McpServerConfig {
        name: name.to_owned(),
        // `enabled` wins over `disabled` when both are set.
        enabled: match entry.get("enabled").and_then(Value::as_bool) {
            Some(enabled) => enabled,
            None => entry.get("disabled").and_then(Value::as_bool) != Some(true),
        },
        ..McpServerConfig::default()
    };
    if let Some(command) = text(entry, "command") {
        server.command = command;
        server.args = strings(entry.get("args"));
        server.env = variables(entry.get("env"));
    } else {
        server.url = ["url", "serverUrl", "httpUrl"]
            .iter()
            .find_map(|key| text(entry, key))?;
        match entry.get("type").and_then(Value::as_str) {
            // Claude's WebSocket servers have no ACP transport.
            Some("ws") => return None,
            Some("sse") => server.sse = true,
            _ => {}
        }
        server.headers = variables(entry.get("headers"));
    }
    Some(server)
}

fn codex_entry(name: &str, value: &Value) -> Option<McpServerConfig> {
    let mut server = entry(name, value)?;
    // Names Codex passes through from its own environment.
    let passed = |name: &str| format!("${{{name}:-}}");
    if server.url.is_empty() {
        // A name, or `{ name, source }`.
        let names = value.get("env_vars").and_then(Value::as_array);
        for name in names.into_iter().flatten().filter_map(|item| {
            item.as_str()
                .map(str::to_owned)
                .or_else(|| text(item, "name"))
        }) {
            if !server.env.iter().any(|v| v.name == name) {
                server.env.push(variable(&name, &passed(&name)));
            }
        }
        return Some(server);
    }
    server.headers = variables(value.get("http_headers"));
    let mut add = |header: &str, value: String| {
        if !server
            .headers
            .iter()
            .any(|v| v.name.eq_ignore_ascii_case(header))
        {
            server.headers.push(variable(header, &value));
        }
    };
    if let Some(token) = text(value, "bearer_token_env_var") {
        add("Authorization", format!("Bearer ${{{token}}}"));
    }
    for (header, name) in value
        .get("env_http_headers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if let Some(name) = name.as_str() {
            add(header, passed(name));
        }
    }
    Some(server)
}

/// OpenCode's shape: `{"type": "local" | "remote", "command": [..]}`, with
/// `{env:NAME}` references.
fn opencode_entry(name: &str, value: &Value) -> Option<McpServerConfig> {
    let reference = |s: &str| s.replace("{env:", "${");
    let object = |key: &str| {
        value.get(key).and_then(Value::as_object).map(|o| {
            Value::Object(
                o.iter()
                    .map(|(k, v)| {
                        let v = v
                            .as_str()
                            .map_or_else(|| v.clone(), |s| reference(s).into());
                        (k.clone(), v)
                    })
                    .collect(),
            )
        })
    };
    let mut server = McpServerConfig {
        name: name.to_owned(),
        enabled: value.get("enabled").and_then(Value::as_bool) != Some(false),
        ..McpServerConfig::default()
    };
    let command: Vec<String> = strings(value.get("command"))
        .iter()
        .map(|s| reference(s))
        .collect();
    if let Some((program, args)) = command.split_first() {
        server.command = program.clone();
        server.args = args.to_vec();
        server.env = variables(object("environment").as_ref());
    } else {
        server.url = reference(&text(value, "url")?);
        server.headers = variables(object("headers").as_ref());
    }
    Some(server)
}

/// `text` without `//` and `/* */` comments and trailing commas.
pub(crate) fn plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push(c);
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            '}' | ']' => {
                let kept = out.trim_end();
                if kept.ends_with(',') {
                    out.truncate(kept.len() - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The servers of one file, with no sources yet.
fn servers_in(format: Format, contents: &str) -> Vec<FoundMcpServer> {
    let file: Option<Value> = match format {
        Format::Codex => contents
            .parse::<toml::Table>()
            .ok()
            .and_then(|t| serde_json::to_value(t).ok()),
        _ => serde_json::from_str(&plain_json(contents)).ok(),
    };
    let Some(file) = file else {
        return Vec::new();
    };
    let each = |servers: Option<&Value>,
                parse: fn(&str, &Value) -> Option<McpServerConfig>,
                known: &[&str],
                project: Option<&String>| {
        servers
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| {
                Some(FoundMcpServer {
                    server: parse(name, value)?,
                    sources: Vec::new(),
                    dropped: value
                        .as_object()?
                        .keys()
                        .filter(|key| !known.contains(&key.as_str()))
                        .cloned()
                        .collect(),
                    project: project.cloned(),
                })
            })
            .collect::<Vec<_>>()
    };
    match format {
        Format::Codex => each(file.get("mcp_servers"), codex_entry, CODEX_KEYS, None),
        Format::OpenCode => each(file.get("mcp"), opencode_entry, OPENCODE_KEYS, None),
        Format::McpServers => {
            let mut servers = each(file.get("mcpServers"), entry, JSON_KEYS, None);
            for (folder, project) in file
                .get("projects")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                servers.extend(each(
                    project.get("mcpServers"),
                    entry,
                    JSON_KEYS,
                    Some(folder),
                ));
            }
            servers
        }
    }
}

fn config_files(
    home: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, PathBuf, Format)> {
    let dir = |name: &str, fallback: &str| {
        var(name)
            .filter(|v| !v.trim().is_empty())
            .map_or_else(|| home.join(fallback), PathBuf::from)
    };
    let claude = var("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.trim().is_empty())
        .map_or_else(|| home.to_path_buf(), PathBuf::from);
    let opencode = dir("XDG_CONFIG_HOME", ".config").join("opencode");
    vec![
        (
            "Claude Code",
            claude.join(".claude.json"),
            Format::McpServers,
        ),
        (
            "Codex",
            dir("CODEX_HOME", ".codex").join("config.toml"),
            Format::Codex,
        ),
        ("Cursor", home.join(".cursor/mcp.json"), Format::McpServers),
        ("OpenCode", opencode.join("opencode.json"), Format::OpenCode),
        (
            "OpenCode",
            opencode.join("opencode.jsonc"),
            Format::OpenCode,
        ),
        (
            "Kiro",
            home.join(".kiro/settings/mcp.json"),
            Format::McpServers,
        ),
        (
            "Antigravity",
            home.join(".gemini/antigravity/mcp_config.json"),
            Format::McpServers,
        ),
        (
            "fx",
            dir("FX_HOME", ".fx").join("mcp.json"),
            Format::McpServers,
        ),
    ]
}

fn found_in(files: &[(&'static str, PathBuf, Format)], home: &Path) -> Vec<FoundMcpServer> {
    let mut found: Vec<FoundMcpServer> = Vec::new();
    for (agent, path, format) in files {
        // A missing or unreadable file names no server.
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let tilde = |path: &Path| {
            path.strip_prefix(home).map_or_else(
                |_| path.display().to_string(),
                |rest| format!("~/{}", rest.display()),
            )
        };
        let source = format!("{agent} · {}", tilde(path));
        for mut server in servers_in(*format, &contents) {
            server.project = server.project.map(|p| tilde(Path::new(&p)));
            // Switched off in one file and on in another is still one server.
            let same = |known: &FoundMcpServer| {
                McpServerConfig {
                    enabled: server.server.enabled,
                    ..known.server.clone()
                } == server.server
            };
            match found.iter_mut().find(|f| same(f)) {
                Some(known) => {
                    known.server.enabled |= server.server.enabled;
                    if !known.sources.contains(&source) {
                        known.sources.push(source.clone());
                    }
                    known.project = match (known.project.take(), server.project) {
                        (Some(a), Some(b)) if a != b => Some(format!("{a}, {b}")),
                        (Some(a), Some(_)) => Some(a),
                        _ => None,
                    };
                    for setting in server.dropped {
                        if !known.dropped.contains(&setting) {
                            known.dropped.push(setting);
                        }
                    }
                }
                None => {
                    server.sources.push(source.clone());
                    found.push(server);
                }
            }
        }
    }
    found
}

impl Engine {
    /// Every server the agents' config files name, including those of Perihelion's
    /// own Claude Code and Codex accounts. Reads files: call off the UI thread.
    pub fn found_mcp_servers(&self) -> Vec<FoundMcpServer> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        let mut files = config_files(&home, &|name| std::env::var(name).ok());
        for (provider, agent, file, format) in [
            (
                "claude-code",
                "Claude Code",
                ".claude.json",
                Format::McpServers,
            ),
            ("codex", "Codex", "config.toml", Format::Codex),
        ] {
            for account in self.provider_accounts(provider).unwrap_or_default() {
                if let Ok(dir) = self.provider_account_dir(&account) {
                    files.push((agent, dir.join(file), format));
                }
            }
        }
        found_in(&files, &home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(home: &Path, path: &str, contents: &str) {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn servers_are_read_from_each_agent_without_their_written_secrets() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        write(
            home,
            ".claude.json",
            r#"{"mcpServers":{"gh":{"type":"http","url":"https://h/mcp",
                "headers":{"Authorization":"Bearer sk-written"}}},
                "projects":{"/p":{"mcpServers":{"local":{"command":"run","args":["-y"],
                "env":{"KEY":"sk-written","REF":"${REF}"}}}}}}"#,
        );
        write(
            home,
            ".codex/config.toml",
            "[mcp_servers.web]\nurl = \"https://w/mcp\"\nbearer_token_env_var = \"WEB_TOKEN\"\n\
             [mcp_servers.pass]\ncommand = \"p\"\nenv_vars = [\"A\", {name = \"B\"}]\n",
        );
        write(
            home,
            ".cursor/mcp.json",
            r#"{"mcpServers":{"local":{"command":"run","args":["-y"],"disabled":true,
                "env":{"KEY":"other","REF":"${REF}"}}}}"#,
        );
        write(
            home,
            ".config/opencode/opencode.jsonc",
            "// mine\n{\"mcp\":{\"oc\":{\"type\":\"local\",\"command\":[\"npx\",\"x\"],\n\
             \"environment\":{\"K\":\"{env:K}\"},\"enabled\":false,},},}\n",
        );
        let found = found_in(&config_files(home, &|_| None), home);
        let by_name = |name: &str| found.iter().find(|f| f.server.name == name).unwrap();
        assert_eq!(found.len(), 5);
        let passed: Vec<_> = by_name("pass")
            .server
            .env
            .iter()
            .map(|v| &v.value)
            .collect();
        assert_eq!(passed, ["${A:-}", "${B:-}"]);
        assert!(!format!("{found:?}").contains("sk-written"));

        assert!(by_name("gh").needs_values());
        // The same server in two files is listed once.
        assert_eq!(by_name("local").sources.len(), 2);
        assert!(by_name("local").server.enabled);
        assert_eq!(by_name("local").server.env[1].value, "${REF}");
        let web = by_name("web");
        assert_eq!(web.server.headers[0].value, "Bearer ${WEB_TOKEN}");
        assert!(!web.needs_values());
        let oc = &by_name("oc").server;
        assert_eq!((oc.command.as_str(), oc.enabled), ("npx", false));
        assert_eq!(oc.env[0].value, "${K}");
        assert_eq!(
            by_name("oc").sources,
            ["OpenCode · ~/.config/opencode/opencode.jsonc"]
        );
    }

    #[test]
    fn settings_that_are_not_kept_and_the_project_are_named() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        write(
            home,
            ".claude.json",
            &format!(
                r#"{{"projects":{{"{}/p":{{"mcpServers":{{"local":{{"command":"run"}}}}}}}}}}"#,
                home.display()
            ),
        );
        write(
            home,
            ".codex/config.toml",
            "[mcp_servers.web]\ncommand = \"run\"\ncwd = \"/w\"\n\
             enabled_tools = [\"a\"]\ndisabled_tools = [\"b\"]\n",
        );
        let found = found_in(&config_files(home, &|_| None), home);
        let by_name = |name: &str| found.iter().find(|f| f.server.name == name).unwrap();
        assert_eq!(by_name("local").project.as_deref(), Some("~/p"));
        assert!(by_name("local").dropped.is_empty());
        assert_eq!(by_name("web").project, None);
        let mut dropped = by_name("web").dropped.clone();
        dropped.sort();
        assert_eq!(dropped, ["cwd", "disabled_tools", "enabled_tools"]);
    }

    #[test]
    fn json_comments_and_trailing_commas_leave_strings_alone() {
        let value: Value =
            serde_json::from_str(&plain_json("{/* c */\"u\":\"http://x,}\", // d\n}")).unwrap();
        assert_eq!(value["u"], "http://x,}");
    }
}
