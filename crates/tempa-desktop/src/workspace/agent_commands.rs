//! The agent's own slash commands: what each session offers, the rows they add
//! to the `/` menu, and telling a command apart from a message.

use super::*;
use tempa_acp::AgentCommand;

/// Rows of agent commands the menu shows; typing narrows the list.
const COMMAND_ROWS: usize = 10;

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

/// Whether `text` starts with one of `commands` as a slash command.
pub(super) fn is_command(commands: &[AgentCommand], text: &str) -> bool {
    text.strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|name| commands.iter().any(|c| c.name == name))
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
}
