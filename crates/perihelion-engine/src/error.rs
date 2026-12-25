//! Error type of the engine.

/// Everything that can go wrong inside the engine.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The database failed.
    #[error(transparent)]
    Store(#[from] perihelion_store::StoreError),
    /// A git operation failed.
    #[error(transparent)]
    Git(#[from] perihelion_git::Error),
    /// A memory anchor or repository map could not be built.
    #[error(transparent)]
    Memory(#[from] perihelion_memory::Error),
    /// The agent connection failed.
    #[error(transparent)]
    Acp(#[from] perihelion_acp::AcpError),
    /// A file system operation failed.
    #[error("{context}: {source}")]
    Io {
        /// What the engine was doing.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A project, thread, item or memory does not exist.
    #[error("{entity} not found: {id}")]
    NotFound {
        /// Kind of record, for example `"thread"`.
        entity: &'static str,
        /// The id that was looked up.
        id: String,
    },
    /// The project's `worktreeLayout` commands are not allowed as written.
    #[error(
        "This project makes its worktrees with its own command (worktreeLayout in \
         perihelion.json), which nobody has allowed as it is written now. Allow it in the card \
         above the composer, then send again."
    )]
    LayoutNotAllowed,
    /// Something beside the checkouts keeps the project's `remove` from
    /// taking the chat's folder.
    #[error(
        "The project's remove command has not run, because {} also holds {}. Move that away, \
         then remove the worktree again.",
        .root.display(),
        .names.join(", ")
    )]
    FolderHeld {
        root: std::path::PathBuf,
        names: Vec<String>,
    },
    /// The request cannot be served in the current state.
    #[error("{0}")]
    Invalid(String),
}

/// Result alias used by every engine method.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Error::Io {
            context: context.into(),
            source,
        }
    }

    pub(crate) fn not_found(entity: &'static str, id: impl ToString) -> Self {
        Error::NotFound {
            entity,
            id: id.to_string(),
        }
    }
}
