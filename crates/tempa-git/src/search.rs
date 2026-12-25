//! The files of a chat's folder, for "Go to file" and "Search project
//! contents". Ignored files are left out, links are never followed out of the
//! folder, and what is kept is bounded. Run inside [`crate::cancellable`] to
//! stop a search the next key press replaces.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::error::{Error, Result};
use crate::git::{Git, cancelled};

/// Files kept from one listing.
const MAX_FILES: usize = 20_000;
/// Matches kept from one search, and from one file.
pub const MAX_MATCHES: usize = 500;
const MAX_FILE_MATCHES: usize = 100;
/// The longest line shown, in bytes.
const MAX_LINE: usize = 512;
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
/// What git is told to put around a match.
const MARK_ON: &str = "\u{1b}[31m";
const MARK_OFF: &str = "\u{1b}[m";

#[derive(Clone, Copy, Debug, Default)]
pub struct ContentQuery<'a> {
    pub text: &'a str,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch {
    /// From the folder searched.
    pub path: String,
    pub line: u32,
    pub text: String,
    /// Byte ranges of `text` that matched.
    pub marks: Vec<Range<usize>>,
}

#[derive(Debug, Default)]
pub struct ContentMatches {
    pub matches: Vec<LineMatch>,
    /// There are more than these.
    pub truncated: bool,
}

fn in_work_tree(dir: &Path) -> bool {
    Git::new(dir, ["rev-parse", "--is-inside-work-tree"])
        .run()
        .is_ok_and(|out| out.text() == "true")
}

/// Whether the folders above `file` stay in `root`, which is canonical: git
/// follows a tracked folder that was replaced by a link.
fn inside(root: &Path, file: &str, seen: &mut HashMap<String, bool>) -> bool {
    let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
    *seen.entry(folder.to_string()).or_insert_with(|| {
        root.join(folder)
            .canonicalize()
            .is_ok_and(|real| real.starts_with(root))
    })
}

/// Files under `dir`, the ones changed last first.
pub fn list_files(dir: &Path) -> Result<Vec<String>> {
    let mut files = if in_work_tree(dir) {
        let out = Git::new(
            dir,
            [
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        )
        .config("core.fsmonitor=false")
        .keep(MAX_OUTPUT)
        .run()?;
        out.stdout
            .split(|byte| *byte == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    } else {
        walk(dir)
    };
    files.sort();
    files.dedup();
    files.truncate(MAX_FILES);
    let root = dir.canonicalize()?;
    let mut seen = HashMap::new();
    let mut dated: Vec<(SystemTime, String)> = files
        .into_iter()
        .filter_map(|file| {
            if !inside(&root, &file, &mut seen) {
                return None;
            }
            // Leaves out deleted files, links and nested checkouts.
            let meta = dir.join(&file).symlink_metadata().ok()?;
            let changed = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            meta.is_file().then_some((changed, file))
        })
        .collect();
    dated.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    Ok(dated.into_iter().map(|(_, file)| file).collect())
}

/// The files of a folder without Git.
fn walk(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if files.len() >= MAX_FILES || cancelled() {
                return files;
            }
            // The entry's own type: a link to a folder is not walked.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && entry.file_name() != ".git" {
                folders.push(entry.path());
            } else if kind.is_file()
                && let Ok(path) = entry.path().strip_prefix(root)
            {
                files.push(path.to_string_lossy().into_owned());
            }
        }
    }
    files
}

/// Lines under `dir` that match, read by `git grep`.
pub fn search_contents(dir: &Path, query: ContentQuery) -> Result<ContentMatches> {
    let tracked = in_work_tree(dir);
    let mut git = Git::new(dir, ["grep", "-n", "-I", "-z", "--color=always"])
        .arg("--no-column")
        .arg(if tracked { "--untracked" } else { "--no-index" })
        .arg("--exclude-standard")
        .arg(if query.regex { "-P" } else { "-F" })
        .config("core.fsmonitor=false")
        .config("color.grep.match=red")
        .config("color.grep.filename=normal")
        .config("color.grep.linenumber=normal")
        .config("color.grep.separator=normal")
        .config("color.grep.selected=normal")
        .keep(MAX_OUTPUT)
        .timeout(TIMEOUT)
        // No match.
        .allow_exit(1);
    if !query.case_sensitive {
        git = git.arg("-i");
    }
    if query.whole_word {
        git = git.arg("-w");
    }
    // The text follows `-e`, so it is never read as an option.
    let out = git.arg("-e").arg(query.text).run()?;
    let full = out.stdout.len() as u64 > MAX_OUTPUT;
    let mut found = parse(&String::from_utf8_lossy(&out.stdout));
    found.truncated |= full;
    let root = dir.canonicalize()?;
    let mut seen = HashMap::new();
    found
        .matches
        .retain(|hit| inside(&root, &hit.path, &mut seen));
    Ok(found)
}

/// Whether git refused the pattern itself.
pub fn is_bad_pattern(error: &Error) -> bool {
    matches!(
        error,
        Error::Git {
            status: Some(128),
            ..
        }
    )
}

/// `path NUL line NUL text LF`, matches between colour codes.
fn parse(output: &str) -> ContentMatches {
    let mut found = ContentMatches::default();
    let mut rest = output;
    let (mut file, mut in_file) = ("", 0);
    while let Some((path, after)) = rest.split_once('\0') {
        let Some((line, after)) = after.split_once('\0') else {
            break;
        };
        let (text, after) = after.split_once('\n').unwrap_or((after, ""));
        rest = after;
        let Ok(line) = line.parse() else {
            continue;
        };
        if path != file {
            (file, in_file) = (path, 0);
        }
        in_file += 1;
        if found.matches.len() >= MAX_MATCHES || in_file > MAX_FILE_MATCHES {
            found.truncated = true;
            continue;
        }
        let (text, marks) = unmark(text.trim_end_matches('\r'));
        found.matches.push(LineMatch {
            path: path.to_string(),
            line,
            text,
            marks,
        });
    }
    found
}

/// The line without its colour codes, cut to [`MAX_LINE`] around the first match.
fn unmark(line: &str) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    let mut marks = Vec::new();
    for (index, part) in line.split(MARK_ON).enumerate() {
        match part.split_once(MARK_OFF) {
            Some((hit, after)) if index > 0 => {
                marks.push(text.len()..text.len() + hit.len());
                text.push_str(hit);
                text.push_str(after);
            }
            _ => text.push_str(part),
        }
    }
    let first = marks.first().map_or(0, |mark| mark.start);
    let mut start = first.saturating_sub(MAX_LINE / 4);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    // Indentation says nothing in a list of lines.
    let indent = text[start..].len() - text[start..].trim_start().len();
    start += indent.min(first - start);
    let mut end = (start + MAX_LINE).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let marks = marks
        .into_iter()
        .filter(|mark| mark.start >= start && mark.start < end)
        .map(|mark| mark.start - start..mark.end.min(end) - start)
        .collect();
    (text[start..end].to_string(), marks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        dir
    }

    fn search(dir: &Path, query: ContentQuery) -> Vec<String> {
        let mut lines: Vec<_> = search_contents(dir, query)
            .unwrap()
            .matches
            .into_iter()
            .map(|hit| {
                let marked: Vec<_> = hit.marks.iter().map(|m| &hit.text[m.clone()]).collect();
                format!(
                    "{}:{}:{}:{}",
                    hit.path,
                    hit.line,
                    hit.text,
                    marked.join("+")
                )
            })
            .collect();
        lines.sort();
        lines
    }

    fn text(text: &str) -> ContentQuery<'_> {
        ContentQuery {
            text,
            ..Default::default()
        }
    }

    #[test]
    fn a_folder_is_searched_with_and_without_git() {
        let outside = folder(&[("secret.txt", "needle outside\n")]);
        for repository in [false, true] {
            let dir = folder(&[
                (".gitignore", "ignored.txt\n"),
                ("ignored.txt", "needle ignored\n"),
                ("src/a.rs", "    let Needle = 1;\nneedles\n-e --help\n"),
            ]);
            #[cfg(unix)]
            std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
            if repository {
                Git::new(dir.path(), ["init", "-q"]).run().unwrap();
            }
            assert_eq!(
                search(dir.path(), text("needle")),
                [
                    "src/a.rs:1:let Needle = 1;:Needle",
                    "src/a.rs:2:needles:needle"
                ],
                "repository: {repository}"
            );
            let exact = ContentQuery {
                case_sensitive: true,
                whole_word: true,
                ..text("Needle")
            };
            assert_eq!(
                search(dir.path(), exact),
                ["src/a.rs:1:let Needle = 1;:Needle"]
            );
            let regex = ContentQuery {
                regex: true,
                ..text(r"need\w+s")
            };
            assert_eq!(search(dir.path(), regex), ["src/a.rs:2:needles:needles"]);
            // Data, never an option.
            assert_eq!(
                search(dir.path(), text("--help")),
                ["src/a.rs:3:-e --help:--help"]
            );
            let bad = ContentQuery {
                regex: true,
                ..text("(")
            };
            assert!(is_bad_pattern(
                &search_contents(dir.path(), bad).unwrap_err()
            ));
            // The ignore file is honoured only inside a repository.
            let files = list_files(dir.path()).unwrap();
            assert!(files.contains(&"src/a.rs".to_string()));
            assert!(files.iter().all(|file| !file.starts_with("link")));
            assert_eq!(files.contains(&"ignored.txt".to_string()), !repository);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tracked_folder_replaced_by_a_link_is_not_read() {
        let outside = folder(&[("a.txt", "needle outside\n")]);
        let dir = folder(&[("sub/a.txt", "needle inside\n")]);
        for args in [&["init", "-q"][..], &["add", "."]] {
            Git::new(dir.path(), args.iter().copied()).run().unwrap();
        }
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("sub")).unwrap();
        assert_eq!(search(dir.path(), text("needle")), [""; 0]);
        assert!(
            !list_files(dir.path())
                .unwrap()
                .contains(&"sub/a.txt".to_string())
        );
    }

    #[test]
    fn a_long_line_is_cut_around_its_match_and_a_file_is_capped() {
        let long = format!("{}needle{}", "é".repeat(600), "x".repeat(600));
        let many = "needle\n".repeat(MAX_FILE_MATCHES + 5);
        let dir = folder(&[("long.txt", &long), ("many.txt", &many)]);
        let found = search_contents(dir.path(), text("needle")).unwrap();
        assert!(found.truncated);
        assert_eq!(found.matches.len(), MAX_FILE_MATCHES + 1);
        let cut = found.matches.iter().find(|m| m.path == "long.txt").unwrap();
        assert!(cut.text.len() <= MAX_LINE);
        assert_eq!(&cut.text[cut.marks[0].clone()], "needle");
    }
}
