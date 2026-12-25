//! The two ways to ask a model for text: one short run of an agent's own
//! command line, with no tools, hooks, MCP servers or saved session, in an
//! empty folder; or one request to a model API through `curl`, the key on its
//! standard input. Both stop when [`perihelion_git::cancellable`] says so.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use perihelion_acp::AgentLaunch;
use serde_json::{Value, json};

use super::GeneratorKind;
use super::prompts::{self, Prompt};

/// Bytes of an answer that are accepted.
const OUTPUT_BYTES: u64 = 512 * 1024;
/// Codex's own model list, about 1 MiB.
const CATALOG_BYTES: u64 = 8 * 1024 * 1024;
const CODEX_SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const MODELS_TIMEOUT: Duration = Duration::from_secs(25);
/// Effort for agents that take one; short text needs none.
const EFFORT: &str = "low";

/// The file a run keeps locked while it lives.
const OWNER: &str = "owner";

/// Removes what runs that are gone left behind: a crash skips the removal.
pub(super) fn sweep(root: &Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let dir = entry.path();
        if let Ok(owner) = File::open(dir.join(OWNER))
            && owner.try_lock().is_ok()
        {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// A folder of one run, readable by the user only, removed on drop.
pub(crate) struct RunDir(PathBuf, #[allow(dead_code)] File);

impl RunDir {
    pub(crate) fn new(root: &Path) -> Result<Self, String> {
        let dir = root.join(uuid::Uuid::now_v7().simple().to_string());
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        // Locked before it gets its name, so no sweep sees it free.
        let owner = builder
            .create(&dir)
            .and_then(|()| {
                let unnamed = dir.join("owner.new");
                let owner = File::create(&unnamed)?;
                owner.lock()?;
                std::fs::rename(unnamed, dir.join(OWNER))?;
                Ok(owner)
            })
            .map_err(|e| format!("Couldn't make a folder for the request: {e}."))?;
        Ok(Self(dir, owner))
    }

    /// An empty folder inside, where the program runs.
    pub(super) fn empty(&self) -> Result<PathBuf, String> {
        let dir = self.0.join("empty");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Couldn't make a folder for the request: {e}."))?;
        Ok(dir)
    }

    pub(crate) fn write(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let path = self.0.join(name);
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        file.open(&path)
            .and_then(|mut file| file.write_all(bytes))
            .map_err(|e| format!("Couldn't write the request: {e}."))?;
        Ok(path)
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `command` with `input` on stdin, bounded in time and output.
pub(crate) fn run(
    who: &str,
    command: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    limit: u64,
) -> Result<std::process::Output, String> {
    if input.is_none() {
        command.stdin(Stdio::null());
    }
    let out =
        perihelion_git::run_with_input(command, input, timeout, limit).map_err(|e| {
            match e.kind() {
                io::ErrorKind::Interrupted => "Cancelled.".to_owned(),
                io::ErrorKind::TimedOut => format!("{who} took too long to respond."),
                io::ErrorKind::NotFound => format!("{who} is not installed."),
                _ => format!("Couldn't run {who}: {e}."),
            }
        })?;
    if out.stdout.len() as u64 > limit {
        return Err(format!("{who} returned too much text."));
    }
    Ok(out)
}

/// What a program said on failing. It can quote a gateway address or a key it was given, so those
/// are hidden; before the cut, which could leave the start of one.
pub(super) fn said(text: &str, launch: &AgentLaunch, settings: &Value) -> String {
    let mut hidden = private_values(launch, settings);
    // Longest first: a value can be the start of another.
    hidden.sort_by_key(|value| std::cmp::Reverse(value.len()));
    let text = hidden
        .iter()
        .fold(text.to_owned(), |text, value| text.replace(value, "***"));
    brief(&text)
}

/// The first line of `text`, short enough for a notice.
pub(crate) fn brief(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    line.chars().filter(|c| !c.is_control()).take(300).collect()
}

fn command(cli: &Path, launch: &AgentLaunch, cwd: &Path) -> Command {
    let mut command = Command::new(cli);
    for name in &launch.env_remove {
        command.env_remove(name);
    }
    command
        .env("PATH", perihelion_acp::login_path())
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd);
    command
}

/// One run of Claude Code with every tool off.
pub(super) fn claude(
    cli: &Path,
    launch: &AgentLaunch,
    root: &Path,
    model: &str,
    prompt: &Prompt,
    timeout: Duration,
) -> Result<Value, String> {
    let dir = RunDir::new(root)?;
    let cwd = dir.empty()?;
    claude_in(cli, launch, &cwd, None, model, prompt, timeout)
}

/// One run of Claude Code that can read the files of `cwd` and nothing else: no other tool, no
/// settings file that could allow more, and `dontAsk` refuses what would have to be asked. `dir`
/// keeps the user's own settings for the run; `cwd` must not hold it.
pub(super) fn claude_reading(
    cli: &Path,
    launch: &AgentLaunch,
    dir: &RunDir,
    cwd: &Path,
    model: &str,
    prompt: &Prompt,
    timeout: Duration,
) -> Result<Value, String> {
    let settings = reading_settings(launch)?;
    let file = dir.write("settings.json", settings.to_string().as_bytes())?;
    let reading = Some((file.as_path(), &settings));
    claude_in(cli, launch, cwd, reading, model, prompt, timeout)
}

/// The user's Claude settings for a run that reads files, as T3's `investigationSettings` keeps
/// them: sign-in, backend and `env` as they are, of the permissions only the deny rules, and no
/// hooks. A missing file is no settings; a broken one stops the run.
pub(super) fn reading_settings(launch: &AgentLaunch) -> Result<Value, String> {
    // What the program will see: the launch's own value, else one it inherits.
    let var = |name: &str| {
        let set = launch.env.iter().rev().find(|(key, _)| key == name);
        set.map(|(_, value)| value.into())
            .or_else(|| {
                (!launch.env_remove.iter().any(|removed| removed == name))
                    .then(|| std::env::var_os(name))
                    .flatten()
            })
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let dir = var("CLAUDE_CONFIG_DIR").or_else(|| {
        var("HOME")
            .or_else(std::env::home_dir)
            .map(|home| home.join(".claude"))
    });
    // Claude Code would look for it in the copy of the pull request, which could bring its own.
    if dir.as_ref().is_some_and(|dir| dir.is_relative()) {
        return Err(
            "CLAUDE_CONFIG_DIR must be a full path to write a review guide with Claude Code."
                .to_owned(),
        );
    }
    let mut settings = match dir.map(|dir| dir.join("settings.json")) {
        None => json!({}),
        Some(path) => {
            let broken = |why: String| {
                format!(
                    "Claude Code's settings file {why}, so no guide was written: {}.",
                    path.display()
                )
            };
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    let text = text.trim_start_matches('\u{feff}');
                    // The line only: the file can hold keys.
                    let parsed: Value = serde_json::from_str(&crate::mcp_import::plain_json(text))
                        .map_err(|e| broken(format!("isn't valid JSON (line {})", e.line())))?;
                    if !parsed.is_object() {
                        return Err(broken("isn't a JSON object".to_owned()));
                    }
                    parsed
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
                Err(e) => return Err(broken(format!("can't be read ({})", e.kind()))),
            }
        }
    };
    let deny = settings["permissions"]["deny"]
        .as_array()
        .filter(|deny| !deny.is_empty())
        .cloned();
    if let Some(map) = settings.as_object_mut() {
        map.remove("permissions");
        if let Some(deny) = deny {
            map.insert("permissions".to_owned(), json!({ "deny": deny }));
        }
        map.insert("disableAllHooks".to_owned(), json!(true));
    }
    Ok(settings)
}

/// What an error must not repeat, line by line: the variables the agent was given, and of its
/// settings `env` and the helper commands. Short ones are switches such as `1` or `true`, which
/// would only spoil the message.
fn private_values<'a>(launch: &'a AgentLaunch, settings: &'a Value) -> Vec<&'a str> {
    let helpers = [
        "apiKeyHelper",
        "awsAuthRefresh",
        "awsCredentialExport",
        "otelHeadersHelper",
    ];
    let env = settings["env"].as_object().into_iter().flatten();
    env.map(|(_, value)| value)
        .chain(helpers.map(|name| &settings[name]))
        .filter_map(Value::as_str)
        .chain(launch.env.iter().map(|(_, value)| value.as_str()))
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|value| value.len() >= 8)
        .collect()
}

fn claude_in(
    cli: &Path,
    launch: &AgentLaunch,
    cwd: &Path,
    // The settings file of a run that reads, and what it says; none gives no tool at all.
    reading: Option<(&Path, &Value)>,
    model: &str,
    prompt: &Prompt,
    timeout: Duration,
) -> Result<Value, String> {
    let mut command = command(cli, launch, cwd);
    command.args(["-p", "--output-format", "json", "--json-schema"]);
    command
        .arg(prompt.schema().to_string())
        .args(["--model", model]);
    if !model.contains("haiku") {
        command.args(["--effort", EFFORT]);
    }
    command.arg("--settings");
    match reading {
        Some((file, _)) => command.arg(file),
        None => command.arg(r#"{"disableAllHooks":true}"#),
    };
    command.args([
        "--tools",
        if reading.is_some() {
            "Read,Grep,Glob"
        } else {
            ""
        },
        "--disable-slash-commands",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--permission-mode",
        "dontAsk",
    ]);
    if reading.is_some() {
        // No settings file is loaded by itself: a project's could allow anything.
        command.args(["--setting-sources", ""]);
    }
    let out = run(
        "Claude Code",
        &mut command,
        Some(prompt.text.clone().into_bytes()),
        timeout,
        OUTPUT_BYTES,
    )?;
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let messages = match &reply {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    let failed = messages
        .iter()
        .find(|m| m["is_error"] == true)
        .and_then(|m| m["result"].as_str());
    if !out.status.success() || failed.is_some() {
        let detail = failed.map_or_else(
            || String::from_utf8_lossy(&out.stderr).into_owned(),
            str::to_owned,
        );
        let settings = reading.map_or(&Value::Null, |(_, settings)| settings);
        return Err(format!(
            "Claude Code failed: {}",
            said(&detail, launch, settings)
        ));
    }
    messages
        .iter()
        .find_map(|m| {
            let found = &m["structured_output"];
            (!found.is_null()).then(|| found.clone())
        })
        .ok_or_else(|| "Claude Code returned no structured output.".to_owned())
}

/// Settings that leave a Codex run no tool and start no program around it.
/// The tools a model brings itself are cut from its model list in
/// [`codex_models`].
const CODEX_OFF: [&str; 16] = [
    "features.apps=false",
    "features.plugins=false",
    "features.hooks=false",
    "features.shell_tool=false",
    "features.unified_exec=false",
    "features.view_image=false",
    "features.multi_agent=false",
    "features.multi_agent_v2=false",
    "features.goals=false",
    "features.image_generation=false",
    "features.sleep_tool=false",
    "tools.experimental_request_user_input.enabled=false",
    "tools.update_plan.enabled=false",
    "web_search=\"disabled\"",
    "notify=[]",
    "daybreak=false",
];

/// Codex's built-in model list with the tools each model brings taken out:
/// no feature setting removes its shell, patch or code-mode tools. A model
/// outside the list would keep them, so it is refused.
fn codex_models(
    cli: &Path,
    launch: &AgentLaunch,
    cwd: &Path,
    model: &str,
) -> Result<Value, String> {
    const FAILED: &str =
        "This Codex can't be run without tools. Update Codex, or pick another text model.";
    let mut command = command(cli, launch, cwd);
    command.args(["debug", "models", "--bundled"]);
    let out = run(
        "Codex",
        &mut command,
        None,
        CODEX_SETUP_TIMEOUT,
        CATALOG_BYTES,
    )?;
    let mut list: Value = out
        .status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
        .ok_or(FAILED)?;
    let models = list["models"].as_array_mut().ok_or(FAILED)?;
    if !models.iter().any(|known| known["slug"] == model) {
        return Err(format!(
            "This Codex can't run {model} without tools. Update Codex, or pick another text model."
        ));
    }
    for model in models {
        let model = model.as_object_mut().ok_or(FAILED)?;
        for (key, value) in [
            ("shell_type", json!("disabled")),
            ("apply_patch_tool_type", Value::Null),
            ("tool_mode", Value::Null),
            ("multi_agent_version", Value::Null),
            ("experimental_supported_tools", json!([])),
            ("supports_search_tool", json!(false)),
            ("input_modalities", json!(["text"])),
        ] {
            model.insert(key.to_owned(), value);
        }
    }
    Ok(list)
}

/// Whether the events of `codex exec --json` show a finished turn that only
/// thought and answered. Anything else is a tool that was still on.
fn codex_used_no_tool(events: &[u8]) -> bool {
    let events: Vec<Value> = String::from_utf8_lossy(events)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    events.iter().any(|e| e["type"] == "turn.completed")
        && events.iter().all(|e| {
            !e["type"].as_str().unwrap_or_default().starts_with("item.")
                || matches!(
                    e["item"]["type"].as_str(),
                    Some("agent_message" | "reasoning" | "error")
                )
        })
}

/// The enabled MCP servers, which a run has to turn off one by one.
fn codex_mcp_servers(cli: &Path, launch: &AgentLaunch, cwd: &Path) -> Result<Vec<String>, String> {
    const FAILED: &str = "Codex could not list its MCP servers to turn them off for this request.";
    let mut command = command(cli, launch, cwd);
    for off in CODEX_OFF {
        command.args(["--config", off]);
    }
    command.args(["mcp", "list", "--json"]);
    let out = run(
        "Codex",
        &mut command,
        None,
        CODEX_SETUP_TIMEOUT,
        OUTPUT_BYTES,
    )?;
    let servers: Vec<Value> = out
        .status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
        .ok_or(FAILED)?;
    Ok(servers
        .iter()
        .filter(|server| server["enabled"] != false)
        .filter_map(|server| server["name"].as_str().map(str::to_owned))
        .collect())
}

/// One ephemeral, read-only `codex exec` with no tool.
pub(super) fn codex(
    cli: &Path,
    launch: &AgentLaunch,
    root: &Path,
    model: &str,
    prompt: &Prompt,
    timeout: Duration,
) -> Result<Value, String> {
    let dir = RunDir::new(root)?;
    let cwd = dir.empty()?;
    let schema = dir.write("schema.json", prompt.schema().to_string().as_bytes())?;
    let output = dir.0.join("answer.json");
    let models = dir.write(
        "models.json",
        codex_models(cli, launch, &cwd, model)?
            .to_string()
            .as_bytes(),
    )?;
    let servers = codex_mcp_servers(cli, launch, &cwd)?;

    let mut command = command(cli, launch, &cwd);
    command.arg("exec");
    if !servers.is_empty() {
        let table: Vec<String> = servers
            .iter()
            .map(|name| format!("{}={{enabled=false}}", json!(name)))
            .collect();
        command.args(["--config", &format!("mcp_servers={{{}}}", table.join(","))]);
    }
    for off in CODEX_OFF {
        command.args(["--config", off]);
    }
    for name in servers.iter().filter(|n| !n.contains(['.', '='])) {
        command.args(["--config", &format!("mcp_servers.{name}.enabled=false")]);
    }
    command.args([
        "--config",
        &format!("model_catalog_json={}", json!(models.to_string_lossy())),
    ]);
    command.args([
        "--json",
        "--ephemeral",
        "--skip-git-repo-check",
        "-s",
        "read-only",
        "--model",
        model,
        "--config",
        &format!("model_reasoning_effort=\"{EFFORT}\""),
    ]);
    command.arg("--output-schema").arg(&schema);
    command.arg("--output-last-message").arg(&output);
    command.arg("-");
    let out = run(
        "Codex",
        &mut command,
        Some(prompt.text.clone().into_bytes()),
        timeout,
        OUTPUT_BYTES,
    )?;
    if !out.status.success() {
        return Err(format!(
            "Codex failed: {}",
            said(&String::from_utf8_lossy(&out.stderr), launch, &Value::Null)
        ));
    }
    if !codex_used_no_tool(&out.stdout) {
        return Err("Codex tried to use a tool, so its answer was dropped.".to_owned());
    }
    let text = std::fs::metadata(&output)
        .ok()
        .filter(|meta| meta.len() <= OUTPUT_BYTES)
        .and_then(|_| std::fs::read_to_string(&output).ok())
        .ok_or("Codex returned no answer.")?;
    prompts::answer(&text, prompt.fields)
        .ok_or_else(|| "Codex returned invalid structured output.".to_owned())
}

/// Where an API is reached and the key to it.
pub(super) struct Api<'a> {
    pub kind: GeneratorKind,
    pub base_url: &'a str,
    pub key: &'a str,
    /// Names it in errors.
    pub label: &'a str,
}

/// Whether `url` names this computer.
pub(super) fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The base URL without a trailing slash. Only `https`, or `http` to this
/// computer; no sign-in, query or fragment in the address.
pub(crate) fn base_url(url: &str) -> Result<String, String> {
    let url = url.trim().trim_end_matches('/');
    let refused = || {
        Err("Enter a base URL that starts with https://, or http:// for this computer.".to_owned())
    };
    if url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains(['?', '#', '"', '\\'])
    {
        return refused();
    }
    let (secure, rest) = match url.split_once("://") {
        Some(("https", rest)) => (true, rest),
        Some(("http", rest)) => (false, rest),
        _ => return refused(),
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => host,
        _ => authority,
    };
    let bracketed = host.starts_with('[') && host.ends_with(']');
    if host.is_empty() || authority.contains('@') || (host.contains(':') && !bracketed) {
        return refused();
    }
    if !secure && !is_loopback(host) {
        return refused();
    }
    Ok(url.to_owned())
}

/// A string of a `curl` configuration file.
pub(crate) fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Api<'_> {
    /// One request; anything but a 2xx JSON answer becomes a readable error.
    fn request(
        &self,
        root: &Path,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let base = base_url(self.base_url)?;
        if self.key.chars().any(char::is_control) {
            return Err("The API key has characters that can't be sent.".to_owned());
        }
        let dir = RunDir::new(root)?;
        let mut config = format!("url = {}\n", quoted(&format!("{base}{path}")));
        let mut header = |text: String| config.push_str(&format!("header = {}\n", quoted(&text)));
        match self.kind {
            GeneratorKind::Anthropic => {
                header(format!("x-api-key: {}", self.key));
                header("anthropic-version: 2023-06-01".to_owned());
            }
            _ if !self.key.is_empty() => header(format!("Authorization: Bearer {}", self.key)),
            _ => {}
        }
        if let Some(body) = body {
            header("content-type: application/json".to_owned());
            let file = dir.write("body.json", body.to_string().as_bytes())?;
            config.push_str(&format!(
                "data-binary = {}\n",
                quoted(&format!("@{}", file.display()))
            ));
        }
        let secure = base.starts_with("https://");
        let mut command = Command::new(if Path::new("/usr/bin/curl").is_file() {
            "/usr/bin/curl"
        } else {
            "curl"
        });
        // `-q` first: no user curlrc. Redirects are never followed.
        command.args(["-q", "--silent", "--globoff", "--config", "-"]);
        command.args(["--proto", if secure { "=https" } else { "=http" }]);
        command.args(["--noproxy", "localhost,127.0.0.1,::1"]);
        command.args(["--max-time", &timeout.as_secs().max(1).to_string()]);
        command.args(["--max-filesize", &OUTPUT_BYTES.to_string()]);
        command.args(["--write-out", "\n%{http_code}"]);
        let label = self.label;
        let out = run(
            label,
            &mut command,
            Some(config.into_bytes()),
            timeout,
            OUTPUT_BYTES,
        )?;
        if !out.status.success() {
            return Err(format!(
                "Couldn't reach {label}. Check the base URL and your connection."
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let (body, status) = text.rsplit_once('\n').unwrap_or(("", &text));
        let reply: Option<Value> = serde_json::from_str(body).ok();
        let status: u16 = status.trim().parse().unwrap_or(0);
        if !(200..300).contains(&status) {
            let reason = match status {
                401 | 403 => "rejected the API key".to_owned(),
                404 => "couldn't find that model or endpoint".to_owned(),
                429 => "is rate-limiting requests".to_owned(),
                _ => format!("returned HTTP {status}"),
            };
            let mut said = reply
                .as_ref()
                .and_then(|r| r["error"]["message"].as_str())
                .unwrap_or_default()
                .to_owned();
            // Some APIs quote the key back. Hidden before the cut, which could
            // otherwise leave a part of it.
            if !self.key.is_empty() {
                said = said.replace(self.key, "***");
            }
            let said = brief(&said);
            return Err(match said.is_empty() {
                true => format!("{label} {reason}."),
                false => format!("{label} {reason}: {said}"),
            });
        }
        reply.ok_or_else(|| format!("{label} returned a reply Perihelion couldn't read."))
    }

    /// The text the model answers `prompt` with.
    pub(super) fn generate(
        &self,
        root: &Path,
        model: &str,
        prompt: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        let label = self.label;
        let messages = json!([{ "role": "user", "content": prompt }]);
        let (text, cut) = if self.kind == GeneratorKind::Anthropic {
            let body = json!({ "model": model, "max_tokens": 8192, "messages": messages });
            let reply = self.request(root, "/messages", Some(&body), timeout)?;
            let text: String = reply["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect();
            (text, reply["stop_reason"] == "max_tokens")
        } else {
            let body = json!({ "model": model, "messages": messages });
            let reply = self.request(root, "/chat/completions", Some(&body), timeout)?;
            let choice = &reply["choices"][0];
            let text = choice["message"]["content"].as_str().unwrap_or_default();
            (text.to_owned(), choice["finish_reason"] == "length")
        };
        if cut {
            return Err(format!("{label} reached its output limit."));
        }
        match text.trim() {
            "" => Err(format!("{label} returned no text.")),
            text => Ok(text.to_owned()),
        }
    }

    /// The models the key can use, sorted.
    // shortcut: one page of up to 1000 models; page when an API lists more.
    pub(super) fn models(&self, root: &Path) -> Result<Vec<String>, String> {
        let path = match self.kind {
            GeneratorKind::Anthropic => "/models?limit=1000",
            _ => "/models",
        };
        let reply = self.request(root, path, None, MODELS_TIMEOUT)?;
        let mut models: Vec<String> = reply["data"]
            .as_array()
            .ok_or_else(|| format!("{} returned a reply Perihelion couldn't read.", self.label))?
            .iter()
            .filter_map(|entry| entry["id"].as_str().map(str::trim))
            .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
            .take(1000)
            .map(str::to_owned)
            .collect();
        models.sort();
        models.dedup();
        Ok(models)
    }
}
