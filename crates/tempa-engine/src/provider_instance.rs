//! What the user sets per agent: environment variables applied when the agent
//! starts, and model ids it does not list itself.

use tempa_acp::{AgentLaunch, PresetModel};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::secrets::{EnvVar, VarKind};
use crate::settings::AppSettings;

/// The window sizes Claude Code takes.
const COMPACT_WINDOW: std::ops::RangeInclusive<u32> = 100_000..=1_000_000;
const COMPACT_WINDOW_VAR: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// Claude Code compacts this far below its window.
const COMPACT_RESERVE: u32 = 33_000;

fn scope(provider: &str) -> String {
    format!("env/{provider}")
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
        // The Keychain work comes first: it may wait on a prompt, and settings
        // changed meanwhile must not be overwritten.
        let before = self.settings()?.provider_env.remove(provider);
        let new = self.store_vars(
            &scope(provider),
            VarKind::Env,
            &before.unwrap_or_default(),
            vars,
        )?;
        let mut old = Vec::new();
        let saved = self.update_settings(|s| {
            old = s.provider_env.remove(provider).unwrap_or_default();
            if !new.is_empty() {
                s.provider_env.insert(provider.to_owned(), new.clone());
            }
        })?;
        self.drop_secrets(&scope(provider), &old, &new);
        self.forget_old_plain_text(&new);
        Ok(saved)
    }

    /// Adds the user's variables for this agent to a launch that is about to
    /// start. A Tempa account keeps the variables that point at its own folder,
    /// and never gets back the ones its isolation removes.
    pub(crate) fn apply_provider_env(
        &self,
        choice: &AgentChoice,
        launch: &mut AgentLaunch,
    ) -> Result<()> {
        let settings = self.settings().unwrap_or_default();
        // What a named account relies on, before anything else is added: what
        // points at its folder, and what its isolation removes.
        let account_vars: Vec<String> = if choice.account.is_some() {
            launch
                .env
                .iter()
                .map(|(name, _)| name.clone())
                .chain(launch.env_remove.iter().cloned())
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
        let Some(vars) = settings.provider_env.get(&choice.provider) else {
            return Ok(());
        };
        for (name, value) in self.load_vars(&scope(&choice.provider), vars)? {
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

    /// Replaces the model ids the user added for `provider`.
    pub fn set_custom_models(&self, provider: &str, models: Vec<String>) -> Result<AppSettings> {
        let mut unique: Vec<String> = Vec::new();
        for model in models {
            let model = model.trim();
            if !model.is_empty() && !unique.iter().any(|known| known == model) {
                unique.push(model.to_owned());
            }
        }
        self.update_settings(|s| {
            if unique.is_empty() {
                s.custom_models.remove(provider);
            } else {
                s.custom_models.insert(provider.to_owned(), unique);
            }
        })
    }

    /// Lists the user's own model ids after each agent's.
    pub(crate) fn add_custom_models(&self, choices: &mut [AgentChoice]) {
        let settings = self.settings().unwrap_or_default();
        for choice in choices {
            let Some(models) = settings.custom_models.get(&choice.provider) else {
                continue;
            };
            for id in models {
                if !choice.models.iter().any(|m| &m.id == id) {
                    choice.models.push(PresetModel {
                        id: id.clone(),
                        label: id.clone(),
                    });
                }
            }
        }
    }

    /// Forgets everything set for a provider that was removed.
    pub(crate) fn forget_provider_instance(&self, provider: &str) -> Result<()> {
        self.set_provider_env(provider, Vec::new())?;
        self.set_custom_models(provider, Vec::new())?;
        Ok(())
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
            keep_saved: false,
        }
    }

    fn codex(engine: &Engine) -> AgentChoice {
        engine
            .agents()
            .into_iter()
            .find(|a| a.id == "codex")
            .expect("codex preset")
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
        engine.forget_provider_instance("codex").unwrap();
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
        launch.env_remove = vec!["ANTHROPIC_API_KEY".into()];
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
}
