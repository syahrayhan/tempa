//! Best-of-N comparisons: one task sent to several agents at once, each in a
//! fresh worktree of its own, so their results can be compared side by side
//! and one of them kept.
//!
//! A comparison is a small record in the key-value store: the prompt, the
//! candidate threads with the agent each one runs, and the winner once the
//! user picks one. The candidate threads are ordinary threads, so every
//! existing surface (chat, review, commit, PR) works on them unchanged.

use perihelion_core::{ProjectId, Thread, ThreadId, ThreadStatus, now_ms};
use serde::{Deserialize, Serialize};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::threads::Isolation;

/// Fewest agents a comparison runs.
pub const MIN_COMPARE_AGENTS: usize = 2;
/// Most agents a comparison runs.
pub const MAX_COMPARE_AGENTS: usize = 4;
/// Characters of the prompt kept in candidate thread titles.
const TITLE_CHARS: usize = 48;

/// One agent's attempt at the comparison's task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareCandidate {
    /// The thread the agent works in; it has a worktree of its own.
    pub thread_id: ThreadId,
    /// [`AgentChoice::id`] of the agent.
    pub agent_id: String,
    /// [`AgentChoice::label`] of the agent, for display.
    pub agent_label: String,
}

/// The same task sent to several agents, see [`Engine::start_comparison`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparison {
    /// Stable identifier.
    pub id: String,
    /// The project the candidates belong to.
    pub project_id: ProjectId,
    /// The task every candidate received.
    pub prompt: String,
    /// One entry per agent, in the order they were picked.
    pub candidates: Vec<CompareCandidate>,
    /// The candidate the user kept, once picked.
    pub winner: Option<ThreadId>,
    /// Unix milliseconds.
    pub created_at: i64,
}

impl Comparison {
    /// The candidate working in `thread_id`, if any.
    pub fn candidate(&self, thread_id: &ThreadId) -> Option<&CompareCandidate> {
        self.candidates.iter().find(|c| &c.thread_id == thread_id)
    }
}

/// Where one candidate stands, see [`Engine::comparison_status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateStatus {
    /// The candidate.
    pub candidate: CompareCandidate,
    /// Its thread as stored now.
    pub thread: Thread,
    /// Files changed in its worktree against `HEAD`.
    pub files_changed: usize,
    /// Added lines over all changed files.
    pub additions: u64,
    /// Removed lines over all changed files.
    pub deletions: u64,
}

/// The outcome of [`Engine::pick_comparison_winner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComparisonPick {
    /// The comparison with its winner set.
    pub comparison: Comparison,
    /// Candidate threads that were archived.
    pub archived: Vec<ThreadId>,
}

impl Engine {
    /// Starts a comparison of `agents` on `prompt` in `project_id`: one new
    /// thread per agent, each on a fresh git worktree and branch, all titled
    /// after the prompt and the agent. Nothing is sent to the agents; the
    /// caller starts one turn per candidate with the same prompt.
    ///
    /// Fails, leaving nothing behind, when fewer than
    /// [`MIN_COMPARE_AGENTS`] or more than [`MAX_COMPARE_AGENTS`] agents are
    /// given, when an agent appears twice, or when the project can't have
    /// worktrees (not a git repository, or no commit yet): candidates sharing
    /// one checkout would overwrite each other's work.
    pub fn start_comparison(
        &self,
        project_id: &ProjectId,
        prompt: &str,
        agents: &[AgentChoice],
        from: Option<&ThreadId>,
    ) -> Result<Comparison> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err(Error::Invalid("a comparison needs a task".to_owned()));
        }
        if !(MIN_COMPARE_AGENTS..=MAX_COMPARE_AGENTS).contains(&agents.len()) {
            return Err(Error::Invalid(format!(
                "pick {MIN_COMPARE_AGENTS} to {MAX_COMPARE_AGENTS} agents to compare, not {}",
                agents.len()
            )));
        }
        for (ix, agent) in agents.iter().enumerate() {
            if agents[..ix].iter().any(|other| other.id == agent.id) {
                return Err(Error::Invalid(format!(
                    "{} is picked twice; pick different agents",
                    agent.label
                )));
            }
        }
        // Validates the project before any worktree is made.
        self.project_of(project_id)?;

        let topic = short_title(prompt);
        let mut candidates: Vec<CompareCandidate> = Vec::with_capacity(agents.len());
        for agent in agents {
            let title = format!("{topic} \u{b7} {}", agent.label);
            let made = self.create_worktree_thread(project_id, &title, from);
            match made {
                Ok(thread) => candidates.push(CompareCandidate {
                    thread_id: thread.id,
                    agent_id: agent.id.clone(),
                    agent_label: agent.label.clone(),
                }),
                Err(error) => {
                    self.discard_candidates(&candidates);
                    return Err(error);
                }
            }
        }

        let comparison = Comparison {
            id: uuid::Uuid::now_v7().to_string(),
            project_id: project_id.clone(),
            prompt: prompt.to_owned(),
            candidates,
            winner: None,
            created_at: now_ms(),
        };
        if let Err(error) = self.save_comparison(&comparison) {
            self.discard_candidates(&comparison.candidates);
            return Err(error);
        }
        Ok(comparison)
    }

    /// A new thread on a worktree of its own. Fails, leaving nothing behind,
    /// when the project can't have worktrees: agents sharing one checkout
    /// would overwrite each other's work.
    pub fn create_worktree_thread(
        &self,
        project_id: &ProjectId,
        title: &str,
        from: Option<&ThreadId>,
    ) -> Result<Thread> {
        let thread = self.create_thread_from(project_id, title, Isolation::Worktree, from)?;
        if thread.worktree_path.is_some() {
            return Ok(thread);
        }
        let _ = self.delete_thread(&thread.id, false);
        Err(Error::Invalid(
            "each agent needs its own worktree, so this needs a git repository with at least \
             one commit"
                .to_owned(),
        ))
    }

    /// The comparison `thread_id` is a candidate of, if any.
    pub fn comparison_for_thread(&self, thread_id: &ThreadId) -> Result<Option<Comparison>> {
        let store = &self.inner.store;
        let Some(id) = store.get_setting(&thread_key(thread_id))? else {
            return Ok(None);
        };
        self.comparison(&id)
    }

    /// The comparison with id `id`, if it exists.
    pub fn comparison(&self, id: &str) -> Result<Option<Comparison>> {
        let Some(raw) = self.inner.store.get_setting(&group_key(id))? else {
            return Ok(None);
        };
        serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| Error::Invalid(format!("comparison {id} is unreadable: {e}")))
    }

    /// Every candidate of `comparison` with its thread and the size of the
    /// changes in its worktree. A candidate whose thread was deleted is left
    /// out; one whose worktree can't be read counts as unchanged.
    pub fn comparison_status(&self, comparison: &Comparison) -> Result<Vec<CandidateStatus>> {
        let mut out = Vec::with_capacity(comparison.candidates.len());
        for candidate in &comparison.candidates {
            let Some(thread) = self.inner.store.get_thread(&candidate.thread_id)? else {
                continue;
            };
            let changes = self
                .workdir(&thread)
                .ok()
                .and_then(|dir| perihelion_git::status(&dir).ok())
                .unwrap_or_default();
            out.push(CandidateStatus {
                candidate: candidate.clone(),
                files_changed: changes.len(),
                additions: changes.iter().map(|c| u64::from(c.additions)).sum(),
                deletions: changes.iter().map(|c| u64::from(c.deletions)).sum(),
                thread,
            });
        }
        Ok(out)
    }

    /// Keeps `winner`'s result: records it as the comparison's winner and
    /// archives every other candidate thread that isn't archived yet. The
    /// archived candidates keep their worktrees and branches on disk, so no
    /// work is lost and unarchiving one brings it back as it was.
    ///
    /// Fails when `winner` is not a candidate of the comparison or when any
    /// candidate is still running or waiting for approval.
    pub fn pick_comparison_winner(
        &self,
        comparison_id: &str,
        winner: &ThreadId,
    ) -> Result<ComparisonPick> {
        let mut comparison = self
            .comparison(comparison_id)?
            .ok_or_else(|| Error::not_found("comparison", comparison_id))?;
        if comparison.candidate(winner).is_none() {
            return Err(Error::Invalid(format!(
                "thread {winner} is not part of comparison {comparison_id}"
            )));
        }
        let mut threads = Vec::new();
        for candidate in &comparison.candidates {
            if let Some(thread) = self.inner.store.get_thread(&candidate.thread_id)? {
                if matches!(
                    thread.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                ) {
                    return Err(Error::Invalid(format!(
                        "\"{}\" is still working; wait for every agent to finish before picking",
                        thread.title
                    )));
                }
                threads.push(thread);
            }
        }
        let mut archived = Vec::new();
        for thread in threads {
            if &thread.id != winner && thread.status != ThreadStatus::Archived {
                self.archive_thread(&thread.id, false)?;
                archived.push(thread.id);
            }
        }
        comparison.winner = Some(winner.clone());
        self.save_comparison(&comparison)?;
        Ok(ComparisonPick {
            comparison,
            archived,
        })
    }

    fn save_comparison(&self, comparison: &Comparison) -> Result<()> {
        let store = &self.inner.store;
        let raw = serde_json::to_string(comparison)
            .map_err(|e| Error::Invalid(format!("can't store comparison: {e}")))?;
        store.set_setting(&group_key(&comparison.id), &raw)?;
        for candidate in &comparison.candidates {
            store.set_setting(&thread_key(&candidate.thread_id), &comparison.id)?;
        }
        Ok(())
    }

    /// Removes half-made candidates: their threads and their (still clean)
    /// worktrees.
    fn discard_candidates(&self, candidates: &[CompareCandidate]) {
        for candidate in candidates {
            if let Err(error) = self.delete_thread(&candidate.thread_id, true) {
                log::warn!(
                    "could not remove the half-made candidate {}: {error}",
                    candidate.thread_id
                );
            }
        }
    }
}

fn group_key(id: &str) -> String {
    format!("comparison:{id}")
}

fn thread_key(thread_id: &ThreadId) -> String {
    format!("comparison_of_thread:{thread_id}")
}

/// The first line of `prompt`, cut to [`TITLE_CHARS`] characters.
pub(crate) fn short_title(prompt: &str) -> String {
    let line = prompt.lines().next().unwrap_or("").trim();
    if line.chars().count() <= TITLE_CHARS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(TITLE_CHARS).collect();
    format!("{}\u{2026}", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::short_title;

    #[test]
    fn titles_keep_the_first_line_and_cut_long_ones() {
        assert_eq!(short_title("Fix the login\nmore detail"), "Fix the login");
        let long = "a".repeat(60);
        let title = short_title(&long);
        assert_eq!(title.chars().count(), 49);
        assert!(title.ends_with('\u{2026}'));
    }
}
