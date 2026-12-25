//! Cross-agent review: another vendor's agent reads the open thread's changes
//! in a fork and reports problems, which Merge back can hand to the agent
//! that wrote them.

use super::*;

/// Characters of diff a review prompt carries; the rest is cut.
const REVIEW_DIFF_LIMIT: usize = 80_000;

/// The agent that should review work done by `agents[current]`: the one
/// `query` names, or else the first usable agent from another provider, or
/// else any other usable agent.
pub(super) fn reviewer_for(
    agents: &[AgentChoice],
    current: usize,
    query: &str,
    off: &[String],
) -> Option<usize> {
    let usable = |ix: &usize| can_compare(&agents[*ix]) && !off.contains(&agents[*ix].provider);
    let query = query.trim();
    if !query.is_empty() {
        let choices: Vec<(String, String)> = (0..agents.len())
            .filter(usable)
            .map(|ix| (agents[ix].id.clone(), agents[ix].label.to_string()))
            .collect();
        let id = pick_by_name(&choices, query)?;
        return agents.iter().position(|agent| agent.id == id);
    }
    let author = agents.get(current);
    let other_provider = (0..agents.len())
        .filter(usable)
        .find(|ix| author.is_none_or(|a| agents[*ix].provider != a.provider));
    other_provider.or_else(|| {
        (0..agents.len())
            .filter(usable)
            .find(|ix| author.is_none_or(|a| agents[*ix].id != a.id))
    })
}

/// The reviewer's task: find problems in `diff`, written by `author`, and
/// change nothing.
pub(super) fn review_prompt(author: &str, diff: &str) -> String {
    let mut diff = diff.trim_end().to_string();
    if diff.len() > REVIEW_DIFF_LIMIT {
        let mut cut = REVIEW_DIFF_LIMIT;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        diff.truncate(cut);
        diff.push_str("\n… (diff cut here; read the files for the rest)");
    }
    format!(
        "You are reviewing changes another coding agent ({author}) made in this repository. \
         Don't edit any files. Look for bugs, regressions, security problems, missing tests and \
         anything that doesn't match what was asked earlier in this thread. Report each finding \
         as a numbered item with the file and line, how serious it is, and the fix you suggest. \
         Say so plainly if you find nothing worth changing.\n\n```diff\n{diff}\n```"
    )
}

impl Workspace {
    /// Forks the open thread and asks another agent (the one `query` names,
    /// or one from another provider) to review its changes there.
    pub(super) fn cross_review(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        if open.running.is_some() || self.preparing.contains(&open.thread.id) {
            self.notice = Some("Wait for the agent to finish before asking for a review.".into());
            cx.notify();
            return;
        }
        let Some(reviewer_ix) =
            reviewer_for(&self.agents, self.agent_ix, query, &self.off_providers)
        else {
            self.notice = Some(if query.trim().is_empty() {
                "A review needs another agent that is installed and signed in. Set one up in Settings → Providers.".into()
            } else {
                format!("No usable agent matches \"{}\".", query.trim()).into()
            });
            cx.notify();
            return;
        };
        let reviewer = self.agents[reviewer_ix].clone();
        let author = self
            .agents
            .get(self.agent_ix)
            .map(|agent| agent.label.to_string())
            .unwrap_or_else(|| "another agent".to_string());
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        let mut diff = self.engine.diff(&thread_id).unwrap_or_default();
        if diff.trim().is_empty()
            && let Ok(Some(base)) = perihelion_git::branch_base(&workdir)
        {
            diff = perihelion_git::diff_since_branch_base(&workdir, &base).unwrap_or_default();
        }
        if diff.trim().is_empty() {
            self.notice = Some("There are no changes to review yet.".into());
            cx.notify();
            return;
        }
        let title = format!("Review by {}", reviewer.label);
        let child = match self.engine.fork_thread(&thread_id, None, &title) {
            Ok(child) => child,
            Err(error) => {
                self.fail("Couldn't start the review", error);
                cx.notify();
                return;
            }
        };
        self.reload_projects();
        self.open_thread(&child.id, window, cx);
        let target = TurnTarget {
            thread_id: child.id.clone(),
            workdir,
            model: None,
            options: Vec::new(),
        };
        if self.launch_turn(
            target,
            reviewer.clone(),
            review_prompt(&author, &diff),
            Vec::new(),
            window,
            cx,
        ) {
            self.notice = Some(
                format!(
                    "{} is reviewing in this fork. Use Merge back to hand its findings to {author}.",
                    reviewer.label
                )
                .into(),
            );
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, provider: &str, available: bool) -> AgentChoice {
        AgentChoice {
            id: id.to_owned(),
            label: id.to_owned(),
            provider: provider.to_owned(),
            model: "default".to_owned(),
            launch: perihelion_acp::AgentLaunch::default(),
            available,
            offline: false,
            models: Vec::new(),
            options: Vec::new(),
            account: None,
            needs_account: false,
            enabled: true,
        }
    }

    #[test]
    fn the_reviewer_comes_from_another_provider() {
        let agents = vec![
            agent("claude-a", "claude", true),
            agent("claude-b", "claude", true),
            agent("codex", "codex", true),
            agent("gemini", "gemini", false),
        ];
        assert_eq!(reviewer_for(&agents, 0, "", &[]), Some(2));
        assert_eq!(reviewer_for(&agents, 2, "", &[]), Some(0));
        // A named agent wins, but only a usable one.
        assert_eq!(reviewer_for(&agents, 0, "claude-b", &[]), Some(1));
        assert_eq!(reviewer_for(&agents, 0, "gemini", &[]), None);
        // With one provider, another agent of it still beats none.
        let same = vec![agent("a", "claude", true), agent("b", "claude", true)];
        assert_eq!(reviewer_for(&same, 0, "", &[]), Some(1));
        assert_eq!(reviewer_for(&same[..1], 0, "", &[]), None);
    }

    #[test]
    fn the_prompt_carries_the_diff_and_cuts_a_huge_one() {
        let prompt = review_prompt("Claude", "+fn main() {}\n");
        assert!(prompt.contains("(Claude)"));
        assert!(prompt.contains("```diff\n+fn main() {}\n```"));
        let huge = review_prompt("Codex", &"+x\n".repeat(REVIEW_DIFF_LIMIT));
        assert!(huge.contains("diff cut here"));
        assert!(huge.len() < REVIEW_DIFF_LIMIT + 2_000);
    }
}
