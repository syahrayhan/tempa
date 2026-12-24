//! Workspace-confined file access for `fs/read_text_file` and `fs/write_text_file`.
//!
//! Every path is resolved against a canonical root. The longest existing
//! prefix of the path is canonicalised (which resolves symlinks and `..`), the
//! not-yet-existing tail may only contain plain names, and the result must
//! still start with the root. Races between the check and the file operation
//! (a symlink swapped in between) are not defended against.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Why a file request failed.
#[derive(Debug)]
pub(crate) enum FsError {
    /// The path resolves outside the workspace root.
    Outside(PathBuf),
    /// An I/O error while resolving, reading or writing.
    Io(io::Error),
}

impl FsError {
    /// JSON-RPC error code for this failure.
    pub(crate) fn code(&self) -> i64 {
        match self {
            FsError::Outside(_) => -32602,
            FsError::Io(e) if e.kind() == io::ErrorKind::NotFound => -32002,
            FsError::Io(_) => -32603,
        }
    }

    /// Message for the JSON-RPC error and for events.
    pub(crate) fn message(&self) -> String {
        match self {
            FsError::Outside(p) => format!("path is outside the workspace: {}", p.display()),
            FsError::Io(e) => e.to_string(),
        }
    }
}

/// Resolve `requested` inside `root`, returning the canonical target path.
pub(crate) fn resolve_in_root(root: &Path, requested: &Path) -> Result<PathBuf, FsError> {
    let root = root.canonicalize().map_err(FsError::Io)?;
    let full = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let outside = || FsError::Outside(full.clone());

    let mut existing = full.clone();
    let mut tail: Vec<OsString> = Vec::new();
    while existing.symlink_metadata().is_err() {
        // A trailing `..` or a bare root cannot be split into a plain name.
        let name = existing.file_name().ok_or_else(outside)?.to_owned();
        tail.push(name);
        if !existing.pop() {
            return Err(outside());
        }
    }
    // Fails for dangling symlinks, which are rejected as well.
    let mut resolved = existing.canonicalize().map_err(|_| outside())?;
    resolved.extend(tail.iter().rev());

    if resolved.starts_with(&root) {
        Ok(resolved)
    } else {
        Err(outside())
    }
}

/// Whether `path`, relative ones taken from `cwd`, stays inside `cwd` or one
/// of `extra` once links and `..` are resolved. A path that can't be resolved
/// is not inside.
pub fn path_in_folders(cwd: &Path, extra: &[PathBuf], path: &str) -> bool {
    let path = Path::new(path);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if cwd.is_absolute() {
        cwd.join(path)
    } else {
        return false;
    };
    // Some agents drop `..` from the text before opening, others let the OS
    // follow links first: both readings must stay inside.
    let mut lexical = PathBuf::new();
    for part in full.components() {
        match part {
            Component::ParentDir => {
                lexical.pop();
            }
            Component::CurDir => {}
            part => lexical.push(part),
        }
    }
    let inside = |path: &Path| {
        std::iter::once(cwd)
            .chain(extra.iter().map(PathBuf::as_path))
            .filter(|root| root.is_absolute())
            .any(|root| resolve_in_root(root, path).is_ok())
    };
    inside(&full) && inside(&lexical)
}

/// The first of `roots` that holds `requested`, or the first root when none
/// does (so the error names the main workspace).
pub(crate) fn pick_root(roots: &[PathBuf], requested: &Path) -> PathBuf {
    roots
        .iter()
        .find(|root| resolve_in_root(root, requested).is_ok())
        .or_else(|| roots.first())
        .cloned()
        .unwrap_or_default()
}

/// Read a UTF-8 text file, optionally a window of it (`line` is 1-based).
pub(crate) fn read_text(
    root: &Path,
    path: &Path,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, FsError> {
    let resolved = resolve_in_root(root, path)?;
    let text = fs::read_to_string(resolved).map_err(FsError::Io)?;
    if line.is_none() && limit.is_none() {
        return Ok(text);
    }
    let skip = line.map_or(0, |l| l.saturating_sub(1) as usize);
    let take = limit.map_or(usize::MAX, |l| l as usize);
    Ok(text.split_inclusive('\n').skip(skip).take(take).collect())
}

/// Write a text file, creating missing parent directories. Returns the
/// canonical path that was written.
pub(crate) fn write_text(root: &Path, path: &Path, content: &str) -> Result<PathBuf, FsError> {
    let resolved = resolve_in_root(root, path)?;
    if let Some(parent) = resolved.parent() {
        fs::create_dir_all(parent).map_err(FsError::Io)?;
    }
    fs::write(&resolved, content).map_err(FsError::Io)?;
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_outside<T: std::fmt::Debug>(r: Result<T, FsError>) -> bool {
        matches!(r, Err(FsError::Outside(_)))
    }

    #[test]
    fn picks_the_root_that_holds_the_path() {
        let main = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let roots = vec![main.path().to_path_buf(), other.path().to_path_buf()];
        let inside_other = other.path().canonicalize().unwrap().join("src/lib.rs");
        assert_eq!(pick_root(&roots, &inside_other), roots[1]);
        assert_eq!(pick_root(&roots, Path::new("src/main.rs")), roots[0]);
        assert_eq!(pick_root(&roots, Path::new("/elsewhere/x")), roots[0]);
        assert!(write_text(&pick_root(&roots, &inside_other), &inside_other, "x").is_ok());
    }

    #[test]
    fn writes_new_nested_file_inside_root() {
        let dir = tempfile::tempdir().unwrap();
        let written = write_text(dir.path(), Path::new("a/b/c.txt"), "hi").unwrap();
        assert_eq!(fs::read_to_string(&written).unwrap(), "hi");
        assert!(written.starts_with(dir.path().canonicalize().unwrap()));
    }

    #[test]
    fn relative_paths_resolve_against_the_root() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.txt"), "one\ntwo\nthree\n").unwrap();
        assert_eq!(
            read_text(dir.path(), Path::new("x.txt"), None, None).unwrap(),
            "one\ntwo\nthree\n"
        );
    }

    #[test]
    fn rejects_parent_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        fs::create_dir(&root).unwrap();
        assert!(is_outside(write_text(
            &root,
            Path::new("../escape.txt"),
            "x"
        )));
        assert!(is_outside(write_text(
            &root,
            &root.join("new/../../escape.txt"),
            "x"
        )));
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn rejects_absolute_path_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        fs::create_dir(&root).unwrap();
        let other = dir.path().join("other.txt");
        fs::write(&other, "secret").unwrap();
        assert!(is_outside(read_text(&root, &other, None, None)));
        assert!(is_outside(write_text(&root, &other, "x")));
        assert_eq!(fs::read_to_string(&other).unwrap(), "secret");
    }

    #[test]
    fn rejects_sibling_with_shared_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        let sibling = dir.path().join("ws-evil");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&sibling).unwrap();
        assert!(is_outside(write_text(&root, &sibling.join("f.txt"), "x")));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        let outside = dir.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), root.join("dangling")).unwrap();
        assert!(is_outside(write_text(&root, Path::new("link/f.txt"), "x")));
        assert!(is_outside(write_text(&root, Path::new("dangling"), "x")));
        assert!(!outside.join("f.txt").exists());
    }

    #[test]
    fn reads_a_line_window() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        let p = dir.path().join("x.txt");
        assert_eq!(
            read_text(dir.path(), &p, Some(2), Some(2)).unwrap(),
            "two\nthree\n"
        );
        assert_eq!(read_text(dir.path(), &p, Some(4), None).unwrap(), "four\n");
        assert_eq!(read_text(dir.path(), &p, None, Some(1)).unwrap(), "one\n");
    }

    #[test]
    fn missing_file_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_text(dir.path(), Path::new("nope.txt"), None, None).unwrap_err();
        assert_eq!(err.code(), -32002);
    }
}
