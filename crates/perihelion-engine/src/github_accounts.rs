//! The GitHub tokens and logins chosen in Settings, and what the Source control page says about
//! which account is used. Which credential a `gh` call carries is decided in `perihelion-git`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use perihelion_acp::AgentLaunch;
use perihelion_git::{GhAccounts, GhLogin, HostLogins};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::secrets::{EnvVar, VarKind};

/// The scope of the saved tokens in the secret store; a row's name is its host.
const SCOPE: &str = "github-token";

/// Which choice of login to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginScope {
    /// The host's account.
    Host,
    /// Every repository of one owner.
    Owner(String),
    /// One `owner/name` repository.
    Repository(String),
}

/// The `gh` login choice of one project's repository, for its settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubProjectAccount {
    pub host: String,
    /// `owner/name`.
    pub repository: String,
    /// The logins `gh` can hand over for this host.
    pub logins: Vec<String>,
    /// The repository's own choice.
    pub choice: Option<String>,
    /// What it uses without one.
    pub default: Option<String>,
    /// A variable of this process that comes before any choice.
    pub variable: Option<String>,
    /// A saved token comes before any choice.
    pub saved: bool,
}

/// What the Source control page shows for one GitHub host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubHost {
    pub host: String,
    /// The account Perihelion's calls act as; `None` when nothing signs in.
    pub account: Option<String>,
    /// What signs in and why it wins.
    pub used: String,
    /// A token is saved for this host.
    pub saved: bool,
    /// The logins `gh` holds for this host.
    pub logins: Vec<GhLogin>,
    /// The logins chosen for it.
    pub choice: HostLogins,
    /// The `owner/name` of each project on it, sorted.
    pub repositories: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubStatus {
    pub hosts: Vec<GithubHost>,
    /// Why `gh` could not say its logins.
    pub problem: Option<String>,
}

impl Engine {
    /// The hosts with a token saved in Settings.
    pub fn github_token_hosts(&self) -> Result<Vec<String>> {
        let settings = self.settings()?;
        Ok(settings.github_tokens.into_iter().map(|v| v.name).collect())
    }

    /// Saves `token` for `host` in the secret store after GitHub accepted it; an empty token
    /// removes the saved one.
    ///
    /// # Errors
    /// When the host or token is not usable, GitHub turns it down, or it cannot be saved. No
    /// message holds the token.
    pub fn set_github_token(&self, host: &str, token: &str) -> Result<()> {
        let host = host.trim().to_ascii_lowercase();
        if !perihelion_git::is_github_host(&host) {
            return Err(Error::Invalid(format!("`{host}` is not a host name.")));
        }
        let token = token.trim();
        if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(Error::Invalid("A token holds no spaces.".to_owned()));
        }
        if !token.is_empty() {
            perihelion_git::check_github_token(&host, token)?;
        }
        {
            let _secrets = self.secrets_write();
            let old = self.settings()?.github_tokens;
            let mut rows: Vec<EnvVar> = old
                .iter()
                .filter(|v| v.name != host)
                .map(|v| EnvVar {
                    value: String::new(),
                    keep_saved: true,
                    ..v.clone()
                })
                .collect();
            if !token.is_empty() {
                rows.push(EnvVar {
                    name: host,
                    value: token.to_owned(),
                    sensitive: true,
                    ..EnvVar::default()
                });
            }
            let rows = self.store_vars(SCOPE, VarKind::Env, &old, rows)?;
            match self.update_settings(|s| s.github_tokens = rows.clone()) {
                Ok(_) => self.drop_secrets(SCOPE, &old, &rows),
                Err(error) => {
                    self.drop_secrets(SCOPE, &rows, &old);
                    return Err(error);
                }
            }
            self.forget_old_plain_text(&rows);
        }
        self.apply_github_accounts();
        Ok(())
    }

    /// Chooses the `gh` login for a host, an owner or a repository; `None` removes the choice.
    pub fn set_github_login(
        &self,
        host: &str,
        scope: LoginScope,
        login: Option<&str>,
    ) -> Result<()> {
        let host = host.trim().to_ascii_lowercase();
        let login = login.map(str::to_owned);
        if !perihelion_git::is_github_host(&host)
            || login
                .as_deref()
                .is_some_and(|l| !perihelion_git::is_github_login(l))
        {
            return Err(Error::Invalid("That login can't be chosen.".to_owned()));
        }
        self.update_settings(|s| {
            let choice = s.github_logins.entry(host.clone()).or_default();
            let (rules, key) = match &scope {
                LoginScope::Host => {
                    choice.account = login.clone();
                    (None, "")
                }
                LoginScope::Owner(owner) => (Some(&mut choice.owners), owner.as_str()),
                LoginScope::Repository(name) => (Some(&mut choice.repositories), name.as_str()),
            };
            if let Some(rules) = rules {
                let key = key.to_ascii_lowercase();
                match login.clone() {
                    Some(login) => rules.insert(key, login),
                    None => rules.remove(&key),
                };
            }
            if choice.is_empty() {
                s.github_logins.remove(&host);
            }
        })?;
        self.apply_github_accounts();
        Ok(())
    }

    /// The login choice for the project at `path`; `None` when there is nothing to choose.
    /// Calls `git` and `gh`, so run it off the UI thread.
    pub fn github_project_account(&self, path: &str) -> Option<GithubProjectAccount> {
        let (host, repository) = self.github_repository(path)?;
        let all = perihelion_git::gh_logins().ok().flatten()?;
        let logins: Vec<&GhLogin> = all
            .iter()
            .filter(|l| l.host == host && l.ok && l.variable.is_none())
            .collect();
        let settings = self.settings().ok()?;
        let chosen = settings.github_logins.get(&host);
        let choice = chosen.and_then(|c| c.repositories.get(&repository).cloned());
        if logins.len() < 2 && choice.is_none() {
            return None;
        }
        let owner = repository.split('/').next().unwrap_or_default();
        let held = |name: &&str| logins.iter().any(|l| l.login == *name);
        let default = chosen
            .and_then(|c| c.chosen(Some(owner)).into_iter().find(held))
            .map(str::to_owned)
            .or_else(|| logins.iter().find(|l| l.active).map(|l| l.login.clone()));
        Some(GithubProjectAccount {
            variable: perihelion_git::env_token_variable(&host).map(str::to_owned),
            saved: settings.github_tokens.iter().any(|v| v.name == host),
            logins: logins.iter().map(|l| l.login.clone()).collect(),
            host,
            repository,
            choice,
            default,
        })
    }

    /// The host and `owner/name` `gh` acts on in the project at `path`.
    pub fn github_repository(&self, path: &str) -> Option<(String, String)> {
        perihelion_git::gh_repository(std::path::Path::new(path))
    }

    fn github_token(&self, host: &str) -> Result<Option<String>> {
        let rows: Vec<EnvVar> = self
            .settings()?
            .github_tokens
            .into_iter()
            .filter(|v| v.name == host)
            .collect();
        Ok(self.load_vars(SCOPE, &rows)?.pop().map(|(_, value)| value))
    }

    /// Adds the chosen login's token as `GH_TOKEN` to the agent `provider`, about to start in
    /// `workdir`, unless it keeps its own sign-in. Returns what was chosen then; `None` when no
    /// choice can reach this agent. Blocks.
    pub(crate) fn hand_github_token(
        &self,
        provider: &str,
        launch: &mut AgentLaunch,
        workdir: &Path,
    ) -> Result<Option<BTreeMap<String, HostLogins>>> {
        let own = |(name, _): &(String, String)| name == "GH_TOKEN" || name == "GITHUB_TOKEN";
        if provider == "cursor" || launch.env.iter().any(own) {
            return Ok(None);
        }
        let chosen = perihelion_git::gh_agent_choices();
        if let Some(token) = perihelion_git::gh_agent_token(workdir)? {
            launch.env.push(("GH_TOKEN".to_owned(), token));
        }
        Ok(Some(chosen))
    }

    /// Records what the Claude with process id `pid` was started with.
    pub(crate) fn note_claude_github(&self, pid: u32, chosen: BTreeMap<String, HostLogins>) {
        self.inner
            .claude_github
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid, chosen);
    }

    /// Whether the Claude with process id `pid` started before the GitHub accounts chosen now.
    /// Claude takes a change on its next turn; other agents keep theirs until they are started
    /// again.
    pub fn github_login_changed(&self, pid: u32) -> bool {
        self.inner
            .claude_github
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&pid)
            .is_some_and(|then| *then != perihelion_git::gh_agent_choices())
    }

    /// Hands the saved sign-in choices to the calls `perihelion-git` makes.
    pub(crate) fn apply_github_accounts(&self) {
        // Read and stored as one, so two changes at once can't leave the older one in place.
        static APPLYING: Mutex<()> = Mutex::new(());
        let _applying = APPLYING.lock().unwrap_or_else(PoisonError::into_inner);
        let settings = match self.settings() {
            Ok(settings) => settings,
            Err(error) => {
                log::warn!("reading the GitHub sign-in settings failed: {error}");
                return;
            }
        };
        let saved: BTreeSet<String> = settings.github_tokens.into_iter().map(|v| v.name).collect();
        let hosts = settings.github_logins;
        if saved.is_empty() && hosts.is_empty() {
            perihelion_git::set_gh_accounts(None);
            return;
        }
        let engine = self.clone();
        perihelion_git::set_gh_accounts(Some(GhAccounts {
            hosts,
            saved,
            read_token: Arc::new(move |host| engine.github_token(host).map_err(|e| e.to_string())),
        }));
    }

    /// Which account each GitHub host is read and written as, and why. Calls `gh`, so run it
    /// off the UI thread.
    pub fn github_status(&self) -> GithubStatus {
        let (logins, problem) = match perihelion_git::gh_logins() {
            Ok(Some(logins)) => (logins, None),
            Ok(None) => (
                Vec::new(),
                Some("The GitHub CLI (gh) isn't installed.".to_owned()),
            ),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let saved = self.github_token_hosts().unwrap_or_default();
        let choices = self.settings().map(|s| s.github_logins).unwrap_or_default();
        let projects: Vec<(String, String)> = self
            .projects()
            .unwrap_or_default()
            .iter()
            .filter_map(|p| self.github_repository(&p.root_path))
            .collect();
        let mut hosts: BTreeSet<&str> = logins.iter().map(|l| l.host.as_str()).collect();
        hosts.extend(saved.iter().map(String::as_str));
        hosts.extend(choices.keys().map(String::as_str));
        hosts.insert("github.com");
        let hosts = hosts
            .into_iter()
            .map(|host| {
                let logins: Vec<GhLogin> =
                    logins.iter().filter(|l| l.host == host).cloned().collect();
                let saved = saved.iter().any(|h| h == host);
                let choice = choices.get(host).cloned().unwrap_or_default();
                let (account, used) = self.github_account_used(host, saved, &choice, &logins);
                let repositories: BTreeSet<&String> = projects
                    .iter()
                    .filter(|(of, _)| of == host)
                    .map(|(_, repository)| repository)
                    .collect();
                GithubHost {
                    host: host.to_owned(),
                    account,
                    used,
                    saved,
                    logins,
                    choice,
                    repositories: repositories.into_iter().cloned().collect(),
                }
            })
            .collect();
        GithubStatus { hosts, problem }
    }

    fn github_account_used(
        &self,
        host: &str,
        saved: bool,
        choice: &HostLogins,
        logins: &[GhLogin],
    ) -> (Option<String>, String) {
        if saved {
            let checked = self.github_token(host).and_then(|token| {
                Ok(perihelion_git::check_github_token(
                    host,
                    &token.unwrap_or_default(),
                )?)
            });
            return match checked {
                Ok(login) => (
                    Some(login),
                    "The token saved here, which comes before GH_TOKEN and the gh login."
                        .to_owned(),
                ),
                Err(error) => (None, format!("The saved token can't be used. {error}")),
            };
        }
        if let Some(variable) = perihelion_git::env_token_variable(host) {
            let account = logins.iter().find(|l| l.variable.is_some());
            return (
                account.map(|l| l.login.clone()),
                format!("{variable} is set for Perihelion, which comes before the gh login."),
            );
        }
        let held = |name: &str| logins.iter().any(|l| l.ok && l.login == name);
        if let Some(chosen) = choice.account.as_deref().filter(|c| held(c)) {
            return (
                Some(chosen.to_owned()),
                "The login chosen for this host.".to_owned(),
            );
        }
        let gone = choice.account.as_deref().map(|gone| {
            format!("The chosen login {gone} is not signed in, so the active gh login is used.")
        });
        match logins.iter().find(|l| l.active && l.ok) {
            Some(login) => (
                Some(login.login.clone()),
                gone.unwrap_or_else(|| "The active gh login. No token is saved here.".to_owned()),
            ),
            None => (
                None,
                format!("Not signed in. Run gh auth login --hostname {host} or save a token."),
            ),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use super::*;

    const CHILD: &str = "PERIHELION_FAKE_GH";

    /// Writes what each call got, never a real token: `good-token` is the only one accepted.
    const FAKE: &str = r#"#!/bin/sh
dir=${0%/*}
echo "$* | GH_TOKEN=$GH_TOKEN GH_ENTERPRISE_TOKEN=$GH_ENTERPRISE_TOKEN" >> "$dir/calls"
# Without a named host, gh takes only remotes on github.com or GH_HOST.
case "$*" in
  *--hostname*|*" -R "*) ;;
  *)
    host=$(git remote get-url origin 2>/dev/null | sed -E 's#^(https://|git@)([^/:]+).*#\2#')
    case "$host" in
      ""|github.com|"$GH_HOST") ;;
      *) echo "none of the git remotes point to a known GitHub host" >&2; exit 1 ;;
    esac ;;
esac
case "$*" in
  "api --hostname "*" user --jq .login")
    case "$GH_TOKEN$GH_ENTERPRISE_TOKEN" in
      good-*) echo octo ;;
      *) echo "HTTP 401: Bad credentials for $GH_TOKEN" >&2; exit 1 ;;
    esac ;;
  "auth token --hostname github.com --user work") echo work-token ;;
  "auth token --hostname github.com --user bot") echo bot-token ;;
  "auth token --hostname github.com --user locked") echo "keyring is locked" >&2; exit 1 ;;
  "auth token "*) echo "no oauth token found for github.com account" >&2; exit 1 ;;
  "auth status --json hosts") echo '{"hosts":{"github.com":[{"host":"github.com","login":"me","state":"success","active":true}]}}' ;;
  "repo view --json url") echo '{"url":"https://github.acme.test/o/r"}' ;;
  *) echo '{"default_branch":"main"}' ;;
esac
"#;

    /// Runs `test` again in a process of its own with the fake `gh` first on `PATH`, which
    /// a whole process shares, as it does the sign-in choices.
    fn with_fake_gh(test: &str, run: impl FnOnce(PathBuf, Engine)) {
        let Ok(fake) = std::env::var(CHILD) else {
            let tmp = tempfile::tempdir().unwrap();
            let gh = tmp.path().join("gh");
            std::fs::write(&gh, FAKE).unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = format!(
                "{}:{}",
                tmp.path().display(),
                std::env::var("PATH").unwrap()
            );
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &format!("github_accounts::tests::{test}")])
                .env("PATH", path)
                .env("GH_CONFIG_DIR", tmp.path())
                .env(CHILD, tmp.path());
            for name in [
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_ENTERPRISE_TOKEN",
                "GITHUB_ENTERPRISE_TOKEN",
                "GH_HOST",
            ] {
                child.env_remove(name);
            }
            assert!(child.status().unwrap().success());
            return;
        };
        let fake = PathBuf::from(fake);
        let engine = Engine::in_memory(&fake.join("data")).unwrap();
        run(fake, engine);
    }

    fn calls(fake: &Path) -> String {
        let calls = std::fs::read_to_string(fake.join("calls")).unwrap_or_default();
        let _ = std::fs::remove_file(fake.join("calls"));
        calls
    }

    fn repo(host: &str) -> perihelion_git::RepoId {
        perihelion_git::RepoId::from_pr_url(&format!("https://{host}/o/r/pull/1")).unwrap()
    }

    #[test]
    fn a_saved_token_is_checked_kept_secret_and_used() {
        with_fake_gh(
            "a_saved_token_is_checked_kept_secret_and_used",
            |fake, engine| {
                let error = engine
                    .set_github_token("github.com", "bad-token")
                    .unwrap_err();
                assert!(!error.to_string().contains("bad-token"), "{error}");
                assert_eq!(engine.github_token_hosts().unwrap(), Vec::<String>::new());
                assert!(engine.set_github_token("a/b", "good-token").is_err());
                calls(&fake);

                engine
                    .set_github_token("GitHub.com", " good-token ")
                    .unwrap();
                assert_eq!(engine.github_token_hosts().unwrap(), ["github.com"]);
                let saved = serde_json::to_string(&engine.settings().unwrap()).unwrap();
                assert!(!saved.contains("good-token"));
                calls(&fake);

                let dir = fake.clone();
                perihelion_git::default_branch_of(&dir, &repo("github.com")).unwrap();
                let said = calls(&fake);
                assert!(
                    said.contains("repos/o/r | GH_TOKEN=good-token GH_ENTERPRISE_TOKEN="),
                    "{said}"
                );
                // Never an argument.
                assert!(
                    said.lines()
                        .all(|l| !l.split(" | ").next().unwrap().contains("good-token"))
                );

                // Another host gets nothing.
                perihelion_git::default_branch_of(&dir, &repo("git.acme.test")).unwrap();
                assert!(!calls(&fake).contains("good-token"));

                let status = engine.github_status();
                let github = &status.hosts[0];
                assert_eq!(github.account.as_deref(), Some("octo"));
                assert!(github.saved && github.used.starts_with("The token saved here"));
                calls(&fake);

                engine.set_github_token("github.com", "").unwrap();
                assert_eq!(engine.fake_secret_count(), 0);
                perihelion_git::default_branch_of(&dir, &repo("github.com")).unwrap();
                assert!(calls(&fake).contains("repos/o/r | GH_TOKEN= GH_ENTERPRISE_TOKEN=\n"));
                assert_eq!(
                    engine.github_status().hosts[0].account.as_deref(),
                    Some("me")
                );
            },
        );
    }

    #[test]
    fn the_chosen_login_signs_each_repository_in() {
        with_fake_gh(
            "the_chosen_login_signs_each_repository_in",
            |fake, engine| {
                use LoginScope::{Host, Owner, Repository};
                let read = |path: &str| {
                    let repo = perihelion_git::RepoId::from_pr_url(&format!(
                        "https://github.com/{path}/pull/1"
                    ))
                    .unwrap();
                    perihelion_git::default_branch_of(&fake, &repo).map(|_| {
                        let said = calls(&fake);
                        said.lines().last().unwrap().to_owned()
                    })
                };
                // Nothing chosen: nothing is asked and nothing added.
                assert!(
                    read("o/r")
                        .unwrap()
                        .ends_with("| GH_TOKEN= GH_ENTERPRISE_TOKEN=")
                );

                engine
                    .set_github_login("github.com", Host, Some("gone"))
                    .unwrap();
                engine
                    .set_github_login("github.com", Owner("Acme".into()), Some("work"))
                    .unwrap();
                engine
                    .set_github_login("github.com", Repository("acme/app".into()), Some("bot"))
                    .unwrap();
                assert!(read("Acme/App").unwrap().contains("GH_TOKEN=bot-token "));
                assert!(read("acme/other").unwrap().contains("GH_TOKEN=work-token "));
                // A login gh no longer holds falls through to the active one.
                assert!(read("o/r").unwrap().contains("GH_TOKEN= "));
                engine
                    .set_github_login("github.com", Repository("acme/app".into()), Some("gone"))
                    .unwrap();
                assert!(read("acme/app").unwrap().contains("GH_TOKEN=work-token "));

                // Any other failure refuses the call: it must not go out as someone else.
                engine
                    .set_github_login("github.com", Owner("acme".into()), Some("locked"))
                    .unwrap();
                calls(&fake);
                let error = read("acme/other").unwrap_err().to_string();
                assert!(error.contains("locked"), "{error}");
                assert!(!calls(&fake).contains("repos/"));

                // A saved token wins over every choice.
                engine.set_github_token("github.com", "good-token").unwrap();
                assert!(read("acme/app").unwrap().contains("GH_TOKEN=good-token "));

                assert!(
                    engine
                        .set_github_login("github.com", Host, Some("-x"))
                        .is_err()
                );

                // A project's settings offer the choice only where there is one.
                let project = fake.join("project");
                std::fs::create_dir_all(&project).unwrap();
                perihelion_git::init_repository(&project).unwrap();
                let remote = std::process::Command::new("git")
                    .args(["remote", "add", "origin", "git@github.com:Acme/App.git"])
                    .current_dir(&project)
                    .status()
                    .unwrap();
                assert!(remote.success());
                let account = engine
                    .github_project_account(project.to_str().unwrap())
                    .unwrap();
                assert_eq!(account.repository, "acme/app");
                assert_eq!(account.choice.as_deref(), Some("gone"));
                assert_eq!(account.default.as_deref(), Some("me"));
                assert!(account.saved);
                engine.set_github_login("github.com", Host, None).unwrap();
                engine
                    .set_github_login("github.com", Owner("acme".into()), None)
                    .unwrap();
                engine
                    .set_github_login("github.com", Repository("acme/app".into()), None)
                    .unwrap();
                assert!(engine.settings().unwrap().github_logins.is_empty());
            },
        );
    }

    #[test]
    fn an_agent_gets_the_chosen_login_as_gh_token() {
        with_fake_gh(
            "an_agent_gets_the_chosen_login_as_gh_token",
            |fake, engine| {
                use LoginScope::{Host, Owner, Repository};
                let checkout = |name: &str, url: &str| {
                    let dir = fake.join(name);
                    std::fs::create_dir_all(&dir).unwrap();
                    perihelion_git::init_repository(&dir).unwrap();
                    let added = std::process::Command::new("git")
                        .args(["remote", "add", "origin", url])
                        .current_dir(&dir)
                        .status()
                        .unwrap();
                    assert!(added.success());
                    dir
                };
                let project = checkout("project", "https://github.com/Acme/App.git");
                let server = checkout("server", "https://git.acme.test/acme/app.git");
                let handed = |provider: &str, dir: &Path, own: &[(&str, &str)]| {
                    let env = own
                        .iter()
                        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                        .collect();
                    let mut launch = AgentLaunch {
                        env,
                        ..AgentLaunch::default()
                    };
                    engine
                        .hand_github_token(provider, &mut launch, dir)
                        .map(|_| {
                            launch
                                .env
                                .into_iter()
                                .filter(|(name, _)| name == "GH_TOKEN")
                                .map(|(_, value)| value)
                                .collect::<Vec<_>>()
                        })
                };
                let none = Vec::<String>::new();

                // Nothing chosen: nothing is asked and nothing added.
                assert_eq!(handed("claude-code", &project, &[]).unwrap(), none);
                assert_eq!(calls(&fake), "");

                engine
                    .set_github_login("github.com", Owner("acme".into()), Some("work"))
                    .unwrap();
                engine
                    .set_github_login("git.acme.test", Host, Some("work"))
                    .unwrap();
                for provider in ["claude-code", "codex", "opencode", "antigravity"] {
                    assert_eq!(handed(provider, &project, &[]).unwrap(), ["work-token"]);
                }
                engine.note_claude_github(1, perihelion_git::gh_agent_choices());
                assert!(!engine.github_login_changed(1));
                assert_eq!(handed("cursor", &project, &[]).unwrap(), none);
                assert_eq!(
                    handed("claude-code", &project, &[("GITHUB_TOKEN", "own")]).unwrap(),
                    none
                );
                assert_eq!(
                    handed("claude-code", &project, &[("GH_TOKEN", "own")]).unwrap(),
                    ["own"]
                );
                // An Enterprise Server keeps `gh`'s own login.
                assert_eq!(handed("claude-code", &server, &[]).unwrap(), none);

                engine
                    .set_github_login("github.com", Repository("acme/app".into()), Some("bot"))
                    .unwrap();
                assert!(engine.github_login_changed(1));
                assert_eq!(handed("claude-code", &project, &[]).unwrap(), ["bot-token"]);

                // Never another account than the chosen one.
                engine
                    .set_github_login("github.com", Repository("acme/app".into()), Some("locked"))
                    .unwrap();
                assert!(handed("claude-code", &project, &[]).is_err());
                engine
                    .set_github_login("github.com", Repository("acme/app".into()), None)
                    .unwrap();

                // A chat's agent gets it as it starts; a model probe does not.
                let agent = fake.join("agent");
                std::fs::write(
                    &agent,
                    "#!/bin/sh\necho \"seen=$GH_TOKEN\" > \"${0%/*}/seen\"\n",
                )
                .unwrap();
                std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o700)).unwrap();
                let mut choice = engine.agents().remove(0);
                choice.launch.program = agent.to_str().unwrap().to_owned();
                choice.launch.args = Vec::new();
                choice.available = true;
                let added = engine.add_project(&project).unwrap();
                let thread = engine
                    .create_thread(&added.id, "t", crate::Isolation::ProjectRoot)
                    .unwrap();
                let seen = || std::fs::read_to_string(fake.join("seen")).unwrap();
                assert!(
                    engine
                        .connect_thread(&thread.id, &choice, &project)
                        .is_err()
                );
                assert_eq!(seen(), "seen=work-token\n");
                assert!(engine.connect(&choice, &project).is_err());
                assert_eq!(seen(), "seen=\n");

                // A saved token is never handed to an agent.
                engine.set_github_token("github.com", "good-token").unwrap();
                assert_eq!(handed("claude-code", &project, &[]).unwrap(), none);
                assert!(engine.github_login_changed(1));
            },
        );
    }

    /// A repository at `fake/name` with these remotes.
    fn checkout(fake: &Path, name: &str, remotes: &[(&str, &str)]) -> PathBuf {
        let dir = fake.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        perihelion_git::init_repository(&dir).unwrap();
        for (remote, url) in remotes {
            let added = std::process::Command::new("git")
                .args(["remote", "add", remote, url])
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(added.success());
        }
        dir
    }

    #[test]
    fn a_call_with_placeholders_takes_the_repository_gh_would_fill_in() {
        with_fake_gh(
            "a_call_with_placeholders_takes_the_repository_gh_would_fill_in",
            |fake, engine| {
                use LoginScope::{Host, Repository};
                let fork = checkout(
                    &fake,
                    "fork",
                    &[
                        ("origin", "https://github.com/o/r.git"),
                        ("upstream", "https://github.com/up/r.git"),
                    ],
                );
                engine
                    .set_github_login("github.com", Host, Some("work"))
                    .unwrap();
                engine
                    .set_github_login("github.com", Repository("up/r".into()), Some("bot"))
                    .unwrap();
                // The fake's answer is no feedback; only the call matters.
                let _ = perihelion_git::pr_feedback(&fork, 1);
                let said = calls(&fake);
                let asked = said.lines().find(|l| l.starts_with("api graphql")).unwrap();
                assert!(asked.contains("owner={owner}"), "{said}");
                assert!(said.contains("GH_TOKEN=bot-token "), "{said}");
                assert!(!said.contains("GH_TOKEN=work-token"), "{said}");
            },
        );
    }

    #[test]
    fn the_reader_of_a_list_is_the_login_chosen_for_its_repository() {
        with_fake_gh(
            "the_reader_of_a_list_is_the_login_chosen_for_its_repository",
            |fake, engine| {
                use LoginScope::{Host, Repository};
                let of = |path: &str| perihelion_git::RepoId {
                    path: path.into(),
                    ..repo("github.com")
                };
                let key = |path: &str| perihelion_git::gh_account_key(&of(path));
                assert_eq!(key("up/r"), key("o/r"));
                engine
                    .set_github_login("github.com", Host, Some("work"))
                    .unwrap();
                engine
                    .set_github_login("github.com", Repository("up/r".into()), Some("bot"))
                    .unwrap();
                assert_eq!(key("o/r"), key("o/other"));
                assert_ne!(key("Up/R"), key("o/r"));
                calls(&fake);
                // The fake names nobody; only the call matters.
                let _ = perihelion_git::viewer_login(&fake, &of("Up/R"));
                assert!(calls(&fake).contains("GH_TOKEN=bot-token "));
                let _ = perihelion_git::viewer_login(&fake, &of("o/r"));
                assert!(calls(&fake).contains("GH_TOKEN=work-token "));
            },
        );
    }

    #[test]
    fn a_saved_token_alone_reaches_an_enterprise_server() {
        with_fake_gh(
            "a_saved_token_alone_reaches_an_enterprise_server",
            |fake, engine| {
                let server = checkout(
                    &fake,
                    "server",
                    &[("origin", "https://github.acme.test/o/r.git")],
                );
                engine
                    .set_github_token("github.acme.test", "good-ent")
                    .unwrap();
                calls(&fake);
                let known = |error: Option<perihelion_git::Error>| {
                    let said = error.map(|e| e.to_string()).unwrap_or_default();
                    assert!(!said.contains("known GitHub host"), "{said}");
                };
                // What the fake answers is not read here, only that it took the call.
                known(perihelion_git::list_open_prs(&server, 5).err());
                known(perihelion_git::create_pr(&server, "t", "b", false).err());
                known(perihelion_git::pr_comment(&server, 1, "hello").err());
                known(perihelion_git::ci_status(&server).err());
                known(perihelion_git::pr_checks(&server).err());
                let said = calls(&fake);
                for call in ["pr list", "pr create", "pr comment", "pr view", "pr checks"] {
                    let line = said.lines().find(|l| l.starts_with(call));
                    let line = line.unwrap_or_else(|| panic!("no `{call}` in {said}"));
                    assert!(line.ends_with("GH_ENTERPRISE_TOKEN=good-ent"), "{line}");
                }
            },
        );
    }

    #[test]
    fn an_enterprise_token_goes_only_to_its_server() {
        with_fake_gh(
            "an_enterprise_token_goes_only_to_its_server",
            |fake, engine| {
                engine
                    .set_github_token("git.acme.test", "good-ent")
                    .unwrap();
                calls(&fake);
                perihelion_git::default_branch_of(&fake, &repo("git.acme.test")).unwrap();
                assert!(calls(&fake).contains("GH_TOKEN= GH_ENTERPRISE_TOKEN=good-ent"));
                perihelion_git::default_branch_of(&fake, &repo("github.com")).unwrap();
                assert!(!calls(&fake).contains("good-ent"));
            },
        );
    }
}
