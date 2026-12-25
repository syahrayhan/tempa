//! Tidying up after a pull request merges: a worktree chat whose PR has
//! merged can be archived and its worktree removed, as long as nothing exists
//! only there. The branch is kept, so no commit is ever lost.

use perihelion_core::{ThreadId, ThreadStatus};
use perihelion_git::PullRequestInfo;

use crate::engine::Engine;
use crate::error::Result;

/// Whether a chat can be tidied away after its pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergedCleanup {
    /// The pull request is still open, or was closed without merging.
    NotMerged,
    /// The chat works in the project root, so there is nothing to remove.
    NoWorktree,
    /// The chat is running a turn.
    Busy,
    /// This many files in the worktree, or in those of the linked
    /// repositories, are uncommitted, so it stays.
    Uncommitted(usize),
    /// Nothing is uncommitted, but one of them has commits on no branch, an
    /// unfinished rebase, another repository inside it or the like, is locked
    /// or could not be looked through.
    OnlyHere,
    /// Safe to archive the chat and remove its worktree.
    Ready,
}

impl MergedCleanup {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

impl Engine {
    /// Whether `thread_id`, whose pull request is `pr`, can be archived along
    /// with its worktree. Once the pull request has merged this looks through
    /// the whole worktree, so ask it in the background.
    pub fn merged_cleanup(
        &self,
        thread_id: &ThreadId,
        pr: &PullRequestInfo,
    ) -> Result<MergedCleanup> {
        if !pr.state.eq_ignore_ascii_case("merged") {
            return Ok(MergedCleanup::NotMerged);
        }
        let thread = self.thread_of(thread_id)?;
        // The user's own worktree is not for Perihelion to remove.
        if thread.worktree_path.is_none() || self.users_worktree(thread_id)?.is_some() {
            return Ok(MergedCleanup::NoWorktree);
        }
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Ok(MergedCleanup::Busy);
        }
        let dirs = self.thread_worktrees(&thread)?;
        let uncommitted: usize = dirs
            .iter()
            // What git cannot read is not removable either.
            .filter_map(|dir| Some(perihelion_git::status(dir).ok()?.len()))
            .sum();
        Ok(if uncommitted > 0 {
            MergedCleanup::Uncommitted(uncommitted)
        } else if dirs
            .iter()
            .all(|dir| perihelion_git::is_removable(dir).is_ok_and(|safe| safe))
        {
            MergedCleanup::Ready
        } else {
            MergedCleanup::OnlyHere
        })
    }

    /// Archives `thread_id` and removes its worktree when
    /// [`Engine::merged_cleanup`] says it is ready; otherwise changes nothing.
    /// Returns what the check found.
    pub fn archive_merged_thread(
        &self,
        thread_id: &ThreadId,
        pr: &PullRequestInfo,
    ) -> Result<MergedCleanup> {
        let verdict = self.merged_cleanup(thread_id, pr)?;
        if verdict.is_ready() {
            self.archive_thread(thread_id, true)?;
        }
        Ok(verdict)
    }
}
