//! The branch's local commits, and the changes one of them made.

use std::path::Path;

use crate::Result;
use crate::changes::{DiffRange, branch_base, diff_range};
use crate::git::{Git, absolute, head_sha};

/// The most commits [`branch_commits`] lists.
pub const COMMIT_LIMIT: usize = 100;

/// One commit of the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// Full object id.
    pub id: String,
    /// The first line of the message.
    pub subject: String,
    /// Commit time, in milliseconds since the Unix epoch.
    pub committed_at_ms: u64,
}

/// The commits on `HEAD` since it left the branch's base (else its upstream, else all of
/// them), newest first, at most [`COMMIT_LIMIT`]. The flag is true when older ones were
/// left out.
pub fn branch_commits(worktree: &Path) -> Result<(Vec<CommitInfo>, bool)> {
    let dir = absolute(worktree)?;
    if head_sha(&dir)?.is_none() {
        return Ok((Vec::new(), false));
    }
    let base = match branch_base(&dir)? {
        Some(base) => Some(base),
        None => {
            let upstream = Git::new(&dir, ["rev-parse", "--verify", "--quiet", "@{upstream}"])
                .allow_exit(1)
                .allow_exit(128)
                .run()?;
            (upstream.code == 0).then(|| upstream.text())
        }
    };
    let range = base.map_or_else(|| "HEAD".to_string(), |base| format!("{base}..HEAD"));
    let mut commits = read_log(&dir, COMMIT_LIMIT + 1, &range)?;
    let truncated = commits.len() > COMMIT_LIMIT;
    commits.truncate(COMMIT_LIMIT);
    Ok((commits, truncated))
}

/// The commit `id` names, or `None` when this repository does not have it.
pub fn find_commit(worktree: &Path, id: &str) -> Option<CommitInfo> {
    if id.len() < 4 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let dir = absolute(worktree).ok()?;
    read_log(&dir, 1, id).ok()?.into_iter().next()
}

/// `git log` of `range`, which never starts with a dash, as commits.
fn read_log(dir: &Path, count: usize, range: &str) -> Result<Vec<CommitInfo>> {
    let out = Git::new(
        dir,
        [
            "log",
            "-z",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%H%x00%ct%x00%s",
        ],
    )
    .arg(format!("--max-count={count}"))
    .arg(range)
    .arg("--")
    .run()?;
    let text = out.raw_text();
    let fields: Vec<&str> = text.split('\0').collect();
    Ok(fields
        .as_chunks::<3>()
        .0
        .iter()
        .map(|field| CommitInfo {
            id: field[0].to_string(),
            committed_at_ms: field[1].parse::<u64>().unwrap_or(0).saturating_mul(1000),
            subject: field[2].to_string(),
        })
        .collect())
}

/// Unified patch of what commit `id` changed against its first parent (everything, for a
/// root commit).
///
/// # Errors
/// [`Error::InvalidInput`] when `id` is not a hexadecimal object id.
pub fn commit_diff(worktree: &Path, id: &str) -> Result<String> {
    diff_range(worktree, DiffRange::Commit(id), false)
}
