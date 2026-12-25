use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::language::Language;
use crate::symbols::{Symbol, analyze};

/// Files larger than this are not indexed.
const MAX_FILE_BYTES: u64 = 512 * 1024;
/// Maximum wall-clock time spent walking and parsing files for a repo map.
const MAX_INDEX_DURATION: Duration = Duration::from_secs(3);
/// Maximum number of parsed source files before stopping the walk.
const MAX_INDEXED_FILES: usize = 2_000;
/// Maximum number of filesystem entries visited before stopping the walk.
const MAX_WALKED_ENTRIES: usize = 25_000;
/// Heavy dependency, build, cache, or OS directories skipped even when no
/// `.gitignore` is present (e.g. if a user opens their home directory).
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "Library",
    "Applications",
    "DerivedData",
    "Pods",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "vendor",
    "Pictures",
    "Movies",
    "Music",
];
/// Bytes inspected for NUL when deciding whether a file is binary.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
/// Weight of one referencing file for a name defined in exactly one file.
const EDGE_WEIGHT: u64 = 1_000_000;
/// References coming from a focused file count this many times.
const FOCUS_EDGE_MULTIPLIER: u64 = 5;
/// Added to the score of a focused file so it always ranks first.
const FOCUS_FILE_BONUS: u64 = 1_000_000_000_000;

/// Options for [`build_repo_map`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoMapOptions {
    /// Maximum size of the rendered map, estimated as `ceil(bytes / 4)`.
    pub token_budget: usize,
    /// Maximum number of files shown.
    pub max_files: usize,
    /// Files or directories (relative to the root, `/` separated) to boost.
    /// Focused files rank first and references from them weigh more.
    pub focus_paths: Vec<String>,
}

impl Default for RepoMapOptions {
    fn default() -> Self {
        RepoMapOptions {
            token_budget: 1_000,
            max_files: 50,
            focus_paths: Vec::new(),
        }
    }
}

/// A ranked, token-budgeted summary of a repository's definitions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMap {
    /// The rendered map: `path:` headers followed by indented signatures.
    pub text: String,
    /// Source files that were parsed.
    pub files_indexed: usize,
    /// Definitions found across all parsed files, shown or not.
    pub symbols_indexed: usize,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    /// Time taken to build the map.
    pub elapsed_micros: u64,
}

struct IndexedFile {
    path: String,
    symbols: Vec<Symbol>,
    identifiers: HashSet<String>,
}

/// Builds a repository map in the spirit of Aider's repo map.
///
/// The tree is walked respecting `.gitignore` (also outside a git checkout)
/// and hidden-file rules. Files over 512 KB, binary files and unsupported
/// languages are skipped. Files are ranked by how many other files reference
/// the names they define, then listed best first with their definition
/// signatures until the token budget is reached. Ties break by path, so the
/// output is deterministic.
pub fn build_repo_map(root: &Path, options: &RepoMapOptions) -> Result<RepoMap> {
    let started = Instant::now();
    fs::metadata(root).map_err(|source| Error::Io {
        path: root.display().to_string(),
        source,
    })?;

    let files = index_files(root);
    let scores = rank(&files, &options.focus_paths);

    let mut order: Vec<usize> = (0..files.len())
        .filter(|&i| !files[i].symbols.is_empty())
        .collect();
    order.sort_by(|&a, &b| {
        scores[b]
            .cmp(&scores[a])
            .then_with(|| files[a].path.cmp(&files[b].path))
    });
    order.truncate(options.max_files);

    let text = render(&files, &order, options.token_budget);
    let tokens = estimate_tokens(&text);
    Ok(RepoMap {
        text,
        files_indexed: files.len(),
        symbols_indexed: files.iter().map(|f| f.symbols.len()).sum(),
        tokens,
        elapsed_micros: started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
    })
}

fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// Walks `root` and parses eligible source files, bounded by time and entry
/// caps so huge or non-repo directories (like `$HOME`) never stall a turn.
fn index_files(root: &Path) -> Vec<IndexedFile> {
    let started = Instant::now();
    let walker = WalkBuilder::new(root)
        // Honour .gitignore even when the tree is not a git checkout, but do
        // not let a machine-specific global ignore change the result.
        .require_git(false)
        .git_global(false)
        .filter_entry(|entry| {
            if entry.depth() > 0
                && entry.file_type().is_some_and(|t| t.is_dir())
                && let Some(name) = entry.file_name().to_str()
                && SKIP_DIRS.contains(&name)
            {
                return false;
            }
            true
        })
        .build();
    let mut files = Vec::new();
    let mut walked = 0usize;
    for entry in walker {
        walked += 1;
        if walked > MAX_WALKED_ENTRIES
            || files.len() >= MAX_INDEXED_FILES
            || (walked.is_multiple_of(64) && started.elapsed() >= MAX_INDEX_DURATION)
        {
            log::warn!(
                "repo map walk hit safety limit for {} (walked={}, indexed={}, elapsed={:?})",
                root.display(),
                walked,
                files.len(),
                started.elapsed()
            );
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                log::debug!("repo map walk error: {error}");
                continue;
            }
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(language) = Language::from_path(path) else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if let Some(file) = index_file(path, rel, language) {
            files.push(file);
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

fn index_file(path: &Path, rel: &Path, language: Language) -> Option<IndexedFile> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0) {
        return None;
    }
    let source = String::from_utf8(bytes).ok()?;
    let analysis = analyze(&source, language)?;
    let rel_path = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Some(IndexedFile {
        path: rel_path,
        symbols: analysis.symbols,
        identifiers: analysis.identifiers,
    })
}

fn is_focused(path: &str, focus: &[String]) -> bool {
    focus.iter().any(|f| {
        let f = f.trim_start_matches("./").trim_end_matches('/');
        !f.is_empty()
            && (path == f
                || path
                    .strip_prefix(f)
                    .is_some_and(|rest| rest.starts_with('/')))
    })
}

/// Scores each file by how many other files reference the names it defines.
///
/// A name defined in `n` files gives each definer `1/n` of the weight, so
/// ubiquitous names such as `new` do not dominate. Integer arithmetic keeps
/// the result independent of hash-set iteration order.
fn rank(files: &[IndexedFile], focus: &[String]) -> Vec<u64> {
    let focused: Vec<bool> = files.iter().map(|f| is_focused(&f.path, focus)).collect();

    // Name -> files defining it (deduplicated, ascending).
    let mut definers: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, file) in files.iter().enumerate() {
        for symbol in &file.symbols {
            let entry = definers.entry(symbol.name.as_str()).or_default();
            if entry.last() != Some(&index) {
                entry.push(index);
            }
        }
    }

    let mut scores = vec![0u64; files.len()];
    for (referrer, file) in files.iter().enumerate() {
        let multiplier = if focused[referrer] {
            FOCUS_EDGE_MULTIPLIER
        } else {
            1
        };
        for identifier in &file.identifiers {
            let Some(defining) = definers.get(identifier.as_str()) else {
                continue;
            };
            let weight = EDGE_WEIGHT / defining.len() as u64 * multiplier;
            for &definer in defining {
                if definer != referrer {
                    scores[definer] += weight;
                }
            }
        }
    }
    for (score, is_focused) in scores.iter_mut().zip(&focused) {
        if *is_focused {
            *score += FOCUS_FILE_BONUS;
        }
    }
    scores
}

/// Renders files in `order`, stopping once the next line would exceed the
/// budget. The final file may be shown partially.
fn render(files: &[IndexedFile], order: &[usize], token_budget: usize) -> String {
    let max_bytes = token_budget.saturating_mul(4);
    let mut text = String::new();
    'files: for &index in order {
        let file = &files[index];
        let header = format!("{}:\n", file.path);
        if text.len() + header.len() > max_bytes {
            break;
        }
        // Only keep the header if at least one signature fits under it.
        let header_len = header.len();
        let mut block = header;
        for symbol in &file.symbols {
            let line = format!("  {}\n", symbol.signature);
            if text.len() + block.len() + line.len() > max_bytes {
                if block.len() > header_len {
                    text.push_str(&block);
                }
                break 'files;
            }
            block.push_str(&line);
        }
        text.push_str(&block);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write(root: &Path, rel: &str, content: &str) {
        let path: PathBuf = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn paths(map: &RepoMap) -> Vec<&str> {
        map.text
            .lines()
            .filter(|l| !l.starts_with(' '))
            .map(|l| l.trim_end_matches(':'))
            .collect()
    }

    fn sample_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/core.rs",
            "pub struct Engine;\npub fn start_engine() {}\n",
        );
        write(root, "src/a.rs", "pub fn alpha() { start_engine(); }\n");
        write(root, "src/b.rs", "pub fn beta() { start_engine(); }\n");
        write(root, "src/c.py", "def gamma():\n    start_engine()\n");
        write(root, "src/lonely.rs", "pub fn lonely_function() {}\n");
        dir
    }

    #[test]
    fn widely_referenced_file_ranks_first() {
        let dir = sample_repo();
        let map = build_repo_map(dir.path(), &RepoMapOptions::default()).unwrap();
        let listed = paths(&map);
        assert_eq!(listed[0], "src/core.rs", "{}", map.text);
        assert_eq!(listed.len(), 5);
        assert_eq!(map.files_indexed, 5);
        assert_eq!(map.symbols_indexed, 6);
        assert!(map.text.contains("  pub fn start_engine() {}\n"));
        assert!(map.text.contains("  pub struct Engine;\n"));
    }

    #[test]
    fn ties_break_by_path_and_output_is_deterministic() {
        let dir = sample_repo();
        let options = RepoMapOptions::default();
        let first = build_repo_map(dir.path(), &options).unwrap();
        for _ in 0..5 {
            let again = build_repo_map(dir.path(), &options).unwrap();
            assert_eq!(first.text, again.text);
        }
        // Unreferenced files all tie and are ordered by path.
        assert_eq!(
            paths(&first),
            vec![
                "src/core.rs",
                "src/a.rs",
                "src/b.rs",
                "src/c.py",
                "src/lonely.rs"
            ]
        );
    }

    #[test]
    fn respects_token_budget() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..40 {
            write(
                dir.path(),
                &format!("m{i:02}.rs"),
                &format!(
                    "pub fn function_number_{i:02}(argument: usize) -> usize {{ argument }}\n"
                ),
            );
        }
        for budget in [0, 1, 10, 50, 200, 1_000] {
            let options = RepoMapOptions {
                token_budget: budget,
                ..RepoMapOptions::default()
            };
            let map = build_repo_map(dir.path(), &options).unwrap();
            assert!(map.tokens <= budget, "budget {budget}: {}", map.tokens);
            assert_eq!(map.tokens, map.text.len().div_ceil(4));
            assert_eq!(map.files_indexed, 40);
        }
        let small = build_repo_map(
            dir.path(),
            &RepoMapOptions {
                token_budget: 100,
                ..RepoMapOptions::default()
            },
        )
        .unwrap();
        assert!(!small.text.is_empty());
        assert!(paths(&small).len() < 40);
        // Every header is followed by at least one signature.
        assert!(small.text.lines().filter(|l| l.starts_with("  ")).count() >= paths(&small).len());
    }

    #[test]
    fn max_files_limits_listed_files() {
        let dir = sample_repo();
        let options = RepoMapOptions {
            max_files: 2,
            ..RepoMapOptions::default()
        };
        let map = build_repo_map(dir.path(), &options).unwrap();
        assert_eq!(paths(&map).len(), 2);
        assert_eq!(map.files_indexed, 5);
    }

    #[test]
    fn respects_gitignore_without_a_git_repo() {
        let dir = sample_repo();
        write(dir.path(), ".gitignore", "ignored/\n*.gen.rs\n");
        write(dir.path(), "ignored/secret.rs", "pub fn hidden_one() {}\n");
        write(dir.path(), "src/x.gen.rs", "pub fn generated() {}\n");
        let map = build_repo_map(dir.path(), &RepoMapOptions::default()).unwrap();
        assert!(!map.text.contains("hidden_one"), "{}", map.text);
        assert!(!map.text.contains("generated"), "{}", map.text);
        assert_eq!(map.files_indexed, 5);
    }

    #[test]
    fn skips_large_binary_and_unsupported_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "ok.rs", "pub fn visible() {}\n");
        let big = format!("pub fn huge() {{}}\n{}", "// pad\n".repeat(100_000));
        assert!(big.len() as u64 > MAX_FILE_BYTES);
        write(dir.path(), "big.rs", &big);
        fs::write(dir.path().join("bin.rs"), b"pub fn nul() {}\0\0\0").unwrap();
        write(dir.path(), "notes.txt", "not code");
        let map = build_repo_map(dir.path(), &RepoMapOptions::default()).unwrap();
        assert_eq!(map.files_indexed, 1);
        assert_eq!(paths(&map), vec!["ok.rs"]);
    }

    #[test]
    fn focus_paths_boost_files() {
        let dir = sample_repo();
        let options = RepoMapOptions {
            focus_paths: vec!["src/lonely.rs".to_owned()],
            ..RepoMapOptions::default()
        };
        let map = build_repo_map(dir.path(), &options).unwrap();
        assert_eq!(paths(&map)[0], "src/lonely.rs");

        let options = RepoMapOptions {
            focus_paths: vec!["./src/".to_owned()],
            ..RepoMapOptions::default()
        };
        let map = build_repo_map(dir.path(), &options).unwrap();
        assert_eq!(paths(&map).len(), 5);
    }

    #[test]
    fn missing_root_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let result = build_repo_map(&dir.path().join("nope"), &RepoMapOptions::default());
        assert!(matches!(result, Err(Error::Io { .. })));
    }

    #[test]
    fn builds_a_two_hundred_file_repo_quickly() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..200 {
            let next = (i + 1) % 200;
            write(
                dir.path(),
                &format!("pkg{}/mod{i}.rs", i % 10),
                &format!(
                    "pub struct Thing{i};\n\
                     impl Thing{i} {{\n    pub fn run_{i}(&self) -> usize {{ helper_{next}() }}\n}}\n\
                     pub fn helper_{i}() -> usize {{ {i} }}\n"
                ),
            );
        }
        let started = Instant::now();
        let map = build_repo_map(dir.path(), &RepoMapOptions::default()).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(map.files_indexed, 200);
        assert_eq!(map.symbols_indexed, 600);
        assert!(map.tokens <= 1_000);
        assert!(
            elapsed.as_secs_f64() < 2.0,
            "repo map of 200 files took {elapsed:?}"
        );
    }
}
