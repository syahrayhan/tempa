//! The GitHub tokens saved in Settings, and what the Source control page says about which
//! account is used. Which credential a `gh` call carries is decided in `perihelion-git`.

use std::collections::BTreeSet;
use std::sync::Arc;

use perihelion_git::{GhAccounts, GhLogin};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::secrets::{EnvVar, VarKind};

/// The scope of the saved tokens in the secret store; a row's name is its host.
const SCOPE: &str = "github-token";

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

    fn github_token(&self, host: &str) -> Result<Option<String>> {
        let rows: Vec<EnvVar> = self
            .settings()?
            .github_tokens
            .into_iter()
            .filter(|v| v.name == host)
            .collect();
        Ok(self.load_vars(SCOPE, &rows)?.pop().map(|(_, value)| value))
    }

    /// Hands the saved sign-in choices to the calls `perihelion-git` makes.
    pub(crate) fn apply_github_accounts(&self) {
        let saved: BTreeSet<String> = match self.github_token_hosts() {
            Ok(hosts) => hosts.into_iter().collect(),
            Err(error) => {
                log::warn!("reading the GitHub sign-in settings failed: {error}");
                return;
            }
        };
        if saved.is_empty() {
            perihelion_git::set_gh_accounts(None);
            return;
        }
        let engine = self.clone();
        perihelion_git::set_gh_accounts(Some(GhAccounts {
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
        let mut hosts: BTreeSet<&str> = logins.iter().map(|l| l.host.as_str()).collect();
        hosts.extend(saved.iter().map(String::as_str));
        hosts.insert("github.com");
        let hosts = hosts
            .into_iter()
            .map(|host| {
                let logins: Vec<GhLogin> =
                    logins.iter().filter(|l| l.host == host).cloned().collect();
                let saved = saved.iter().any(|h| h == host);
                let (account, used) = self.github_account_used(host, saved, &logins);
                GithubHost {
                    host: host.to_owned(),
                    account,
                    used,
                    saved,
                    logins,
                }
            })
            .collect();
        GithubStatus { hosts, problem }
    }

    fn github_account_used(
        &self,
        host: &str,
        saved: bool,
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
        match logins.iter().find(|l| l.active && l.ok) {
            Some(login) => (
                Some(login.login.clone()),
                "The active gh login. No token is saved here.".to_owned(),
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
case "$*" in
  "api --hostname "*" user --jq .login")
    case "$GH_TOKEN$GH_ENTERPRISE_TOKEN" in
      good-*) echo octo ;;
      *) echo "HTTP 401: Bad credentials for $GH_TOKEN" >&2; exit 1 ;;
    esac ;;
  "auth status --json hosts") echo '{"hosts":{"github.com":[{"host":"github.com","login":"me","state":"success","active":true}]}}' ;;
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
