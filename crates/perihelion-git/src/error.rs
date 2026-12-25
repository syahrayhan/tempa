//! Error type for the crate.

use std::path::PathBuf;

/// Errors returned by `perihelion-git`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The `git` executable could not be found on `PATH`.
    #[error("the `git` executable was not found")]
    GitNotFound,

    /// A git command ran but exited unsuccessfully.
    #[error("`git {command}` failed (exit {}): {stderr}", status.map_or_else(|| "signal".to_string(), |s| s.to_string()))]
    Git {
        /// The git arguments, space separated (for diagnostics only).
        command: String,
        /// The exit code, or `None` when the process was killed by a signal.
        status: Option<i32>,
        /// Everything git wrote to stderr, trimmed.
        stderr: String,
    },

    /// The given path is not inside a git work tree.
    #[error("not a git repository: {}", .0.display())]
    NotARepository(PathBuf),

    /// The caller passed an argument that cannot be used safely or at all.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// A change was sent to the host and no clear answer came back, so it may have been made.
    #[error("{0}")]
    Unsure(String),

    /// Git produced output that could not be parsed.
    #[error("unexpected git output: {0}")]
    Parse(String),

    /// `commit_all` found nothing to commit.
    #[error("nothing to commit")]
    NothingToCommit,

    /// A stopped commit left `HEAD` on a commit that cannot be told to be ours.
    #[error("Stopped. A new commit is on this branch: {commit}. Check whether it is yours.")]
    UnprovenCommit {
        /// The short id and subject of the commit.
        commit: String,
    },

    /// The host has no pull request with this number, or this account cannot see it.
    #[error("pull request #{0} not found")]
    PrNotFound(u64),

    /// No checkpoint matches the given id.
    #[error("checkpoint not found: {0}")]
    CheckpointNotFound(String),

    /// The requested hunk does not exist in the current diff of the file.
    #[error("hunk {index} not found in the diff of {path}")]
    HunkNotFound {
        /// The repository-relative path.
        path: String,
        /// The requested zero-based hunk index.
        index: usize,
    },

    /// The hunk adds bytes that are not UTF-8, so what the user saw cannot be compared.
    #[error(
        "This hunk adds text that is not UTF-8, so Perihelion cannot tell whether it changed since. Undo it in an editor."
    )]
    HunkNotUtf8,

    /// No default branch could be determined.
    #[error("could not determine the default branch")]
    NoDefaultBranch,

    /// A local I/O error (temporary index files, file deletion, ...).
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Whether a change that failed with this may have reached the host all the same.
    #[must_use]
    pub fn unsure(&self) -> bool {
        matches!(self, Self::Unsure(_))
            || matches!(self, Self::Io(io) if io.kind() == std::io::ErrorKind::TimedOut)
    }
}
