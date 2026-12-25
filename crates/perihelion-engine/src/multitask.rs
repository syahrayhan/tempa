//! `/multitask`: the agent splits a task into independent parts, and each
//! part runs at the same time in a subagent chat of its own, on a worktree
//! and branch of its own, under the chat that asked.
//!
//! The split is the agent's answer to [`multitask_prompt`]: a fenced block
//! named [`SUBTASKS_FENCE`] that holds a JSON list. [`parse_subtasks`] reads
//! it; [`Engine::start_subtasks`] makes the chats; [`subtask_prompt`] is what
//! each subagent is sent.

use perihelion_core::{Thread, ThreadId};
use serde::Deserialize;

use crate::compare::short_title;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::threads::Isolation;

/// Info string of the fenced block the split comes in.
pub const SUBTASKS_FENCE: &str = "perihelion-subtasks";
/// Fewest parts worth running in parallel.
pub const MIN_SUBTASKS: usize = 2;
/// Most parts run at once; more would crowd the machine and the user.
pub const MAX_SUBTASKS: usize = 6;

/// One part of a split task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subtask {
    /// A few words, used for the subagent chat's title.
    pub title: String,
    /// What the subagent is asked to do.
    pub task: String,
}

/// The start of [`multitask_prompt`], before the task.
fn prompt_head() -> String {
    format!(
        "Split this task into {MIN_SUBTASKS} to {MAX_SUBTASKS} parts that separate agents can \
         build at the same time, each in its own copy of the repository:\n\n"
    )
}

/// What follows the task in [`multitask_prompt`].
const PROMPT_TAIL: &str = "\n\nRead the code first.";

/// Asks the agent to split `task` into parts that can be built at the same
/// time without touching the same files.
pub fn multitask_prompt(task: &str) -> String {
    format!(
        "{}{}{PROMPT_TAIL} Each part must stand on its own and should not edit the same files \
         as another part, so the results merge cleanly. Do not change any files now.\n\n\
         Answer with one short paragraph on how you split it, then the parts in a fenced block \
         like this:\n\n```{SUBTASKS_FENCE}\n[\n  {{\"title\": \"Few words\", \"task\": \"What \
         this agent must do, with the files and names it needs\"}}\n]\n```\n\n\
         If the task can't be split well, say why and give a single part.",
        prompt_head(),
        task.trim()
    )
}

/// The task a message made by [`multitask_prompt`] asks to split, or
/// `None` when `message` is not such a message.
pub fn multitask_goal(message: &str) -> Option<String> {
    let head = prompt_head();
    let start = message.find(&head)? + head.len();
    let len = message[start..].find(PROMPT_TAIL)?;
    let goal = message[start..start + len].trim();
    (!goal.is_empty()).then(|| goal.to_owned())
}

/// What one subagent is told: the whole goal, its own part, and what the
/// other subagents are doing, so it stays out of their way.
pub fn subtask_prompt(goal: &str, parts: &[Subtask], index: usize) -> String {
    let part = &parts[index];
    let others: Vec<String> = parts
        .iter()
        .enumerate()
        .filter(|(ix, _)| *ix != index)
        .map(|(_, other)| format!("- {}: {}", other.title, other.task))
        .collect();
    let mut prompt = format!(
        "You are one of {} agents working in parallel, each in its own worktree, on this goal:\n\n\
         {}\n\nYour part: {}\n\n{}",
        parts.len(),
        goal.trim(),
        part.title,
        part.task.trim()
    );
    if !others.is_empty() {
        prompt.push_str(&format!(
            "\n\nThe other agents are doing these parts; don't do them or edit their files:\n{}",
            others.join("\n")
        ));
    }
    prompt.push_str(
        "\n\nWhen you are done, commit your work on this branch and sum up what you changed.",
    );
    prompt
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawSubtask {
    Full {
        #[serde(default)]
        title: String,
        task: String,
    },
    Text(String),
}

/// The parts in the last [`SUBTASKS_FENCE`] block of `text`, at most
/// [`MAX_SUBTASKS`] of them; empty when there is no readable block. Parts
/// without a task are dropped, and a part without a title is named after
/// its task.
pub fn parse_subtasks(text: &str) -> Vec<Subtask> {
    let Some(body) = last_fenced_block(text, SUBTASKS_FENCE) else {
        return Vec::new();
    };
    let Ok(raw) = serde_json::from_str::<Vec<RawSubtask>>(body.trim()) else {
        return Vec::new();
    };
    raw.into_iter()
        .filter_map(|raw| {
            let (title, task) = match raw {
                RawSubtask::Full { title, task } => (title, task),
                RawSubtask::Text(task) => (String::new(), task),
            };
            let task = task.trim().to_owned();
            if task.is_empty() {
                return None;
            }
            let title = match title.trim() {
                "" => short_title(&task),
                title => short_title(title),
            };
            Some(Subtask { title, task })
        })
        .take(MAX_SUBTASKS)
        .collect()
}

/// The body of the last fenced code block whose info string is `info`.
fn last_fenced_block<'a>(text: &'a str, info: &str) -> Option<&'a str> {
    let mut found = None;
    let mut rest = text;
    let mut offset = 0;
    while let Some(start) = rest.find("```") {
        let after_ticks = &rest[start + 3..];
        let Some(line_end) = after_ticks.find('\n') else {
            break;
        };
        let label = after_ticks[..line_end].trim();
        let body_start = start + 3 + line_end + 1;
        let Some(len) = rest[body_start..].find("```") else {
            break;
        };
        if label == info {
            let from = offset + body_start;
            found = Some(&text[from..from + len]);
        }
        let consumed = body_start + len + 3;
        offset += consumed;
        rest = &rest[consumed..];
    }
    found
}

impl Engine {
    /// Makes one subagent chat per part under `parent`, each on a fresh
    /// worktree and branch, titled after its part. Nothing is sent; the
    /// caller starts each with [`subtask_prompt`].
    ///
    /// Fails, leaving nothing behind, with fewer than [`MIN_SUBTASKS`] parts,
    /// or when the project can't have worktrees: parts sharing one checkout
    /// would overwrite each other's work.
    pub fn start_subtasks(&self, parent: &ThreadId, parts: &[Subtask]) -> Result<Vec<Thread>> {
        if parts.len() < MIN_SUBTASKS {
            return Err(Error::Invalid(format!(
                "running in parallel needs at least {MIN_SUBTASKS} parts, not {}",
                parts.len()
            )));
        }
        if parts.len() > MAX_SUBTASKS {
            return Err(Error::Invalid(format!(
                "at most {MAX_SUBTASKS} parts run at once, not {}",
                parts.len()
            )));
        }
        let parent = self.thread_of(parent)?;
        let mut made: Vec<Thread> = Vec::with_capacity(parts.len());
        for part in parts {
            let title = format!("Subtask: {}", part.title);
            let result = self
                .create_child_thread(&parent, &title, Isolation::Worktree)
                .and_then(|thread| {
                    if thread.worktree_path.is_some() {
                        Ok(thread)
                    } else {
                        let _ = self.delete_thread(&thread.id, false);
                        Err(Error::Invalid(
                            "parallel subagents need a git repository with at least one commit, \
                             so each one gets its own worktree"
                                .to_owned(),
                        ))
                    }
                });
            match result {
                Ok(thread) => made.push(thread),
                Err(error) => {
                    for thread in &made {
                        if let Err(cleanup) = self.delete_thread(&thread.id, true) {
                            log::warn!("could not remove subtask chat {}: {cleanup}", thread.id);
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_last_subtasks_block() {
        let text = "I split it in two.\n\n```json\n[1]\n```\n\n```perihelion-subtasks\n[\n  \
                    {\"title\": \"Login form\", \"task\": \"Add the form in login.rs\"},\n  \
                    {\"task\": \"Write the session store in session.rs\"},\n  \
                    \"Document the flow in README\",\n  {\"title\": \"x\", \"task\": \"  \"}\n]\n```\n";
        let parts = parse_subtasks(text);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].title, "Login form");
        assert_eq!(parts[0].task, "Add the form in login.rs");
        assert_eq!(parts[1].title, "Write the session store in session.rs");
        assert_eq!(parts[2].task, "Document the flow in README");
    }

    #[test]
    fn nothing_without_a_readable_block() {
        assert!(parse_subtasks("No block here").is_empty());
        assert!(parse_subtasks("```perihelion-subtasks\nnot json\n```").is_empty());
        assert!(parse_subtasks("```perihelion-subtasks\n[\"never closed\"]").is_empty());
    }

    #[test]
    fn keeps_at_most_the_limit() {
        let list: Vec<String> = (0..9).map(|n| format!("\"part {n}\"")).collect();
        let text = format!("```{SUBTASKS_FENCE}\n[{}]\n```", list.join(","));
        assert_eq!(parse_subtasks(&text).len(), MAX_SUBTASKS);
    }

    #[test]
    fn each_prompt_names_its_part_and_the_others() {
        let parts = vec![
            Subtask {
                title: "A".into(),
                task: "Do a".into(),
            },
            Subtask {
                title: "B".into(),
                task: "Do b".into(),
            },
        ];
        let prompt = subtask_prompt("Build it", &parts, 1);
        assert!(prompt.contains("one of 2 agents"));
        assert!(prompt.contains("Your part: B\n\nDo b"));
        assert!(prompt.contains("- A: Do a"));
        assert!(!prompt.contains("- B:"));
        assert!(multitask_prompt("Build it").contains("```perihelion-subtasks"));
    }

    #[test]
    fn the_goal_comes_back_out_of_the_prompt() {
        let prompt = multitask_prompt("  Add login\nand logout ");
        assert_eq!(
            multitask_goal(&prompt).as_deref(),
            Some("Add login\nand logout")
        );
        let planned = format!("[Plan mode]\n\n{prompt}");
        assert_eq!(
            multitask_goal(&planned).as_deref(),
            Some("Add login\nand logout")
        );
        assert_eq!(multitask_goal("Add login"), None);
    }
}
