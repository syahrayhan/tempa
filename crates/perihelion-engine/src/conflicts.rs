//! Update from base: merges the base branch into a worktree chat's branch and,
//! when that conflicts, hands the conflicts to the chat's agent to resolve
//! (the merge stays in progress until the agent commits it). Ship it uses the
//! same steps when GitHub reports that the pull request conflicts.

use std::path::Path;

use perihelion_core::ThreadId;
use perihelion_git::BaseMerge;

use crate::engine::{Engine, is_git_repo};
use crate::error::{Error, Result};

/// Conflicted files listed by name in the prompt; the rest are counted.
const FILES_IN_PROMPT: usize = 40;

/// What updating a chat's branch from its base did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseUpdate {
    /// The branch already had everything from `base`.
    UpToDate { base: String },
    /// `base` merged in cleanly and was committed.
    Merged { base: String },
    /// The merge stopped on conflicts; send `prompt` to the chat's agent.
    Conflicts {
        base: String,
        files: Vec<String>,
        prompt: String,
    },
}

/// The message that asks the agent to resolve the conflicts of merging
/// `base` into `branch`.
pub fn conflict_prompt(base: &str, branch: &str, files: &[String]) -> String {
    let mut prompt = format!(
        "Merging `{base}` into `{branch}` stopped on conflicts. The merge is still in \
         progress in this worktree. Resolve it:\n\n"
    );
    prompt.push_str(
        "1. Open each conflicted file, read both sides of every conflict (between `<<<<<<<` \
         and `>>>>>>>`) and keep what both sides meant to do. Don't simply take one side.\n\
         2. Remove every conflict marker, then build and run the tests that cover these files.\n\
         3. `git add` the resolved files and finish with `git commit --no-edit`.\n\n\
         Don't run `git merge --abort`, `git reset` or a rebase, and don't push.\n\n",
    );
    if files.is_empty() {
        prompt.push_str("Run `git status` to see the conflicted files.\n");
    } else {
        prompt.push_str("Conflicted files:\n");
        for file in files.iter().take(FILES_IN_PROMPT) {
            prompt.push_str(&format!("- {file}\n"));
        }
        if files.len() > FILES_IN_PROMPT {
            prompt.push_str(&format!(
                "- and {} more (see `git status`)\n",
                files.len() - FILES_IN_PROMPT
            ));
        }
    }
    prompt
}

/// The base branch to merge for `dir`: the open pull request's base, else
/// the repository's default branch.
pub(crate) fn base_branch(dir: &Path) -> Result<String> {
    if let Ok(Some(pr)) = perihelion_git::current_pr(dir)
        && pr.state == "OPEN"
        && !pr.base_branch.is_empty()
    {
        return Ok(pr.base_branch);
    }
    Ok(perihelion_git::Repo::discover(dir)?.default_branch()?)
}

/// Merges `base` into the branch checked out in `dir` and turns the result
/// into a [`BaseUpdate`].
pub(crate) fn merge_base(dir: &Path, base: &str, branch: &str) -> Result<BaseUpdate> {
    Ok(match perihelion_git::merge_base_in(dir, base)? {
        BaseMerge::UpToDate => BaseUpdate::UpToDate {
            base: base.to_owned(),
        },
        BaseMerge::Merged { .. } => BaseUpdate::Merged {
            base: base.to_owned(),
        },
        BaseMerge::Conflicts { files } => BaseUpdate::Conflicts {
            base: base.to_owned(),
            prompt: conflict_prompt(base, branch, &files),
            files,
        },
    })
}

impl Engine {
    /// Merges the base branch (the open pull request's base, else the
    /// repository's default branch, from `origin` when it has one) into the
    /// chat's branch. Only for chats with a worktree of their own, on a
    /// feature branch, with no uncommitted changes to tracked files; call it
    /// while no turn runs. Blocking (runs `git`, and `gh` to find the base).
    pub fn update_from_base(&self, thread_id: &ThreadId) -> Result<BaseUpdate> {
        let _use = self.use_thread_folder(thread_id)?;
        let thread = self.thread_of(thread_id)?;
        if thread.worktree_path.is_none() {
            return Err(Error::Invalid(
                "Update from base needs a chat with its own worktree".to_owned(),
            ));
        }
        let dir = self.workdir(&thread)?;
        if !dir.exists() || !is_git_repo(&dir) {
            return Err(Error::Invalid("the chat's worktree is gone".to_owned()));
        }
        let Some(branch) = perihelion_git::Repo::discover(&dir)?.current_branch()? else {
            return Err(Error::Invalid(
                "the worktree isn't on a branch (detached HEAD)".to_owned(),
            ));
        };
        let base = base_branch(&dir)?;
        if base == branch {
            return Err(Error::Invalid(format!(
                "the worktree is on {base} itself, so there is no base to merge"
            )));
        }
        merge_base(&dir, &base, &branch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_lists_the_files_and_how_to_finish() {
        let files: Vec<String> = (0..45).map(|i| format!("src/f{i}.rs")).collect();
        let prompt = conflict_prompt("develop", "feature", &files);
        assert!(prompt.contains("Merging `develop` into `feature`"));
        assert!(prompt.contains("- src/f0.rs\n"));
        assert!(prompt.contains("- src/f39.rs\n"));
        assert!(!prompt.contains("- src/f40.rs\n"));
        assert!(prompt.contains("and 5 more"));
        assert!(prompt.contains("git commit --no-edit"));
        assert!(prompt.contains("don't push"));
        assert!(conflict_prompt("main", "x", &[]).contains("git status"));
    }
}
