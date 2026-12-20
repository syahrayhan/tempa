//! Account handling for the built-in agents through their official CLIs.
//!
//! Tempa only runs the unmodified vendor binaries. It never reads, copies or
//! logs credential files (token presence is checked with `symlink_metadata`
//! only), never sets `HOME` and never pools or rotates accounts.
//!
//! `provider` arguments are preset ids (`claude-code`, `antigravity`, ...).
//! A [`Profile`] with `dir: None` is the user's default account; a directory
//! points the CLI at its own config home through the vendor's env variables.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::launch::AgentLaunch;
use crate::shell_env::{login_path, run_with_timeout};

/// How long [`logout`] waits for the CLI.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(30);
/// Antigravity's app data directory name, relative to its `--gemini-dir`.
const AGY_APP_DATA: &str = "antigravity-acp";
/// Antigravity's token file inside the app data directory.
const AGY_TOKEN_FILES: [&str; 2] = ["acp_token.json", "antigravity-oauth-token"];
/// Tempa tracks completion of the exact vendor CLI invocation, without reading credentials.
const AGY_LOGIN_MARKER: &str = ".tempa-local-login-completed";

/// Variables that leak the host session into a child agent.
const SESSION_VARS: [&str; 2] = ["CLAUDECODE", "ELECTRON_RUN_AS_NODE"];
/// Every variable with this prefix is session state of a Claude Code host.
const SESSION_PREFIX: &str = "CLAUDE_CODE_";
/// Credential variables that would override the CLI's own sign-in.
// Named personal Google profiles must not inherit an enterprise/project, API
// key or application-default authorization that would pick a different login.
const AGY_ALTERNATE_AUTH_VARS: [&str; 11] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
];

const CREDENTIAL_VARS: [&str; 10] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "KIRO_API_KEY",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
];

/// How an account signs in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    /// Through the vendor's own CLI sign-in.
    #[default]
    OfficialCli,
}

/// Explicit official login entry point, separate from the chosen profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CliLoginMethod {
    #[default]
    Browser,
    DeviceCode,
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
                // The ACP-only flag is not sufficient for some CLI versions:
                // sign-in could otherwise use the single system keychain.
                pair("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1"),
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
/// directory it also points the agent at that directory (never through
/// `HOME`). Custom providers should not be passed here.
pub fn isolate(provider: &str, launch: &mut AgentLaunch, profile: &Profile<'_>) {
    for name in scrub_list() {
        if !launch.env.iter().any(|(k, _)| *k == name) && !launch.env_remove.contains(&name) {
            launch.env_remove.push(name);
        }
    }
    if let Some(dir) = profile.dir {
        if provider == "antigravity" {
            launch
                .env
                .retain(|(name, _)| !AGY_ALTERNATE_AUTH_VARS.contains(&name.as_str()));
            for name in AGY_ALTERNATE_AUTH_VARS {
                if !launch.env_remove.iter().any(|v| v == name) {
                    launch.env_remove.push(name.to_owned());
                }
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
    if provider == "antigravity" && profile.dir.is_some() {
        for name in AGY_ALTERNATE_AUTH_VARS {
            if !env_remove.iter().any(|v| v == name) {
                env_remove.push(name.to_owned());
            }
        }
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
    login_command_with_method(provider, cli, profile, CliLoginMethod::Browser)
}

/// Create an official vendor login command for the supplied profile only.
pub fn login_command_with_method(
    provider: &str,
    cli: &Path,
    profile: &Profile<'_>,
    method: CliLoginMethod,
) -> Option<CliCommand> {
    if method == CliLoginMethod::DeviceCode && (provider != "codex" || profile.dir.is_none()) {
        return None;
    }
    let mut args: Vec<String> = match (provider, profile.dir) {
        ("claude-code", _) => vec!["auth".into(), "login".into()],
        ("antigravity", None) => vec!["login".into()],
        ("antigravity", Some(dir)) => {
            let mut args = vec!["acp".to_owned()];
            args.extend(isolation(provider, dir).1);
            args.push("--login".to_owned());
            args
        }
        ("codex" | "kiro" | "cursor" | "pi", _) => vec!["login".into()],
        ("opencode", _) => vec!["auth".into(), "login".into()],
        ("gemini", _) => Vec::new(),
        _ => return None,
    };
    if method == CliLoginMethod::DeviceCode {
        args.push("--device-auth".into());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Some(cli_command(provider, cli, &args, profile))
}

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
        // A help/error line that mentions "signed in" is not a status.
        let prefix = lower
            .strip_prefix("you are ")
            .map_or(0, |_| "you are ".len());
        let positive = SIGNED_IN_PHRASES
            .iter()
            .find(|p| lower[prefix..].starts_with(**p))?;
        let rest = line[prefix + positive.len()..].trim();
        let lower = rest.to_ascii_lowercase();
        (matches!(rest, "" | ".")
            || ["as ", "using ", "with "]
                .iter()
                .any(|s| lower.starts_with(s)))
        .then_some(rest)
    });
    match rest {
        Some(rest) if success => {
            let detail = rest.strip_prefix("as ").unwrap_or(rest);
            let detail = detail.trim().trim_end_matches('.').trim();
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

/// Metadata only; this never opens the vendor's credential or copies its contents.
#[derive(Clone, Copy, PartialEq, Eq)]
struct AgTokenStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}
type AgTokenStamps = [Option<AgTokenStamp>; AGY_TOKEN_FILES.len()];

fn agy_token_stamps(profile: &Path) -> AgTokenStamps {
    let app = profile.join(AGY_APP_DATA);
    if !std::fs::symlink_metadata(profile).is_ok_and(|m| m.is_dir())
        || !std::fs::symlink_metadata(&app).is_ok_and(|m| m.is_dir())
    {
        return [None; AGY_TOKEN_FILES.len()];
    }
    AGY_TOKEN_FILES.map(|name| {
        let meta = std::fs::symlink_metadata(app.join(name)).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return None;
            }
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        Some(AgTokenStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            identity,
        })
    })
}

/// Evidence to check after the successfully exited official CLI for this one profile.
pub struct AntigravityLoginAttempt {
    dir: PathBuf,
    before: AgTokenStamps,
}

impl AntigravityLoginAttempt {
    /// Snapshot metadata before launching the official CLI.
    pub fn begin(profile: &Profile<'_>) -> Option<Self> {
        let dir = profile.dir?.to_path_buf();
        let before = agy_token_stamps(&dir);
        Some(Self { dir, before })
    }

    /// Call only after the official CLI reports successful completion. A
    /// leftover file from a previous attempt cannot establish a new login.
    pub fn record_success(&self) -> io::Result<bool> {
        if !agy_token_stamps(&self.dir)
            .into_iter()
            .zip(self.before)
            .any(|(after, before)| after.is_some() && after != before)
        {
            return Ok(false);
        }
        let marker = self.dir.join(AGY_LOGIN_MARKER);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
        {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Ok(std::fs::symlink_metadata(marker).is_ok_and(|m| m.is_file()))
            }
            Err(e) => Err(e),
        }
    }
}

/// Ask the vendor CLI who is signed in. Runs at most `timeout`.
/// Named Antigravity never queries the terminal-wide status. It needs both a
/// prior successful scoped sign-in and a remaining scoped login artifact. This
/// is local evidence only; the vendor validates access on the actual session.
pub fn status(provider: &str, cli: &Path, profile: &Profile<'_>, timeout: Duration) -> AuthStatus {
    if let ("antigravity", Some(dir)) = (provider, profile.dir) {
        return if !agy_token_stamps(dir).iter().any(Option::is_some) {
            AuthStatus::SignedOut
        } else if std::fs::symlink_metadata(dir.join(AGY_LOGIN_MARKER)).is_ok_and(|m| m.is_file()) {
            AuthStatus::SignedIn { detail: None }
        } else {
            unknown("isolated Google sign-in has not been confirmed by Tempa")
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
    let mut process = to_process(&cli_command(provider, cli, args, profile));
    let output = match run_with_timeout(&mut process, timeout) {
        Ok(output) => output,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            return unknown("the status check timed out");
        }
        Err(e) => return unknown(format!("could not run the CLI: {}", e.kind())),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let success = output.status.success();
    match provider {
        "claude-code" => match parse_claude(&stdout) {
            AuthStatus::SignedIn { .. } if !success => {
                unknown("the status output and exit code disagree")
            }
            status => status,
        },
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
pub fn logout(provider: &str, cli: &Path, profile: &Profile<'_>) -> io::Result<()> {
    if let ("antigravity", Some(dir)) = (provider, profile.dir) {
        for path in AGY_TOKEN_FILES
            .iter()
            .map(|name| dir.join(AGY_APP_DATA).join(name))
            .chain(std::iter::once(dir.join(AGY_LOGIN_MARKER)))
        {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        return Ok(());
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
        l.env.push((
            "GOOGLE_APPLICATION_CREDENTIALS".into(),
            "/other-profile".into(),
        ));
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
        assert_eq!(
            env_of(&l.env, "AGY_CLI_FORCE_FILE_TOKEN_STORAGE"),
            Some("1")
        );
        assert_eq!(env_of(&l.env, "AGY_CLI_DISABLE_AUTO_UPDATE"), Some("true"));
        assert_eq!(env_of(&l.env, "GOOGLE_APPLICATION_CREDENTIALS"), None);
        assert!(
            l.env_remove
                .iter()
                .any(|k| k == "GOOGLE_APPLICATION_CREDENTIALS")
        );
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
            ("Could not determine whether you are signed in", true),
            ("Run login to get logged in", true),
            ("Signed in? See the documentation", true),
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
    fn providers_without_a_status_command_are_unknown() {
        for provider in ["gemini", "fx", "pi", "custom"] {
            let s = status(
                provider,
                Path::new("/nonexistent"),
                &DEFAULT,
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
            Duration::from_secs(1),
        );
        assert!(matches!(s, AuthStatus::Unknown { .. }), "{s:?}");
    }

    #[test]
    fn antigravity_needs_scoped_success_and_a_local_login_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let profile = isolated(dir.path());
        let cli = Path::new("/nonexistent");
        let timeout = Duration::from_secs(1);
        assert_eq!(
            status("antigravity", cli, &profile, timeout),
            AuthStatus::SignedOut
        );

        prepare_profile("antigravity", dir.path(), AuthMode::OfficialCli).unwrap();
        let token = dir.path().join("antigravity-acp").join("acp_token.json");
        std::fs::write(&token, "").unwrap();
        assert_eq!(
            status("antigravity", cli, &profile, timeout),
            AuthStatus::SignedOut
        );
        std::fs::write(&token, "{}").unwrap();
        assert!(matches!(
            status("antigravity", cli, &profile, timeout),
            AuthStatus::Unknown { .. }
        ));
        let login = AntigravityLoginAttempt::begin(&profile).unwrap();
        assert!(
            !login.record_success().unwrap(),
            "a stale artifact stays unconfirmed"
        );
        std::fs::write(&token, "new test artifact").unwrap();
        assert!(login.record_success().unwrap());
        assert_eq!(
            status("antigravity", cli, &profile, timeout),
            AuthStatus::SignedIn { detail: None }
        );
        logout("antigravity", cli, &profile).unwrap();
        assert!(!token.exists());
        logout("antigravity", cli, &profile).unwrap();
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
            "[ -z \"${HOME+x}\" ] && [ \"$TEMPA_TEST_SET\" = 1 ] && [ \"$PATH\" = /tempa/path ] && echo ok",
        );
        let cmd = CliCommand {
            program: script,
            args: Vec::new(),
            env: vec![
                ("TEMPA_TEST_SET".into(), "1".into()),
                ("PATH".into(), "/tempa/path".into()),
            ],
            env_remove: vec!["HOME".into()],
        };
        let out = run_with_timeout(&mut to_process(&cmd), Duration::from_secs(10)).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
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
    fn status_runs_the_cli_with_scrubbed_env() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_cli(
            dir.path(),
            "if [ \"$1 $2 $3\" = \"auth status --json\" ] && [ -z \"$CLAUDECODE\" ]; then\n  echo '{\"loggedIn\":true,\"email\":\"a@b.c\"}'\nelse\n  echo '{\"loggedIn\":false}'\nfi",
        );
        let s = status("claude-code", &script, &DEFAULT, Duration::from_secs(10));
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
            let got = status(provider, &script, &DEFAULT, Duration::from_secs(10));
            match want {
                AuthStatus::Unknown { .. } => {
                    assert!(matches!(got, AuthStatus::Unknown { .. }), "{body}: {got:?}")
                }
                want => assert_eq!(got, want, "{body}"),
            }
        }
    }
}
