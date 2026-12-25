//! How one Perihelion account of Antigravity signs in. The method and the
//! Google Cloud project go into the account's own settings; an API key is a
//! sensitive variable of that account, so it is kept in the Keychain.

use perihelion_acp::AntigravitySignIn;

use crate::accounts::ProviderAccount;
use crate::{Engine, EnvVar, Error, Result};

/// The variables a key can go in: only the one of the method is ever kept.
const KEY_VARS: [&str; 2] = ["GEMINI_API_KEY", "GOOGLE_API_KEY"];

impl Engine {
    /// What `account` is set to sign in with.
    pub fn antigravity_sign_in(&self, account: &ProviderAccount) -> Result<AntigravitySignIn> {
        Ok(perihelion_acp::antigravity_sign_in(
            &self.provider_account_dir(account)?,
        ))
    }

    /// Signing out of an account that uses a key or a project goes back to
    /// the Google account and drops the key.
    pub fn forget_antigravity_key(&self, account: &ProviderAccount) -> Result<()> {
        if self.antigravity_sign_in(account)?.uses_browser() {
            return Ok(());
        }
        let google = AntigravitySignIn {
            method: perihelion_acp::ANTIGRAVITY_METHODS[0].0.to_owned(),
            project: String::new(),
            location: String::new(),
        };
        self.set_antigravity_sign_in(account, google, "")
    }

    /// Saves how `account` signs in. An empty `key` keeps the one saved for the
    /// method. Blocks: the Keychain may ask first.
    pub fn set_antigravity_sign_in(
        &self,
        account: &ProviderAccount,
        mut sign_in: AntigravitySignIn,
        key: &str,
    ) -> Result<()> {
        if account.provider_id != "antigravity"
            || !perihelion_acp::ANTIGRAVITY_METHODS
                .iter()
                .any(|(id, _)| *id == sign_in.method)
        {
            return Err(Error::Invalid("Unknown sign-in method.".into()));
        }
        let uses_cloud = matches!(sign_in.method.as_str(), "oauth-business" | "agent-platform");
        for field in [&mut sign_in.project, &mut sign_in.location] {
            *field = if uses_cloud {
                field.trim().to_owned()
            } else {
                String::new()
            };
        }
        let cloud = !sign_in.project.is_empty() && !sign_in.location.is_empty();
        if sign_in.method == "oauth-business" && !cloud {
            return Err(Error::Invalid(
                "Gemini Enterprise needs a GCP project and location.".into(),
            ));
        }
        let key = key.trim();
        let scope = perihelion_core::provider_scope(&account.provider_id, Some(&account.id));
        let settings = self.settings()?;
        let (owner, shown) = settings.env_of(&scope);
        let var = sign_in.key_var();
        let saved = var.filter(|var| owner == scope && shown.iter().any(|row| row.name == *var));
        match sign_in.method.as_str() {
            "gemini-api-key" if key.is_empty() && saved.is_none() => {
                return Err(Error::Invalid("Enter a Gemini API key.".into()));
            }
            "agent-platform" if key.is_empty() && saved.is_none() && !cloud => {
                return Err(Error::Invalid(
                    "Agent Platform needs an API key, or a GCP project and location.".into(),
                ));
            }
            _ => {}
        }
        let mut rows: Vec<EnvVar> = shown
            .iter()
            .filter(|row| !KEY_VARS.contains(&row.name.as_str()))
            .map(|row| EnvVar {
                keep_saved: row.sensitive,
                ..row.clone()
            })
            .collect();
        // Project and location alone mean Application Default Credentials.
        if let Some(var) = var.filter(|_| !key.is_empty() || saved.is_some()) {
            rows.push(EnvVar {
                name: var.to_owned(),
                value: key.to_owned(),
                sensitive: true,
                keep_saved: key.is_empty(),
                ..EnvVar::default()
            });
        }
        // An account without rows of its own keeps following its provider's.
        let had_key = owner == scope && shown.iter().any(|r| KEY_VARS.contains(&r.name.as_str()));
        if had_key || rows.iter().any(|r| KEY_VARS.contains(&r.name.as_str())) {
            self.merge_provider_env(&scope, shown, rows)?;
        }
        perihelion_acp::set_antigravity_sign_in(&self.provider_account_dir(account)?, &sign_in)
            .map_err(|e| Error::io("saving the sign-in method", e))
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
                .set_antigravity_sign_in(&work, api.clone(), "")
                .is_err()
        );
        engine
            .set_antigravity_sign_in(&work, api.clone(), " fake-key ")
            .unwrap();
        assert_eq!(engine.antigravity_sign_in(&work).unwrap().project, "");
        assert!(env_of(&work.id).contains(&key));
        assert!(chat_env(&work.id).contains(&key));
        assert!(!env_of(&other.id).contains(&key));
        let rows = &engine.settings().unwrap().provider_env[&scope(&work.id)];
        assert!(rows.iter().all(|row| row.value.is_empty()), "no plain key");
        // Saved again without typing it.
        engine.set_antigravity_sign_in(&work, api, "").unwrap();
        assert!(env_of(&work.id).contains(&key));

        engine.forget_antigravity_key(&work).unwrap();
        assert!(engine.antigravity_sign_in(&work).unwrap().uses_browser());
        assert!(!env_of(&work.id).contains(&key));
        assert!(!chat_env(&work.id).iter().any(|(n, _)| n == &key.0));
        assert!(engine.settings().unwrap().provider_env[&scope(&work.id)].is_empty());
        let business = sign_in("oauth-business", "proj", " ");
        assert!(engine.set_antigravity_sign_in(&work, business, "").is_err());
    }
}
