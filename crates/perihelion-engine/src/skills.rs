//! The skills an agent can be asked for by name: the folders holding a
//! `SKILL.md` in the project and in the agent's config folder.

use std::path::{Path, PathBuf};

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

/// Adds the skills under `root`, keeping names already listed.
fn read_dir(root: &Path, project: bool, skills: &mut Vec<Skill>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    folders.sort();
    for folder in folders {
        let file = folder.join("SKILL.md");
        // Only a real, small file: not a pipe or a device behind a link.
        if !std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(root: &Path, folder: &str, text: &str) {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("SKILL.md"), text).unwrap();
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
}
