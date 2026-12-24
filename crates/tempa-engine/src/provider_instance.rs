//! What the user sets per agent: environment variables applied when the agent
//! starts, and model ids it does not list itself.

use tempa_acp::{AgentLaunch, PresetModel};

use crate::engine::{AgentChoice, Engine};
use crate::error::Result;
use crate::secrets::{EnvVar, VarKind};
use crate::settings::AppSettings;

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
        let mut settings = self.settings()?;
        let old = settings.provider_env.remove(provider).unwrap_or_default();
        let new = self.store_vars(&scope(provider), VarKind::Env, &old, vars)?;
        if !new.is_empty() {
            settings
                .provider_env
                .insert(provider.to_owned(), new.clone());
        }
        self.save_settings(&settings)?;
        self.drop_secrets(&scope(provider), &old, &new);
        Ok(settings)
    }

    /// Adds the user's variables for this agent to a launch that is about to
    /// start. A Tempa account keeps the variables that point at its own folder.
    pub(crate) fn apply_provider_env(
        &self,
        choice: &AgentChoice,
        launch: &mut AgentLaunch,
    ) -> Result<()> {
        let settings = self.settings().unwrap_or_default();
        let Some(vars) = settings.provider_env.get(&choice.provider) else {
            return Ok(());
        };
        let account_vars: Vec<String> = if choice.account.is_some() {
            launch.env.iter().map(|(name, _)| name.clone()).collect()
        } else {
            Vec::new()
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

    /// Replaces the model ids the user added for `provider`.
    pub fn set_custom_models(&self, provider: &str, models: Vec<String>) -> Result<AppSettings> {
        let mut unique: Vec<String> = Vec::new();
        for model in models {
            let model = model.trim();
            if !model.is_empty() && !unique.iter().any(|known| known == model) {
                unique.push(model.to_owned());
            }
        }
        let mut settings = self.settings()?;
        if unique.is_empty() {
            settings.custom_models.remove(provider);
        } else {
            settings.custom_models.insert(provider.to_owned(), unique);
        }
        self.save_settings(&settings)?;
        Ok(settings)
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
        let rows = engine.settings().unwrap().provider_env["codex"].clone();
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
}
