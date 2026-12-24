//! The agent's own slash commands: what each session offers, the rows they add
//! to the `/` menu, and telling a command apart from a message.

use super::*;
use tempa_acp::AgentCommand;

/// Rows of agent commands the menu shows; typing narrows the list.
const COMMAND_ROWS: usize = 10;

/// The skills of one agent in one folder.
#[derive(Default)]
pub(super) struct SkillList {
    key: String,
    skills: Vec<tempa_engine::Skill>,
}

/// Commands vary by project as well as by agent and account.
fn cache_key(project: &ProjectId, choice_scope: &str) -> String {
    format!("agent_commands:{project}:{choice_scope}")
}

/// The commands `typed` could still become, leaving out names `taken` by Tempa.
/// Names starting with `$` are skills, not slash commands.
pub(super) fn command_matches<'a>(
    commands: &'a [AgentCommand],
    typed: &str,
    taken: impl Fn(&str) -> bool,
) -> Vec<&'a AgentCommand> {
    let typed = typed.trim_start().to_lowercase();
    let Some(partial) = typed.strip_prefix('/') else {
        return Vec::new();
    };
    if partial.contains(char::is_whitespace) {
        return Vec::new();
    }
    commands
        .iter()
        .filter(|c| !c.name.starts_with('$'))
        .filter(|c| c.name.to_lowercase().starts_with(partial))
        .filter(|c| !taken(&format!("/{}", c.name)))
        .take(COMMAND_ROWS)
        .collect()
}

/// The skills `typed` could still become: `$` and part of a name. Skills the
/// agent offers as `$name` commands count too; hidden ones never do.
pub(super) fn skill_matches(
    files: &[tempa_engine::Skill],
    offered: &[AgentCommand],
    hidden: &[String],
    typed: &str,
) -> Vec<AgentCommand> {
    let Some(partial) = typed.trim_start().strip_prefix('$') else {
        return Vec::new();
    };
    if partial.contains(char::is_whitespace) {
        return Vec::new();
    }
    let partial = partial.to_lowercase();
    let files = files
        .iter()
        .map(|s| (s.name.as_str(), s.description.as_str()));
    let offered = offered
        .iter()
        .filter_map(|c| Some((c.name.strip_prefix('$')?, c.description.as_str())));
    let mut found: Vec<AgentCommand> = Vec::new();
    for (name, description) in files.chain(offered) {
        if name.to_lowercase().contains(&partial)
            && !hidden.iter().any(|h| h == name)
            && !found.iter().any(|c| c.name == name)
        {
            found.push(AgentCommand {
                name: name.to_owned(),
                description: description.to_owned(),
            });
        }
    }
    found.truncate(COMMAND_ROWS);
    found
}

/// Claude runs a skill only as `/name` at the start of the prompt, so a
/// message starting with `$name` for a known skill is rewritten to that.
pub(super) fn claude_skill(skills: &[tempa_engine::Skill], text: &str) -> Option<String> {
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
    skills: &[tempa_engine::Skill],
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

    /// Keeps the list a session reported, also for the next start of Tempa.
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
    /// folder, when the composer first needs them.
    pub(super) fn load_skills(&mut self, typed: &str, cx: &mut Context<Self>) {
        if !typed.trim_start().starts_with('$') {
            // The next `$` reads the folders again.
            self.skills.key.clear();
            return;
        }
        let (Some(open), Some(choice)) = (&self.open, self.agents.get(self.agent_ix)) else {
            return;
        };
        let key = format!("{}:{}", choice.provider_scope(), open.workdir.display());
        if self.skills.key == key {
            return;
        }
        self.skills = SkillList {
            key: key.clone(),
            skills: Vec::new(),
        };
        let (engine, choice, workdir) = (self.engine.clone(), choice.clone(), open.workdir.clone());
        cx.spawn(async move |this, cx| {
            let skills = cx
                .background_spawn(async move { engine.skills(&choice, &workdir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.skills.key == key {
                    this.skills.skills = skills;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The `$` menu: skills, each with a button that hides it.
    pub(super) fn skill_rows(&self, typed: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !typed.trim_start().starts_with('$') {
            return Vec::new();
        }
        let (Some(open), Some(choice)) = (&self.open, self.agents.get(self.agent_ix)) else {
            return Vec::new();
        };
        let offered = self.agent_commands(&open.thread.id, choice);
        // Claude takes a skill as a slash command, Codex as `$name`.
        let prefix = if choice.provider == "claude-code" {
            "/"
        } else {
            "$"
        };
        skill_matches(
            &self.skills.skills,
            &offered,
            &self.settings.hidden_skills,
            typed,
        )
        .into_iter()
        .map(|skill| {
            let name = skill.name.clone();
            h_flex()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.command_row(prefix, &skill, cx)),
                )
                .child(
                    Button::new(SharedString::from(format!("skill-hide-{name}")))
                        .ghost()
                        .xsmall()
                        .label("Hide")
                        .accessibility_label(format!("Hide the skill {name}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match this.engine.set_skill_hidden(&name, true) {
                                Ok(saved) => {
                                    this.settings.hidden_skills = saved.hidden_skills;
                                }
                                Err(error) => this.fail("Couldn't hide the skill", error),
                            }
                            cx.notify();
                        })),
                )
                .into_any_element()
        })
        .collect()
    }

    /// The `/` menu rows for the picked agent's commands. Picking one puts it
    /// in the composer, so arguments can follow.
    pub(super) fn agent_command_rows(
        &self,
        typed: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !typed.trim_start().starts_with('/') {
            return Vec::new();
        }
        let (Some(open), Some(choice)) = (&self.open, self.agents.get(self.agent_ix)) else {
            return Vec::new();
        };
        let commands = self.agent_commands(&open.thread.id, choice);
        let workflows = tempa_engine::workflows_matching(&self.settings.workflows, typed);
        let taken = |slash: &str| {
            slash_exact(slash).is_some()
                || workflows
                    .iter()
                    .any(|w| w.slash().as_deref() == Some(slash))
        };
        command_matches(&commands, typed, taken)
            .into_iter()
            .filter(|command| !self.settings.hidden_skills.contains(&command.name))
            .map(|command| self.command_row("/", command, cx))
            .collect()
    }

    /// One menu row that writes `prefix` and the command's name.
    pub(super) fn command_row(
        &self,
        prefix: &'static str,
        command: &AgentCommand,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = format!("{prefix}{}", command.name);
        let insert = format!("{shown} ");
        ListItem::new(SharedString::from(format!("agent-command-{shown}")))
            .h(px(28.))
            .px_2()
            .rounded(cx.theme().radius)
            .on_click(cx.listener(move |this, _, window, cx| {
                let value = insert.clone();
                this.composer.update(cx, |state, cx| {
                    state.set_value(value, window, cx);
                    state.focus(window, cx);
                });
                this.schedule_composer_draft_save(cx);
                cx.notify();
            }))
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(84.))
                            .text_sm()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(shown),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(command.description.clone()),
                    ),
            )
            .into_any_element()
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
    fn agent_commands_match_what_is_typed_and_yield_to_tempa() {
        let offered = commands(&["compact", "review", "$deploy"]);
        let names = |typed: &str| -> Vec<String> {
            command_matches(&offered, typed, |slash| slash == "/review")
                .iter()
                .map(|c| c.name.clone())
                .collect()
        };
        assert_eq!(names("/"), ["compact"]);
        assert_eq!(names("/com"), ["compact"]);
        assert!(names("/compact now").is_empty());
        assert!(names("compact").is_empty());
        assert!(is_command(&offered, "/compact keep the plan"));
        assert!(!is_command(&offered, "/compactx"));
        assert!(!is_command(&offered, "about /compact"));
    }

    #[test]
    fn skills_are_picked_with_a_dollar_and_reach_claude_as_commands() {
        let files = [tempa_engine::Skill {
            name: "deploy".into(),
            description: String::new(),
        }];
        let offered = commands(&["compact", "$deploy", "$review-it"]);
        let names = |typed: &str, hidden: &[String]| -> Vec<String> {
            skill_matches(&files, &offered, hidden, typed)
                .into_iter()
                .map(|c| c.name)
                .collect()
        };
        assert_eq!(names("$", &[]), ["deploy", "review-it"]);
        assert_eq!(names("$view", &[]), ["review-it"]);
        assert_eq!(names("$", &["deploy".into()]), ["review-it"]);
        assert!(names("$deploy now", &[]).is_empty());
        assert_eq!(
            claude_skill(&files, "$deploy to staging").as_deref(),
            Some("/deploy to staging")
        );
        assert_eq!(claude_skill(&files, "$5 is the price"), None);
    }

    #[test]
    fn a_skill_on_disk_is_a_command_before_any_session_reported_one() {
        let skills = [tempa_engine::Skill {
            name: "deploy".into(),
            description: String::new(),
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
