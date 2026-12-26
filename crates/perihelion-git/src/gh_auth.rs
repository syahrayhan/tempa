//! The one place that decides which GitHub credential a `gh` call carries. Every `gh` call of
//! Perihelion is built by `pr::cli_command`, which asks [`gh_env`].
//!
//! A token only ever goes into the environment of the `gh` process that needs it: never into an
//! argument, an error or a log. Without a saved token or a chosen login nothing is added and
//! `gh` runs as the user set it up.
//!
//! The order is T3 Code's: a token saved in Settings, then a token variable of this process,
//! then the login chosen for the repository, its owner or its host, then `gh`'s active login.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::git::{Git, run_with_input};
use crate::{Error, RepoId, Result};

/// Time limit for a call that only reads the login, so a stuck keyring does not hang the rest.
const AUTH_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 15 });

/// Reads the token saved for a host; `Err` says why it cannot be read.
pub type ReadToken = dyn Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync;

/// The `gh` logins chosen on one host. Owners and `owner/name` repositories are lowercase.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostLogins {
    /// The host's account.
    pub account: Option<String>,
    pub owners: BTreeMap<String, String>,
    pub repositories: BTreeMap<String, String>,
}

impl HostLogins {
    /// The logins chosen for `repository` (`owner/name`, or an owner), the most specific
    /// first. A login `gh` no longer holds gives way to the next.
    pub fn chosen(&self, repository: Option<&str>) -> Vec<&str> {
        let key = repository.map(str::to_ascii_lowercase);
        let owner = key.as_deref().and_then(|k| k.split('/').next());
        let mut chosen: Vec<&str> = Vec::new();
        for login in [
            key.as_deref().and_then(|k| self.repositories.get(k)),
            owner.and_then(|o| self.owners.get(o)),
            self.account.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !chosen.contains(&login.as_str()) {
                chosen.push(login);
            }
        }
        chosen
    }

    pub fn is_empty(&self) -> bool {
        self.account.is_none() && self.owners.is_empty() && self.repositories.is_empty()
    }
}

/// A name `gh` can have for an account; nothing that reads as a flag.
pub fn is_github_login(login: &str) -> bool {
    (1..=100).contains(&login.len())
        && !login.starts_with('-')
        && login
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

/// What Settings say about GitHub sign-in.
#[derive(Clone)]
pub struct GhAccounts {
    /// The chosen logins by lowercase host.
    pub hosts: BTreeMap<String, HostLogins>,
    /// Lowercase hosts with a token saved in Settings.
    pub saved: BTreeSet<String>,
    pub read_token: Arc<ReadToken>,
}

static ACCOUNTS: RwLock<Option<GhAccounts>> = RwLock::new(None);

/// Replaces what [`gh_env`] reads; `None` leaves every call to `gh`'s own sign-in.
pub fn set_gh_accounts(accounts: Option<GhAccounts>) {
    *ACCOUNTS.write().unwrap_or_else(PoisonError::into_inner) = accounts;
}

fn accounts() -> Option<GhAccounts> {
    ACCOUNTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// A bare host name, so that nothing else (a path, a user, a port range) reaches `gh`.
pub fn is_github_host(host: &str) -> bool {
    let (name, port) = host.split_once(':').unwrap_or((host, ""));
    port.len() <= 5
        && port.chars().all(|c| c.is_ascii_digit())
        && !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

/// Hosts `gh` reads `GH_TOKEN` for: github.com and GHE.com with data residency.
pub fn is_github_dot_com(host: &str) -> bool {
    host == "github.com" || host.ends_with(".ghe.com")
}

/// The variable of this process that already signs `gh` in to `host`, if any.
pub fn env_token_variable(host: &str) -> Option<&'static str> {
    let named_host = std::env::var("GH_HOST").is_ok_and(|h| h.trim().eq_ignore_ascii_case(host));
    let names: &[&'static str] = if is_github_dot_com(host) {
        &["GH_TOKEN", "GITHUB_TOKEN"]
    } else if named_host {
        &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
    } else {
        &[]
    };
    names
        .iter()
        .copied()
        .find(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()))
}

/// The variable that hands `gh` a token for `host`.
fn token_variable(host: &str) -> &'static str {
    if is_github_dot_com(host) {
        "GH_TOKEN"
    } else {
        "GH_ENTERPRISE_TOKEN"
    }
}

thread_local! {
    static ACTING_ON: RefCell<Option<Target>> = const { RefCell::new(None) };
}

/// Ends [`acting_on`].
pub(crate) struct ActingOn(Option<Target>);

impl Drop for ActingOn {
    fn drop(&mut self) {
        ACTING_ON.set(self.0.take());
    }
}

/// Names the repository of the `gh` calls this thread makes while the guard lives, for those
/// whose arguments only hold a node id.
pub(crate) fn acting_on(repo: &RepoId) -> ActingOn {
    ActingOn(ACTING_ON.replace(Some(Target {
        host: repo.domain.to_ascii_lowercase(),
        // A bare name has no owner to choose a login by.
        repository: Some(repo.path.to_ascii_lowercase()).filter(|path| path.contains('/')),
    })))
}

/// The host and repository (`owner/name`) a `gh` call acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) host: String,
    pub(crate) repository: Option<String>,
}

/// Reads the target from the arguments, else from the remotes of `dir` as `gh` itself would.
pub(crate) fn target(dir: &Path, args: &[String]) -> Target {
    if let Some(named) = ACTING_ON.with_borrow(Clone::clone) {
        return named;
    }
    let mut host = None;
    let mut repository = None;
    let (mut owner, mut name) = (None, None);
    let api = args.first().is_some_and(|a| a == "api");
    let mut rest = args.iter().enumerate();
    while let Some((at, arg)) = rest.next() {
        match arg.as_str() {
            // Free text must never read as a flag or a repository.
            "--title" | "--body" | "--subject" => {
                rest.next();
            }
            "--hostname" => host = rest.next().map(|(_, v)| v.to_ascii_lowercase()),
            "-R" | "--repo" => {
                if let Some((_, value)) = rest.next() {
                    let (of_host, of_repo) = repository_argument(value);
                    host = host.or(of_host);
                    repository = of_repo;
                }
            }
            _ if api && arg.starts_with("repos/") => {
                let mut parts = arg.split(['/', '?']).skip(1);
                if let (Some(o), Some(n)) = (parts.next(), parts.next()) {
                    repository = Some(format!("{o}/{n}"));
                }
            }
            _ if api && arg.starts_with("owner=") => owner = Some(&arg["owner=".len()..]),
            _ if api && arg.starts_with("name=") => name = Some(&arg["name=".len()..]),
            _ if api && arg.starts_with("repo=") => name = name.or(Some(&arg["repo=".len()..])),
            // `gh pr view <url>`.
            _ if at == 2 && arg.starts_with("https://") => {
                if let Some(of) = crate::RepoId::from_pr_url(arg) {
                    host = host.or(Some(of.domain));
                    repository = Some(of.path);
                }
            }
            _ => {}
        }
    }
    if let (None, Some(owner), Some(name)) = (&repository, owner, name) {
        repository = Some(format!("{owner}/{name}"));
    }
    // `gh` fills `{owner}` and `{repo}` (or `:owner` and `:repo`) from the repository it picks.
    let filled = repository.as_ref().is_some_and(|r| r.contains(['{', ':']));
    if filled {
        repository = None;
    }
    if args.first().is_some_and(|a| a == "repo") && args.get(1).is_some_and(|a| a == "create") {
        // Nothing exists yet: the name says the owner, `GH_HOST` the server.
        repository = args.get(2).filter(|n| n.contains('/')).cloned();
        host = host.or_else(|| Some(default_host()));
    }
    if host.is_none() || (repository.is_none() && (!api || filled)) {
        let base = base_repository(dir, host.as_deref());
        if let Some(base) = base {
            host = host.or(Some(base.0));
            repository = repository.or(Some(base.1));
        }
    }
    Target {
        host: host.unwrap_or_else(default_host),
        repository: repository.map(|r| r.to_ascii_lowercase()),
    }
}

fn default_host() -> String {
    std::env::var("GH_HOST")
        .ok()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "github.com".to_owned())
}

/// `[host/]owner/repo` or a web address.
fn repository_argument(value: &str) -> (Option<String>, Option<String>) {
    let value = value.trim().trim_end_matches('/');
    let bare = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    let parts: Vec<&str> = bare.unwrap_or(value).split('/').collect();
    match parts.as_slice() {
        [host, owner, name] => (
            Some(host.to_ascii_lowercase()),
            Some(format!("{owner}/{name}")),
        ),
        [owner, name] => (None, Some(format!("{owner}/{name}"))),
        _ => (None, None),
    }
}

/// The repository `gh` picks in `dir` when none is named: what `gh repo set-default` wrote, else
/// the remote called `upstream`, `github`, `origin`, or the first.
fn base_repository(dir: &Path, on_host: Option<&str>) -> Option<(String, String)> {
    let run = |args: &[&str]| {
        Git::new(dir, args.iter().copied())
            .allow_exit(1)
            .run()
            .map(|out| out.text())
            .unwrap_or_default()
    };
    let listed = run(&["remote", "-v"]);
    let remotes: Vec<(&str, String, String)> = listed
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once('\t')?;
            let url = rest.strip_suffix(" (fetch)")?;
            let (host, path) = crate::items::web_address(url)?;
            Some((name, host.to_ascii_lowercase(), path))
        })
        .collect();
    let host = on_host.map(str::to_owned).or_else(|| {
        let of_origin = remotes.iter().find(|r| r.0 == "origin");
        of_origin.or_else(|| remotes.first()).map(|r| r.1.clone())
    })?;
    let mut here: Vec<_> = remotes.iter().filter(|r| r.1 == host).collect();
    let resolved = run(&["config", "--get-regexp", "^remote\\..*\\.gh-resolved$"]);
    for line in resolved.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let remote = key
            .strip_prefix("remote.")
            .and_then(|k| k.strip_suffix(".gh-resolved"));
        let Some(picked) = here.iter().find(|r| Some(r.0) == remote) else {
            continue;
        };
        let path = if value == "base" {
            picked.2.clone()
        } else {
            value.to_owned()
        };
        return Some((host, path));
    }
    here.sort_by_key(|r| {
        ["upstream", "github", "origin"]
            .iter()
            .position(|n| r.0.eq_ignore_ascii_case(n))
            .unwrap_or(3)
    });
    let picked = here.first()?;
    Some((host.clone(), picked.2.clone()))
}

/// The variables that sign the `gh` call with `args` in `dir` in as Settings say; none when
/// Settings say nothing, so that `gh` does what it would do by itself.
///
/// # Errors
/// When a saved token or a chosen login's token cannot be read: the call must not go out
/// under another account.
pub(crate) fn gh_env(dir: &Path, args: &[String]) -> Result<Vec<(&'static str, String)>> {
    let Some(accounts) = accounts() else {
        return Ok(Vec::new());
    };
    let target = target(dir, args);
    let host = target.host.as_str();
    if accounts.saved.contains(host) {
        let token = (accounts.read_token)(host)
            .ok()
            .flatten()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                Error::InvalidInput(format!(
                    "The GitHub token saved for {host} can't be read. Save it again in Settings \
                     → Source control & issues."
                ))
            })?;
        return Ok(signed_in(host, token));
    }
    let token = chosen_login(&accounts, host, target.repository.as_deref())?;
    Ok(token.map_or_else(Vec::new, |token| signed_in(host, token)))
}

/// What to keep an answer by that depends on who is signed in: one name for all repositories of
/// a server, unless Settings choose other logins for some.
pub fn gh_account_key(repo: &RepoId) -> String {
    let host = repo.domain.to_ascii_lowercase();
    let accounts = ACCOUNTS.read().unwrap_or_else(PoisonError::into_inner);
    let logins = accounts
        .as_ref()
        .filter(|accounts| !accounts.saved.contains(&host))
        .and_then(|accounts| accounts.hosts.get(&host));
    match logins.map(|logins| logins.chosen(Some(&repo.path)).join(" ")) {
        Some(chosen) if !chosen.is_empty() => format!("{host} {chosen}"),
        _ => host,
    }
}

/// What Settings choose that the `GH_TOKEN` of an agent depends on: the logins of github.com and
/// GHE.com hosts without a saved token. Compare two to see whether a running agent is out of date.
pub fn gh_agent_choices() -> BTreeMap<String, HostLogins> {
    let Some(GhAccounts { hosts, saved, .. }) = accounts() else {
        return BTreeMap::new();
    };
    hosts
        .into_iter()
        .filter(|(host, logins)| {
            is_github_dot_com(host) && !saved.contains(host) && !logins.is_empty()
        })
        .collect()
}

/// The token an agent working in `dir` gets as `GH_TOKEN`, so that its own `gh` acts as the
/// login chosen for that repository. A saved or environment token is never handed over, and an
/// Enterprise Server keeps `gh`'s own login: `gh` sends `GH_TOKEN` to whatever github.com or
/// GHE.com host a command names, but to no other.
///
/// # Errors
/// When the chosen login's token cannot be read.
pub fn gh_agent_token(dir: &Path) -> Result<Option<String>> {
    let choices = gh_agent_choices();
    if choices.is_empty() {
        return Ok(None);
    }
    // An agent keeps `GH_REPO`, which `gh` takes over the remotes.
    let named = std::env::var("GH_REPO").ok().and_then(|value| {
        let (host, repository) = repository_argument(&value);
        Some((
            host.unwrap_or_else(default_host),
            repository?.to_ascii_lowercase(),
        ))
    });
    let Some((host, repository)) = named.or_else(|| gh_repository(dir)) else {
        return Ok(None);
    };
    match accounts() {
        Some(accounts) if choices.contains_key(&host) => {
            chosen_login(&accounts, &host, Some(&repository))
        }
        _ => Ok(None),
    }
}

/// The token of the login Settings choose for a repository, when a choice applies: not when a
/// token variable of this process comes first, nor when `gh` holds none of the chosen logins.
fn chosen_login(
    accounts: &GhAccounts,
    host: &str,
    repository: Option<&str>,
) -> Result<Option<String>> {
    let Some(logins) = accounts.hosts.get(host) else {
        return Ok(None);
    };
    if env_token_variable(host).is_some() {
        return Ok(None);
    }
    for login in logins.chosen(repository) {
        if let Some(token) = login_token(host, login)? {
            return Ok(Some(token));
        }
    }
    Ok(None)
}

/// The token `gh` keeps for `login` on `host`; `None` when it has none.
fn login_token(host: &str, login: &str) -> Result<Option<String>> {
    if !is_github_login(login) || !is_github_host(host) {
        return Ok(None);
    }
    let mut cmd = auth_command(&["auth", "token", "--hostname", host, "--user", login]);
    // `gh` answers with these variables instead of the login it was asked for.
    for var in TOKEN_VARIABLES {
        cmd.env_remove(var);
    }
    let Some(out) = run_auth(cmd)? else {
        return Ok(None);
    };
    let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && !token.is_empty() {
        return Ok(Some(token));
    }
    let said = String::from_utf8_lossy(&out.stderr);
    // A `gh` before 2.40 holds one login per host, so there is nothing to choose.
    if said.contains("no oauth token") || said.contains("unknown flag: --user") {
        return Ok(None);
    }
    // What `gh` printed stays out of the message: it was asked for a token.
    Err(Error::InvalidInput(format!(
        "gh couldn't hand over the login {login} for {host}. Check `gh auth status`."
    )))
}

const TOKEN_VARIABLES: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// The repository `gh` acts on in `dir` when none is named: its host and `owner/name`.
pub fn gh_repository(dir: &Path) -> Option<(String, String)> {
    let (host, path) = base_repository(dir, None)?;
    Some((host, path.to_ascii_lowercase()))
}

fn signed_in(host: &str, token: String) -> Vec<(&'static str, String)> {
    vec![
        (token_variable(host), token),
        // `gh` takes only remotes of hosts it knows, and must not take one on another host
        // than this token's.
        ("GH_HOST", host.to_owned()),
        // `gh` prints requests when `GH_DEBUG` is set.
        ("GH_DEBUG", String::new()),
    ]
}

/// A `gh` command for what is asked of the sign-in itself, with no repository.
fn auth_command(args: &[&str]) -> Command {
    let mut cmd = Command::new("gh");
    cmd.args(args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .env("NO_COLOR", "1")
        .env("GH_DEBUG", "")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env_remove("GH_REPO")
        .env_remove("GH_HOST");
    cmd
}

fn run_auth(mut cmd: Command) -> Result<Option<std::process::Output>> {
    if crate::forge::is_off(crate::PrHost::GitHub) {
        return Err(Error::InvalidInput(
            "GitHub is switched off in Settings \u{2192} Source control.".to_owned(),
        ));
    }
    match run_with_input(&mut cmd, None, AUTH_TIMEOUT, 1024 * 1024) {
        Ok(out) => Ok(Some(out)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // These calls only ask about the sign-in: nothing was sent, so not `Error::unsure`.
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(Error::InvalidInput(
            "gh didn't answer about its sign-in in time. Check `gh auth status`.".to_owned(),
        )),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Asks GitHub who `token` is, which tells whether `host` accepts it.
///
/// # Errors
/// When `gh` is missing, or the host turns the token down or cannot be reached. The message
/// never holds the token.
pub fn check_github_token(host: &str, token: &str) -> Result<String> {
    if !is_github_host(host) {
        return Err(Error::InvalidInput(format!("`{host}` is not a host name.")));
    }
    let mut cmd = auth_command(&["api", "--hostname", host, "user", "--jq", ".login"]);
    cmd.env(token_variable(host), token);
    let out = run_auth(cmd)?.ok_or_else(|| {
        Error::InvalidInput("The GitHub CLI (gh) isn't installed. Install it first.".to_owned())
    })?;
    let login = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && !login.is_empty() {
        return Ok(login);
    }
    let said = String::from_utf8_lossy(&out.stderr).replace(token, "***");
    Err(Error::InvalidInput(format!(
        "{host} did not accept the token: {}",
        said.trim()
    )))
}

/// One login `gh` holds, or that a variable of this process gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhLogin {
    pub host: String,
    pub login: String,
    pub active: bool,
    pub ok: bool,
    /// The variable the token comes from, when `gh` did not store it itself.
    pub variable: Option<String>,
}

/// Every login of `gh auth status`; `Ok(None)` when `gh` is not installed.
///
/// # Errors
/// When `gh` is older than 2.81.0, which cannot say its logins as JSON.
pub fn gh_logins() -> Result<Option<Vec<GhLogin>>> {
    let Some(out) = run_auth(auth_command(&["auth", "status", "--json", "hosts"]))? else {
        return Ok(None);
    };
    parse_logins(&String::from_utf8_lossy(&out.stdout))
        .map(Some)
        .ok_or_else(|| {
            Error::InvalidInput("Update gh to 2.81.0 or newer to see its logins.".to_owned())
        })
}

fn parse_logins(json: &str) -> Option<Vec<GhLogin>> {
    let hosts = serde_json::from_str::<Value>(json).ok()?;
    let entries = hosts.get("hosts")?.as_object()?;
    Some(
        entries
            .values()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|entry| {
                let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or("").trim();
                let (host, login) = (text("host").to_ascii_lowercase(), text("login").to_owned());
                if host.is_empty() || login.is_empty() {
                    return None;
                }
                let source = text("tokenSource");
                Some(GhLogin {
                    host,
                    login,
                    active: entry.get("active").and_then(Value::as_bool) == Some(true),
                    ok: text("state") == "success",
                    variable: source.ends_with("_TOKEN").then(|| source.to_owned()),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(args: &[&str]) -> Target {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        target(Path::new("/nonexistent"), &args)
    }

    #[test]
    fn a_call_names_its_host_and_repository() {
        let on = |host: &str, repo: Option<&str>| Target {
            host: host.to_owned(),
            repository: repo.map(str::to_owned),
        };
        assert_eq!(
            of(&["pr", "diff", "5", "-R", "GitHub.com/Acme/App"]),
            on("github.com", Some("acme/app"))
        );
        assert_eq!(
            of(&["run", "view", "-R", "acme.ghe.com/o/r"]),
            on("acme.ghe.com", Some("o/r"))
        );
        assert_eq!(
            of(&[
                "api",
                "--hostname",
                "git.acme.test",
                "repos/o/r/issues?per_page=100"
            ]),
            on("git.acme.test", Some("o/r"))
        );
        assert_eq!(
            of(&[
                "api",
                "--hostname",
                "github.com",
                "graphql",
                "-f",
                "owner=o",
                "-F",
                "repo=r"
            ]),
            on("github.com", Some("o/r"))
        );
        assert_eq!(
            of(&["api", "--hostname", "github.com", "user"]),
            on("github.com", None)
        );
        // A title is not a flag.
        assert_eq!(
            of(&["pr", "create", "--title", "-R", "--hostname", "github.com"]),
            on("github.com", None)
        );
    }

    #[test]
    fn the_most_specific_choice_comes_first() {
        let logins = HostLogins {
            account: Some("host".into()),
            owners: [("acme".to_owned(), "work".to_owned())].into(),
            repositories: [("acme/app".to_owned(), "bot".to_owned())].into(),
        };
        assert_eq!(logins.chosen(Some("Acme/App")), ["bot", "work", "host"]);
        assert_eq!(logins.chosen(Some("acme/other")), ["work", "host"]);
        assert_eq!(logins.chosen(Some("acme")), ["work", "host"]);
        assert_eq!(logins.chosen(Some("o/r")), ["host"]);
        assert_eq!(logins.chosen(None), ["host"]);
        assert!(!is_github_login("-x") && !is_github_login("a b") && is_github_login("a_b-1"));
    }

    #[test]
    fn a_node_id_call_takes_the_named_repository() {
        let repo = RepoId::from_pr_url("https://github.com/Acme/App/pull/1").unwrap();
        let args = ["api", "--hostname", "github.com", "graphql"];
        {
            let _of = acting_on(&repo);
            assert_eq!(of(&args).repository.as_deref(), Some("acme/app"));
            // A new repository named without its owner.
            let bare = RepoId {
                path: "app".into(),
                ..repo
            };
            let _of = acting_on(&bare);
            assert_eq!(of(&args).repository, None);
        }
        assert_eq!(of(&args).repository, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_in_question_that_hangs_sent_nothing() {
        let mut hung = Command::new("sleep");
        hung.arg("30");
        let error = run_auth(hung).unwrap_err();
        assert!(!error.unsure(), "{error}");
        assert!(error.to_string().contains("in time"), "{error}");
    }

    #[test]
    fn only_a_bare_host_is_one() {
        for host in ["github.com", "acme.ghe.com", "git.acme.test:8443"] {
            assert!(is_github_host(host), "{host}");
        }
        for host in ["", "a/b", "a@b", "-x.com", "A.com", "a b", "a..b", "a:1x"] {
            assert!(!is_github_host(host), "{host}");
        }
    }

    #[test]
    fn logins_are_read_from_json() {
        let json = r#"{"hosts":{"github.com":[
            {"host":"github.com","login":"work","state":"success","active":true},
            {"host":"github.com","login":"old","state":"error","active":false},
            {"host":"github.com","login":"ci","state":"success","active":false,"tokenSource":"GH_TOKEN"}]}}"#;
        let logins = parse_logins(json).unwrap();
        assert_eq!(logins.len(), 3);
        assert!(logins[0].active && logins[0].ok && logins[0].variable.is_none());
        assert!(!logins[1].ok);
        assert_eq!(logins[2].variable.as_deref(), Some("GH_TOKEN"));
        assert!(parse_logins("unknown flag: --json").is_none());
    }
}
