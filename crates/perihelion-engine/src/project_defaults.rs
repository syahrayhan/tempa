//! Personal project defaults. These settings belong to the local Perihelion
//! database, not to worktree files or other users of the repository.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;

use perihelion_core::{ProjectId, Thread, ThreadId};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::settings::RuntimeMode;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectDefaults {
    /// None inherits the global composer choices.
    pub chat: Option<ProjectChatDefault>,
    /// None inherits the OS login shell. Only Perihelion's interactive terminal
    /// uses this option; commands, setup and check scripts are unaffected.
    pub shell: Option<ProjectShell>,
    /// Permission mode of new chats; None inherits the one from Settings.
    pub runtime_mode: Option<RuntimeMode>,
    /// Review guide instructions of this project; None uses the ones from Settings.
    pub review_guide_instructions: Option<String>,
    /// Whether agents may use the browser here; None inherits Settings.
    pub agent_browser_access: Option<bool>,
    /// Whether new threads get their own worktree.
    pub new_worktree: Option<bool>,
    pub submodules: Option<crate::Submodules>,
    /// Whether new branches start at the remote's default branch.
    pub start_from_remote: Option<bool>,
    /// The project's own worktree cleanup; None follows Settings.
    pub cleanup: Option<crate::ProjectCleanup>,
    /// Whether the default branch is pulled by itself; None follows Settings.
    pub auto_pull: Option<bool>,
    /// The project's merge method, "" for "Last selected"; None follows Settings.
    pub merge_method: Option<String>,
    /// Providers no new turn of this project starts on.
    pub disabled_providers: Vec<String>,
    /// MCP servers switched on or off here, by name, where that differs from Settings.
    pub mcp_enabled: std::collections::BTreeMap<String, bool>,
    /// Skills switched off here (`true`) or brought back (`false`), by name.
    pub disabled_skills: std::collections::BTreeMap<String, bool>,
    /// The project's own actions; None uses those of Settings.
    #[serde(deserialize_with = "crate::settings::own_items")]
    pub actions: Option<Vec<crate::ProjectAction>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectChatDefault {
    pub provider: String,
    pub account_id: String,
    /// None uses this exact account's model default, not another account's model.
    pub model: Option<String>,
}

impl ProjectChatDefault {
    pub fn scope(&self) -> String {
        perihelion_core::provider_scope(&self.provider, Some(&self.account_id))
    }
}

/// A fixed allowlist, never an arbitrary executable or a command from a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectShell {
    Zsh,
    Bash,
    Sh,
}

impl ProjectShell {
    pub const CHOICES: [Self; 3] = [Self::Zsh, Self::Bash, Self::Sh];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Zsh => "Zsh",
            Self::Bash => "Bash",
            Self::Sh => "POSIX sh",
        }
    }

    pub const fn executable(self) -> &'static str {
        match self {
            Self::Zsh => "/bin/zsh",
            Self::Bash => "/bin/bash",
            Self::Sh => "/bin/sh",
        }
    }

    pub fn available(self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            Path::new(self.executable())
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            Path::new(self.executable()).is_file()
        }
    }
}

/// Whether `what` was not asked about before.
fn first_time(what: String) -> bool {
    static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    (SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner))
    .insert(what)
}

/// Reads each saved entry alone, so that a damaged one, or one of a newer
/// Perihelion, does not take the others with it. Those it could not read come
/// back too. `None` when the text is no object.
fn saved_entries(
    text: &str,
) -> Option<(ProjectDefaults, serde_json::Map<String, serde_json::Value>)> {
    let serde_json::Value::Object(saved) = serde_json::from_str(text).ok()? else {
        return None;
    };
    let known = serde_json::to_value(ProjectDefaults::default()).ok()?;
    let mut read = serde_json::Map::new();
    let mut kept = serde_json::Map::new();
    for (name, value) in saved {
        let mut alone = serde_json::Map::new();
        alone.insert(name.clone(), value.clone());
        if known.get(&name).is_some()
            && serde_json::from_value::<ProjectDefaults>(alone.into()).is_ok()
        {
            read.insert(name, value);
        } else {
            // Read on every use: said once.
            if first_time(format!("{name}\0{text}")) {
                log::warn!("a saved project default could not be read: {name}");
            }
            kept.insert(name, value);
        }
    }
    Some((serde_json::from_value(read.into()).ok()?, kept))
}

pub(crate) fn project_key(id: &ProjectId) -> String {
    format!("project_defaults:{id}")
}

fn thread_key(id: &ThreadId) -> String {
    format!("new_chat_project_default:{id}")
}

fn valid_model_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id.trim() == id && !id.chars().any(char::is_control)
}

impl Engine {
    pub fn project_defaults(&self, id: &ProjectId) -> Result<ProjectDefaults> {
        let mut defaults = self.stored_project_defaults(id)?;
        self.drop_locked_overrides(&mut defaults);
        Ok(defaults)
    }

    /// What the project's defaults say, whatever a policy makes of it.
    fn stored_project_defaults(&self, id: &ProjectId) -> Result<ProjectDefaults> {
        self.project_of(id)?;
        let value = self.store().get_setting(&project_key(id))?;
        value.map_or(Ok(ProjectDefaults::default()), |v| {
            saved_entries(&v)
                .map(|(defaults, _)| defaults)
                .ok_or_else(|| Error::Invalid("Invalid saved project defaults".into()))
        })
    }

    /// Stores local defaults only. A new chat default requires a scoped
    /// supported-provider sign-in that was already verified.
    pub fn save_project_defaults(&self, id: &ProjectId, defaults: &ProjectDefaults) -> Result<()> {
        let previous = self.stored_project_defaults(id)?;
        // What a policy locks stays as the user last left it, for when it is
        // lifted.
        let mut defaults = defaults.clone();
        crate::managed_policy::copy_fields(&mut defaults, &previous, &self.locked_overrides());
        let mut shown = previous.clone();
        self.drop_locked_overrides(&mut shown);
        if defaults.cleanup == shown.cleanup {
            defaults.cleanup = previous.cleanup;
        } else if let Some(own) = previous.cleanup {
            let rules = match own {
                crate::ProjectCleanup::Off => crate::CleanupRules::default(),
                crate::ProjectCleanup::Custom(rules) => rules,
            };
            self.keep_locked_rules(&mut defaults.cleanup, &rules);
        }
        if let Some(chat) = &defaults.chat
            && previous.chat.as_ref() != Some(chat)
        {
            if !self.supported_account_last_verified(&chat.provider, &chat.account_id)? {
                return Err(Error::Invalid(
                    "Choose a named Codex or Claude account whose sign-in was verified".into(),
                ));
            }
            if chat
                .model
                .as_deref()
                .is_some_and(|model| !valid_model_id(model))
            {
                return Err(Error::Invalid("Invalid model selection".into()));
            }
        }
        if defaults.shell != previous.shell
            && defaults.shell.is_some_and(|shell| !shell.available())
        {
            return Err(Error::Invalid("That shell is not installed".into()));
        }
        // What this Perihelion cannot read (a newer one's) is left as it was,
        // unless the same setting was chosen again.
        let kept = self
            .store()
            .get_setting(&project_key(id))?
            .and_then(|v| saved_entries(&v))
            .map(|(_, kept)| kept)
            .unwrap_or_default();
        if defaults == ProjectDefaults::default() && kept.is_empty() {
            self.store().delete_setting(&project_key(id))?;
        } else {
            let failed = |_| Error::Invalid("Couldn't serialize project defaults".into());
            let mut value = serde_json::to_value(&defaults).map_err(failed)?;
            let unset = serde_json::to_value(ProjectDefaults::default()).map_err(failed)?;
            if let Some(entries) = value.as_object_mut() {
                for (name, saved) in kept {
                    if entries.get(&name) == unset.get(&name) {
                        entries.insert(name, saved);
                    }
                }
            }
            self.store()
                .set_setting(&project_key(id), &value.to_string())?;
        }
        Ok(())
    }

    /// Snapshot a default for a newly created, empty chat. Do not recalculate
    /// it on navigation or after project settings change. A removed account's
    /// former scope remains a tombstone, not permission to pick another login.
    pub fn snapshot_new_chat_project_default(&self, thread: &Thread) -> Result<()> {
        let key = thread_key(&thread.id);
        let record = self.store().get_thread(&thread.id)?;
        if record.as_ref() != Some(thread)
            || thread.active_session_id.is_some()
            || !self.store().list_sessions(&thread.id)?.is_empty()
            || !self.store().list_items(&thread.id)?.is_empty()
            || self.store().get_setting(&key)?.is_some()
        {
            return Ok(());
        }
        if let Some(default) = self.project_defaults(&thread.project_id)?.chat {
            let value = serde_json::to_string(&default)
                .map_err(|_| Error::Invalid("Couldn't serialize new chat default".into()))?;
            self.store().set_setting(&key, &value)?;
        }
        Ok(())
    }

    pub fn new_chat_project_default(&self, id: &ThreadId) -> Result<Option<ProjectChatDefault>> {
        // A snapshot from before the policy does not outlive it.
        if self.locked_overrides().contains(&"chat") {
            return Ok(None);
        }
        self.store()
            .get_setting(&thread_key(id))?
            .map(|v| {
                let default: ProjectChatDefault = serde_json::from_str(&v)
                    .map_err(|_| Error::Invalid("Invalid saved chat default".into()))?;
                if !crate::supported_named_provider(&default.provider)
                    || default
                        .model
                        .as_deref()
                        .is_some_and(|model| !valid_model_id(model))
                {
                    return Err(Error::Invalid("Invalid saved chat default".into()));
                }
                Ok(default)
            })
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Isolation;

    #[test]
    fn defaults_are_local_by_project_and_new_chat_snapshots_are_immutable() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let a = engine.add_project(&first).unwrap();
        let b = engine.add_project(&second).unwrap();
        let old = engine
            .create_thread(&a.id, "old", Isolation::ProjectRoot)
            .unwrap();
        let account_a = engine.add_provider_account("codex", "Fixture A").unwrap();
        let account_b = engine.add_provider_account("codex", "Fixture B").unwrap();
        for account in [&account_a, &account_b] {
            engine
                .record_supported_account_status("codex", &account.id, true)
                .unwrap();
        }
        let choose = |account: &crate::ProviderAccount, model: &str| ProjectDefaults {
            chat: Some(ProjectChatDefault {
                provider: "codex".into(),
                account_id: account.id.clone(),
                model: Some(model.into()),
            }),
            shell: ProjectShell::Sh.available().then_some(ProjectShell::Sh),
            review_guide_instructions: Some(model.into()),
            ..Default::default()
        };
        let first_default = choose(&account_a, "model-a");
        let second_default = choose(&account_b, "model-b");
        engine.save_project_defaults(&a.id, &first_default).unwrap();
        assert_eq!(
            engine.project_defaults(&b.id).unwrap(),
            ProjectDefaults::default()
        );
        assert!(!first.join("perihelion.json").exists());
        let new = engine
            .create_thread(&a.id, "new", Isolation::ProjectRoot)
            .unwrap();
        engine.snapshot_new_chat_project_default(&new).unwrap();
        engine
            .save_project_defaults(&a.id, &second_default)
            .unwrap();
        engine.snapshot_new_chat_project_default(&new).unwrap();
        let next = engine
            .create_thread(&a.id, "next", Isolation::ProjectRoot)
            .unwrap();
        engine.snapshot_new_chat_project_default(&next).unwrap();
        drop(engine);

        let engine = Engine::open(&dir.path().join("data")).unwrap();
        assert_eq!(engine.new_chat_project_default(&old.id).unwrap(), None);
        assert_eq!(
            engine.new_chat_project_default(&new.id).unwrap(),
            first_default.chat
        );
        assert_eq!(
            engine.new_chat_project_default(&next.id).unwrap(),
            second_default.chat
        );
        assert_eq!(engine.project_defaults(&a.id).unwrap(), second_default);
        engine
            .remove_provider_account("codex", &account_b.id)
            .unwrap();
        let changed_shell = ProjectDefaults {
            shell: None,
            ..second_default
        };
        engine.save_project_defaults(&a.id, &changed_shell).unwrap();
        assert_eq!(engine.project_defaults(&a.id).unwrap(), changed_shell);
        assert_eq!(
            engine.new_chat_project_default(&next.id).unwrap(),
            changed_shell.chat
        );
        engine
            .save_project_defaults(&a.id, &ProjectDefaults::default())
            .unwrap();
        assert_eq!(
            engine.project_defaults(&a.id).unwrap(),
            ProjectDefaults::default()
        );
    }

    #[test]
    fn a_damaged_saved_entry_is_dropped_alone_and_kept_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let raw = r#"{"new_worktree":false,"runtime_mode":"from-the-future","later":[1]}"#;
        engine
            .store()
            .set_setting(&project_key(&project.id), raw)
            .unwrap();
        let read = engine.project_defaults(&project.id).unwrap();
        assert_eq!(read.new_worktree, Some(false));
        assert_eq!(read.runtime_mode, None);
        engine
            .save_project_defaults(&project.id, &ProjectDefaults::default())
            .unwrap();
        let saved = engine.store().get_setting(&project_key(&project.id));
        let saved: serde_json::Value = serde_json::from_str(&saved.unwrap().unwrap()).unwrap();
        assert_eq!(saved["runtime_mode"], "from-the-future");
        assert_eq!(saved["later"][0], 1);
        assert!(saved["new_worktree"].is_null());
        // A choice made again replaces what could not be read.
        let own = ProjectDefaults {
            runtime_mode: Some(RuntimeMode::default()),
            ..Default::default()
        };
        engine.save_project_defaults(&project.id, &own).unwrap();
        assert_eq!(engine.project_defaults(&project.id).unwrap(), own);
    }

    #[test]
    fn shell_and_named_scope_inputs_are_not_commands() {
        assert!(serde_json::from_str::<ProjectShell>("\"/tmp/anything\"").is_err());
        assert!(!valid_model_id("bad\nmodel"));
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let defaults = ProjectDefaults {
            chat: Some(ProjectChatDefault {
                provider: "codex".into(),
                account_id: "missing-id".into(),
                model: None,
            }),
            ..Default::default()
        };
        assert!(
            engine
                .save_project_defaults(&project.id, &defaults)
                .is_err()
        );
        let agy = engine
            .add_provider_account("antigravity", "Legacy fixture")
            .unwrap();
        engine
            .record_supported_account_status("antigravity", &agy.id, true)
            .unwrap();
        let unsupported = ProjectDefaults {
            chat: Some(ProjectChatDefault {
                provider: "antigravity".into(),
                account_id: agy.id,
                model: None,
            }),
            ..Default::default()
        };
        assert!(
            engine
                .save_project_defaults(&project.id, &unsupported)
                .is_err()
        );
        assert_eq!(
            engine.project_defaults(&project.id).unwrap(),
            ProjectDefaults::default()
        );
    }

    #[test]
    fn a_damaged_entry_is_warned_about_once() {
        assert!(first_time("warned-once-test".into()));
        assert!(!first_time("warned-once-test".into()));
    }
}
