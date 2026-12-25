//! Workspace-confined paths, and file reading for `fs/read_text_file`.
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
    /// An I/O error while resolving or reading.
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

/// Folders whose files can run code later or loosen what an agent may do:
/// git, editors and hooks, what the agents Perihelion starts read from a project
/// (Claude Code, Codex, OpenCode, Gemini CLI and Antigravity, Cursor, Kiro,
/// Pi, Fx), and `node_modules`, where `npx` looks for an agent's adapter.
const PROTECTED_FOLDERS: [&str; 15] = [
    ".git",
    ".claude",
    ".codex",
    ".vscode",
    ".idea",
    ".husky",
    ".opencode",
    ".gemini",
    ".agents",
    ".agent",
    ".cursor",
    ".kiro",
    ".pi",
    ".fx",
    "node_modules",
];
/// Files that do the same, wherever they are.
const PROTECTED_FILES: [&str; 8] = [
    ".mcp.json",
    ".envrc",
    ".env",
    ".npmrc",
    "opencode.json",
    "opencode.jsonc",
    "perihelion.json",
    // Its name when the app was called Tempa, still read.
    "tempa.json",
];

/// A name as a file system that folds case and forms may read it. Fullwidth
/// letters and dot look-alikes become ASCII; any other character outside ASCII
/// (`None`) may stand for some ASCII letters or for none, as `ſ` does for `s`
/// and an ignorable character for nothing.
fn folded(name: &str) -> Vec<Option<char>> {
    name.chars()
        .map(|c| match c {
            '\u{2024}' | '\u{fe52}' => Some('.'),
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0),
            c => c.is_ascii().then_some(c),
        })
        .map(|c| c.map(|c| c.to_ascii_lowercase()))
        .collect()
}

/// `name` with only the characters known to stand for ASCII ones read as
/// them. For names with no leading dot to go by, where any other rule would
/// protect every name written in another script.
fn plain(name: &str) -> String {
    let mut read = String::new();
    for c in name.chars() {
        match c {
            '\u{17f}' => read.push('s'),
            '\u{212a}' => read.push('k'),
            '\u{df}' | '\u{1e9e}' => read.push_str("ss"),
            '\u{fb05}' | '\u{fb06}' => read.push_str("st"),
            '\u{2024}' | '\u{fe52}' => read.push('.'),
            '\u{ff01}'..='\u{ff5e}' => {
                read.extend(char::from_u32(c as u32 - 0xfee0).map(|c| c.to_ascii_lowercase()));
            }
            // Ignored in names: soft hyphen, joiners, marks of direction.
            '\u{ad}' | '\u{34f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' => {}
            '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' => {}
            c => read.push(c.to_ascii_lowercase()),
        }
    }
    read
}

/// Whether `name` could be read as `wanted`, which is ASCII. A name that does
/// not show the leading dot of `wanted` is not it.
fn may_be(name: &str, wanted: &str) -> bool {
    if !wanted.starts_with('.') {
        return plain(name) == wanted;
    }
    let name = folded(name);
    if name.iter().flatten().next() != Some(&'.') {
        return false;
    }
    // Which lengths of `wanted` the characters so far can spell.
    let mut spelled = vec![false; wanted.len() + 1];
    spelled[0] = true;
    for c in name {
        match c {
            Some(c) => {
                for (i, w) in wanted.bytes().enumerate().rev() {
                    spelled[i + 1] = spelled[i] && char::from(w) == c;
                }
                spelled[0] = false;
            }
            None => {
                for i in 1..spelled.len() {
                    spelled[i] |= spelled[i - 1];
                }
            }
        }
    }
    spelled[wanted.len()]
}

pub(crate) fn names_protected(path: &Path) -> bool {
    let names: Vec<String> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    names.iter().any(|name| {
        PROTECTED_FOLDERS
            .iter()
            .chain(&PROTECTED_FILES)
            .any(|wanted| may_be(name, wanted))
    })
        // Perihelion's own rules, which every new session of the project reads.
        || names
            .windows(2)
            .any(|pair| {
                [".perihelion", ".tempa"].iter().any(|own| may_be(&pair[0], own))
                    && may_be(&pair[1], "rules")
            })
}

/// A git dir under another name: a bare repository, or one kept apart from
/// its work tree.
fn in_git_dir(path: &Path) -> bool {
    path.ancestors().any(|dir| {
        dir.join("HEAD").is_file()
            && (dir.join("objects").is_dir() || dir.join("commondir").is_file())
    })
}

/// Whether writing `path`, relative ones taken from `cwd`, could run code
/// later or loosen permissions. Letter case and look-alike characters are
/// allowed for, and both the path as
/// given and where it resolves are looked at. A path that can't be resolved
/// counts, so it is asked about.
pub fn is_protected_path(cwd: &Path, path: &str) -> bool {
    let full = cwd.join(path);
    let real_cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    // Only what is under the folder itself counts by name: the folder may sit
    // below `.claude` or the like, as a worktree can.
    let named = |path: &Path| {
        names_protected(
            path.strip_prefix(cwd)
                .or_else(|_| path.strip_prefix(&real_cwd))
                .unwrap_or(path),
        )
    };
    if named(&full) {
        return true;
    }
    let mut existing = full.as_path();
    let mut tail = Vec::new();
    while existing.symlink_metadata().is_err() {
        let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else {
            return true;
        };
        tail.push(name);
        existing = parent;
    }
    let Ok(mut resolved) = existing.canonicalize() else {
        return true;
    };
    resolved.extend(tail.iter().rev());
    named(&resolved) || in_git_dir(&resolved)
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
        assert!(resolve_in_root(&pick_root(&roots, &inside_other), &inside_other).is_ok());
    }

    #[test]
    fn a_new_nested_file_resolves_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let written = resolve_in_root(dir.path(), Path::new("a/b/c.txt")).unwrap();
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
        assert!(is_outside(resolve_in_root(
            &root,
            Path::new("../escape.txt")
        )));
        assert!(is_outside(resolve_in_root(
            &root,
            &root.join("new/../../escape.txt")
        )));
    }

    #[test]
    fn rejects_absolute_path_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        fs::create_dir(&root).unwrap();
        let other = dir.path().join("other.txt");
        fs::write(&other, "secret").unwrap();
        assert!(is_outside(read_text(&root, &other, None, None)));
        assert!(is_outside(resolve_in_root(&root, &other)));
    }

    #[test]
    fn rejects_sibling_with_shared_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        let sibling = dir.path().join("ws-evil");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&sibling).unwrap();
        assert!(is_outside(resolve_in_root(&root, &sibling.join("f.txt"))));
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
        assert!(is_outside(resolve_in_root(&root, Path::new("link/f.txt"))));
        assert!(is_outside(resolve_in_root(&root, Path::new("dangling"))));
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

    #[test]
    fn files_that_can_run_code_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join(".claude/worktrees/w");
        for folder in [".git/hooks", "src", "bare.git/objects"] {
            std::fs::create_dir_all(cwd.join(folder)).unwrap();
        }
        std::fs::write(cwd.join("bare.git/HEAD"), "ref: x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(cwd.join(".git/hooks"), cwd.join("hooks")).unwrap();
            std::os::unix::fs::symlink(dir.path().join("gone"), cwd.join("dangling")).unwrap();
        }
        let protected = |path: &str| is_protected_path(&cwd, path);
        for path in [
            ".git/config",
            ".GIT/hooks/pre-commit",
            "sub/.git/modules/x/config",
            ".claude/settings.json",
            ".Codex/config.toml",
            ".mcp.json",
            "a/.vscode/tasks.json",
            ".idea/x.xml",
            ".husky/pre-push",
            ".envrc",
            ".perihelion/rules/a.md",
            ".Tempa/rules/a.md",
            "perihelion.json",
            "sub/tempa.json",
            "bare.git/hooks/pre-push",
            &cwd.join(".envrc").display().to_string(),
            // APFS reads these as the names above.
            ".v\u{17f}code/tasks.json",
            ".mcp.j\u{17f}on",
            ".hu\u{17f}ky/pre-push",
            ".g\u{200c}it/config",
            "\u{feff}.envrc",
            "\u{ff0e}\u{ff47}\u{ff49}\u{ff54}/config",
            ".perihelion/rule\u{17f}/a.md",
        ] {
            assert!(protected(path), "{path}");
        }
        #[cfg(unix)]
        {
            assert!(protected("hooks/pre-push"));
            assert!(protected("dangling"));
        }
        for path in [
            "src/lib.rs",
            ".github/workflows/ci.yml",
            ".gitignore",
            ".perihelion/specs/a/tasks.md",
            "docs/r\u{e9}sum\u{e9}.md",
            "\u{8a2d}\u{5b9a}.md",
            "\u{17f}rc/a.rs",
            ".\u{17f}hellrc-of-mine",
            &cwd.join("src/a.rs").display().to_string(),
        ] {
            assert!(!protected(path), "{path}");
        }
    }

    /// What an agent reads from a project and runs, or obeys, in a later
    /// session.
    #[test]
    fn what_agents_load_from_a_project_is_protected_at_any_depth_and_case() {
        let dir = tempfile::tempdir().unwrap();
        for path in [
            "opencode.json",
            "a/b/OpenCode.JSONC",
            ".opencode/plugin/x.js",
            "sub/.OpenCode/agent/a.md",
            ".gemini/settings.json",
            ".cursor/mcp.json",
            ".codex/config.toml",
            ".claude/settings.local.json",
            ".agents/hooks.json",
            ".agent/workflows/a.md",
            ".kiro/settings/mcp.json",
            ".pi/extensions/x.ts",
            ".fx/config.json",
            "x/.MCP.json",
            "Perihelion.json",
            ".env",
            ".npmrc",
            "node_modules/@scope/adapter/package.json",
            "opencode.j\u{17f}on",
            "open\u{200c}code.json",
        ] {
            assert!(is_protected_path(dir.path(), path), "{path}");
        }
        for path in [
            "package.json",
            "opencode.md",
            "my-opencode.json",
            "docs/perihelion.json.md",
            "\u{8a2d}\u{5b9a}.ts",
            "\u{43a}\u{43e}\u{434}.ts",
        ] {
            assert!(!is_protected_path(dir.path(), path), "{path}");
        }
    }
}
