use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use tempa_core::{CodeAnchor, Memory, MemoryFreshness};

use crate::error::{Error, Result};
use crate::hash::{ast_hash, normalized_bytes_hash};
use crate::language::Language;

/// What the anchored code looks like on disk right now.
enum Current {
    Hash(String),
    /// The file or symbol no longer exists.
    Gone,
    /// The file exists but could not be read; freshness is unknown.
    Unreadable,
}

/// Builds a [`CodeAnchor`] for `rel_path` (relative to `root`), optionally
/// narrowed to `symbol`, hashing the current content.
///
/// Files in unsupported languages are hashed as raw bytes with whitespace
/// normalised and cannot be anchored to a symbol.
pub fn anchor_for(root: &Path, rel_path: &str, symbol: Option<&str>) -> Result<CodeAnchor> {
    let path = resolve(root, rel_path)?;
    let bytes = fs::read(&path).map_err(|source| Error::Io {
        path: rel_path.to_owned(),
        source,
    })?;
    let hash = match Language::from_path(&path) {
        Some(language) => {
            let source = String::from_utf8_lossy(&bytes);
            ast_hash(&source, language, symbol).ok_or_else(|| match symbol {
                Some(symbol) => Error::SymbolNotFound {
                    path: rel_path.to_owned(),
                    symbol: symbol.to_owned(),
                },
                None => Error::Parse(rel_path.to_owned()),
            })?
        }
        None => match symbol {
            Some(symbol) => {
                return Err(Error::UnsupportedLanguage {
                    path: rel_path.to_owned(),
                    symbol: symbol.to_owned(),
                });
            }
            None => normalized_bytes_hash(&bytes),
        },
    };
    Ok(CodeAnchor {
        path: rel_path.to_owned(),
        symbol: symbol.map(str::to_owned),
        ast_hash: hash,
    })
}

/// Compares a memory's anchor with the code on disk.
///
/// - [`MemoryFreshness::Unanchored`]: the memory has no anchor.
/// - [`MemoryFreshness::Orphaned`]: the file or symbol is gone.
/// - [`MemoryFreshness::Stale`]: the current hash differs from the anchor's, or
///   the file exists but cannot be read.
/// - [`MemoryFreshness::Fresh`]: the hash matches.
pub fn check_freshness(root: &Path, memory: &Memory) -> MemoryFreshness {
    let Some(anchor) = &memory.anchor else {
        return MemoryFreshness::Unanchored;
    };
    match current_hash(root, &anchor.path, anchor.symbol.as_deref()) {
        Current::Gone => MemoryFreshness::Orphaned,
        Current::Unreadable => MemoryFreshness::Stale,
        Current::Hash(hash) if hash == anchor.ast_hash => MemoryFreshness::Fresh,
        Current::Hash(_) => MemoryFreshness::Stale,
    }
}

fn current_hash(root: &Path, rel_path: &str, symbol: Option<&str>) -> Current {
    let Ok(path) = resolve(root, rel_path) else {
        return Current::Gone;
    };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Current::Gone,
        // A directory where a file used to be.
        Err(error) if path.is_dir() => {
            log::debug!("anchor path `{rel_path}` is a directory: {error}");
            return Current::Gone;
        }
        Err(error) => {
            log::warn!("cannot read anchored file `{rel_path}`: {error}");
            return Current::Unreadable;
        }
    };
    match Language::from_path(&path) {
        Some(language) => {
            let source = String::from_utf8_lossy(&bytes);
            match ast_hash(&source, language, symbol) {
                Some(hash) => Current::Hash(hash),
                None => Current::Gone,
            }
        }
        // A symbol cannot be resolved without a grammar.
        None if symbol.is_some() => Current::Gone,
        None => Current::Hash(normalized_bytes_hash(&bytes)),
    }
}

/// Joins `rel_path` onto `root`, rejecting absolute paths and `..`.
fn resolve(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let rel = Path::new(rel_path);
    let safe = !rel_path.is_empty()
        && rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !safe {
        return Err(Error::InvalidPath(rel_path.to_owned()));
    }
    Ok(root.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempa_core::{MemoryId, MemoryScope};

    fn memory(anchor: Option<CodeAnchor>) -> Memory {
        Memory {
            id: MemoryId::generate(),
            project_id: None,
            scope: MemoryScope::Project,
            branch: None,
            text: "note".to_owned(),
            anchor,
            freshness: MemoryFreshness::Fresh,
            supersedes: None,
            source_thread_id: None,
            created_at: 0,
            verified_at: None,
        }
    }

    const SOURCE: &str = "\
pub struct Store;

impl Store {
    pub fn open(&self) -> u32 {
        1
    }
}
";

    #[test]
    fn unanchored_memory() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            check_freshness(dir.path(), &memory(None)),
            MemoryFreshness::Unanchored
        );
    }

    #[test]
    fn fresh_then_stale_then_orphaned() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("src/lib.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, SOURCE).unwrap();

        let anchor = anchor_for(dir.path(), "src/lib.rs", Some("Store::open")).unwrap();
        assert_eq!(anchor.path, "src/lib.rs");
        assert_eq!(anchor.symbol.as_deref(), Some("Store::open"));
        let memory = memory(Some(anchor));
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Fresh);

        // Formatting and comment changes keep it fresh.
        fs::write(
            &file,
            "// header\npub struct Store;\nimpl Store { pub fn open(&self) -> u32 { /* x */ 1 } }\n",
        )
        .unwrap();
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Fresh);

        // A code change makes it stale.
        fs::write(&file, SOURCE.replace("        1\n", "        2\n")).unwrap();
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Stale);

        // The symbol disappears.
        fs::write(&file, "pub struct Store;\n").unwrap();
        assert_eq!(
            check_freshness(dir.path(), &memory),
            MemoryFreshness::Orphaned
        );

        // The file disappears.
        fs::write(&file, SOURCE).unwrap();
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Fresh);
        fs::remove_file(&file).unwrap();
        assert_eq!(
            check_freshness(dir.path(), &memory),
            MemoryFreshness::Orphaned
        );
    }

    #[test]
    fn whole_file_anchor_for_supported_language() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.py"), "def f():\n    return 1\n").unwrap();
        let anchor = anchor_for(dir.path(), "a.py", None).unwrap();
        let memory = memory(Some(anchor));
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Fresh);
        fs::write(dir.path().join("a.py"), "def f():\n    return 2\n").unwrap();
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Stale);
    }

    #[test]
    fn unsupported_language_uses_normalised_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "a = 1\nb = 2\n").unwrap();
        let anchor = anchor_for(dir.path(), "config.toml", None).unwrap();
        let memory = memory(Some(anchor));
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Fresh);

        fs::write(&file, "a   = 1\n\n\n  b = 2").unwrap();
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Fresh);

        fs::write(&file, "a = 1\nb = 3\n").unwrap();
        assert_eq!(check_freshness(dir.path(), &memory), MemoryFreshness::Stale);

        let err = anchor_for(dir.path(), "config.toml", Some("a")).unwrap_err();
        assert!(matches!(err, Error::UnsupportedLanguage { .. }));
    }

    #[test]
    fn anchor_errors() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), SOURCE).unwrap();
        assert!(matches!(
            anchor_for(dir.path(), "lib.rs", Some("nope")),
            Err(Error::SymbolNotFound { .. })
        ));
        assert!(matches!(
            anchor_for(dir.path(), "missing.rs", None),
            Err(Error::Io { .. })
        ));
        assert!(matches!(
            anchor_for(dir.path(), "../lib.rs", None),
            Err(Error::InvalidPath(_))
        ));
        assert!(matches!(
            anchor_for(dir.path(), "/etc/hosts", None),
            Err(Error::InvalidPath(_))
        ));
    }

    #[test]
    fn escaping_anchor_path_is_orphaned() {
        let dir = tempfile::tempdir().unwrap();
        let anchor = CodeAnchor {
            path: "../outside.rs".to_owned(),
            symbol: None,
            ast_hash: "x".to_owned(),
        };
        assert_eq!(
            check_freshness(dir.path(), &memory(Some(anchor))),
            MemoryFreshness::Orphaned
        );
    }
}
