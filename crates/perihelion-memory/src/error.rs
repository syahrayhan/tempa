use std::io;

/// Errors returned by this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The path is absolute or escapes the project root.
    #[error("invalid path `{0}`: it must be relative and stay inside the project root")]
    InvalidPath(String),
    /// A file or directory could not be read.
    #[error("failed to read `{path}`: {source}")]
    Io {
        /// The path that failed, as given by the caller.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The named symbol does not exist in the file.
    #[error("symbol `{symbol}` not found in `{path}`")]
    SymbolNotFound {
        /// The file that was searched.
        path: String,
        /// The symbol that was requested.
        symbol: String,
    },
    /// A symbol anchor was requested in a file whose language is not supported.
    #[error("cannot anchor symbol `{symbol}` in `{path}`: unsupported language")]
    UnsupportedLanguage {
        /// The file that was searched.
        path: String,
        /// The symbol that was requested.
        symbol: String,
    },
    /// The file could not be parsed.
    #[error("failed to parse `{0}`")]
    Parse(String),
}

/// Result type of this crate.
pub type Result<T> = std::result::Result<T, Error>;
