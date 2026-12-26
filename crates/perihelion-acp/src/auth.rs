//! Account handling for the built-in agents through their official CLIs.
//!
//! Perihelion only runs the unmodified vendor binaries. It never reads, copies or
//! logs credential files (token presence is checked with `symlink_metadata`
//! only), never sets `HOME` and never pools or rotates accounts.
//!
//! `provider` arguments are preset ids (`claude-code`, `antigravity`, ...).
//! A [`Profile`] with `dir: None` is the user's default account; a directory
//! points the CLI at its own config home through the vendor's env variables.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::launch::AgentLaunch;
use crate::shell_env::{Cancel, login_path, run_with_timeout};

/// How long [`logout`] waits for the CLI.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(30);
/// Antigravity's app data directory name, relative to its `--gemini-dir`.
const AGY_APP_DATA: &str = "antigravity-acp";
/// Antigravity's token file inside the app data directory.
const AGY_TOKEN_FILE: &str = "acp_token.json";

/// Variables that leak the host session into a child agent.
const SESSION_VARS: [&str; 2] = ["CLAUDECODE", "ELECTRON_RUN_AS_NODE"];
/// Every variable with this prefix is session state of a Claude Code host.
const SESSION_PREFIX: &str = "CLAUDE_CODE_";
/// Credential variables that would override the CLI's own sign-in.
const CREDENTIAL_VARS: [&str; 9] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "KIRO_API_KEY",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
];

/// What would sign Claude in as someone else, move its traffic to another
/// backend, or redirect it.
const CLAUDE_DENIED: [&str; 17] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "AWS_BEARER_TOKEN_BEDROCK",
];
const CODEX_DENIED: [&str; 2] = ["CODEX_ACCESS_TOKEN", "OPENAI_BASE_URL"];
/// OpenCode reads another store or configuration from these.
const OPENCODE_DENIED: [&str; 7] = [
    "OPENCODE_DATA_DIR",
    "OPENCODE_DB",
    "OPENCODE_AUTH_CONTENT",
    "OPENCODE_API_KEY",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_CONFIG_CONTENT",
];
const GOOGLE_DENIED: [&str; 6] = [
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_GENAI_USE_GCA",
    "GOOGLE_GEMINI_BASE_URL",
    "GOOGLE_VERTEX_BASE_URL",
    "CODE_ASSIST_ENDPOINT",
];

/// The variables a named account of `provider` never gets from the user's
/// per-agent settings. Fixed, whatever Perihelion itself was started with.
pub fn named_account_denied(provider: &str) -> impl Iterator<Item = &'static str> {
    let own: &[&[&str]] = match provider {
        "claude-code" => &[&CLAUDE_DENIED],
        "codex" => &[&CODEX_DENIED],
        "gemini" | "antigravity" => &[&GOOGLE_DENIED],
        "opencode" => &[
            &CLAUDE_DENIED,
            &CODEX_DENIED,
            &GOOGLE_DENIED,
            &OPENCODE_DENIED,
        ],
        // These reach several vendors.
        _ => &[&CLAUDE_DENIED, &CODEX_DENIED, &GOOGLE_DENIED],
    };
    CREDENTIAL_VARS
        .into_iter()
        .chain(own.iter().flat_map(|list| list.iter().copied()))
}

/// How an account signs in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    /// Through the vendor's own CLI sign-in.
    #[default]
    OfficialCli,
}

/// Which account a command acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile<'a> {
    /// Config home of the account; `None` is the default account.
    pub dir: Option<&'a Path>,
    /// How the account signs in.
    pub mode: AuthMode,
}

/// A vendor CLI invocation, ready to run in a terminal or as a child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCommand {
    /// The CLI to run.
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<String>,
    /// Variables to set.
    pub env: Vec<(String, String)>,
    /// Inherited variables to remove.
    pub env_remove: Vec<String>,
}

impl CliCommand {
    /// Adds what the user set for this agent; it wins over the rest.
    pub fn with_vars(mut self, vars: &[(String, String)]) -> Self {
        self.env_remove
            .retain(|name| !vars.iter().any(|(set, _)| set == name));
        for (name, value) in vars {
            set_env(&mut self.env, name.clone(), value.clone());
        }
        self
    }
}

/// What a vendor CLI says about the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStatus {
    /// Signed in; `detail` is the account, when the CLI tells.
    SignedIn {
        /// Account name or email.
        detail: Option<String>,
    },
    /// Not signed in.
    SignedOut,
    /// The state could not be determined, for example the CLI has no status
    /// command or its output was not understood.
    Unknown {
        /// Why.
        reason: String,
    },
}

fn scrub_from(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut list: Vec<String> = SESSION_VARS
        .iter()
        .chain(&CREDENTIAL_VARS)
        .map(|s| (*s).to_owned())
        .collect();
    for name in names {
        if name.starts_with(SESSION_PREFIX) && !list.contains(&name) {
            list.push(name);
        }
    }
    list
}

/// Variables to remove from the inherited environment of every agent run.
fn scrub_list() -> Vec<String> {
    scrub_from(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()))
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Environment (and extra agent arguments) that point a provider at `dir`.
fn isolation(provider: &str, dir: &Path) -> (Vec<(String, String)>, Vec<String>) {
    let d = path_str(dir);
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    let xdg = || {
        ["config", "data", "cache", "state"]
            .map(|sub| {
                (
                    format!("XDG_{}_HOME", sub.to_uppercase()),
                    path_str(&dir.join(sub)),
                )
            })
            .to_vec()
    };
    match provider {
        "claude-code" => (vec![pair("CLAUDE_CONFIG_DIR", &d)], Vec::new()),
        "antigravity" => (
            vec![
                pair("GEMINI_HOME", &d),
                pair("AGY_ACP_FORCE_FILE_STORAGE", "1"),
                pair("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
            ],
            ["--gemini-dir", &d, "--app-data-dir", AGY_APP_DATA]
                .map(str::to_owned)
                .to_vec(),
        ),
        "codex" => (vec![pair("CODEX_HOME", &d)], Vec::new()),
        "opencode" | "kiro" => (xdg(), Vec::new()),
        "gemini" => (
            vec![pair("GEMINI_CLI_HOME", &d), pair("GEMINI_HOME", &d)],
            Vec::new(),
        ),
        "pi" => (vec![pair("PI_CODING_AGENT_DIR", &d)], Vec::new()),
        "cursor" => (
            vec![pair("CURSOR_CONFIG_DIR", &d), pair("XDG_CONFIG_HOME", &d)],
            Vec::new(),
        ),
        _ => (Vec::new(), Vec::new()),
    }
}

/// The variables that point `provider` at a named account's own folder.
pub fn isolation_vars(provider: &str) -> impl Iterator<Item = String> {
    let (env, _) = isolation(provider, Path::new(""));
    env.into_iter().map(|(name, _)| name)
}

fn set_env(env: &mut Vec<(String, String)>, key: String, value: String) {
    match env.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 = value,
        None => env.push((key, value)),
    }
}

/// Prepare `launch` for the account of `profile`.
///
/// Always removes session-leak and credential variables from the inherited
/// environment, except those the launch sets itself in `env`. With a profile
/// directory it also removes [`named_account_denied`] and points the agent at
/// that directory (never through `HOME`). Custom providers should not be passed
/// here.
pub fn isolate(provider: &str, launch: &mut AgentLaunch, profile: &Profile<'_>) {
    // A named account also takes no redirect from whatever started Perihelion.
    let denied = profile
        .dir
        .into_iter()
        .flat_map(|_| named_account_denied(provider))
        .map(str::to_owned);
    for name in scrub_list().into_iter().chain(denied) {
        if !launch.env.iter().any(|(k, _)| *k == name) && !launch.env_remove.contains(&name) {
            launch.env_remove.push(name);
        }
    }
    if let Some(dir) = profile.dir {
        if provider == "codex" {
            // A terminal-injected Codex token must not replace the explicitly
            // selected profile. Legacy provider environments are unchanged.
            launch.env.retain(|(key, _)| key != "CODEX_ACCESS_TOKEN");
            if !launch
                .env_remove
                .iter()
                .any(|key| key == "CODEX_ACCESS_TOKEN")
            {
                launch.env_remove.push("CODEX_ACCESS_TOKEN".into());
            }
        }
        let (env, args) = isolation(provider, dir);
        for (k, v) in env {
            set_env(&mut launch.env, k, v);
        }
        launch.args.extend(args);
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Write `content` to `path` unless the file exists.
fn write_if_missing(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => file.write_all(content.as_bytes()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Antigravity's sign-in methods: the ids it keeps in `auth.type` and T3
/// Code's names for them.
pub const ANTIGRAVITY_METHODS: [(&str, &str); 4] = [
    ("oauth-personal", "Google account"),
    ("oauth-business", "Gemini Enterprise"),
    ("gemini-api-key", "Gemini API key"),
    ("agent-platform", "Agent Platform (Vertex AI)"),
];

/// How an isolated Antigravity account signs in. Never holds a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravitySignIn {
    /// One of the ids in [`ANTIGRAVITY_METHODS`].
    pub method: String,
    /// Google Cloud project, empty when the method takes none.
    pub project: String,
    /// Google Cloud location, empty when the method takes none.
    pub location: String,
}

impl AntigravitySignIn {
    /// The variable an API key goes to Antigravity in, for methods that take one.
    pub fn key_var(&self) -> Option<&'static str> {
        match self.method.as_str() {
            "gemini-api-key" => Some("GEMINI_API_KEY"),
            "agent-platform" => Some("GOOGLE_API_KEY"),
            _ => None,
        }
    }

    /// Whether it signs in on a page in the browser.
    pub fn uses_browser(&self) -> bool {
        self.method.starts_with("oauth-")
    }
}

/// The settings file of the Antigravity account in `dir`.
pub fn antigravity_settings_file(dir: &Path) -> PathBuf {
    dir.join(AGY_APP_DATA).join("settings.json")
}

fn antigravity_settings(dir: &Path) -> Value {
    std::fs::read(antigravity_settings_file(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Whether Gemini Enterprise is set up as a Google sign-in, for an `agy` that
/// has none of its own.
pub fn antigravity_enterprise_through_google(dir: &Path) -> bool {
    let json = antigravity_settings(dir);
    let text = |pointer: &str| json.pointer(pointer).and_then(Value::as_str);
    text("/auth/type") == Some(ANTIGRAVITY_METHODS[0].0)
        && text("/gcp/project").is_some_and(|project| !project.is_empty())
}

/// What the account in `dir` is set to; a Google account when nothing is.
pub fn antigravity_sign_in(dir: &Path) -> AntigravitySignIn {
    let json = antigravity_settings(dir);
    let text = |pointer: &str| {
        json.pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let project = text("/gcp/project");
    let method = match text("/auth/type").as_str() {
        _ if antigravity_enterprise_through_google(dir) => "oauth-business".to_owned(),
        "" => ANTIGRAVITY_METHODS[0].0.to_owned(),
        method => method.to_owned(),
    };
    AntigravitySignIn {
        method,
        project,
        location: text("/gcp/location"),
    }
}

/// Writes the method into the account's own settings, keeping what else is
/// there. A file that can't be read as settings is left as it is.
pub fn set_antigravity_sign_in(dir: &Path, sign_in: &AntigravitySignIn) -> io::Result<()> {
    create_private_dir(&dir.join(AGY_APP_DATA))?;
    let path = antigravity_settings_file(dir);
    let target = settings_target(dir);
    let mut json: Value = match std::fs::read(&target) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} is not a JSON object, so it was not changed",
                        path.display()
                    ),
                )
            })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Object(Default::default()),
        Err(e) => return Err(e),
    };
    for key in ["auth", "gcp"] {
        if !json[key].is_object() {
            json[key] = Value::Object(Default::default());
        }
    }
    json["auth"]["type"] = sign_in.method.clone().into();
    for (name, value) in [
        ("project", &sign_in.project),
        ("location", &sign_in.location),
    ] {
        match json["gcp"].as_object_mut() {
            Some(gcp) if value.is_empty() => {
                gcp.remove(name);
            }
            _ => json["gcp"][name] = value.clone().into(),
        }
    }
    if let Some(object) = json.as_object_mut()
        && object["gcp"].as_object().is_some_and(|gcp| gcp.is_empty())
    {
        object.remove("gcp");
    }
    replace_file(&target, format!("{json}\n").as_bytes())
}

/// Puts back settings as they were read before a change to them.
pub fn restore_antigravity_settings(dir: &Path, content: &[u8]) -> io::Result<()> {
    replace_file(&settings_target(dir), content)
}

/// The file the settings are in: a linked one stays a link, what it points at
/// is written.
fn settings_target(dir: &Path) -> PathBuf {
    let path = antigravity_settings_file(dir);
    std::fs::canonicalize(&path).unwrap_or_else(|_| match std::fs::read_link(&path) {
        Ok(to) => dir.join(AGY_APP_DATA).join(to),
        Err(_) => path,
    })
}

/// Writes `content` through a file beside `target`, readable by nobody the
/// target is not, and leaves none behind.
fn replace_file(target: &Path, content: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let known = std::fs::metadata(target).map(|known| known.permissions());
    let mut temporary = target.as_os_str().to_owned();
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    temporary.push(format!(".{}-{write}.new", std::process::id()));
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let written = open.open(&temporary).and_then(|mut file| {
        if let Ok(known) = known {
            file.set_permissions(known)?;
        }
        file.write_all(content)?;
        std::fs::rename(&temporary, target)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Drops the Google sign-in the account in `dir` holds.
pub fn forget_antigravity_token(dir: &Path) -> io::Result<()> {
    match std::fs::remove_file(dir.join(AGY_APP_DATA).join(AGY_TOKEN_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Create the profile directory and the config files the provider needs for a
/// file-based sign-in. Existing files are left alone.
pub fn prepare_profile(provider: &str, dir: &Path, _mode: AuthMode) -> io::Result<()> {
    create_private_dir(dir)?;
    match provider {
        "antigravity" => {
            create_private_dir(&dir.join(AGY_APP_DATA))?;
            write_if_missing(
                &dir.join(AGY_APP_DATA).join("settings.json"),
                "{\"auth\":{\"type\":\"oauth-personal\"}}\n",
            )
        }
        "codex" => write_if_missing(
            &dir.join("config.toml"),
            "cli_auth_credentials_store = \"file\"\n",
        ),
        _ => Ok(()),
    }
}

fn cli_command(provider: &str, cli: &Path, args: &[&str], profile: &Profile<'_>) -> CliCommand {
    let mut env = profile
        .dir
        .map(|dir| isolation(provider, dir).0)
        .unwrap_or_default();
    // A GUI app inherits a bare PATH; CLIs such as `#!/usr/bin/env node`
    // scripts need the login shell's. Terminal and process runs both use it.
    set_env(
        &mut env,
        "PATH".to_owned(),
        login_path().to_string_lossy().into_owned(),
    );
    let mut env_remove = scrub_list();
    if profile.dir.is_some() {
        env_remove.extend(named_account_denied(provider).map(str::to_owned));
    }
    CliCommand {
        program: cli.to_path_buf(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        env,
        env_remove,
    }
}

/// The command that signs the account in, to run in a terminal. `None` for
/// providers without a CLI sign-in (Fx and custom ones).
///
/// Unverified: the Gemini, Kiro, Cursor and Pi sub-commands were not run
/// against the real CLIs. Gemini has no login sub-command; its plain
/// interactive start offers the sign-in.
pub fn login_command(provider: &str, cli: &Path, profile: &Profile<'_>) -> Option<CliCommand> {
    let args: Vec<String> = match (provider, profile.dir) {
        ("claude-code", _) => vec!["auth".into(), "login".into()],
        ("antigravity", None) => vec!["login".into()],
        ("antigravity", Some(dir)) => {
            let mut args = vec!["acp".to_owned()];
            args.extend(isolation(provider, dir).1);
            args.push("--login".to_owned());
            args
        }
        ("codex" | "kiro" | "cursor" | "pi" | "muse", _) => vec!["login".into()],
        ("opencode", _) => vec!["auth".into(), "login".into()],
        ("gemini", _) => Vec::new(),
        _ => return None,
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Some(cli_command(provider, cli, &args, profile))
}

/// Signs Codex in with an API key, written to the CLI's standard input so it
/// is never an argument or a variable. The CLI's output is thrown away. Blocks.
///
/// `vars` are what the user set for the account. `cancel` ends the CLI and all
/// it started.
///
/// The error never holds the key.
pub fn codex_api_key_login(
    cli: &Path,
    profile: &Profile<'_>,
    vars: &[(String, String)],
    key: &str,
    cancel: &Cancel,
) -> Result<(), String> {
    use std::io::Write as _;
    use std::process::Stdio;

    let command = login_command("codex", cli, profile)
        .ok_or_else(|| "No Codex sign-in command is available.".to_owned())?
        .with_vars(vars);
    let mut process = to_process(&command);
    process
        .arg("--with-api-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        process.process_group(0);
    }
    if cancel.cancelled() {
        return Err(SIGN_IN_CANCELLED.to_owned());
    }
    let mut child = process
        .spawn()
        .map_err(|error| format!("Couldn't start Codex: {error}"))?;
    // Closing the pipe ends the key. A CLI that exits early is judged by its
    // exit status, so a failed write needs no report of its own.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{}", key.trim());
    }
    match cancel.wait(&mut child, Duration::from_secs(30)) {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err("Codex didn't accept the API key.".to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Err(SIGN_IN_CANCELLED.to_owned()),
        Err(_) => Err("Codex took too long to sign in.".to_owned()),
    }
}

const SIGN_IN_CANCELLED: &str = "The sign-in was cancelled.";

fn to_process(cmd: &CliCommand) -> Command {
    let mut process = Command::new(&cmd.program);
    process.args(&cmd.args).stdin(std::process::Stdio::null());
    // Not the app's working directory: a CLI could pick up project files.
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && home.is_absolute()
        && home.is_dir()
    {
        process.current_dir(home);
    }
    for key in &cmd.env_remove {
        process.env_remove(key);
    }
    process.envs(cmd.env.iter().map(|(k, v)| (k, v)));
    process
}

fn unknown(reason: impl Into<String>) -> AuthStatus {
    AuthStatus::Unknown {
        reason: reason.into(),
    }
}

/// `true` when a regular, non-empty file exists at `path`. Never opens it.
fn has_token(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn parse_claude(stdout: &str) -> AuthStatus {
    let Ok(json) = serde_json::from_str::<Value>(stdout) else {
        return unknown("unreadable `auth status` output");
    };
    match json.get("loggedIn").and_then(Value::as_bool) {
        Some(true) => AuthStatus::SignedIn {
            detail: json.get("email").and_then(Value::as_str).map(str::to_owned),
        },
        Some(false) => AuthStatus::SignedOut,
        None => unknown("`auth status` output has no `loggedIn`"),
    }
}

/// Remove ANSI escape sequences (`ESC [ ... letter`).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Phrases that clearly say the account is signed out, lowercase.
const SIGNED_OUT_PHRASES: [&str; 3] = ["not logged in", "not signed in", "login required"];
/// Phrases that clearly say the account is signed in, lowercase.
const SIGNED_IN_PHRASES: [&str; 2] = ["signed in", "logged in"];

/// Judge a CLI's free-form status text by phrases only, case-insensitively.
/// `Signed in as <email> (Google OAuth).` gives `<email> (Google OAuth)`.
///
/// Signed out wins over signed in and needs no particular exit code. Signed
/// in also needs `success`. Anything else is [`AuthStatus::Unknown`]: an exit
/// code alone says nothing about the account.
fn parse_text_status(text: &str, success: bool) -> AuthStatus {
    let text = strip_ansi(text);
    let lines: Vec<(&str, String)> = text
        .lines()
        .map(|line| (line.trim(), line.trim().to_ascii_lowercase()))
        .collect();
    if lines
        .iter()
        .any(|(_, lower)| SIGNED_OUT_PHRASES.iter().any(|p| lower.contains(p)))
    {
        return AuthStatus::SignedOut;
    }
    let rest = lines.iter().find_map(|(line, lower)| {
        let end = SIGNED_IN_PHRASES
            .iter()
            .find_map(|p| lower.find(p).map(|at| at + p.len()))?;
        Some(line[end..].trim())
    });
    match rest {
        Some(rest) if success => {
            let detail = rest.strip_prefix("as ").unwrap_or(rest);
            let mut detail = detail.trim().trim_end_matches('.').trim();
            // Codex prints part of the key after this; show none of it.
            if detail.to_ascii_lowercase().contains("api key") {
                detail = "API key";
            }
            AuthStatus::SignedIn {
                detail: (!detail.is_empty()).then(|| detail.to_owned()),
            }
        }
        Some(_) => unknown("the status output and exit code disagree"),
        None => unknown("unreadable status output"),
    }
}

/// Count from the `N credentials` line of `opencode auth list`.
fn parse_opencode(stdout: &str) -> AuthStatus {
    let text = strip_ansi(stdout);
    let words: Vec<&str> = text.split_whitespace().collect();
    let count = words.windows(2).find_map(|w| {
        w[1].starts_with("credential")
            .then(|| w[0].parse::<usize>().ok())
            .flatten()
    });
    match count {
        Some(0) => AuthStatus::SignedOut,
        Some(n) => AuthStatus::SignedIn {
            detail: Some(format!("{n} credential{}", if n == 1 { "" } else { "s" })),
        },
        None => unknown("unreadable `auth list` output"),
    }
}

/// Ask the vendor CLI who is signed in. Runs at most `timeout`.
///
/// An isolated Antigravity profile is judged by its token file, or by the key
/// or project its method needs, because `agy login --status` ignores the
/// isolation and reports the default account. Providers without a known status command report
/// [`AuthStatus::Unknown`], never a guessed sign-in. `vars` is what the user
/// set for the agent, which can name another sign-in.
pub fn status(
    provider: &str,
    cli: &Path,
    profile: &Profile<'_>,
    vars: &[(String, String)],
    timeout: Duration,
) -> AuthStatus {
    if let ("antigravity", Some(dir)) = (provider, profile.dir) {
        let sign_in = antigravity_sign_in(dir);
        let signed_in = |detail: &str| AuthStatus::SignedIn {
            detail: Some(detail.to_owned()),
        };
        let has_key = sign_in
            .key_var()
            .is_some_and(|var| vars.iter().any(|(n, v)| n == var && !v.is_empty()));
        return match sign_in.method.as_str() {
            "gemini-api-key" if has_key => signed_in("Gemini API key"),
            "agent-platform" if has_key => signed_in("Agent Platform"),
            "agent-platform" if !sign_in.project.is_empty() && !sign_in.location.is_empty() => {
                signed_in("Application Default Credentials, not checked")
            }
            "gemini-api-key" | "agent-platform" => AuthStatus::SignedOut,
            _ if has_token(&dir.join(AGY_APP_DATA).join(AGY_TOKEN_FILE)) => AuthStatus::SignedIn {
                detail: antigravity_enterprise_through_google(dir)
                    .then(|| "Google sign-in".to_owned()),
            },
            _ => AuthStatus::SignedOut,
        };
    }
    let args: &[&str] = match provider {
        "claude-code" => &["auth", "status", "--json"],
        "antigravity" => &["login", "--status"],
        "codex" => &["login", "status"],
        "kiro" => &["whoami"],
        "cursor" => &["status"],
        "opencode" => &["auth", "list"],
        _ => return unknown("no status command known for this provider"),
    };
    let command = cli_command(provider, cli, args, profile).with_vars(vars);
    let output = match run_with_timeout(&mut to_process(&command), timeout) {
        Ok(output) => output,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            return unknown("the status check timed out");
        }
        Err(e) => return unknown(format!("could not run the CLI: {}", e.kind())),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let success = output.status.success();
    match provider {
        "claude-code" => parse_claude(&stdout),
        "opencode" if success => parse_opencode(&stdout),
        "opencode" => unknown("`auth list` failed"),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            parse_text_status(&format!("{stdout}\n{stderr}"), success)
        }
    }
}

/// The command that signs the account out. `None` for providers without a
/// CLI sign-out. Unverified for Kiro, Cursor and Antigravity (default).
pub fn logout_command(provider: &str, cli: &Path, profile: &Profile<'_>) -> Option<CliCommand> {
    let args: &[&str] = match provider {
        "claude-code" => &["auth", "logout"],
        "antigravity" if profile.dir.is_none() => &["logout"],
        "codex" | "kiro" | "cursor" => &["logout"],
        "opencode" => &["auth", "logout"],
        _ => return None,
    };
    Some(cli_command(provider, cli, args, profile))
}

/// Sign the account out. An isolated Antigravity profile just loses its token
/// file. OpenCode asks which credential to remove, so it needs a terminal:
/// run [`logout_command`] there instead.
pub fn logout(
    provider: &str,
    cli: &Path,
    profile: &Profile<'_>,
    vars: &[(String, String)],
) -> io::Result<()> {
    if let ("antigravity", Some(dir)) = (provider, profile.dir) {
        return forget_antigravity_token(dir);
    }
    if provider == "opencode" {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "OpenCode asks which credential to remove; run its logout in a terminal",
        ));
    }
    let Some(command) = logout_command(provider, cli, profile) else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this provider has no CLI sign-out",
        ));
    };
    let command = command.with_vars(vars);
    let output = run_with_timeout(&mut to_process(&command), LOGOUT_TIMEOUT)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "sign-out failed ({})",
            output.status
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: Profile<'static> = Profile {
        dir: None,
        mode: AuthMode::OfficialCli,
    };

    fn isolated(dir: &Path) -> Profile<'_> {
        Profile {
            dir: Some(dir),
            mode: AuthMode::OfficialCli,
        }
    }

    fn launch(program: &str, args: &[&str]) -> AgentLaunch {
        AgentLaunch {
            name: program.to_owned(),
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            ..AgentLaunch::default()
        }
    }

    fn login_path_string() -> String {
        login_path().to_string_lossy().into_owned()
    }

    fn env_of<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn auth_mode_serializes_kebab_case() {
        assert_eq!(
            serde_json::to_string(&AuthMode::OfficialCli).unwrap(),
            "\"official-cli\""
        );
    }

    #[test]
    fn default_account_scrubs_but_does_not_isolate() {
        let mut l = launch("agy", &["acp"]);
        isolate("antigravity", &mut l, &DEFAULT);
        assert_eq!(l.args, ["acp"]);
        assert!(l.env.is_empty());
        for var in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "CLAUDECODE",
        ] {
            assert!(l.env_remove.iter().any(|v| v == var), "{var}");
        }
        assert!(!l.env_remove.iter().any(|v| v == "HOME"));
    }

    #[test]
    fn explicit_launch_env_keeps_its_credential() {
        let mut l = launch("codex", &[]);
        l.env.push(("OPENAI_API_KEY".into(), "set-by-user".into()));
        isolate("codex", &mut l, &DEFAULT);
        assert!(!l.env_remove.iter().any(|v| v == "OPENAI_API_KEY"));
        assert!(l.env_remove.iter().any(|v| v == "ANTHROPIC_API_KEY"));
        assert_eq!(env_of(&l.env, "OPENAI_API_KEY"), Some("set-by-user"));
    }

    #[test]
    fn claude_code_session_vars_are_scrubbed_by_prefix() {
        let list = scrub_from(["CLAUDE_CODE_ENTRYPOINT".to_owned(), "PATH".to_owned()]);
        assert!(list.contains(&"CLAUDE_CODE_ENTRYPOINT".to_owned()));
        assert!(list.contains(&"ELECTRON_RUN_AS_NODE".to_owned()));
        assert!(!list.contains(&"PATH".to_owned()));
    }

    #[test]
    fn isolation_env_per_provider() {
        let dir = Path::new("/p/acct");
        let cases: [(&str, &[(&str, &str)]); 7] = [
            ("claude-code", &[("CLAUDE_CONFIG_DIR", "/p/acct")]),
            ("codex", &[("CODEX_HOME", "/p/acct")]),
            ("pi", &[("PI_CODING_AGENT_DIR", "/p/acct")]),
            (
                "gemini",
                &[("GEMINI_CLI_HOME", "/p/acct"), ("GEMINI_HOME", "/p/acct")],
            ),
            (
                "cursor",
                &[
                    ("CURSOR_CONFIG_DIR", "/p/acct"),
                    ("XDG_CONFIG_HOME", "/p/acct"),
                ],
            ),
            (
                "opencode",
                &[
                    ("XDG_CONFIG_HOME", "/p/acct/config"),
                    ("XDG_DATA_HOME", "/p/acct/data"),
                    ("XDG_CACHE_HOME", "/p/acct/cache"),
                    ("XDG_STATE_HOME", "/p/acct/state"),
                ],
            ),
            (
                "kiro",
                &[
                    ("XDG_CONFIG_HOME", "/p/acct/config"),
                    ("XDG_DATA_HOME", "/p/acct/data"),
                    ("XDG_CACHE_HOME", "/p/acct/cache"),
                    ("XDG_STATE_HOME", "/p/acct/state"),
                ],
            ),
        ];
        for (provider, expected) in cases {
            let mut l = launch(provider, &["acp"]);
            isolate(provider, &mut l, &isolated(dir));
            let want: Vec<(String, String)> = expected
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            assert_eq!(l.env, want, "{provider}");
            assert_eq!(l.args, ["acp"], "{provider}");
            assert!(env_of(&l.env, "HOME").is_none(), "{provider}");
        }
    }

    #[test]
    fn isolation_replaces_a_conflicting_launch_env_value() {
        let mut l = launch("npx", &[]);
        l.env
            .push(("CLAUDE_CONFIG_DIR".into(), "/elsewhere".into()));
        isolate("claude-code", &mut l, &isolated(Path::new("/p/acct")));
        assert_eq!(
            l.env,
            [("CLAUDE_CONFIG_DIR".to_owned(), "/p/acct".to_owned())]
        );
    }

    #[test]
    fn antigravity_isolation_adds_args_and_env() {
        let mut l = launch("agy", &["acp"]);
        isolate("antigravity", &mut l, &isolated(Path::new("/p/acct")));
        assert_eq!(
            l.args,
            [
                "acp",
                "--gemini-dir",
                "/p/acct",
                "--app-data-dir",
                "antigravity-acp"
            ]
        );
        assert_eq!(env_of(&l.env, "GEMINI_HOME"), Some("/p/acct"));
        assert_eq!(env_of(&l.env, "AGY_ACP_FORCE_FILE_STORAGE"), Some("1"));
        assert_eq!(env_of(&l.env, "AGY_CLI_DISABLE_AUTO_UPDATE"), Some("true"));
        assert_eq!(env_of(&l.env, "SSH_CONNECTION"), None);
    }

    #[test]
    fn unknown_providers_get_no_isolation() {
        let mut l = launch("fx", &["acp"]);
        isolate("fx", &mut l, &isolated(Path::new("/p/acct")));
        assert!(l.env.is_empty());
        assert_eq!(l.args, ["acp"]);
    }

    #[test]
    fn login_commands_default_account() {
        let cli = Path::new("/bin/cli");
        let args = |provider: &str| {
            login_command(provider, cli, &DEFAULT)
                .unwrap_or_else(|| panic!("{provider} has a login"))
                .args
        };
        assert_eq!(args("claude-code"), ["auth", "login"]);
        assert_eq!(args("antigravity"), ["login"]);
        assert_eq!(args("codex"), ["login"]);
        assert_eq!(args("opencode"), ["auth", "login"]);
        assert_eq!(args("kiro"), ["login"]);
        assert_eq!(args("cursor"), ["login"]);
        assert!(args("gemini").is_empty());
        assert!(login_command("fx", cli, &DEFAULT).is_none());
        assert!(login_command("my-custom", cli, &DEFAULT).is_none());

        let cmd = login_command("claude-code", cli, &DEFAULT).unwrap();
        assert_eq!(cmd.program, cli);
        assert_eq!(cmd.env, [("PATH".to_owned(), login_path_string())]);
        assert!(cmd.env_remove.iter().any(|v| v == "ANTHROPIC_API_KEY"));
    }

    #[test]
    fn login_commands_isolated() {
        let cli = Path::new("/bin/cli");
        let dir = Path::new("/p/acct");
        let agy = login_command("antigravity", cli, &isolated(dir)).unwrap();
        assert_eq!(
            agy.args,
            [
                "acp",
                "--gemini-dir",
                "/p/acct",
                "--app-data-dir",
                "antigravity-acp",
                "--login"
            ]
        );
        assert_eq!(env_of(&agy.env, "GEMINI_HOME"), Some("/p/acct"));
        let claude = login_command("claude-code", cli, &isolated(dir)).unwrap();
        assert_eq!(claude.args, ["auth", "login"]);
        assert_eq!(env_of(&claude.env, "CLAUDE_CONFIG_DIR"), Some("/p/acct"));
    }

    #[test]
    fn named_codex_never_inherits_a_terminal_access_token() {
        let p = isolated(Path::new("/fixture"));
        let mut l = launch("npx", &[]);
        l.env
            .push(("CODEX_ACCESS_TOKEN".into(), "synthetic".into()));
        isolate("codex", &mut l, &p);
        assert!(env_of(&l.env, "CODEX_ACCESS_TOKEN").is_none());
        assert!(l.env_remove.iter().any(|k| k == "CODEX_ACCESS_TOKEN"));
        let cli = Path::new("/fictional/codex");
        for command in [
            login_command("codex", cli, &p),
            logout_command("codex", cli, &p),
        ] {
            assert!(
                command
                    .unwrap()
                    .env_remove
                    .iter()
                    .any(|k| k == "CODEX_ACCESS_TOKEN")
            );
        }
        assert!(
            !login_command("antigravity", cli, &p)
                .unwrap()
                .env_remove
                .iter()
                .any(|k| k == "CODEX_ACCESS_TOKEN")
        );
    }

    #[test]
    fn terminal_commands_carry_the_login_path() {
        let cli = Path::new("/bin/cli");
        let dir = Path::new("/p/acct");
        let path = login_path_string();
        for profile in [DEFAULT, isolated(dir)] {
            for cmd in [
                login_command("claude-code", cli, &profile).unwrap(),
                logout_command("claude-code", cli, &profile).unwrap(),
            ] {
                assert_eq!(env_of(&cmd.env, "PATH"), Some(path.as_str()));
            }
        }
    }

    #[test]
    fn logout_commands() {
        let cli = Path::new("/bin/cli");
        let dir = Path::new("/p/acct");
        let args =
            |provider: &str, p: &Profile<'_>| logout_command(provider, cli, p).map(|c| c.args);
        assert_eq!(
            args("claude-code", &DEFAULT),
            Some(vec!["auth".into(), "logout".into()])
        );
        assert_eq!(args("codex", &DEFAULT), Some(vec!["logout".into()]));
        assert_eq!(args("antigravity", &DEFAULT), Some(vec!["logout".into()]));
        assert_eq!(args("antigravity", &isolated(dir)), None);
        assert_eq!(args("gemini", &DEFAULT), None);
    }

    #[test]
    fn claude_status_parsing() {
        assert_eq!(
            parse_claude(r#"{"loggedIn":true,"authMethod":"claude.ai","email":"a@b.c"}"#),
            AuthStatus::SignedIn {
                detail: Some("a@b.c".into())
            }
        );
        assert_eq!(
            parse_claude(r#"{"loggedIn":true}"#),
            AuthStatus::SignedIn { detail: None }
        );
        assert_eq!(parse_claude(r#"{"loggedIn":false}"#), AuthStatus::SignedOut);
        assert!(matches!(
            parse_claude("not json"),
            AuthStatus::Unknown { .. }
        ));
        assert!(matches!(parse_claude("{}"), AuthStatus::Unknown { .. }));
    }

    #[test]
    fn text_status_parsing() {
        assert_eq!(
            parse_text_status("Logged in using an API key - sk-proj-ab***wxyz\n", true),
            AuthStatus::SignedIn {
                detail: Some("API key".into())
            }
        );
        assert_eq!(
            parse_text_status("Signed in as me@x.dev (Google OAuth).\n", true),
            AuthStatus::SignedIn {
                detail: Some("me@x.dev (Google OAuth)".into())
            }
        );
        assert_eq!(
            parse_text_status("Signed in\n", true),
            AuthStatus::SignedIn { detail: None }
        );
        assert_eq!(
            parse_text_status(
                "update available\n\u{1b}[1mLogged in as me\u{1b}[0m\n",
                true
            ),
            AuthStatus::SignedIn {
                detail: Some("me".into())
            }
        );
        for out in [
            "Not signed in.\n",
            "banner\nYou are NOT LOGGED IN\n",
            "Login required\n",
        ] {
            assert_eq!(parse_text_status(out, true), AuthStatus::SignedOut, "{out}");
            assert_eq!(
                parse_text_status(out, false),
                AuthStatus::SignedOut,
                "{out}"
            );
        }
        // The exit code alone, or unknown text, never decides.
        for (out, success) in [
            ("", true),
            ("", false),
            ("something went wrong\n", true),
            ("something went wrong\n", false),
            ("Signed in as x", false),
        ] {
            assert!(
                matches!(parse_text_status(out, success), AuthStatus::Unknown { .. }),
                "{out:?} {success}"
            );
        }
    }

    #[test]
    fn opencode_status_parsing() {
        let box_output = "\u{1b}[0m┌  Credentials ~/.local/share/opencode/auth.json\n│\n└  \u{1b}[1m2 credentials\u{1b}[0m\n";
        assert_eq!(
            parse_opencode(box_output),
            AuthStatus::SignedIn {
                detail: Some("2 credentials".into())
            }
        );
        assert_eq!(
            parse_opencode("└  1 credential\n"),
            AuthStatus::SignedIn {
                detail: Some("1 credential".into())
            }
        );
        assert_eq!(parse_opencode("└  0 credentials\n"), AuthStatus::SignedOut);
        assert!(matches!(parse_opencode("boom"), AuthStatus::Unknown { .. }));
    }

    #[test]
    fn a_status_check_runs_with_the_variables_set_for_the_agent() {
        let command = cli_command("codex", Path::new("codex"), &["login", "status"], &DEFAULT);
        let removed = command.env_remove[0].clone();
        let vars = [
            ("CODEX_HOME".to_owned(), "/work".to_owned()),
            (removed.clone(), "kept".to_owned()),
        ];
        let command = command.with_vars(&vars);
        assert!(vars.iter().all(|var| command.env.contains(var)));
        assert!(!command.env_remove.contains(&removed));
    }

    #[test]
    fn providers_without_a_status_command_are_unknown() {
        for provider in ["gemini", "fx", "pi", "custom"] {
            let s = status(
                provider,
                Path::new("/nonexistent"),
                &DEFAULT,
                &[],
                Duration::from_secs(1),
            );
            assert!(matches!(s, AuthStatus::Unknown { .. }), "{provider}");
        }
    }

    #[test]
    fn missing_cli_is_unknown_not_signed_in() {
        let s = status(
            "codex",
            Path::new("/definitely/not/here/codex"),
            &DEFAULT,
            &[],
            Duration::from_secs(1),
        );
        assert!(matches!(s, AuthStatus::Unknown { .. }), "{s:?}");
    }

    #[test]
    fn isolated_antigravity_status_checks_the_token_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let profile = isolated(dir.path());
        let cli = Path::new("/nonexistent");
        let timeout = Duration::from_secs(1);
        assert_eq!(
            status("antigravity", cli, &profile, &[], timeout),
            AuthStatus::SignedOut
        );

        prepare_profile("antigravity", dir.path(), AuthMode::OfficialCli).unwrap();
        let token = dir.path().join("antigravity-acp").join("acp_token.json");
        std::fs::write(&token, "").unwrap();
        assert_eq!(
            status("antigravity", cli, &profile, &[], timeout),
            AuthStatus::SignedOut
        );
        std::fs::write(&token, "{}").unwrap();
        assert_eq!(
            status("antigravity", cli, &profile, &[], timeout),
            AuthStatus::SignedIn { detail: None }
        );
        logout("antigravity", cli, &profile, &[]).unwrap();
        assert!(!token.exists());
        logout("antigravity", cli, &profile, &[]).unwrap();
    }

    #[test]
    fn prepare_profile_writes_missing_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let agy = dir.path().join("agy");
        prepare_profile("antigravity", &agy, AuthMode::OfficialCli).unwrap();
        assert!(agy.join("antigravity-acp").is_dir());
        assert_eq!(
            std::fs::read_to_string(agy.join("antigravity-acp").join("settings.json")).unwrap(),
            "{\"auth\":{\"type\":\"oauth-personal\"}}\n"
        );
        std::fs::write(agy.join("antigravity-acp").join("settings.json"), "mine").unwrap();
        prepare_profile("antigravity", &agy, AuthMode::OfficialCli).unwrap();
        assert_eq!(
            std::fs::read_to_string(agy.join("antigravity-acp").join("settings.json")).unwrap(),
            "mine"
        );

        let codex = dir.path().join("codex");
        prepare_profile("codex", &codex, AuthMode::OfficialCli).unwrap();
        assert_eq!(
            std::fs::read_to_string(codex.join("config.toml")).unwrap(),
            "cli_auth_credentials_store = \"file\"\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(agy.join("antigravity-acp"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    fn fake_cli(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake-cli");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[test]
    fn process_env_removes_variables_sets_others_and_overrides_path() {
        let dir = tempfile::tempdir().unwrap();
        // HOME is always set in the test process, so removing it must show.
        let script = fake_cli(
            dir.path(),
            "[ -z \"${HOME+x}\" ] && [ \"$PERIHELION_TEST_SET\" = 1 ] && [ \"$PATH\" = /perihelion/path ] && echo ok",
        );
        let cmd = CliCommand {
            program: script,
            args: Vec::new(),
            env: vec![
                ("PERIHELION_TEST_SET".into(), "1".into()),
                ("PATH".into(), "/perihelion/path".into()),
            ],
            env_remove: vec!["HOME".into()],
        };
        let out = run_with_timeout(&mut to_process(&cmd), Duration::from_secs(10)).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
    }

    #[cfg(unix)]
    #[test]
    fn an_api_key_reaches_codex_on_stdin_only() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_cli(
            dir.path(),
            "read -r key; [ \"$*\" = \"login --with-api-key\" ] && [ \"$key\" = sk-test ] && ! env | grep -q sk-test",
        );
        let login = |key| codex_api_key_login(&script, &DEFAULT, &[], key, &Cancel::default());
        assert_eq!(login(" sk-test \n"), Ok(()));
        let error = login("sk-wrong").unwrap_err();
        assert!(!error.contains("sk-wrong"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_api_key_sign_in_ends_the_cli_and_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let started = dir.path().join("started");
        // A helper of its own, which holds on after the CLI is gone.
        let script = fake_cli(
            dir.path(),
            &format!("sleep 30 & echo $! > '{}'; wait", started.display()),
        );
        let cancel = std::sync::Arc::new(Cancel::default());
        let stop = cancel.clone();
        let pid_file = started.clone();
        let canceller = std::thread::spawn(move || {
            while std::fs::read_to_string(&pid_file).map_or(true, |pid| pid.trim().is_empty()) {
                std::thread::sleep(Duration::from_millis(10));
            }
            stop.cancel();
        });
        let began = std::time::Instant::now();
        let error = codex_api_key_login(&script, &DEFAULT, &[], "sk-test", &cancel).unwrap_err();
        canceller.join().unwrap();
        assert!(error.contains("cancelled"), "{error}");
        assert!(began.elapsed() < Duration::from_secs(20));
        let helper = std::fs::read_to_string(started).unwrap();
        let alive = Command::new("/bin/kill")
            .args(["-0", helper.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the CLI's helper is still running");
    }

    #[cfg(unix)]
    #[test]
    fn process_runs_in_home_with_the_login_path_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_cli(dir.path(), "pwd -P; echo \"$PATH\"");
        let cmd = cli_command("claude-code", &script, &[], &DEFAULT);
        let out = run_with_timeout(&mut to_process(&cmd), Duration::from_secs(10)).unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines();
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        assert_eq!(
            Path::new(lines.next().unwrap()),
            home.canonicalize().unwrap()
        );
        assert_eq!(lines.next(), Some(login_path_string().as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn inherited_redirects_reach_only_the_default_account() {
        // The parent environment is the point, so the checks run in a child
        // test process that was started with it.
        const CHILD: &str = "PERIHELION_TEST_REDIRECT_PARENT";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "auth::tests::inherited_redirects_reach_only_the_default_account",
                ])
                .env(CHILD, "1")
                .env("ANTHROPIC_BASE_URL", "https://proxy")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{text}");
            assert!(text.contains("1 passed"), "{text}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        // A session is also answered, so that it starts.
        let echo = format!(
            r#"echo "${{ANTHROPIC_BASE_URL-unset}}" >> '{}'
if read -r line; then
  id=${{line#*\"id\":}}; id=${{id%%[!0-9]*}}
  printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1}}}}\n' "$id"
fi"#,
            seen.display()
        );
        let cli = fake_cli(dir.path(), &echo);
        let account = dir.path().join("account");
        let timeout = Duration::from_secs(10);
        for (profile, expected) in [(isolated(&account), "unset"), (DEFAULT, "https://proxy")] {
            std::fs::write(&seen, "").unwrap();
            status("claude-code", &cli, &profile, &[], timeout);
            let sign_in = login_command("claude-code", &cli, &profile).unwrap();
            run_with_timeout(&mut to_process(&sign_in), timeout).unwrap();
            let mut session = launch("/bin/sh", &[]);
            session.args = vec![cli.display().to_string()];
            isolate("claude-code", &mut session, &profile);
            let running = crate::AgentConnection::spawn(
                session,
                dir.path().to_path_buf(),
                crate::ClientOptions::default(),
            )
            .unwrap();
            let lines = || std::fs::read_to_string(&seen).unwrap_or_default();
            let started = std::time::Instant::now();
            while lines().lines().count() < 3 && started.elapsed() < timeout {
                std::thread::sleep(Duration::from_millis(10));
            }
            drop(running);
            assert_eq!(lines().lines().collect::<Vec<_>>(), [expected; 3]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn status_runs_the_cli_with_scrubbed_env() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_cli(
            dir.path(),
            "if [ \"$1 $2 $3\" = \"auth status --json\" ] && [ -z \"$CLAUDECODE\" ]; then\n  echo '{\"loggedIn\":true,\"email\":\"a@b.c\"}'\nelse\n  echo '{\"loggedIn\":false}'\nfi",
        );
        let s = status(
            "claude-code",
            &script,
            &DEFAULT,
            &[],
            Duration::from_secs(10),
        );
        assert_eq!(
            s,
            AuthStatus::SignedIn {
                detail: Some("a@b.c".into())
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn status_of_text_clis_ignores_the_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let unknown = || unknown("");
        let cases = [
            (
                "echo 'Logged in as a@b.c'",
                "kiro",
                AuthStatus::SignedIn {
                    detail: Some("a@b.c".into()),
                },
            ),
            (
                "echo 'Not logged in' >&2; exit 1",
                "cursor",
                AuthStatus::SignedOut,
            ),
            ("echo oops", "kiro", unknown()),
            ("exit 0", "cursor", unknown()),
            ("echo oops; exit 1", "cursor", unknown()),
        ];
        for (body, provider, want) in cases {
            let script = fake_cli(dir.path(), body);
            let got = status(provider, &script, &DEFAULT, &[], Duration::from_secs(10));
            match want {
                AuthStatus::Unknown { .. } => {
                    assert!(matches!(got, AuthStatus::Unknown { .. }), "{body}: {got:?}")
                }
                want => assert_eq!(got, want, "{body}"),
            }
        }
    }

    #[test]
    fn an_antigravity_account_keeps_its_sign_in_method_and_is_judged_by_it() {
        let dir = tempfile::tempdir().unwrap();
        prepare_profile("antigravity", dir.path(), AuthMode::OfficialCli).unwrap();
        assert_eq!(antigravity_sign_in(dir.path()).method, "oauth-personal");
        let check = |vars: &[(String, String)]| {
            status(
                "antigravity",
                Path::new("agy"),
                &isolated(dir.path()),
                vars,
                Duration::from_secs(1),
            )
        };
        let set = |method: &str, project: &str, location: &str| {
            let sign_in = AntigravitySignIn {
                method: method.into(),
                project: project.into(),
                location: location.into(),
            };
            set_antigravity_sign_in(dir.path(), &sign_in).unwrap();
            assert_eq!(antigravity_sign_in(dir.path()), sign_in);
        };
        set("gemini-api-key", "", "");
        assert_eq!(check(&[]), AuthStatus::SignedOut);
        let key = [("GEMINI_API_KEY".to_owned(), "fake".to_owned())];
        assert!(matches!(check(&key), AuthStatus::SignedIn { .. }));
        set("agent-platform", "proj", "us-central1");
        assert!(matches!(check(&[]), AuthStatus::SignedIn { .. }));
        set("oauth-business", "proj", "global");
        assert_eq!(check(&key), AuthStatus::SignedOut);
        // An `agy` without its own Enterprise sign-in gets a Google one, and
        // the status does not call that Gemini Enterprise.
        let google = AntigravitySignIn {
            method: "oauth-personal".into(),
            project: "proj".into(),
            location: "global".into(),
        };
        set_antigravity_sign_in(dir.path(), &google).unwrap();
        assert!(antigravity_enterprise_through_google(dir.path()));
        assert_eq!(antigravity_sign_in(dir.path()).method, "oauth-business");
        let token = dir.path().join(AGY_APP_DATA).join(AGY_TOKEN_FILE);
        std::fs::write(&token, r#"{"token":"x"}"#).unwrap();
        let detail = Some("Google sign-in".to_owned());
        assert_eq!(check(&[]), AuthStatus::SignedIn { detail });
    }

    #[test]
    fn a_write_that_fails_leaves_no_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing can be renamed over a folder that holds something.
        let target = dir.path().join("settings.json");
        std::fs::create_dir_all(target.join("in-the-way")).unwrap();
        assert!(replace_file(&target, b"{}").is_err());
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "{left:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_settings_file_keeps_its_link_and_what_else_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        prepare_profile("antigravity", dir.path(), AuthMode::OfficialCli).unwrap();
        let file = antigravity_settings_file(dir.path());
        let real = dir.path().join("mine.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::write(
            &real,
            r#"{"auth":{"other":1},"gcp":{"quota":2,"project":"old"},"theme":"dark"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&real, &file).unwrap();
        let mut sign_in = AntigravitySignIn {
            method: "agent-platform".into(),
            project: "proj".into(),
            location: "us".into(),
        };
        let read = || serde_json::from_slice::<Value>(&std::fs::read(&real).unwrap()).unwrap();
        set_antigravity_sign_in(dir.path(), &sign_in).unwrap();
        assert!(file.symlink_metadata().unwrap().file_type().is_symlink());
        let json = read();
        assert_eq!(json["auth"]["other"], 1);
        assert_eq!(json["auth"]["type"], "agent-platform");
        assert_eq!(json["gcp"]["quota"], 2);
        assert_eq!(json["gcp"]["project"], "proj");
        assert_eq!(json["theme"], "dark");
        sign_in.project.clear();
        sign_in.location.clear();
        set_antigravity_sign_in(dir.path(), &sign_in).unwrap();
        assert_eq!(read()["gcp"], serde_json::json!({"quota": 2}));

        let comments = "{\n  // mine\n  \"auth\": {}\n}\n";
        std::fs::write(&real, comments).unwrap();
        let error = set_antigravity_sign_in(dir.path(), &sign_in).unwrap_err();
        assert!(error.to_string().contains("settings.json"), "{error}");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), comments);
    }
}
