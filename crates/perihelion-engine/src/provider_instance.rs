//! What the user sets per agent: environment variables applied when the agent
//! starts, and model ids it does not list itself.

use std::sync::MutexGuard;

use perihelion_acp::{AgentLaunch, PresetModel, isolation_vars, named_account_denied};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::secrets::{EnvVar, VarKind};
use crate::settings::{AppSettings, InstanceSettings, ProviderOverride};
use crate::usage::UsageProvider;

/// The window sizes Claude Code takes.
const COMPACT_WINDOW: std::ops::RangeInclusive<u32> = 100_000..=1_000_000;
const COMPACT_WINDOW_VAR: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// Claude Code compacts this far below its window.
const COMPACT_RESERVE: u32 = 33_000;
/// A CLI finds its login and configuration under these.
const HOME_VARS: [&str; 4] = ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];

/// The variables a Perihelion account of `provider` never takes from Settings: they
/// would move it to another login or folder, or its traffic elsewhere.
pub fn account_denied(provider: &str) -> impl Iterator<Item = String> {
    isolation_vars(provider).chain(named_account_denied(provider).map(str::to_owned))
}

fn scope(provider: &str) -> String {
    format!("env/{provider}")
}

/// The provider of an instance's scope: the scope itself for the provider's own
/// sign-in, else what is before its account.
pub fn scope_provider(scope: &str) -> &str {
    scope
        .split_once('@')
        .map_or(scope, |(provider, _)| provider)
}

/// An instance (a provider's scope, see [`perihelion_core::provider_scope`]) uses
/// its own value where it has one, and its provider's otherwise.
impl AppSettings {
    /// The user's name for the instance `scope`.
    pub fn name_of(&self, scope: &str) -> Option<&str> {
        self.instances.get(scope)?.name.as_deref()
    }

    /// Whether the instance `scope` is switched off.
    pub fn is_off(&self, scope: &str) -> bool {
        self.instances.get(scope).is_some_and(|i| i.off)
    }

    /// Changes what only `scope` has, keeping no entry that says nothing.
    pub(crate) fn change_instance(
        &mut self,
        scope: &str,
        change: impl FnOnce(&mut InstanceSettings),
    ) {
        let mut instance = self.instances.remove(scope).unwrap_or_default();
        change(&mut instance);
        if instance != InstanceSettings::default() {
            self.instances.insert(scope.to_owned(), instance);
        }
    }

    /// Whether Perihelion may read the sign-in and limits of the instance `scope`.
    /// An agent without a usage access question is not held back.
    pub fn reads_usage(&self, scope: &str) -> bool {
        UsageProvider::from_id(scope_provider(scope)).is_none_or(|provider| {
            self.usage.allowed(provider) && !self.instances.get(scope).is_some_and(|i| i.usage_off)
        })
    }

    /// Whether limits the agent of `scope` reports may be shown. One whose
    /// limits Perihelion never reads itself is not held back.
    pub fn shows_limits(&self, scope: &str) -> bool {
        UsageProvider::from_id(scope_provider(scope)).is_some_and(|p| !p.has_limits())
            || self.reads_usage(scope)
    }

    /// The binary path and arguments `scope` starts with.
    pub fn override_of(&self, scope: &str) -> Option<&ProviderOverride> {
        if self.managed_launch {
            return None;
        }
        let of = |id: &str| self.provider_overrides.iter().find(|o| o.provider_id == id);
        of(scope).or_else(|| of(scope_provider(scope)))
    }

    /// The variables of `scope`, and the scope they are saved under, which
    /// names their secrets.
    pub fn env_of<'a>(&'a self, scope: &'a str) -> (&'a str, &'a [EnvVar]) {
        if self.managed_launch {
            return (scope, &[]);
        }
        let owner = if self.provider_env.contains_key(scope) {
            scope
        } else {
            scope_provider(scope)
        };
        (
            owner,
            self.provider_env.get(owner).map_or(&[], Vec::as_slice),
        )
    }

    /// The user's name for the model `id` as `scope` lists it.
    pub fn model_name_of(&self, scope: &str, id: &str) -> Option<&str> {
        [scope, scope_provider(scope)]
            .into_iter()
            .find_map(|scope| self.instances.get(scope)?.model_names.get(id))
            .map(String::as_str)
    }

    /// The model ids the user added that `scope` lists.
    pub fn custom_models_of(&self, scope: &str) -> &[String] {
        self.custom_models
            .get(scope)
            .or_else(|| self.custom_models.get(scope_provider(scope)))
            .map_or(&[], Vec::as_slice)
    }
}

/// Where a row of a merged variable list comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvMerge {
    /// Index into the edited rows.
    Ours(usize),
    /// Index into the rows saved now.
    Theirs(usize),
}

/// Applies the edit of `base` into `ours` to `theirs`, the rows saved
/// meanwhile. A row added or changed in `ours` stays, one removed there stays
/// removed, one left alone follows `theirs`, and what only `theirs` has is
/// added at the end. Rows are matched by name.
pub fn merge_env_rows(base: &[EnvVar], ours: &[EnvVar], theirs: &[EnvVar]) -> Vec<EnvMerge> {
    let find = |vars: &[EnvVar], name: &str| vars.iter().position(|v| v.name.trim() == name);
    let mut merged = Vec::new();
    for (ix, row) in ours.iter().enumerate() {
        let name = row.name.trim();
        let old = find(base, name).map(|ix| &base[ix]);
        match old.filter(|old| old.value == row.value && old.sensitive == row.sensitive) {
            Some(old) => match find(theirs, name) {
                Some(new) if theirs[new] != *old => merged.push(EnvMerge::Theirs(new)),
                Some(_) => merged.push(EnvMerge::Ours(ix)),
                None => {}
            },
            None => merged.push(EnvMerge::Ours(ix)),
        }
    }
    for (ix, new) in theirs.iter().enumerate() {
        let name = new.name.trim();
        if find(base, name).is_none() && find(ours, name).is_none() {
            merged.push(EnvMerge::Theirs(ix));
        }
    }
    merged
}

/// One literal argument per line; nothing is split on spaces or expanded.
pub fn literal_args(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

impl Engine {
    /// Replaces the environment variables of `provider`. Sensitive values go
    /// to the secret store; an empty sensitive value keeps the saved one.
    pub fn set_provider_env(&self, provider: &str, vars: Vec<EnvVar>) -> Result<AppSettings> {
        self.save_provider_env(provider, None, vars)
    }

    /// [`Engine::set_provider_env`] for a form that was loaded with `base`:
    /// only what differs from that changes what is saved now.
    pub fn merge_provider_env(
        &self,
        provider: &str,
        base: &[EnvVar],
        vars: Vec<EnvVar>,
    ) -> Result<AppSettings> {
        self.save_provider_env(provider, Some(base), vars)
    }

    fn save_provider_env(
        &self,
        instance: &str,
        base: Option<&[EnvVar]>,
        mut vars: Vec<EnvVar>,
    ) -> Result<AppSettings> {
        // The Keychain work comes first: it may wait on a prompt, and settings
        // changed meanwhile must not be overwritten.
        if self.policy_caps_modes() {
            return Err(self.refused_by_policy("changing what an agent starts with"));
        }
        let _secrets = self.secrets_write();
        self.check_instance(instance)?;
        let settings = self.settings()?;
        let own = instance != scope_provider(instance);
        // What the form showed: an account without rows of its own shows its
        // provider's.
        let (owner, shown) = settings.env_of(instance);
        if let Some(base) = base {
            vars = merge_env_rows(base, &vars, shown)
                .into_iter()
                .map(|from| match from {
                    EnvMerge::Ours(ix) => vars[ix].clone(),
                    EnvMerge::Theirs(ix) => EnvVar {
                        keep_saved: shown[ix].sensitive,
                        ..shown[ix].clone()
                    },
                })
                .collect();
        }
        // A secret kept from the provider's rows is copied, so it is the
        // account's from now on.
        if owner != instance {
            for var in vars
                .iter_mut()
                .filter(|v| v.keep_saved && v.value.is_empty())
            {
                if let Some(saved) = shown.iter().find(|o| o.sensitive && o.name == var.name) {
                    let loaded = self.saved_vars(&scope(owner), std::slice::from_ref(saved))?;
                    var.value = loaded
                        .into_iter()
                        .next()
                        .map(|(_, v)| v)
                        .unwrap_or_default();
                }
            }
        }
        let old = settings
            .provider_env
            .get(instance)
            .cloned()
            .unwrap_or_default();
        let checked = if owner == instance { &old[..] } else { shown };
        let new = self.store_vars(&scope(instance), VarKind::Env, checked, vars)?;
        let saved = self.update_settings(|s| {
            s.provider_env.remove(instance);
            // An account keeps its empty list: that is its own, not the provider's.
            if own || !new.is_empty() {
                s.provider_env.insert(instance.to_owned(), new.clone());
            }
        });
        let saved = match saved {
            Ok(saved) => saved,
            Err(error) => {
                self.drop_secrets(&scope(instance), &new, &old);
                return Err(error);
            }
        };
        self.drop_secrets(&scope(instance), &old, &new);
        self.forget_old_plain_text(&new);
        Ok(saved)
    }

    /// The variables set in Settings for an instance, which its chats get.
    /// Fails when a value kept in the Keychain can't be read. Blocks: the
    /// Keychain may ask first.
    pub fn provider_env(&self, instance: &str) -> Result<Vec<(String, String)>> {
        let _secrets = self.secrets_write();
        let settings = self.settings()?;
        let (owner, vars) = settings.env_of(instance);
        self.load_vars(&scope(owner), vars)
    }

    /// [`Engine::provider_env`] as the CLI of `instance` signs in and reads its
    /// limits with it: a Perihelion account gets none that would take it away from its
    /// own login, nor another home folder. Its chats do get that. Blocks.
    pub fn instance_env(&self, instance: &str) -> Result<Vec<(String, String)>> {
        let mut vars = self.provider_env(instance)?;
        let provider = scope_provider(instance);
        if instance != provider {
            let settings = self.settings()?;
            let key = self.method_key(instance, settings.env_of(instance).0);
            let denied: Vec<String> = account_denied(provider)
                .filter(|name| Some(name.as_str()) != key)
                .collect();
            vars.retain(|(name, _)| !denied.contains(name) && !HOME_VARS.contains(&name.as_str()));
        }
        Ok(vars)
    }

    /// Adds the user's variables for this agent to a launch that is about to
    /// start. A Perihelion account keeps the variables that point at its own folder,
    /// and never gets the ones that would change who or where it talks to.
    pub(crate) fn apply_provider_env(
        &self,
        choice: &AgentChoice,
        launch: &mut AgentLaunch,
    ) -> Result<()> {
        // So a save can't replace the entries between reading rows and values.
        let _secrets = self.secrets_write();
        let settings = self.settings().unwrap_or_default();
        // What a named account relies on, before anything else is added: what
        // points at its folder, and the fixed deny list.
        let account_vars: Vec<String> = if choice.account.is_some() {
            let instance = choice.provider_scope();
            let key = self.method_key(&instance, settings.env_of(&instance).0);
            launch
                .env
                .iter()
                .map(|(name, _)| name.clone())
                .chain(account_denied(&choice.provider).filter(|name| Some(name.as_str()) != key))
                .collect()
        } else {
            Vec::new()
        };
        // A variable of the same name set for this agent wins, below.
        if choice.provider == "claude-code"
            && let Some(window) = settings.claude_auto_compact_window
        {
            launch.env.retain(|(key, _)| key != COMPACT_WINDOW_VAR);
            launch
                .env
                .push((COMPACT_WINDOW_VAR.to_owned(), window.to_string()));
        }
        let instance = choice.provider_scope();
        let (owner, vars) = settings.env_of(&instance);
        for (name, value) in self.load_vars(&scope(owner), vars)? {
            if account_vars.contains(&name) {
                continue;
            }
            launch.env.retain(|(key, _)| *key != name);
            launch.env.push((name, value));
        }
        Ok(())
    }

    /// Sets when Claude compacts by itself, or `None` for its own default.
    pub fn set_claude_auto_compact_window(&self, window: Option<u32>) -> Result<AppSettings> {
        if window.is_some_and(|w| !COMPACT_WINDOW.contains(&w)) {
            return Err(Error::Invalid(
                "Enter a window from 100,000 to 1,000,000 tokens, or leave it empty.".into(),
            ));
        }
        self.update_settings(|s| s.claude_auto_compact_window = window)
    }

    /// The token count at which `provider` compacts by itself, when set.
    pub(crate) fn auto_compact_threshold(&self, provider: &str) -> Option<u32> {
        let window = self.settings().ok()?.claude_auto_compact_window?;
        (provider == "claude-code").then(|| window.saturating_sub(COMPACT_RESERVE))
    }

    /// Replaces the model ids the user added for an instance.
    pub fn set_custom_models(&self, instance: &str, models: Vec<String>) -> Result<AppSettings> {
        let mut unique: Vec<String> = Vec::new();
        for model in models {
            let model = model.trim();
            if !model.is_empty() && !unique.iter().any(|known| known == model) {
                unique.push(model.to_owned());
            }
        }
        self.update_provider_settings(instance, |s| {
            if let Some(own) = s.instances.get_mut(instance) {
                own.model_names.retain(|id, _| unique.contains(id));
                if *own == InstanceSettings::default() {
                    s.instances.remove(instance);
                }
            }
            if instance == scope_provider(instance) && unique.is_empty() {
                s.custom_models.remove(instance);
            } else {
                s.custom_models.insert(instance.to_owned(), unique);
            }
        })
    }

    /// Lists the user's own model ids after each agent's.
    pub(crate) fn add_custom_models(&self, choices: &mut [AgentChoice]) {
        let settings = self.settings().unwrap_or_default();
        for choice in choices {
            let scope = choice.provider_scope();
            for id in settings.custom_models_of(&scope) {
                if !choice.models.iter().any(|m| &m.id == id) {
                    choice.models.push(PresetModel {
                        id: id.clone(),
                        label: settings.model_name_of(&scope, id).unwrap_or(id).to_owned(),
                    });
                }
            }
        }
    }

    /// Deletes the saved secrets of `provider` but keeps their rows, so it
    /// won't start until each value is entered again. The caller holds
    /// [`Engine::secrets_write`].
    pub(crate) fn forget_provider_secrets(&self, provider: &str) -> Result<()> {
        if let Some(rows) = self.settings()?.provider_env.get(provider) {
            self.delete_secrets(&scope(provider), rows)?;
        }
        Ok(())
    }

    /// Forgets everything saved for one account that is being removed, secrets
    /// first, so a failure keeps the rows that name them. The caller gets the
    /// secrets and settings locks back and drops the account while it holds
    /// them, so a save that waits puts nothing back under it.
    pub(crate) fn forget_account_settings(
        &self,
        instance: &str,
    ) -> Result<(MutexGuard<'_, ()>, MutexGuard<'_, ()>)> {
        debug_assert_ne!(instance, scope_provider(instance));
        let secrets = self.secrets_write();
        if let Some(rows) = self.settings()?.provider_env.get(instance) {
            self.delete_secrets(&scope(instance), rows)?;
        }
        let write = self.settings_write();
        let mut settings = self.settings()?;
        settings.provider_env.remove(instance);
        settings.custom_models.remove(instance);
        settings.instances.remove(instance);
        settings
            .provider_overrides
            .retain(|o| o.provider_id != instance);
        self.write_settings(&settings)?;
        Ok((secrets, write))
    }

    /// Puts an account back on its provider's variables, when its own rows are
    /// the provider's: the same names and values, leaving out `ignored`.
    pub(crate) fn follow_provider_env(&self, instance: &str, ignored: &[&str]) -> Result<()> {
        let _secrets = self.secrets_write();
        let settings = self.settings()?;
        let Some(own) = settings.provider_env.get(instance) else {
            return Ok(());
        };
        let provider = scope_provider(instance);
        let theirs: Vec<EnvVar> = settings
            .env_of(provider)
            .1
            .iter()
            .filter(|row| !ignored.contains(&row.name.as_str()))
            .cloned()
            .collect();
        let shape = |rows: &[EnvVar]| -> Vec<(String, bool)> {
            rows.iter()
                .map(|row| (row.name.clone(), row.sensitive))
                .collect()
        };
        if shape(own) != shape(&theirs)
            || self.saved_vars(&scope(instance), own)?
                != self.saved_vars(&scope(provider), &theirs)?
        {
            return Ok(());
        }
        self.update_settings(|s| {
            s.provider_env.remove(instance);
        })?;
        self.drop_secrets(&scope(instance), own, &[]);
        Ok(())
    }

    /// Forgets the variables and models of a provider that is being removed or
    /// added. Secrets go first, so a failure keeps the rows that name them. The
    /// caller holds [`Engine::secrets_write`], and gets the settings lock back:
    /// while it holds that, nothing is saved for the provider again.
    pub(crate) fn forget_provider_instance(&self, provider: &str) -> Result<MutexGuard<'_, ()>> {
        if let Some(rows) = self.settings()?.provider_env.get(provider) {
            self.delete_secrets(&scope(provider), rows)?;
        }
        let write = self.settings_write();
        let mut settings = self.settings()?;
        settings.provider_env.remove(provider);
        settings.custom_models.remove(provider);
        settings.instances.remove(provider);
        self.write_settings(&settings)?;
        Ok(write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> (tempfile::TempDir, Engine) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        (dir, engine)
    }

    fn var(name: &str, value: &str, sensitive: bool) -> EnvVar {
        EnvVar {
            name: name.into(),
            value: value.into(),
            sensitive,
            ..EnvVar::default()
        }
    }

    fn codex(engine: &Engine) -> AgentChoice {
        engine
            .agents()
            .into_iter()
            .find(|a| a.id == "codex")
            .expect("codex preset")
    }

    fn custom(label: &str) -> crate::settings::CustomProviderConfig {
        serde_json::from_value(serde_json::json!({
            "id": "", "label": label, "program": "agent"
        }))
        .unwrap()
    }

    #[test]
    fn agents_with_unreadable_names_get_their_own_ids_and_secrets_stay_with_a_program() {
        let (_dir, engine) = engine();
        let first = engine
            .add_custom_provider(custom("\u{65e5}\u{672c}"))
            .unwrap();
        let second = engine
            .add_custom_provider(custom("\u{4e2d}\u{6587}"))
            .unwrap();
        assert_eq!(
            [first.as_str(), second.as_str()],
            ["custom-acp", "custom-acp-2"]
        );
        assert_eq!(engine.custom_providers().unwrap().len(), 2);

        engine
            .set_provider_env(&first, vec![var("KEY", "sk-first", true)])
            .unwrap();
        let mut changed = engine.custom_providers().unwrap().remove(0);
        engine.upsert_custom_provider(changed.clone()).unwrap();
        assert_eq!(engine.fake_secret_count(), 1);

        changed.program = "another-program".into();
        engine.upsert_custom_provider(changed.clone()).unwrap();
        assert_eq!(engine.fake_secret_count(), 0);
        let rows = engine.settings().unwrap().provider_env[&first].clone();
        let error = engine.load_vars(&scope(&first), &rows).unwrap_err();
        assert!(error.to_string().contains("Enter it again"), "{error}");

        // A secret that can't be deleted keeps the program it was given to.
        engine
            .set_provider_env(&first, vec![var("KEY", crate::secrets::FAIL_DELETE, true)])
            .unwrap();
        changed.program = "a-third-program".into();
        assert!(engine.upsert_custom_provider(changed).is_err());
        assert!(
            engine
                .custom_providers()
                .unwrap()
                .iter()
                .all(|p| p.program != "a-third-program")
        );
    }

    #[test]
    fn no_variables_are_saved_for_a_provider_that_is_not_there() {
        let (_dir, engine) = engine();
        let id = engine.add_custom_provider(custom("Mine")).unwrap();
        engine.remove_custom_provider(&id).unwrap();
        let saved = engine.set_provider_env(&id, vec![var("KEY", "sk-late", true)]);
        assert!(saved.is_err());
        assert_eq!(engine.fake_secret_count(), 0);
        assert!(engine.settings().unwrap().provider_env.is_empty());
    }

    #[test]
    fn no_model_is_saved_for_a_provider_that_is_not_there() {
        let (_dir, engine) = engine();
        let id = engine.add_custom_provider(custom("Mine")).unwrap();
        engine.remove_custom_provider(&id).unwrap();
        assert!(engine.set_custom_models(&id, vec!["late".into()]).is_err());
        assert!(engine.settings().unwrap().custom_models.is_empty());
    }

    #[test]
    fn no_override_is_saved_for_a_provider_that_is_not_there() {
        let (_dir, engine) = engine();
        let id = engine.add_custom_provider(custom("Mine")).unwrap();
        engine.remove_custom_provider(&id).unwrap();
        let args = vec!["--late".to_owned()];
        assert!(engine.set_provider_override(&id, None, args).is_err());
        assert!(engine.settings().unwrap().provider_overrides.is_empty());
    }

    #[test]
    fn a_provider_installed_again_starts_without_what_was_left_under_its_id() {
        let (_dir, engine) = engine();
        let mut agent = custom("Mine");
        agent.id = "registry-mine".into();
        engine.upsert_custom_provider(agent.clone()).unwrap();
        engine
            .set_provider_env(&agent.id, vec![var("KEY", "sk-old", true)])
            .unwrap();
        let rows = engine.settings().unwrap().provider_env;
        engine.remove_custom_provider(&agent.id).unwrap();
        assert_eq!(engine.fake_secret_count(), 0);
        // As a save that came too late left it, before those were refused.
        engine
            .set_provider_env("codex", vec![var("KEY", "sk-orphan", true)])
            .unwrap();
        engine
            .update_settings(|s| {
                let orphan = s.provider_env.remove("codex").unwrap();
                s.provider_env.insert(agent.id.clone(), orphan);
                s.custom_models.insert(agent.id.clone(), vec!["old".into()]);
            })
            .unwrap();
        assert!(!rows.is_empty());
        engine.upsert_custom_provider(agent).unwrap();
        let settings = engine.settings().unwrap();
        assert!(settings.provider_env.is_empty(), "{settings:?}");
        assert!(settings.custom_models.is_empty());
    }

    #[test]
    fn a_merged_save_changes_only_what_the_form_changed() {
        let (_dir, engine) = engine();
        let saved = |engine: &Engine| engine.settings().unwrap().provider_env["codex"].clone();
        let rows = vec![var("SAME", "1", false), var("GONE", "1", false)];
        engine.set_provider_env("codex", rows).unwrap();
        let base = saved(&engine);

        // Another window changes one, and adds a secret.
        let theirs = vec![
            var("SAME", "2", false),
            var("GONE", "1", false),
            var("KEY", "sk-theirs", true),
        ];
        engine.set_provider_env("codex", theirs).unwrap();

        // This form removed one and added one.
        let mine = vec![base[0].clone(), var("NEW", "1", false)];
        engine.merge_provider_env("codex", &base, mine).unwrap();

        let loaded = engine.load_vars("env/codex", &saved(&engine)).unwrap();
        let expected = [("SAME", "2"), ("NEW", "1"), ("KEY", "sk-theirs")];
        assert_eq!(
            loaded,
            expected.map(|(name, value)| (name.to_owned(), value.to_owned()))
        );
        assert_eq!(engine.fake_secret_count(), 1);
    }

    #[test]
    fn an_instance_that_is_off_is_not_offered_or_started_and_keeps_what_it_has() {
        let (dir, engine) = engine();
        engine
            .set_custom_models("codex", vec!["mine".into()])
            .unwrap();
        let before = codex(&engine);
        engine.set_instance_enabled("codex", false).unwrap();
        let off = codex(&engine);
        assert!(!off.enabled && !off.available);
        // The choice read before the switch is refused too.
        let error = engine.connect(&before, dir.path()).err().unwrap();
        assert!(error.to_string().contains("is disabled"), "{error}");
        let settings = engine.settings().unwrap();
        assert_eq!(settings.custom_models_of("codex"), ["mine"]);

        engine.set_instance_enabled("codex", true).unwrap();
        assert!(codex(&engine).enabled);
        assert!(engine.settings().unwrap().instances.is_empty());

        // Settings saved before the switch existed load as switched on.
        let old: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.is_off("codex"));
    }

    #[test]
    fn an_account_uses_the_providers_settings_until_it_has_its_own() {
        let (_dir, engine) = engine();
        engine
            .set_provider_env(
                "codex",
                vec![var("KEY", "sk-shared", true), var("URL", "http://a", false)],
            )
            .unwrap();
        engine
            .set_custom_models("codex", vec!["shared".into()])
            .unwrap();
        engine
            .set_provider_override("codex", Some("/opt/codex".into()), Vec::new())
            .unwrap();
        let account = engine.add_provider_account("codex", "Work").unwrap();
        let scope = perihelion_core::provider_scope("codex", Some(&account.id));
        let choice = |engine: &Engine| {
            engine
                .workspace_agents()
                .into_iter()
                .find(|a| a.provider_scope() == scope)
                .unwrap()
        };
        let settings = engine.settings().unwrap();
        assert_eq!(choice(&engine).launch.program, "/opt/codex");
        assert_eq!(settings.custom_models_of(&scope), ["shared"]);
        assert_eq!(engine.provider_env(&scope).unwrap()[0].1, "sk-shared");

        // Changed for the account: the kept secret becomes its own, and the
        // provider's stays as it was.
        let mut rows = settings.env_of(&scope).1.to_vec();
        rows[0].keep_saved = true;
        rows[1].value = "http://b".into();
        engine.set_provider_env(&scope, rows).unwrap();
        engine.set_custom_models(&scope, Vec::new()).unwrap();
        engine
            .set_provider_override(&scope, None, Vec::new())
            .unwrap();
        assert_eq!(engine.fake_secret_count(), 2);
        let own = engine.provider_env(&scope).unwrap();
        assert_eq!(own[0].1, "sk-shared");
        assert_eq!(own[1].1, "http://b");
        assert_eq!(engine.provider_env("codex").unwrap()[1].1, "http://a");
        let settings = engine.settings().unwrap();
        assert!(settings.custom_models_of(&scope).is_empty());
        assert_eq!(settings.custom_models_of("codex"), ["shared"]);
        assert_ne!(choice(&engine).launch.program, "/opt/codex");

        // Removing the account takes only what is its own.
        engine
            .remove_provider_account("codex", &account.id)
            .unwrap();
        assert_eq!(engine.fake_secret_count(), 1);
        let settings = engine.settings().unwrap();
        assert!(!settings.provider_env.contains_key(&scope));
        assert!(!settings.custom_models.contains_key(&scope));
        assert!(
            settings
                .provider_overrides
                .iter()
                .all(|o| o.provider_id == "codex")
        );
        assert!(
            engine
                .set_provider_env(&scope, vec![var("A", "1", false)])
                .is_err()
        );
    }

    #[test]
    fn literal_args_keep_spaces_quotes_and_variables() {
        assert_eq!(
            literal_args("--profile\r\n\nmy work\n\"$HOME\"\n  \n"),
            ["--profile", "my work", "\"$HOME\""]
        );
    }

    #[test]
    fn sensitive_values_reach_the_launch_but_never_the_settings() {
        let (_dir, engine) = engine();
        engine
            .set_provider_env(
                "codex",
                vec![
                    var("API_KEY", "sk-very-secret", true),
                    var("BASE_URL", "http://localhost", false),
                ],
            )
            .unwrap();

        let saved = engine.store().get_setting("app_settings").unwrap().unwrap();
        assert!(!saved.contains("sk-very-secret"), "{saved}");
        assert!(saved.contains("API_KEY") && saved.contains("http://localhost"));

        let choice = codex(&engine);
        assert!(!format!("{choice:?}").contains("sk-very-secret"));
        let mut launch = choice.launch.clone();
        engine.apply_provider_env(&choice, &mut launch).unwrap();
        assert!(
            launch
                .env
                .contains(&("API_KEY".into(), "sk-very-secret".into()))
        );
        assert!(!launch.args.iter().any(|a| a.contains("sk-very-secret")));

        // Saving again with the value left blank keeps it; removing drops it.
        let mut rows = engine.settings().unwrap().provider_env["codex"].clone();
        assert!(engine.set_provider_env("codex", rows.clone()).is_err());
        rows[0].keep_saved = true;
        engine.set_provider_env("codex", rows.clone()).unwrap();
        assert_eq!(
            engine.load_vars("env/codex", &rows).unwrap()[0].1,
            "sk-very-secret"
        );
        engine.set_provider_env("codex", Vec::new()).unwrap();
        assert!(engine.load_vars("env/codex", &rows).is_err());
    }

    #[test]
    fn bad_rows_are_refused_without_saving_anything() {
        let (_dir, engine) = engine();
        for rows in [
            vec![var("A=B", "1", false)],
            vec![var("A", "1", false), var("A", "2", false)],
            vec![var("A", "secret-one", true), var("B", "", true)],
            vec![var("A", "x\0y", true)],
        ] {
            let error = engine.set_provider_env("codex", rows).unwrap_err();
            assert!(!error.to_string().contains("secret-one"), "{error}");
        }
        assert!(engine.settings().unwrap().provider_env.is_empty());
        assert!(
            engine
                .load_vars("env/codex", &[var("A", "", true)])
                .is_err()
        );
    }

    #[test]
    fn a_saved_secret_is_not_turned_into_plain_text_silently() {
        let (_dir, engine) = engine();
        engine
            .set_provider_env("codex", vec![var("K", "v", true)])
            .unwrap();
        assert!(
            engine
                .set_provider_env("codex", vec![var("K", "", false)])
                .is_err()
        );
    }

    #[test]
    fn custom_models_are_listed_after_the_agents_own_and_removed_with_it() {
        let (_dir, engine) = engine();
        engine
            .set_custom_models("codex", vec![" my-model ".into(), "my-model".into()])
            .unwrap();
        let choice = codex(&engine);
        assert_eq!(choice.models.last().unwrap().id, "my-model");
        assert_eq!(
            choice.models.iter().filter(|m| m.id == "my-model").count(),
            1
        );
        drop(engine.forget_provider_instance("codex").unwrap());
        assert!(engine.settings().unwrap().custom_models.is_empty());
    }

    #[test]
    fn a_named_account_keeps_its_isolation_and_the_users_window_still_wins() {
        let (_dir, engine) = engine();
        engine
            .set_claude_auto_compact_window(Some(200_000))
            .unwrap();
        engine
            .set_provider_env(
                "claude-code",
                vec![
                    var("ANTHROPIC_API_KEY", "sk-user", true),
                    var("CLAUDE_CONFIG_DIR", "/elsewhere", false),
                    var("ANTHROPIC_BASE_URL", "https://proxy.test", false),
                    var("CLAUDE_CODE_OAUTH_TOKEN", "sk-other", true),
                    var("CLAUDE_CODE_USE_BEDROCK", "1", false),
                    var(COMPACT_WINDOW_VAR, "150000", false),
                ],
            )
            .unwrap();
        let mut choice = codex(&engine);
        choice.provider = "claude-code".into();
        choice.account = Some(crate::ProviderAccount {
            id: "work".into(),
            provider_id: "claude-code".into(),
            label: "Work".into(),
        });
        let mut launch = choice.launch.clone();
        launch.env = vec![("CLAUDE_CONFIG_DIR".into(), "/account".into())];
        // As when Perihelion was started from a shell that had the window set: that
        // must not decide what the account may get, either way.
        launch.env_remove = vec![COMPACT_WINDOW_VAR.into()];
        engine.apply_provider_env(&choice, &mut launch).unwrap();
        assert_eq!(
            launch.env,
            [
                ("CLAUDE_CONFIG_DIR".to_owned(), "/account".to_owned()),
                (COMPACT_WINDOW_VAR.to_owned(), "150000".to_owned()),
            ]
        );
    }

    #[test]
    fn the_compact_window_reaches_claude_only_and_is_range_checked() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        assert!(engine.set_claude_auto_compact_window(Some(99_999)).is_err());
        engine
            .set_claude_auto_compact_window(Some(200_000))
            .unwrap();
        assert_eq!(engine.auto_compact_threshold("claude-code"), Some(167_000));
        assert_eq!(engine.auto_compact_threshold("codex"), None);

        let mut choice = engine.agents().remove(0);
        for (provider, expected) in [("claude-code", Some("200000")), ("codex", None)] {
            choice.provider = provider.into();
            let mut launch = choice.launch.clone();
            launch.env.clear();
            engine.apply_provider_env(&choice, &mut launch).unwrap();
            let got = launch
                .env
                .iter()
                .find(|(key, _)| key == COMPACT_WINDOW_VAR)
                .map(|(_, value)| value.as_str());
            assert_eq!(got, expected, "{provider}");
        }
    }

    #[test]
    fn usage_access_is_per_instance_and_off_reads_nothing() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let account = engine.add_provider_account("opencode", "Work").unwrap();
        let work = perihelion_core::provider_scope("opencode", Some(&account.id));
        let reads = |scope: &str| engine.settings().unwrap().reads_usage(scope);
        assert!(!reads("opencode") && !reads(&work));

        // Allowing one instance leaves the others unread.
        engine.set_instance_usage_access(&work, true).unwrap();
        assert!(reads(&work) && !reads("opencode"));
        engine.set_instance_usage_access("opencode", true).unwrap();
        assert!(reads(&work) && reads("opencode"));

        engine.set_instance_usage_access(&work, false).unwrap();
        assert!(!reads(&work) && reads("opencode"));
        // With none left, the agent's history is not read either.
        engine.set_instance_usage_access("opencode", false).unwrap();
        let settings = engine.settings().unwrap();
        assert!(!settings.usage.allowed(crate::UsageProvider::OpenCode));

        // The agent's own switch reads them all again.
        engine
            .set_agent_usage_access(crate::UsageProvider::OpenCode, true)
            .unwrap();
        assert!(reads(&work) && reads("opencode"));
    }

    #[test]
    fn a_model_an_account_inherits_keeps_the_name_given_on_the_provider() {
        let (_dir, engine) = engine();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        engine
            .set_custom_models("codex", vec!["gpt-own".into()])
            .unwrap();
        engine
            .update_provider_settings("codex", |settings| {
                settings.change_instance("codex", |i| {
                    i.model_names.insert("gpt-own".into(), "Mine".into());
                });
            })
            .unwrap();
        let choices = engine.workspace_agents();
        let account = choices
            .iter()
            .find(|c| c.account_id() == Some(work.id.as_str()))
            .unwrap();
        let model = account.models.iter().find(|m| m.id == "gpt-own").unwrap();
        assert_eq!(model.label, "Mine");
    }

    #[test]
    fn a_named_accounts_chat_gets_home_from_settings_and_its_sign_in_does_not() {
        let (_dir, engine) = engine();
        let work = engine.add_provider_account("claude-code", "Work").unwrap();
        let scope = perihelion_core::provider_scope("claude-code", Some(&work.id));
        engine
            .set_provider_env(&scope, vec![var("HOME", "/srv/home", false)])
            .unwrap();
        let home = ("HOME".to_owned(), "/srv/home".to_owned());
        assert!(!engine.instance_env(&scope).unwrap().contains(&home));
        let choice = engine
            .agents()
            .into_iter()
            .find(|a| a.id == "claude-code" && a.account.as_ref().is_some_and(|a| a.id == work.id))
            .expect("the account's choice");
        let mut launch = choice.launch.clone();
        engine.apply_provider_env(&choice, &mut launch).unwrap();
        assert!(launch.env.contains(&home));
    }
}
