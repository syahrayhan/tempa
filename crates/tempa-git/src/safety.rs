//! What removing a worktree would lose, asked before Tempa cleans one up.

use std::path::Path;

use crate::error::Result;
use crate::git::Git;

/// The state of one worktree. Anything git cannot say is an error, and the
/// caller keeps the worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorktreeSafety {
    /// Changed and untracked files that are not committed.
    pub uncommitted: usize,
    /// Ignored files other than `node_modules`, such as `.env`.
    pub ignored: bool,
    /// A remote-tracking branch holds `HEAD`.
    pub pushed: bool,
    /// `HEAD` adds no commit to the default branch, local or `origin`'s.
    pub in_default: bool,
}

impl WorktreeSafety {
    /// Whether every commit is kept somewhere besides this worktree's branch.
    pub fn commits_are_safe(&self) -> bool {
        self.pushed || self.in_default
    }
}

/// Reads the safety of the worktree at `dir`, whose repository's default
/// branch is `default_branch`.
pub fn worktree_safety(dir: &Path, default_branch: &str) -> Result<WorktreeSafety> {
    let porcelain = |args: &[&str]| -> Result<String> { Ok(Git::new(dir, args).run()?.text()) };
    let uncommitted = porcelain(&["status", "--porcelain", "--untracked-files=all"])?
        .lines()
        .count();
    let ignored = porcelain(&["status", "--porcelain", "--ignored"])?
        .lines()
        .filter_map(|line| line.strip_prefix("!! "))
        .any(|path| !path.trim_end_matches('/').ends_with("node_modules"));
    let pushed = !porcelain(&["branch", "--remotes", "--contains", "HEAD"])?
        .trim()
        .is_empty();
    let mut in_default = false;
    for base in [
        format!("refs/heads/{default_branch}"),
        format!("refs/remotes/origin/{default_branch}"),
    ] {
        // Exit 1: not an ancestor. 128: no such ref.
        let out = Git::new(dir, ["merge-base", "--is-ancestor", "HEAD", &base])
            .allow_exit(1)
            .allow_exit(128)
            .run()?;
        in_default |= out.code == 0;
    }
    Ok(WorktreeSafety {
        uncommitted,
        ignored,
        pushed,
        in_default,
    })
}
