//! How one Perihelion account of Antigravity signs in. The method and the
//! Google Cloud project go into the account's own settings; an API key is a
//! sensitive variable of that account, so it is kept in the Keychain.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_channel::Receiver;
use perihelion_acp::{
    AgentConnection, AgentEvent, AgentLaunch, AntigravitySignIn, AuthMethod, ClientOptions,
};

use crate::accounts::ProviderAccount;
use crate::{AgentChoice, Engine, EnvVar, Error, Result};

/// The variables a key can go in: only the one of the method is ever kept.
const KEY_VARS: [&str; 2] = ["GEMINI_API_KEY", "GOOGLE_API_KEY"];

fn is_key(row: &EnvVar) -> bool {
    KEY_VARS.contains(&row.name.as_str())
}

/// `rows` without the keys, each secret kept as it is saved.
fn without_keys(rows: &[EnvVar]) -> Vec<EnvVar> {
    rows.iter()
        .filter(|row| !is_key(row))
        .map(|row| EnvVar {
            keep_saved: row.sensitive,
            ..row.clone()
        })
        .collect()
}

/// Where [`Engine::antigravity_mapped`] is kept.
fn mapped_key(account: &str) -> String {
    format!("antigravity-mapped:{account}")
}

fn scope_of(account: &ProviderAccount) -> String {
    perihelion_core::provider_scope(&account.provider_id, Some(&account.id))
}

impl Engine {
    /// What `account` is set to sign in with.
    pub fn antigravity_sign_in(&self, account: &ProviderAccount) -> Result<AntigravitySignIn> {
        Ok(perihelion_acp::antigravity_sign_in(
            &self.provider_account_dir(account)?,
        ))
    }

    /// Signing out drops the account's key, whatever method it is set to, and
    /// goes from a key or a project back to the Google account.
    pub fn forget_antigravity_key(&self, account: &ProviderAccount) -> Result<()> {
        self.drop_antigravity_keys(&scope_of(account))?;
        if self.antigravity_sign_in(account)?.uses_browser() {
            return Ok(());
        }
        let google = AntigravitySignIn {
            method: perihelion_acp::ANTIGRAVITY_METHODS[0].0.to_owned(),
            project: String::new(),
            location: String::new(),
        };
        self.set_antigravity_sign_in(account, google, Some(""))
    }

    /// The variable `account` has a key saved in.
    pub fn antigravity_saved_key(&self, account: &ProviderAccount) -> Result<Option<String>> {
        let scope = scope_of(account);
        let settings = self.settings()?;
        let (owner, rows) = settings.env_of(&scope);
        Ok(rows
            .iter()
            .find(|row| owner == scope && is_key(row))
            .map(|row| row.name.clone()))
    }

    /// Says what `sign_in` still misses, without saving anything. `key` is as
    /// for [`Engine::set_antigravity_sign_in`].
    pub fn check_antigravity_sign_in(
        &self,
        account: &ProviderAccount,
        sign_in: &AntigravitySignIn,
        key: Option<&str>,
    ) -> Result<()> {
        if account.provider_id != "antigravity"
            || !perihelion_acp::ANTIGRAVITY_METHODS
                .iter()
                .any(|(id, _)| *id == sign_in.method)
        {
            return Err(Error::Invalid("Unknown sign-in method.".into()));
        }
        let cloud = !sign_in.project.trim().is_empty() && !sign_in.location.trim().is_empty();
        let saved = self.antigravity_saved_key(account)?;
        let has_key = match key.map(str::trim) {
            None => false,
            Some("") => saved.is_some() && saved.as_deref() == sign_in.key_var(),
            Some(_) => true,
        };
        let missing = match sign_in.method.as_str() {
            "oauth-business" if !cloud => "Gemini Enterprise needs a GCP project and location.",
            "gemini-api-key" if !has_key => "Enter a Gemini API key.",
            "agent-platform" if !has_key && !cloud => {
                "Agent Platform needs an API key, or a GCP project and location."
            }
            _ => return Ok(()),
        };
        Err(Error::Invalid(missing.into()))
    }

    /// Whether the account's `agy` has no Gemini Enterprise sign-in of its own,
    /// so that a Google one stands in: T3 Code's `antigravityAuthMethodId`, for
    /// agy 1.5.29 on. Starts `agy` to ask it: call it off the UI thread.
    pub fn antigravity_enterprise_is_google(&self, account: &ProviderAccount) -> bool {
        let methods = self.antigravity_methods(account).unwrap_or_default();
        self.note_antigravity_methods(&account.id, &methods) == Some(true)
    }

    /// Keeps what `methods` say about Enterprise; `None` when they say nothing.
    fn note_antigravity_methods(&self, account: &str, methods: &[AuthMethod]) -> Option<bool> {
        if methods.is_empty() {
            return None;
        }
        let google = !methods.iter().any(|m| m.id == "oauth-business");
        self.enterprise_google().insert(account.to_owned(), google);
        Some(google)
    }

    fn enterprise_google(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        let known = self.inner.enterprise_google.lock();
        known.unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts the agent of `choice`. Antigravity reads its settings as it
    /// starts, so one that may have read an Enterprise account written for
    /// another version is started again, on the file as it takes it.
    pub(crate) fn spawn_agent(
        &self,
        choice: &AgentChoice,
        launch: AgentLaunch,
        workdir: &Path,
        options: ClientOptions,
    ) -> Result<(AgentConnection, Receiver<AgentEvent>)> {
        let spawn = |launch, options| {
            AgentConnection::spawn(launch, workdir.to_path_buf(), options).map_err(Error::from)
        };
        let account = choice
            .account
            .as_ref()
            .filter(|_| choice.provider == "antigravity");
        let Some((account, dir)) = account.and_then(|account| {
            let dir = self.provider_account_dir(account).ok()?;
            Some((account, dir))
        }) else {
            return spawn(launch, options);
        };
        let lock = self.antigravity_start(&account.id);
        let _starting = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Read before the start: that is what the process may have read.
        let read = perihelion_acp::antigravity_enterprise_through_google(&dir);
        let started = spawn(launch.clone(), options.clone())?;
        let methods = started.0.auth_methods();
        if !self.map_antigravity_enterprise(&account.id, &dir, &methods, read) {
            return Ok(started);
        }
        started.0.shutdown();
        spawn(launch, options)
    }

    fn antigravity_start(&self, account: &str) -> Arc<Mutex<()>> {
        let starts = self.inner.antigravity_starts.lock();
        let mut starts = starts.unwrap_or_else(|poisoned| poisoned.into_inner());
        starts.entry(account.to_owned()).or_default().clone()
    }

    /// Writes Gemini Enterprise as the `agy` that offers `methods` takes it:
    /// it may have been saved for another version. A file that Perihelion did
    /// not write as a Google sign-in is left as it is. True when `agy` takes
    /// another form than the one it `read`.
    fn map_antigravity_enterprise(
        &self,
        account: &str,
        dir: &Path,
        methods: &[AuthMethod],
        read: bool,
    ) -> bool {
        let Some(google) = self.note_antigravity_methods(account, methods) else {
            return false;
        };
        let mut sign_in = perihelion_acp::antigravity_sign_in(dir);
        if sign_in.method != "oauth-business" {
            return false;
        }
        if google != perihelion_acp::antigravity_enterprise_through_google(dir) {
            if google {
                sign_in.method = perihelion_acp::ANTIGRAVITY_METHODS[0].0.to_owned();
            } else if !self.antigravity_mapped(account, &sign_in.project) {
                return false;
            }
            if let Err(error) = perihelion_acp::set_antigravity_sign_in(dir, &sign_in) {
                log::warn!("writing the Antigravity sign-in method: {error}");
                return false;
            }
            self.set_antigravity_mapped(account, google.then_some(&sign_in.project));
        }
        google != read
    }

    /// Whether Perihelion wrote the account's Enterprise as a Google sign-in, for
    /// this `project`. Kept by Perihelion: the file itself is the user's to edit.
    fn antigravity_mapped(&self, account: &str, project: &str) -> bool {
        let kept = self.inner.store.get_setting(&mapped_key(account));
        !project.is_empty() && kept.ok().flatten().is_some_and(|kept| kept == project)
    }

    /// Notes the `project` of an account written that way, `None` for one that is not.
    fn set_antigravity_mapped(&self, account: &str, project: Option<&String>) {
        let value = project.map_or("", String::as_str);
        if let Err(error) = self.inner.store.set_setting(&mapped_key(account), value) {
            log::warn!("keeping how the Antigravity sign-in was written: {error}");
        }
    }

    /// Not through [`Engine::connect`]: an account that is still being signed
    /// in to is not ready for it.
    fn antigravity_methods(&self, account: &ProviderAccount) -> Result<Vec<AuthMethod>> {
        let Some(mut preset) = perihelion_acp::presets()
            .into_iter()
            .find(|preset| preset.id == account.provider_id)
        else {
            return Ok(Vec::new());
        };
        let settings = self.settings()?;
        crate::engine::apply_override(&mut preset, settings.override_of(&scope_of(account)));
        let dir = self.provider_account_dir(account)?;
        let profile = perihelion_acp::Profile {
            dir: Some(&dir),
            mode: perihelion_acp::AuthMode::OfficialCli,
        };
        perihelion_acp::isolate(&preset.id, &mut preset.launch, &profile);
        let (connection, _events) = perihelion_acp::AgentConnection::spawn(
            preset.launch,
            self.sign_in_dir()?,
            Default::default(),
        )?;
        Ok(connection.auth_methods())
    }

    /// Saves how `account` signs in. An empty `key` keeps the one saved for the
    /// method and `None` removes it. Blocks: the Keychain may ask first.
    pub fn set_antigravity_sign_in(
        &self,
        account: &ProviderAccount,
        mut sign_in: AntigravitySignIn,
        key: Option<&str>,
    ) -> Result<()> {
        self.check_antigravity_sign_in(account, &sign_in, key)?;
        let uses_cloud = matches!(sign_in.method.as_str(), "oauth-business" | "agent-platform");
        for field in [&mut sign_in.project, &mut sign_in.location] {
            *field = if uses_cloud {
                field.trim().to_owned()
            } else {
                String::new()
            };
        }
        let scope = scope_of(account);
        let var = sign_in.key_var();
        let typed = key.map(str::trim).unwrap_or_default();
        let kept = key.is_some()
            && var.is_some()
            && self.antigravity_saved_key(account)?.as_deref() == var;
        let dir = self.provider_account_dir(account)?;
        let before = perihelion_acp::antigravity_sign_in(&dir);
        let file = perihelion_acp::antigravity_settings_file(&dir);
        let old = std::fs::read(&file).ok();
        let mut written = sign_in.clone();
        let known = self.enterprise_google().get(&account.id).copied();
        if written.method == "oauth-business"
            && known.unwrap_or_else(|| self.antigravity_enterprise_is_google(account))
        {
            written.method = perihelion_acp::ANTIGRAVITY_METHODS[0].0.to_owned();
        }
        // The file goes first: when it can't be written, the old key stays.
        let failed = |e| Error::io("saving the sign-in method", e);
        perihelion_acp::set_antigravity_sign_in(&dir, &written).map_err(failed)?;
        let restore = || match &old {
            Some(old) => perihelion_acp::restore_antigravity_settings(&dir, old).map_err(failed),
            None => std::fs::remove_file(&file).map_err(failed),
        };
        // Another Google sign-in: the token of the old one is not its token.
        // Put back when it can't go, so that saving again tries again.
        if sign_in.uses_browser()
            && sign_in != before
            && let Err(error) = perihelion_acp::forget_antigravity_token(&dir)
        {
            restore()?;
            return Err(failed(error));
        }
        // Project and location alone mean Application Default Credentials.
        let keys = match var.filter(|_| !typed.is_empty() || kept) {
            Some(var) => self.settings().and_then(|settings| {
                let shown = settings.env_of(&scope).1;
                let mut rows = without_keys(shown);
                rows.push(EnvVar {
                    name: var.to_owned(),
                    value: typed.to_owned(),
                    sensitive: true,
                    keep_saved: typed.is_empty(),
                    ..EnvVar::default()
                });
                self.merge_provider_env(&scope, shown, rows).map(|_| ())
            }),
            None => self.drop_antigravity_keys(&scope),
        };
        if keys.is_err() {
            // A method without its key would not sign in.
            restore()?;
        } else {
            let mapped = written.method != sign_in.method;
            self.set_antigravity_mapped(&account.id, mapped.then_some(&written.project));
        }
        keys
    }

    /// Drops the key rows of the account at `scope`. One left with only what
    /// its provider has follows the provider again.
    fn drop_antigravity_keys(&self, scope: &str) -> Result<()> {
        let settings = self.settings()?;
        let (owner, shown) = settings.env_of(scope);
        if owner != scope || !shown.iter().any(is_key) {
            return Ok(());
        }
        self.merge_provider_env(scope, shown, without_keys(shown))?;
        self.follow_provider_env(scope, &KEY_VARS)
    }

    /// The credential variable the named account `instance` gets although named
    /// accounts get none: the key its own sign-in method asks for, saved on it.
    pub(crate) fn method_key(&self, instance: &str, owner: &str) -> Option<&'static str> {
        let (provider, id) = instance.split_once('@')?;
        if provider != "antigravity" || owner != instance {
            return None;
        }
        let account = self.provider_accounts(provider).ok()?;
        let account = account.iter().find(|a| a.id == id)?;
        self.antigravity_sign_in(account).ok()?.key_var()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_in(method: &str, project: &str, location: &str) -> AntigravitySignIn {
        AntigravitySignIn {
            method: method.into(),
            project: project.into(),
            location: location.into(),
        }
    }

    #[test]
    fn a_key_reaches_only_the_account_and_method_it_was_saved_for() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let work = engine.add_provider_account("antigravity", "Work").unwrap();
        let other = engine.add_provider_account("antigravity", "Other").unwrap();
        let scope = |id: &str| perihelion_core::provider_scope("antigravity", Some(id));
        let env_of = |id: &str| engine.instance_env(&scope(id)).unwrap();
        let chat_env = |id: &str| {
            let choice = engine
                .agents()
                .into_iter()
                .find(|a| a.account.as_ref().is_some_and(|a| a.id == id))
                .unwrap();
            let mut launch = choice.launch.clone();
            engine.apply_provider_env(&choice, &mut launch).unwrap();
            launch.env
        };
        let key = ("GEMINI_API_KEY".to_owned(), "fake-key".to_owned());

        let api = sign_in("gemini-api-key", "ignored", "ignored");
        assert!(
            engine
                .set_antigravity_sign_in(&work, api.clone(), Some(""))
                .is_err()
        );
        engine
            .set_antigravity_sign_in(&work, api.clone(), Some(" fake-key "))
            .unwrap();
        assert_eq!(engine.antigravity_sign_in(&work).unwrap().project, "");
        assert!(env_of(&work.id).contains(&key));
        assert!(chat_env(&work.id).contains(&key));
        assert!(!env_of(&other.id).contains(&key));
        let rows = &engine.settings().unwrap().provider_env[&scope(&work.id)];
        assert!(rows.iter().all(|row| row.value.is_empty()), "no plain key");
        // Saved again without typing it.
        engine
            .set_antigravity_sign_in(&work, api, Some(""))
            .unwrap();
        assert!(env_of(&work.id).contains(&key));

        engine.forget_antigravity_key(&work).unwrap();
        assert!(engine.antigravity_sign_in(&work).unwrap().uses_browser());
        assert!(!env_of(&work.id).contains(&key));
        assert!(!chat_env(&work.id).iter().any(|(n, _)| n == &key.0));
        let settings = engine.settings().unwrap();
        assert!(!settings.provider_env.contains_key(&scope(&work.id)));
        let business = sign_in("oauth-business", "proj", " ");
        assert!(
            engine
                .set_antigravity_sign_in(&work, business, Some(""))
                .is_err()
        );
    }

    #[test]
    fn an_account_follows_its_provider_again_once_its_key_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let work = engine.add_provider_account("antigravity", "Work").unwrap();
        let row = |name: &str, value: &str| EnvVar {
            name: name.into(),
            value: value.into(),
            sensitive: true,
            ..EnvVar::default()
        };
        engine
            .set_provider_env("antigravity", vec![row("SHARED", "one")])
            .unwrap();
        let api = sign_in("gemini-api-key", "", "");
        engine
            .set_antigravity_sign_in(&work, api.clone(), Some("fake-key"))
            .unwrap();
        engine.forget_antigravity_key(&work).unwrap();
        let settings = engine.settings().unwrap();
        assert!(!settings.provider_env.contains_key(&scope_of(&work)));

        // What was changed on the account meanwhile stays its own.
        engine
            .set_antigravity_sign_in(&work, api, Some("fake-key"))
            .unwrap();
        let settings = engine.settings().unwrap();
        let scope = scope_of(&work);
        let shown = settings.env_of(&scope).1;
        let mut rows = without_keys(shown);
        rows.push(row("MINE", "two"));
        rows.push(EnvVar {
            keep_saved: true,
            ..shown.iter().find(|r| is_key(r)).unwrap().clone()
        });
        engine
            .merge_provider_env(&scope_of(&work), shown, rows)
            .unwrap();
        engine.forget_antigravity_key(&work).unwrap();
        let env = engine.instance_env(&scope_of(&work)).unwrap();
        assert!(env.contains(&("MINE".into(), "two".into())), "{env:?}");
        assert!(!env.iter().any(|(name, _)| name == "GEMINI_API_KEY"));
    }

    #[test]
    fn a_key_whose_method_cannot_be_saved_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let work = engine.add_provider_account("antigravity", "Work").unwrap();
        // A folder where the settings file goes can't be written over.
        let settings = engine
            .provider_account_dir(&work)
            .unwrap()
            .join("antigravity-acp/settings.json");
        let _ = std::fs::remove_file(&settings);
        std::fs::create_dir_all(settings.join("in-the-way")).unwrap();
        let api = sign_in("gemini-api-key", "", "");
        let saved = engine.set_antigravity_sign_in(&work, api, Some("fake-key"));
        assert!(saved.is_err());
        assert_eq!(engine.antigravity_saved_key(&work).unwrap(), None);
    }

    #[test]
    fn sign_out_drops_a_key_whatever_the_method_and_a_platform_key_can_be_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let work = engine.add_provider_account("antigravity", "Work").unwrap();
        let platform = sign_in("agent-platform", "proj", "us-central1");
        engine
            .set_antigravity_sign_in(&work, platform.clone(), Some("fake-key"))
            .unwrap();
        engine
            .set_antigravity_sign_in(&work, platform.clone(), None)
            .unwrap();
        assert_eq!(engine.antigravity_saved_key(&work).unwrap(), None);

        // A key left behind by a method that was never written.
        engine
            .set_antigravity_sign_in(&work, platform, Some("fake-key"))
            .unwrap();
        let folder = engine.provider_account_dir(&work).unwrap();
        perihelion_acp::set_antigravity_sign_in(&folder, &sign_in("oauth-personal", "", ""))
            .unwrap();
        engine.forget_antigravity_key(&work).unwrap();
        assert_eq!(engine.antigravity_saved_key(&work).unwrap(), None);
    }

    /// Points `account` at a fake `agy` that offers `methods`.
    #[cfg(unix)]
    fn fake_agy(
        engine: &Engine,
        dir: &std::path::Path,
        account: &ProviderAccount,
        methods: &[&str],
    ) {
        use std::os::unix::fs::PermissionsExt as _;
        let methods: Vec<String> = methods
            .iter()
            .map(|id| format!(r#"{{"id":"{id}","name":"{id}"}}"#))
            .collect();
        // Every start is noted, for the test to count.
        let program = dir.join(format!("agy-{}", account.id));
        let script = format!(
            "#!/bin/sh\necho >> \"$0.starts\"\nwhile IFS= read -r line; do\n  id=${{line#*\\\"id\\\":}}; id=${{id%%[!0-9]*}}\n  \
             printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"protocolVersion\":1,\"authMethods\":[{}]}}}}\\n' \"$id\"\ndone\n",
            methods.join(",")
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let scope = scope_of(account);
        engine
            .update_settings(|settings| {
                settings.provider_overrides.push(crate::ProviderOverride {
                    provider_id: scope.clone(),
                    binary_path: Some(program.display().to_string()),
                    extra_args: Vec::new(),
                });
            })
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn enterprise_is_a_google_sign_in_only_where_agy_has_none_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        for (name, methods, mapped) in [
            ("Old", &["oauth-personal", "oauth-business"][..], false),
            ("New", &["oauth-personal"][..], true),
        ] {
            let account = engine.add_provider_account("antigravity", name).unwrap();
            fake_agy(&engine, dir.path(), &account, methods);
            let folder = engine.provider_account_dir(&account).unwrap();
            let token = folder.join("antigravity-acp/acp_token.json");
            let google = sign_in("oauth-personal", "", "");
            engine
                .set_antigravity_sign_in(&account, google.clone(), Some(""))
                .unwrap();
            std::fs::write(&token, r#"{"token":"x"}"#).unwrap();
            // Saved as it was, the account stays signed in.
            engine
                .set_antigravity_sign_in(&account, google, Some(""))
                .unwrap();
            assert!(token.exists());

            let business = sign_in("oauth-business", "proj", "us");
            engine
                .set_antigravity_sign_in(&account, business.clone(), Some(""))
                .unwrap();
            assert!(!token.exists(), "the personal token is not Enterprise's");
            assert_eq!(engine.antigravity_sign_in(&account).unwrap(), business);
            assert_eq!(
                perihelion_acp::antigravity_enterprise_through_google(&folder),
                mapped,
                "{name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_save_keeps_the_key_that_works() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let work = engine.add_provider_account("antigravity", "Work").unwrap();
        let api = sign_in("gemini-api-key", "", "");
        engine
            .set_antigravity_sign_in(&work, api.clone(), Some("old-key"))
            .unwrap();
        let folder = engine.provider_account_dir(&work).unwrap();
        read_only(&folder.join("antigravity-acp"), true);
        let saved = engine.set_antigravity_sign_in(&work, api, Some("new-key"));
        read_only(&folder.join("antigravity-acp"), false);
        assert!(saved.is_err());
        let env = engine.instance_env(&scope_of(&work)).unwrap();
        let old = ("GEMINI_API_KEY".to_owned(), "old-key".to_owned());
        assert!(env.contains(&old), "{env:?}");
    }

    #[cfg(unix)]
    #[test]
    fn enterprise_is_written_again_for_the_agy_a_session_starts() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let account = engine.add_provider_account("antigravity", "Work").unwrap();
        let old = ["oauth-personal", "oauth-business"];
        fake_agy(&engine, dir.path(), &account, &old);
        let business = sign_in("oauth-business", "proj", "us");
        engine
            .set_antigravity_sign_in(&account, business.clone(), Some(""))
            .unwrap();
        let folder = engine.provider_account_dir(&account).unwrap();
        let google = || perihelion_acp::antigravity_enterprise_through_google(&folder);
        assert!(!google());
        let choice = engine
            .agents()
            .into_iter()
            .find(|a| a.provider == "antigravity")
            .unwrap();
        let program = dir.path().join(format!("agy-{}", account.id));
        let launch = AgentLaunch {
            program: program.display().to_string(),
            ..AgentLaunch::default()
        };
        let starts = || {
            let log = program.with_file_name(format!("agy-{}.starts", account.id));
            let count = std::fs::read_to_string(&log).unwrap().lines().count();
            std::fs::remove_file(&log).unwrap();
            count
        };
        let start = || {
            let options = ClientOptions::default();
            engine
                .spawn_agent(&choice, launch.clone(), dir.path(), options)
                .unwrap();
            starts()
        };
        starts();
        assert_eq!(start(), 1);
        // `agy` updates: the file follows, with one more start, once.
        fake_agy(&engine, dir.path(), &account, &["oauth-personal"]);
        assert_eq!(start(), 2);
        assert!(google());
        assert_eq!(engine.antigravity_sign_in(&account).unwrap(), business);
        assert_eq!(start(), 1);
        // And back.
        fake_agy(&engine, dir.path(), &account, &old);
        assert_eq!(start(), 2);
        assert!(!google());
    }

    /// Starts Antigravity for the only account and says how many processes it
    /// took.
    #[cfg(unix)]
    fn starts_taken(engine: &Engine, dir: &std::path::Path, account: &ProviderAccount) -> usize {
        let mut choice = engine
            .agents()
            .into_iter()
            .find(|a| a.provider == "antigravity")
            .unwrap();
        choice.account = Some(account.clone());
        let program = dir.join(format!("agy-{}", account.id));
        let log = dir.join(format!("agy-{}.starts", account.id));
        let _ = std::fs::remove_file(&log);
        let launch = AgentLaunch {
            program: program.display().to_string(),
            ..AgentLaunch::default()
        };
        engine
            .spawn_agent(&choice, launch, dir, ClientOptions::default())
            .unwrap();
        std::fs::read_to_string(&log).unwrap().lines().count()
    }

    #[cfg(unix)]
    #[test]
    fn a_start_that_may_have_read_the_old_form_is_taken_again() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let account = engine.add_provider_account("antigravity", "Work").unwrap();
        fake_agy(
            &engine,
            dir.path(),
            &account,
            &["oauth-personal", "oauth-business"],
        );
        let business = sign_in("oauth-business", "proj", "us");
        engine
            .set_antigravity_sign_in(&account, business, Some(""))
            .unwrap();
        let folder = engine.provider_account_dir(&account).unwrap();
        fake_agy(&engine, dir.path(), &account, &["oauth-personal"]);
        // Another start writes the new form while this one's `agy` comes up.
        let program = dir.path().join(format!("agy-{}", account.id));
        let other = program.with_file_name("other.json");
        let mapped =
            r#"{"auth":{"type":"oauth-personal"},"gcp":{"project":"proj","location":"us"}}"#;
        std::fs::write(&other, mapped).unwrap();
        let settings = perihelion_acp::antigravity_settings_file(&folder);
        let script = std::fs::read_to_string(&program).unwrap().replacen(
            '\n',
            &format!(
                "\n[ -f '{0}' ] && /bin/mv -f '{0}' '{1}'\n",
                other.display(),
                settings.display()
            ),
            1,
        );
        std::fs::write(&program, script).unwrap();
        assert_eq!(starts_taken(&engine, dir.path(), &account), 2);
        assert_eq!(starts_taken(&engine, dir.path(), &account), 1);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_sign_in_that_perihelion_wrote_as_google_is_written_back() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let account = engine.add_provider_account("antigravity", "Work").unwrap();
        let old = ["oauth-personal", "oauth-business"];
        fake_agy(&engine, dir.path(), &account, &old);
        let folder = engine.provider_account_dir(&account).unwrap();
        let settings = perihelion_acp::antigravity_settings_file(&folder);
        let by_hand = r#"{"auth":{"type":"oauth-personal"},"gcp":{"project":"p"}}"#;
        std::fs::write(&settings, by_hand).unwrap();
        assert_eq!(starts_taken(&engine, dir.path(), &account), 1);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), by_hand);

        // Saved where Enterprise is a Google sign-in, it follows `agy` back.
        let other = engine.add_provider_account("antigravity", "Other").unwrap();
        fake_agy(&engine, dir.path(), &other, &["oauth-personal"]);
        let business = sign_in("oauth-business", "proj", "us");
        engine
            .set_antigravity_sign_in(&other, business, Some(""))
            .unwrap();
        let folder = engine.provider_account_dir(&other).unwrap();
        assert!(perihelion_acp::antigravity_enterprise_through_google(
            &folder
        ));
        fake_agy(&engine, dir.path(), &other, &old);
        // Edited since for another project, it is the user's.
        let settings = perihelion_acp::antigravity_settings_file(&folder);
        let mapped = std::fs::read_to_string(&settings).unwrap();
        std::fs::write(&settings, by_hand).unwrap();
        assert_eq!(starts_taken(&engine, dir.path(), &other), 1);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), by_hand);
        std::fs::write(&settings, mapped).unwrap();
        assert_eq!(starts_taken(&engine, dir.path(), &other), 2);
        assert!(!perihelion_acp::antigravity_enterprise_through_google(
            &folder
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_token_that_cannot_go_is_tried_again_by_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let account = engine.add_provider_account("antigravity", "Work").unwrap();
        fake_agy(
            &engine,
            dir.path(),
            &account,
            &["oauth-personal", "oauth-business"],
        );
        let folder = engine.provider_account_dir(&account).unwrap();
        let token = folder.join("antigravity-acp/acp_token.json");
        std::fs::create_dir_all(token.join("in-the-way")).unwrap();
        // Read-only settings are put back all the same.
        let settings = perihelion_acp::antigravity_settings_file(&folder);
        std::fs::write(&settings, r#"{"auth":{"type":"oauth-personal"}}"#).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o400);
        std::fs::set_permissions(&settings, mode).unwrap();
        let business = sign_in("oauth-business", "proj", "us");
        let save = || engine.set_antigravity_sign_in(&account, business.clone(), Some(""));
        assert!(save().is_err());
        assert_ne!(engine.antigravity_sign_in(&account).unwrap(), business);
        std::fs::remove_dir_all(&token).unwrap();
        std::fs::write(&token, r#"{"token":"x"}"#).unwrap();
        save().unwrap();
        assert!(!token.exists());
    }

    /// The settings folder can't take a new file, so the old key has to stay.
    #[cfg(unix)]
    fn read_only(folder: &std::path::Path, on: bool) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if on { 0o500 } else { 0o700 };
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}
