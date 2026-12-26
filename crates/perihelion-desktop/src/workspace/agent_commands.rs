//! The agent's own slash commands and skills: what each session offers, and
//! telling a command apart from a message.

use super::*;
use perihelion_acp::AgentCommand;

/// The skills of one agent in one folder.
#[derive(Default)]
pub(super) struct SkillList {
    key: String,
    /// `None` while the folders are read.
    skills: Option<Vec<perihelion_engine::Skill>>,
}

/// Commands vary by project as well as by agent and account.
fn cache_key(project: &ProjectId, choice_scope: &str) -> String {
    format!("agent_commands:{project}:{choice_scope}")
}

/// A skill the picker offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OfferedSkill {
    pub(super) name: String,
    pub(super) description: String,
    /// Whose it is, as the picker says it.
    pub(super) source: &'static str,
    /// Its `SKILL.md`; none for one only the provider knows.
    pub(super) file: Option<PathBuf>,
}

/// The skills on disk and those a session offers as `$name`, one per name.
/// Hidden ones are left out.
fn offered_skills(
    files: &[perihelion_engine::Skill],
    offered: &[AgentCommand],
    hidden: &[String],
) -> Vec<OfferedSkill> {
    let files = files.iter().map(|skill| OfferedSkill {
        name: skill.name.clone(),
        description: skill.description.clone(),
        source: if skill.project { "Project" } else { "Personal" },
        file: Some(skill.file.clone()),
    });
    let offered = offered.iter().filter_map(|command| {
        Some(OfferedSkill {
            name: command.name.strip_prefix('$')?.to_owned(),
            description: command.description.clone(),
            source: "Provider",
            file: None,
        })
    });
    let mut found: Vec<OfferedSkill> = Vec::new();
    for skill in files.chain(offered) {
        if !hidden.contains(&skill.name) && !found.iter().any(|known| known.name == skill.name) {
            found.push(skill);
        }
    }
    found
}

/// Claude runs a skill only as `/name` at the start of the prompt, so a
/// message starting with `$name` for a known skill is rewritten to that.
pub(super) fn claude_skill(skills: &[perihelion_engine::Skill], text: &str) -> Option<String> {
    let rest = text.strip_prefix('$')?;
    let name = rest.split_whitespace().next()?;
    skills
        .iter()
        .any(|s| s.name == name)
        .then(|| format!("/{rest}"))
}

/// Whether `text` starts with one of `commands` as a slash command.
pub(super) fn is_command(commands: &[AgentCommand], text: &str) -> bool {
    text.strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|name| commands.iter().any(|c| c.name == name))
}

/// The text to send for a message the user typed that may start with a skill
/// or command, and whether the agent must get it as typed. `skills` are the
/// ones on disk, `offered` what a session reported.
pub(super) fn as_agent_command(
    provider: &str,
    skills: &[perihelion_engine::Skill],
    offered: &[AgentCommand],
    text: String,
) -> (String, bool) {
    if provider == "claude-code" {
        if let Some(command) = claude_skill(skills, &text) {
            return (command, true);
        }
        let skill = text
            .strip_prefix('/')
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|name| skills.iter().any(|s| s.name == name));
        if skill {
            return (text, true);
        }
    }
    let command = is_command(offered, &text);
    (text, command)
}

/// Commands that change nothing, so plan mode lets them through.
const PLAN_SAFE_COMMANDS: [&str; 5] = ["compact", "context", "cost", "help", "status"];

/// Whether plan mode must hold `command` back from an agent that cannot
/// enforce planning itself.
pub(super) fn blocked_in_plan_mode(command: &str) -> bool {
    let name = command.split_whitespace().next().unwrap_or_default();
    !PLAN_SAFE_COMMANDS.contains(&name.trim_start_matches(['/', '$']))
}

impl Workspace {
    fn project_of(&self, thread: &ThreadId) -> Option<ProjectId> {
        let thread = self.engine.store().get_thread(thread).ok().flatten()?;
        Some(thread.project_id)
    }

    /// The commands last offered to `choice` in `thread`'s project.
    pub(super) fn agent_commands(
        &self,
        thread: &ThreadId,
        choice: &AgentChoice,
    ) -> Vec<AgentCommand> {
        let Some(project) = self.project_of(thread) else {
            return Vec::new();
        };
        let key = cache_key(&project, &choice.provider_scope());
        if let Some(commands) = self.known_commands.get(&key) {
            return commands.clone();
        }
        self.engine
            .store()
            .get_setting(&key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Keeps the list a session reported, also for the next start of Perihelion.
    /// `live_key` is the session's "{thread}:{provider scope}".
    pub(super) fn remember_commands(
        &mut self,
        thread: &ThreadId,
        live_key: &str,
        commands: &[AgentCommand],
    ) {
        let Some(project) = self.project_of(thread) else {
            return;
        };
        let Some(scope) = live_key.strip_prefix(&format!("{thread}:")) else {
            return;
        };
        let key = cache_key(&project, scope);
        if let Ok(json) = serde_json::to_string(commands)
            && let Err(error) = self.engine.store().set_setting(&key, &json)
        {
            log::warn!("saving the agent's commands: {error}");
        }
        self.known_commands.insert(key, commands.to_vec());
    }

    /// Reads the picked agent's skills in the background, once per agent and
    /// folder while a list that shows them is open.
    pub(super) fn load_skills(&mut self, cx: &mut Context<Self>) {
        let (Some(open), Some(choice)) = (&self.open, self.agents.get(self.agent_ix)) else {
            return;
        };
        let key = self.skills_key();
        if self.skills.key == key {
            return;
        }
        self.skills = SkillList {
            key: key.clone(),
            skills: None,
        };
        let (engine, choice, workdir) = (self.engine.clone(), choice.clone(), open.workdir.clone());
        cx.spawn(async move |this, cx| {
            let skills = cx
                .background_spawn(async move { engine.skills(&choice, &workdir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.skills.key == key {
                    this.skills.skills = Some(skills);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Names the picked agent and the open folder.
    fn skills_key(&self) -> String {
        match (&self.open, self.agents.get(self.agent_ix)) {
            (Some(open), Some(choice)) => {
                format!("{}:{}", choice.provider_scope(), open.workdir.display())
            }
            _ => String::new(),
        }
    }

    /// Whether the skills read, or being read, are the picked agent's in the
    /// open folder.
    pub(super) fn skills_are_current(&self) -> bool {
        self.skills.key == self.skills_key()
    }

    /// The next list reads the folders again.
    pub(super) fn forget_skills(&mut self) {
        self.skills.key.clear();
    }

    pub(super) fn skills_loading(&self) -> bool {
        self.skills.skills.is_none() || !self.skills_are_current()
    }

    /// The slash commands and skills of the picked agent. A skill the agent
    /// also lists as a command is a skill only.
    pub(super) fn offered_by_agent(&self) -> (Vec<AgentCommand>, Vec<OfferedSkill>) {
        let (Some(open), Some(choice)) = (&self.open, self.agents.get(self.agent_ix)) else {
            return Default::default();
        };
        let mut commands = self.agent_commands(&open.thread.id, choice);
        let files = match &self.skills.skills {
            Some(files) if self.skills_are_current() => files.as_slice(),
            _ => &[],
        };
        // What is switched off for agents is not offered either.
        let mut hidden = self.settings.hidden_skills.clone();
        hidden.extend(self.engine.disabled_skills(Some(&open.thread.project_id)));
        let hidden = &hidden;
        let skills = offered_skills(files, &commands, hidden);
        commands.retain(|command| {
            !command.name.starts_with('$')
                && !hidden.contains(&command.name)
                && !skills.iter().any(|skill| skill.name == command.name)
        });
        (commands, skills)
    }

    /// Whether the picked agent runs a skill named in the middle of a message.
    // shortcut: Claude runs `/name` only at the start of a prompt; offer its
    // skills everywhere once a prompt can go out as several text blocks.
    pub(super) fn takes_skills_anywhere(&self) -> bool {
        self.agents
            .get(self.agent_ix)
            .is_some_and(|choice| choice.provider != "claude-code")
    }

    pub(super) fn hide_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        match self.engine.set_skill_hidden(name, true) {
            Ok(saved) => self.settings.hidden_skills = saved.hidden_skills,
            Err(error) => self.fail("Couldn't hide the skill", error),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(names: &[&str]) -> Vec<AgentCommand> {
        names
            .iter()
            .map(|name| AgentCommand {
                name: (*name).into(),
                description: String::new(),
            })
            .collect()
    }

    #[test]
    fn a_command_is_the_whole_first_word() {
        let offered = commands(&["compact", "review", "$deploy"]);
        assert!(is_command(&offered, "/compact keep the plan"));
        assert!(!is_command(&offered, "/compactx"));
        assert!(!is_command(&offered, "about /compact"));
    }

    #[test]
    fn skills_come_from_disk_and_the_session_and_reach_claude_as_commands() {
        let files = [perihelion_engine::Skill {
            name: "deploy".into(),
            description: String::new(),
            project: true,
            file: PathBuf::new(),
        }];
        let offered = commands(&["compact", "$deploy", "$review-it"]);
        let names = |hidden: &[String]| -> Vec<(String, &'static str)> {
            offered_skills(&files, &offered, hidden)
                .into_iter()
                .map(|skill| (skill.name, skill.source))
                .collect()
        };
        assert_eq!(
            names(&[]),
            [
                ("deploy".into(), "Project"),
                ("review-it".into(), "Provider")
            ]
        );
        assert_eq!(
            names(&["deploy".into()]),
            [("review-it".into(), "Provider")]
        );
        assert_eq!(
            claude_skill(&files, "$deploy to staging").as_deref(),
            Some("/deploy to staging")
        );
        assert_eq!(claude_skill(&files, "$5 is the price"), None);
    }

    #[test]
    fn a_skill_on_disk_is_a_command_before_any_session_reported_one() {
        let skills = [perihelion_engine::Skill {
            name: "deploy".into(),
            description: String::new(),
            project: false,
            file: PathBuf::new(),
        }];
        let sent =
            |provider: &str, text: &str| as_agent_command(provider, &skills, &[], text.to_owned());
        for typed in ["/deploy now", "$deploy now"] {
            assert_eq!(sent("claude-code", typed), ("/deploy now".to_owned(), true));
        }
        assert!(!sent("claude-code", "/unknown").1);
        assert!(!sent("codex", "/deploy").1);
        assert!(blocked_in_plan_mode("/deploy now"));
        assert!(blocked_in_plan_mode("$deploy"));
        assert!(!blocked_in_plan_mode("/compact keep the plan"));
    }
}
