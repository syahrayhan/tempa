use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use perihelion_core::{CodeAnchor, Memory, MemoryFreshness};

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

/// Most whitespace-separated tokens [`detect_anchor`] inspects.
const MAX_TOKENS: usize = 200;
/// Punctuation stripped from both ends of a token before parsing it as a path.
const WRAP_PUNCT: &[char] = &[
    '`', '"', '\'', '(', ')', '[', ']', '{', '}', '<', '>', ',', ';', '!', '?',
];

/// Filenames that should never be auto-anchored when mentioned in passing.
const IGNORED_AUTO_ANCHOR_FILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "Gemfile.lock",
    "poetry.lock",
    "uv.lock",
    "composer.lock",
    "go.sum",
];

fn is_ignored_auto_anchor(path: &str) -> bool {
    let p = Path::new(path);
    if p.components().any(|c| c.as_os_str() == ".git") {
        return true;
    }
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| IGNORED_AUTO_ANCHOR_FILES.contains(&name))
}

/// Finds the first file in `text` that exists under `root` and anchors to it.
///
/// Recognises `path`, `path::symbol`, `path:LINE` and `path:LINE:COL`, wrapped
/// in quotes, backticks or brackets. A token counts only if it contains `/` or
/// `.`, resolves inside `root` (no `..`, no symlink escaping it) and is a file.
/// `.git/` internals and lockfiles are skipped. An unknown symbol falls back to
/// anchoring the whole file. Never errors.
pub fn detect_anchor(root: &Path, text: &str) -> Option<CodeAnchor> {
    let canonical_root = root.canonicalize().ok()?;
    text.split_whitespace().take(MAX_TOKENS).find_map(|token| {
        let (path, symbol) = parse_token(token)?;
        if is_ignored_auto_anchor(path) {
            return None;
        }
        let full = resolve(root, path).ok()?;
        if !full.is_file() || !full.canonicalize().ok()?.starts_with(&canonical_root) {
            return None;
        }
        anchor_for(root, path, symbol)
            .or_else(|_| anchor_for(root, path, None))
            .ok()
    })
}

/// Splits a token into `(path, symbol)`, or `None` if it cannot be a file path.
fn parse_token(token: &str) -> Option<(&str, Option<&str>)> {
    let mut token = token
        .trim_start_matches(WRAP_PUNCT)
        .trim_end_matches(|c: char| WRAP_PUNCT.contains(&c) || c == '.' || c == ':');
    // `path:LINE` and `path:LINE:COL`; digits only, so `path::symbol` is kept.
    for _ in 0..2 {
        match token.rsplit_once(':') {
            Some((head, tail))
                if !head.is_empty()
                    && !head.ends_with(':')
                    && !tail.is_empty()
                    && tail.bytes().all(|b| b.is_ascii_digit()) =>
            {
                token = head;
            }
            _ => break,
        }
    }
    let (path, symbol) = match token.split_once("::") {
        Some((path, symbol)) => (path, Some(symbol).filter(|s| !s.is_empty())),
        None => (token, None),
    };
    path.contains(['/', '.']).then_some((path, symbol))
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
    use perihelion_core::{MemoryId, MemoryScope};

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

    fn repo_with_lib() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/lib.rs"), SOURCE).unwrap();
        dir
    }

    fn detected(dir: &tempfile::TempDir, text: &str) -> Option<(String, Option<String>)> {
        detect_anchor(dir.path(), text).map(|a| (a.path, a.symbol))
    }

    #[test]
    fn detect_finds_path() {
        let dir = repo_with_lib();
        let anchor = detect_anchor(dir.path(), "check src/lib.rs for details").unwrap();
        assert_eq!(anchor.path, "src/lib.rs");
        assert_eq!(anchor.symbol, None);
        assert_eq!(anchor, anchor_for(dir.path(), "src/lib.rs", None).unwrap());
        assert_eq!(detected(&dir, "nothing to see, see missing.rs"), None);
    }

    #[test]
    fn detect_path_with_symbol() {
        let dir = repo_with_lib();
        let found = detected(&dir, "see src/lib.rs::Store::open now");
        assert_eq!(
            found,
            Some(("src/lib.rs".to_owned(), Some("Store::open".to_owned())))
        );
    }

    #[test]
    fn detect_strips_line_and_column() {
        let dir = repo_with_lib();
        let whole = Some(("src/lib.rs".to_owned(), None));
        assert_eq!(detected(&dir, "at src/lib.rs:42"), whole);
        assert_eq!(detected(&dir, "at src/lib.rs:42:10"), whole);
        assert_eq!(detected(&dir, "at src/lib.rs:42:10:"), whole);
    }

    #[test]
    fn detect_ignores_wrapping_punctuation() {
        let dir = repo_with_lib();
        let whole = Some(("src/lib.rs".to_owned(), None));
        for text in [
            "see `src/lib.rs`.",
            "see \"src/lib.rs\",",
            "see 'src/lib.rs';",
            "see (src/lib.rs).",
            "see [src/lib.rs:7]!",
            "see <src/lib.rs>?",
        ] {
            assert_eq!(detected(&dir, text), whole, "{text}");
        }
    }

    #[test]
    fn detect_unknown_symbol_falls_back_to_file() {
        let dir = repo_with_lib();
        assert_eq!(
            detected(&dir, "see src/lib.rs::nope"),
            Some(("src/lib.rs".to_owned(), None))
        );
    }

    #[test]
    fn detect_skips_rust_paths_and_escapes() {
        let dir = repo_with_lib();
        fs::write(dir.path().join("x.rs"), SOURCE).unwrap();
        assert_eq!(detected(&dir, "use sqlx::query! and std::vec"), None);
        let nested = dir.path().join("src");
        assert_eq!(detect_anchor(&nested, "see ../x.rs"), None);
        assert_eq!(detected(&dir, "see /etc/hosts"), None);
    }

    #[cfg(unix)]
    #[test]
    fn detect_rejects_symlink_escaping_root() {
        let dir = repo_with_lib();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.rs"), SOURCE).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.rs"), dir.path().join("link.rs"))
            .unwrap();
        assert_eq!(detected(&dir, "see link.rs"), None);
        // A later valid token still wins.
        assert_eq!(
            detected(&dir, "see link.rs and src/lib.rs"),
            Some(("src/lib.rs".to_owned(), None))
        );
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
