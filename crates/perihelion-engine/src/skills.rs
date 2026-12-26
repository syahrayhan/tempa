//! The skills an agent can be asked for by name: the folders holding a
//! `SKILL.md` in the project and in the agent's config folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use perihelion_acp::{AgentLaunch, ClientOptions};
use perihelion_core::ProjectId;
use serde_json::{Map, Value, json};

use crate::engine::{AgentChoice, Engine};
use crate::error::Result;
use crate::settings::AppSettings;

/// A `SKILL.md` is read only up to this size.
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// It belongs to the project, not to the person's own agent.
    pub project: bool,
    /// Its `SKILL.md`.
    pub file: PathBuf,
}

/// The `name` and `description` of a SKILL.md front matter.
fn front_matter(text: &str) -> (Option<String>, String) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, String::new());
    }
    let mut lines = lines.take_while(|line| line.trim() != "---").peekable();
    let (mut name, mut description) = (None, String::new());
    while let Some(line) = lines.next() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let mut value = value.trim().trim_matches(['"', '\'']).to_owned();
        // A block value (`>` or `|`) continues on indented lines.
        if value.starts_with(['>', '|']) {
            let mut parts = Vec::new();
            while let Some(next) = lines.next_if(|next| next.starts_with([' ', '\t'])) {
                parts.push(next.trim());
            }
            value = parts.join(" ");
        }
        match key {
            "name" if !value.is_empty() => name = Some(value),
            "description" => description = value,
            _ => {}
        }
    }
    (name, description)
}

/// A `SKILL.md`, unless it is too big or cannot be read. Only a real, small file: not a
/// pipe or a device behind a link.
fn read_skill(file: &Path) -> Option<String> {
    if !std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES) {
        return None;
    }
    std::fs::read_to_string(file).ok()
}

/// What a skill file says to do: its text without the YAML front matter. `None` when it
/// cannot be read whole or says nothing. Reads a file, so call it off the UI thread.
pub fn skill_instructions(file: &Path) -> Option<String> {
    let text = read_skill(file)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut body = text;
    let mut lines = text.split_inclusive('\n');
    if lines.next().is_some_and(|line| line.trim() == "---") {
        let mut at = text.find('\n').map_or(text.len(), |at| at + 1);
        for line in lines {
            at += line.len();
            if matches!(line.trim_end(), "---" | "...") {
                body = &text[at..];
                break;
            }
        }
    }
    Some(body.trim().to_owned()).filter(|body| !body.is_empty())
}

/// Adds the skills under `root`, keeping names already listed.
fn read_dir(root: &Path, project: bool, skills: &mut Vec<Skill>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    folders.sort();
    for folder in folders {
        let file = folder.join("SKILL.md");
        let Some(text) = read_skill(&file) else {
            continue;
        };
        let (name, description) = front_matter(&text);
        let Some(name) = name.or_else(|| folder.file_name()?.to_str().map(str::to_owned)) else {
            continue;
        };
        if name.contains(char::is_whitespace) || skills.iter().any(|s| s.name == name) {
            continue;
        }
        skills.push(Skill {
            name,
            description,
            project,
            file,
        });
    }
}

impl Engine {
    /// The skills `choice` has in `workdir`, the project's before the agent's
    /// own. Empty for agents without a skills folder. Reads files, so call it
    /// off the UI thread.
    pub fn skills(&self, choice: &AgentChoice, workdir: &Path) -> Vec<Skill> {
        let (home_var, home_folder, project_folders): (_, _, &[&str]) =
            match choice.provider.as_str() {
                "claude-code" => ("CLAUDE_CONFIG_DIR", ".claude", &[".claude/skills"]),
                "codex" => ("CODEX_HOME", ".codex", &[".agents/skills", ".codex/skills"]),
                _ => return Vec::new(),
            };
        let mut skills = Vec::new();
        for folder in project_folders {
            read_dir(&workdir.join(folder), true, &mut skills);
        }
        let settings = self.settings().unwrap_or_default();
        // The config folder the agent will be started with.
        let home = self
            .validated_account_launch(choice)
            .ok()
            .and_then(|launch| launch.env.into_iter().find(|(key, _)| key == home_var))
            .map(|(_, value)| PathBuf::from(value))
            .or_else(|| {
                settings
                    .env_of(&choice.provider_scope())
                    .1
                    .iter()
                    .find(|var| var.name == home_var && !var.sensitive)
                    .map(|var| PathBuf::from(&var.value))
            })
            .or_else(|| std::env::var_os(home_var).map(PathBuf::from))
            .or_else(|| std::env::home_dir().map(|home| home.join(home_folder)));
        if let Some(home) = home {
            read_dir(&home.join("skills"), false, &mut skills);
        }
        skills
    }

    /// The names of the skills Claude and Codex would find for `workdir`, their own
    /// included, and of those switched off. Reads files, so call it off the UI thread.
    pub fn skill_names(&self, workdir: Option<&Path>) -> Vec<String> {
        let nowhere = self.inner.data_dir.clone();
        let workdir = workdir.unwrap_or(&nowhere);
        let mut names: BTreeSet<String> = self.disabled_skills(None).into_iter().collect();
        for choice in self.agents() {
            names.extend(
                self.skills(&choice, workdir)
                    .into_iter()
                    .map(|skill| skill.name),
            );
        }
        names.into_iter().collect()
    }

    /// The skills switched off for agents: Settings' list, changed by the project's.
    pub fn disabled_skills(&self, project: Option<&ProjectId>) -> Vec<String> {
        let mut off: BTreeSet<String> = self
            .settings()
            .map(|settings| settings.disabled_skills)
            .unwrap_or_default()
            .into_iter()
            .collect();
        if let Some(project) = project {
            let own = self.project_defaults(project).unwrap_or_default();
            for (name, hidden) in own.disabled_skills {
                if hidden {
                    off.insert(name);
                } else {
                    off.remove(&name);
                }
            }
        }
        off.into_iter().collect()
    }

    /// Switches a skill off for agents, or on again.
    pub fn set_skill_disabled(&self, name: &str, disabled: bool) -> Result<AppSettings> {
        self.update_settings(|settings| {
            settings.disabled_skills.retain(|known| known != name);
            if disabled {
                settings.disabled_skills.push(name.to_owned());
            }
        })
    }

    /// Hides a skill from Perihelion's pickers, or shows it again. The agent still
    /// has the skill.
    pub fn set_skill_hidden(&self, name: &str, hidden: bool) -> Result<AppSettings> {
        self.update_settings(|settings| {
            settings.hidden_skills.retain(|known| known != name);
            if hidden {
                settings.hidden_skills.push(name.to_owned());
            }
        })
    }
}

/// Tells the agent about to start that `skills` are off. Claude, Codex and OpenCode can
/// hide one; other agents have no way to, so they can still use it. No file of theirs is
/// written.
pub(crate) fn switch_off(
    provider: &str,
    skills: &[String],
    launch: &mut AgentLaunch,
    options: &mut ClientOptions,
) {
    if skills.is_empty() {
        return;
    }
    match provider {
        "claude-code" => {
            let overrides: Map<String, Value> = skills
                .iter()
                .map(|name| (name.clone(), "off".into()))
                .collect();
            options.session_meta = Some(
                json!({"claudeCode": {"options": {"settings": {"skillOverrides": overrides}}}}),
            );
        }
        "codex" => edit_json(launch, "CODEX_CONFIG", |config| {
            let list = &mut config["skills"]["config"];
            if !list.is_array() {
                *list = json!([]);
            }
            if let Some(list) = list.as_array_mut() {
                list.extend(
                    skills
                        .iter()
                        .map(|name| json!({"name": name, "enabled": false})),
                );
            }
        }),
        "opencode" => edit_json(launch, "OPENCODE_CONFIG_CONTENT", |config| {
            deny_skills(&mut config["permission"], skills);
            // An agent's own rules win over these, so say it there too.
            if let Some(agents) = config.get_mut("agent").and_then(Value::as_object_mut) {
                for agent in agents.values_mut() {
                    if let Some(permission) = agent.get_mut("permission") {
                        deny_skills(permission, skills);
                    }
                }
            }
        }),
        _ => {}
    }
}

/// `permission.skill` with `skills` denied, after whatever it already says.
fn deny_skills(permission: &mut Value, skills: &[String]) {
    // A word such as "allow" stands for every key, or every skill.
    if permission.is_string() {
        *permission = json!({"*": permission.clone()});
    }
    let rules = &mut permission["skill"];
    if rules.is_string() {
        *rules = json!({"*": rules.clone()});
    }
    for name in skills {
        rules[name.as_str()] = "deny".into();
    }
}

/// Changes the JSON object an agent reads from the variable `key`. A value that is not one is
/// left as the user wrote it.
fn edit_json(launch: &mut AgentLaunch, key: &str, edit: impl FnOnce(&mut Value)) {
    let existing = launch
        .env
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(key).ok())
        .filter(|value| !value.trim().is_empty());
    let mut value = match existing.as_deref().map(serde_json::from_str::<Value>) {
        None => json!({}),
        Some(Ok(value)) if value.is_object() => value,
        Some(_) => {
            log::warn!("{key} is not a JSON object, so skills stay on");
            return;
        }
    };
    edit(&mut value);
    launch.env.retain(|(name, _)| name != key);
    launch.env.push((key.to_owned(), value.to_string()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(root: &Path, folder: &str, text: &str) {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("SKILL.md"), text).unwrap();
    }

    #[test]
    fn instructions_come_without_the_front_matter() {
        let dir = tempfile::tempdir().unwrap();
        let read = |text: &str| {
            let file = dir.path().join("SKILL.md");
            std::fs::write(&file, text).unwrap();
            skill_instructions(&file)
        };
        assert_eq!(
            read("---\nname: a\n---\n\n# Do it\n---\nnow\n").as_deref(),
            Some("# Do it\n---\nnow")
        );
        // A rule that opens the file and is never closed is text.
        assert_eq!(read("---\nDo it").as_deref(), Some("---\nDo it"));
        assert_eq!(read("---\nname: a\n---\n"), None);
        assert_eq!(read(&"x".repeat(MAX_BYTES as usize + 1)), None);
        assert_eq!(skill_instructions(dir.path()), None);
        assert_eq!(skill_instructions(&dir.path().join("missing")), None);
    }

    #[test]
    fn project_skills_are_listed_with_their_front_matter() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join(".claude/skills");
        skill(
            &root,
            "perihelion-test-deploy",
            "---\nname: perihelion-test-deploy\ndescription: >\n  Ship it\n  safely\n---\nbody",
        );
        skill(&root, "perihelion-test-plain", "no front matter");
        skill(&root, "perihelion test spaced", "");

        let engine = Engine::in_memory(data.path()).unwrap();
        let mut choice = engine.agents().remove(0);
        choice.provider = "claude-code".into();
        choice.account = None;
        let skills = engine.skills(&choice, work.path());
        assert!(
            skills
                .iter()
                .all(|s| s.project == s.name.starts_with("perihelion"))
        );
        let own: Vec<(&str, &str)> = skills
            .iter()
            .filter(|s| s.name.starts_with("perihelion"))
            .map(|s| (s.name.as_str(), s.description.as_str()))
            .collect();
        assert_eq!(
            own,
            [
                ("perihelion-test-deploy", "Ship it safely"),
                ("perihelion-test-plain", "")
            ]
        );

        choice.provider = "opencode".into();
        assert!(engine.skills(&choice, work.path()).is_empty());

        let hidden = engine
            .set_skill_hidden("perihelion-test-plain", true)
            .unwrap();
        assert_eq!(hidden.hidden_skills, ["perihelion-test-plain"]);
        let shown = engine
            .set_skill_hidden("perihelion-test-plain", false)
            .unwrap();
        assert!(shown.hidden_skills.is_empty());
    }

    #[test]
    fn a_project_hides_more_skills_or_brings_one_back() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let project = engine
            .create_demo_project(&dir.path().join("demo"))
            .unwrap();
        engine.set_skill_disabled("grill-me", true).unwrap();
        let mut defaults = engine.project_defaults(&project.id).unwrap();
        defaults.disabled_skills.insert("grill-me".into(), false);
        defaults.disabled_skills.insert("prepare-pr".into(), true);
        engine
            .save_project_defaults(&project.id, &defaults)
            .unwrap();
        assert_eq!(engine.disabled_skills(None), ["grill-me"]);
        assert_eq!(engine.disabled_skills(Some(&project.id)), ["prepare-pr"]);
    }

    #[test]
    fn a_skill_switched_off_is_told_to_each_agent_in_its_own_way() {
        let off = ["grill-me".to_owned()];
        let start = |provider: &str, env: &[(&str, &str)]| {
            let mut launch = AgentLaunch {
                name: "a".into(),
                program: "a".into(),
                args: Vec::new(),
                env: env
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
                env_remove: Vec::new(),
            };
            let mut options = ClientOptions::default();
            switch_off(provider, &off, &mut launch, &mut options);
            let env: Option<Value> = launch
                .env
                .first()
                .map(|(_, value)| serde_json::from_str(value).unwrap());
            (env, options.session_meta)
        };
        assert_eq!(
            start("claude-code", &[]).1.unwrap()["claudeCode"]["options"]["settings"],
            json!({"skillOverrides": {"grill-me": "off"}})
        );
        let codex = start("codex", &[("CODEX_CONFIG", r#"{"model":"m"}"#)])
            .0
            .unwrap();
        assert_eq!(
            codex,
            json!({"model": "m",
                "skills": {"config": [{"name": "grill-me", "enabled": false}]}})
        );
        let opencode = start(
            "opencode",
            &[(
                "OPENCODE_CONFIG_CONTENT",
                r#"{"permission":"ask","agent":{"build":{"permission":{"skill":"allow"}}}}"#,
            )],
        )
        .0
        .unwrap();
        assert_eq!(
            opencode["permission"],
            json!({"*": "ask", "skill": {"grill-me": "deny"}})
        );
        assert_eq!(
            opencode["agent"]["build"]["permission"]["skill"],
            json!({"*": "allow", "grill-me": "deny"})
        );
        // Another agent has no way to hide one; it starts as before.
        assert_eq!(start("kiro", &[]), (None, None));
    }
}
