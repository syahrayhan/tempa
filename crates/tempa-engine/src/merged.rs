//! Tidying up after a pull request merges: a worktree chat whose PR has
//! merged can be archived and its worktree removed, as long as nothing in the
//! worktree is uncommitted. The branch is kept, so no commit is ever lost.

use std::path::Path;

use tempa_core::{ThreadId, ThreadStatus};
use tempa_git::PullRequestInfo;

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
    /// This many files in the worktree are uncommitted, so it stays.
    Uncommitted(usize),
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
    /// with its worktree.
    pub fn merged_cleanup(
        &self,
        thread_id: &ThreadId,
        pr: &PullRequestInfo,
    ) -> Result<MergedCleanup> {
        if !pr.state.eq_ignore_ascii_case("merged") {
            return Ok(MergedCleanup::NotMerged);
        }
        let thread = self.thread_of(thread_id)?;
        let Some(path) = thread.worktree_path.as_deref() else {
            return Ok(MergedCleanup::NoWorktree);
        };
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Ok(MergedCleanup::Busy);
        }
        if !Path::new(path).exists() {
            return Ok(MergedCleanup::Ready);
        }
        let uncommitted = tempa_git::status(Path::new(path))?.len();
        Ok(if uncommitted > 0 {
            MergedCleanup::Uncommitted(uncommitted)
        } else {
            MergedCleanup::Ready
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
