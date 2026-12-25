//! The files of a chat's folder, for "Go to file" and "Search project
//! contents". Ignored files are left out, links are never followed out of the
//! folder, and what is kept is bounded. Run inside [`crate::cancellable`] to
//! stop a search the next key press replaces.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crate::error::{Error, Result};
use crate::git::{Git, Output, cancelled};

/// Files kept from one listing, as T3 Code indexes.
pub const MAX_FILES: usize = 25_000;
/// Larger files are not searched, as in T3 Code: git reads a whole file into memory.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Those files are named on git's command line, which Windows caps at 32,767 characters.
const MAX_EXCLUDE_CHARS: usize = 16_000;
/// Matches kept from one search, and from one file.
pub const MAX_MATCHES: usize = 500;
const MAX_FILE_MATCHES: usize = 100;
/// The longest line shown, in bytes.
const MAX_LINE: usize = 512;
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;
/// Without colour the lines are whole, and one may be as long as the largest file.
const MAX_PLAIN_OUTPUT: u64 = 3 * MAX_FILE_BYTES;
/// What a person waits for; what was found by then is shown.
const TIMEOUT: Duration = Duration::from_secs(5);
/// A locale whose letters are UTF-8, so `é` is one character that has an upper case. Every
/// macOS has `en_US`; glibc, musl and Git for Windows have `C`.
const UTF8: &str = if cfg!(target_os = "macos") {
    "en_US.UTF-8"
} else {
    "C.UTF-8"
};
/// What git is told to put around a match.
const MARK_ON: &[u8] = b"\x1b[31m";
const MARK_OFF: &[u8] = b"\x1b[m";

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

/// What is left before `deadline`.
fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn past(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| left(deadline).is_zero())
}

fn in_work_tree(dir: &Path, deadline: Option<Instant>) -> bool {
    let mut git = Git::new(dir, ["rev-parse", "--is-inside-work-tree"]);
    if let Some(deadline) = deadline {
        git = git.timeout(left(deadline));
    }
    git.run().is_ok_and(|out| out.text() == "true")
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

/// The names under `dir`, and whether some are missing from them. What was read by
/// `deadline` is answered with.
fn names(dir: &Path, tracked: bool, deadline: Option<Instant>) -> Result<(Vec<String>, bool)> {
    if !tracked {
        let files = walk(dir, deadline);
        let more = files.len() > MAX_FILES;
        return Ok((files, more));
    }
    let mut git = Git::new(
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
    .limit(MAX_OUTPUT);
    if let Some(deadline) = deadline {
        git = git.timeout(left(deadline)).partial(|_| false);
    }
    let out = git.run()?;
    let files = out
        .stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    Ok((files, out.cut || out.stdout.len() as u64 > MAX_OUTPUT))
}

/// Files under `dir`, the ones changed last first, and whether some were left out.
pub fn list_files(dir: &Path) -> Result<(Vec<String>, bool)> {
    let (mut files, mut more) = names(dir, in_work_tree(dir, None), None)?;
    files.sort();
    files.dedup();
    more |= files.len() > MAX_FILES;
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
    Ok((dated.into_iter().map(|(_, file)| file).collect(), more))
}

/// Pathspecs that keep git away from the files over the size limit.
fn oversized(dir: &Path, tracked: bool, deadline: Instant) -> Result<Vec<String>> {
    let mut specs = Vec::new();
    let mut length = 0;
    for file in names(dir, tracked, Some(deadline))?.0 {
        if past(Some(deadline)) {
            break;
        }
        let large = dir
            .join(&file)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > MAX_FILE_BYTES);
        if large {
            let spec = format!(":(exclude,literal){file}");
            length += spec.len() + 1;
            if length > MAX_EXCLUDE_CHARS {
                // shortcut: hundreds of large files are read anyway; the time limit covers it.
                break;
            }
            specs.push(spec);
        }
    }
    Ok(specs)
}

/// The files of a folder without Git.
fn walk(root: &Path, deadline: Option<Instant>) -> Vec<String> {
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if files.len() > MAX_FILES || cancelled() || past(deadline) {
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

/// Counts the lines of the output that will be shown, to stop git once there are more.
fn enough_matches(whole_word: bool) -> impl FnMut(&[u8]) -> bool {
    let (mut line, mut file, mut in_file, mut total) = (Vec::new(), Vec::new(), 0, 0);
    move |chunk| {
        for piece in chunk.split_inclusive(|byte| *byte == b'\n') {
            line.extend_from_slice(piece);
            if line.last() != Some(&b'\n') {
                break;
            }
            let mut parts = line.splitn(3, |byte| *byte == 0);
            if let (Some(path), Some(_), Some(text)) = (parts.next(), parts.next(), parts.next())
                && unmark(text, whole_word, false).is_some()
            {
                if file != path {
                    (file, in_file) = (path.to_vec(), 0);
                }
                in_file += 1;
                total += usize::from(in_file <= MAX_FILE_MATCHES);
            }
            line.clear();
        }
        total > MAX_MATCHES
    }
}

/// Lines under `dir` that match, read by `git grep`.
pub fn search_contents(dir: &Path, query: ContentQuery) -> Result<ContentMatches> {
    search_within(dir, query, TIMEOUT)
}

fn search_within(dir: &Path, query: ContentQuery, timeout: Duration) -> Result<ContentMatches> {
    // One limit for all of it; the last fifth is kept for a second run.
    let deadline = Instant::now() + timeout;
    let tracked = in_work_tree(dir, Some(deadline));
    let excluded = oversized(dir, tracked, deadline)?;
    let first = left(deadline).saturating_sub(timeout / 5);
    let out = grep(dir, query, tracked, &excluded, first, true)?;
    let mut found = parse(&out.stdout, query, true);
    let full = out.stdout.len() as u64 > MAX_OUTPUT;
    found.truncated |= out.cut || full;
    if out.cut && !full && found.matches.len() < MAX_MATCHES {
        // Time ran out. Colouring a very long line that ignores case takes git quadratic time,
        // and holds back every file after it; without colour the lines come at once.
        let plain = grep(dir, query, tracked, &excluded, left(deadline), false)?;
        let known: HashSet<(String, u32)> = found
            .matches
            .iter()
            .map(|hit| (hit.path.clone(), hit.line))
            .collect();
        for hit in parse(&plain.stdout, query, false).matches {
            if found.matches.len() < MAX_MATCHES && !known.contains(&(hit.path.clone(), hit.line)) {
                found.matches.push(hit);
            }
        }
        found
            .matches
            .sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    }
    let root = dir.canonicalize()?;
    let mut seen = HashMap::new();
    found
        .matches
        .retain(|hit| inside(&root, &hit.path, &mut seen));
    Ok(found)
}

/// One run of `git grep`, with its matches in colour or not.
fn grep(
    dir: &Path,
    query: ContentQuery,
    tracked: bool,
    excluded: &[String],
    timeout: Duration,
    colour: bool,
) -> Result<Output> {
    let color = if colour {
        "--color=always"
    } else {
        "--color=never"
    };
    let mut git = Git::new(dir, ["grep", "-n", "-I", "-z", color])
        .arg("--no-column")
        .arg(if tracked { "--untracked" } else { "--no-index" })
        .arg("--exclude-standard")
        .arg(if query.regex { "-P" } else { "-F" })
        .config("core.fsmonitor=false")
        // A user's own settings must not break the search or the paths it answers with.
        .config("submodule.recurse=false")
        .config("grep.fullName=false")
        .config("color.grep.match=red")
        .config("color.grep.filename=normal")
        .config("color.grep.linenumber=normal")
        .config("color.grep.separator=normal")
        .config("color.grep.selected=normal")
        // `LC_ALL` would override the two below; empty, it counts as unset.
        .env("LC_ALL", "")
        .env("LC_CTYPE", UTF8)
        .env("LC_MESSAGES", "C")
        .limit(if colour { MAX_OUTPUT } else { MAX_PLAIN_OUTPUT })
        .timeout(timeout)
        // Uncoloured lines have no marks to tell a whole word by.
        .partial(enough_matches(colour && query.whole_word))
        // No match.
        .allow_exit(1);
    if !query.case_sensitive {
        git = git.arg("-i");
    }
    if query.whole_word {
        git = git.arg("-w");
    }
    // The text follows `-e`, so it is never read as an option.
    git = git.arg("-e").arg(query.text);
    if !excluded.is_empty() {
        // The names are literal by their own magic.
        git = git.env("GIT_LITERAL_PATHSPECS", "0").arg("--").arg(".");
        for spec in excluded {
            git = git.arg(spec);
        }
    }
    git.run()
}

/// Why git refused a regular expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternError {
    Invalid,
    /// It gave up on a line: PCRE's match limit.
    TooCostly,
    /// This git was built without PCRE.
    Unsupported,
}

/// What git's message says is wrong with the pattern, if it is the pattern.
pub fn pattern_error(error: &Error) -> Option<PatternError> {
    let Error::Git {
        status: Some(128),
        stderr,
        ..
    } = error
    else {
        return None;
    };
    let says = |words: &str| stderr.contains(words);
    if says("match limit") || says("depth limit") || says("recursion limit") {
        Some(PatternError::TooCostly)
    } else if says("USE_LIBPCRE") || says("Perl-compatible") {
        Some(PatternError::Unsupported)
    } else {
        says("-e option").then_some(PatternError::Invalid)
    }
}

fn find(bytes: &[u8], mark: &[u8]) -> Option<usize> {
    bytes.windows(mark.len()).position(|part| part == mark)
}

/// `path NUL line NUL text LF`, matches between colour codes.
fn parse(output: &[u8], query: ContentQuery, colour: bool) -> ContentMatches {
    let mut found = ContentMatches::default();
    let mut records = output;
    let (mut file, mut in_file) = (String::new(), 0);
    while !records.is_empty() {
        let end = records.iter().position(|byte| *byte == b'\n');
        let mut record = &records[..end.unwrap_or(records.len())];
        records = &records[end.map_or(records.len(), |end| end + 1)..];
        if colour && end.is_none() {
            // Git was stopped inside this line: what follows its last whole match is dropped.
            let Some(last) = record
                .windows(MARK_OFF.len())
                .rposition(|part| part == MARK_OFF)
            else {
                continue;
            };
            record = &record[..last + MARK_OFF.len()];
        }
        let mut parts = record.splitn(3, |byte| *byte == 0);
        let (Some(path), Some(line), Some(text)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Some(line) = std::str::from_utf8(line).ok().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let mut text = text.strip_suffix(b"\r").unwrap_or(text);
        let cut = end.is_none();
        // Git marks what it matched; without colour, whole words are looked for here.
        let checked = colour && query.whole_word;
        if !colour && query.whole_word {
            if cut {
                text = whole_chars(text);
            }
            if !holds_word(text, query, cut) {
                continue;
            }
        }
        let Some((text, marks)) = unmark(text, checked, cut) else {
            continue;
        };
        let path = String::from_utf8_lossy(path).into_owned();
        if path != file {
            (file, in_file) = (path.clone(), 0);
        }
        in_file += 1;
        if found.matches.len() >= MAX_MATCHES || in_file > MAX_FILE_MATCHES {
            found.truncated = true;
            continue;
        }
        found.matches.push(LineMatch {
            path,
            line,
            text,
            marks,
        });
    }
    found
}

/// T3 Code's rule: an end of a match is a word's end unless a word goes on across it.
fn is_whole_word(text: &str, mark: &Range<usize>) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let goes_on =
        |at: usize| word(text[..at].chars().next_back()) && word(text[at..].chars().next());
    !mark.is_empty() && !goes_on(mark.start) && !goes_on(mark.end)
}

/// `bytes` without the start of a character that git was stopped inside.
fn whole_chars(bytes: &[u8]) -> &[u8] {
    let broken = bytes
        .utf8_chunks()
        .last()
        .map_or(0, |chunk| chunk.invalid().len());
    &bytes[..bytes.len() - broken]
}

/// Whether a line git did not mark holds the text as a whole word.
fn holds_word(line: &[u8], query: ContentQuery, cut: bool) -> bool {
    let fold = |text: &str| {
        if query.case_sensitive {
            text.to_string()
        } else {
            text.to_lowercase()
        }
    };
    let text = fold(&String::from_utf8_lossy(line));
    let needle = fold(query.text);
    // shortcut: a regular expression is not found again here, so such a line is left out.
    !query.regex
        && text.match_indices(&needle).any(|(at, _)| {
            let mark = at..at + needle.len();
            is_whole_word(&text, &mark) && !(cut && mark.end == text.len())
        })
}

/// The line without its colour codes, cut to [`MAX_LINE`] around the first match. `None` when
/// whole words were asked for and no match is one: git only knows the ASCII letters of a word.
/// A line git was stopped in (`cut`) ends on a whole character, and what ends it is not
/// known to be a whole word.
fn unmark(line: &[u8], whole_word: bool, cut: bool) -> Option<(String, Vec<Range<usize>>)> {
    let mut bytes = Vec::new();
    let mut raw = Vec::new();
    let mut rest = line;
    while let Some(on) = find(rest, MARK_ON) {
        let after = &rest[on + MARK_ON.len()..];
        let Some(off) = find(after, MARK_OFF) else {
            break;
        };
        bytes.extend_from_slice(&rest[..on]);
        raw.push(bytes.len()..bytes.len() + off);
        bytes.extend_from_slice(&after[..off]);
        rest = &after[off + MARK_OFF.len()..];
    }
    bytes.extend_from_slice(rest);
    if cut {
        let kept = whole_chars(&bytes).len();
        bytes.truncate(kept);
        for mark in &mut raw {
            *mark = mark.start.min(kept)..mark.end.min(kept);
        }
        raw.retain(|mark| !mark.is_empty());
    }
    // Without a UTF-8 locale git matches bytes: a mark is widened to whole characters.
    let inside_char = |at: usize| bytes.get(at).is_some_and(|byte| byte & 0xC0 == 0x80);
    let mut wide: Vec<Range<usize>> = Vec::new();
    for mut mark in raw {
        while mark.start > 0 && inside_char(mark.start) {
            mark.start -= 1;
        }
        while inside_char(mark.end) {
            mark.end += 1;
        }
        match wide.last_mut() {
            Some(last) if mark.start < last.end => last.end = last.end.max(mark.end),
            _ => wide.push(mark),
        }
    }
    let mut text = String::new();
    let mut marks = Vec::new();
    let mut done = 0;
    for mark in wide {
        text.push_str(&String::from_utf8_lossy(&bytes[done..mark.start]));
        let start = text.len();
        text.push_str(&String::from_utf8_lossy(&bytes[mark.clone()]));
        marks.push(start..text.len());
        done = mark.end;
    }
    text.push_str(&String::from_utf8_lossy(&bytes[done..]));
    if whole_word {
        marks.retain(|mark| is_whole_word(&text, mark) && !(cut && mark.end == text.len()));
        if marks.is_empty() {
            return None;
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
    Some((text[start..end].to_string(), marks))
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
            let refused = search_contents(dir.path(), bad).unwrap_err();
            assert_eq!(pattern_error(&refused), Some(PatternError::Invalid));
            // The ignore file is honoured only inside a repository.
            let (files, more) = list_files(dir.path()).unwrap();
            assert!(!more);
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
                .0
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

    #[test]
    fn a_users_git_settings_do_not_change_what_is_found() {
        let dir = folder(&[("sub/a.txt", "needle\n")]);
        for args in [
            &["init", "-q"][..],
            &["config", "submodule.recurse", "true"],
            &["config", "grep.fullName", "true"],
        ] {
            Git::new(dir.path(), args.iter().copied()).run().unwrap();
        }
        assert_eq!(
            search(&dir.path().join("sub"), text("needle")),
            ["a.txt:1:needle:needle"]
        );
    }

    #[test]
    fn letters_outside_ascii_ignore_case_and_stay_whole() {
        let line = "École café été caf";
        let dir = folder(&[("a.txt", line)]);
        let marked = |mark: &str| [format!("a.txt:1:{line}:{mark}")];
        assert_eq!(search(dir.path(), text("école")), marked("École"));
        let regex = |pattern| ContentQuery {
            regex: true,
            ..text(pattern)
        };
        assert_eq!(search(dir.path(), regex("^.cole")), marked("École"));
        assert_eq!(search(dir.path(), regex("t.")), marked("té"));
        let word = |word| ContentQuery {
            whole_word: true,
            ..text(word)
        };
        assert_eq!(search(dir.path(), word("caf")), marked("caf"));
        assert_eq!(search(dir.path(), word("col")), [""; 0]);
    }

    #[test]
    fn a_very_large_file_is_left_out() {
        let big = format!("needle\n{}", " ".repeat(10 * 1024 * 1024));
        for repository in [false, true] {
            let dir = folder(&[("sub/big.txt", &big), ("sub/a.txt", "needle\n")]);
            if repository {
                Git::new(dir.path(), ["init", "-q"]).run().unwrap();
            }
            assert_eq!(
                search(&dir.path().join("sub"), text("needle")),
                ["a.txt:1:needle:needle"]
            );
        }
    }

    #[test]
    fn a_minified_file_still_answers() {
        let dense = "a;".repeat(3_500_000);
        let dir = folder(&[("dense.js", &dense), ("z.txt", "a\n")]);
        let started = std::time::Instant::now();
        let found = search_contents(dir.path(), text("a")).unwrap();
        eprintln!("dense: {:?}", started.elapsed());
        assert!(found.truncated);
        let paths: Vec<_> = found.matches.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(paths, ["dense.js", "z.txt"]);
        assert!(started.elapsed() < Duration::from_secs(12));
    }

    #[test]
    fn a_pattern_that_cannot_finish_is_not_called_invalid() {
        let dir = folder(&[("a.txt", &format!("{}!", "a".repeat(40)))]);
        let query = ContentQuery {
            regex: true,
            ..text("(a+)+$")
        };
        let refused = search_contents(dir.path(), query).unwrap_err();
        assert_eq!(pattern_error(&refused), Some(PatternError::TooCostly));
        let error = |stderr: &str| Error::Git {
            command: "grep".into(),
            status: Some(128),
            stderr: stderr.into(),
        };
        let none = "fatal: cannot use Perl-compatible regexes when not compiled with USE_LIBPCRE";
        assert_eq!(pattern_error(&error(none)), Some(PatternError::Unsupported));
        assert_eq!(pattern_error(&error("fatal: not a git repository")), None);
    }

    #[test]
    fn a_match_cut_inside_a_character_is_widened_to_it() {
        // What a git without a UTF-8 locale marks for `t.` on "été".
        let line = b"a\x001\x00\xc3\xa9\x1b[31mt\xc3\x1b[m\xa9\n";
        let found = parse(line, text("x"), true);
        let hit = &found.matches[0];
        assert_eq!(hit.text, "été");
        assert_eq!(&hit.text[hit.marks[0].clone()], "té");
    }

    #[test]
    fn what_was_found_is_kept_when_time_is_up() {
        let dir = folder(&[("a.txt", "needle\n")]);
        let found = search_within(dir.path(), text("needle"), Duration::ZERO).unwrap();
        assert!(found.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn the_time_limit_covers_the_whole_search() {
        let dir = folder(&[("a.txt", "needle\n")]);
        Git::new(dir.path(), ["init", "-q"]).run().unwrap();
        // Git reads the excludes file to list untracked files; reading this never ends.
        let fifo = dir.path().join(".git/never");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        Git::new(
            dir.path(),
            ["config", "core.excludesFile", fifo.to_str().unwrap()],
        )
        .run()
        .unwrap();
        let started = std::time::Instant::now();
        let found = search_within(dir.path(), text("needle"), Duration::from_millis(500)).unwrap();
        assert!(found.truncated);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn whole_words_stay_whole_when_time_runs_out() {
        let dense = "caf;".repeat(1_750_000);
        let dir = folder(&[("dense.js", &dense), ("z.txt", "café\ncaf\n")]);
        let query = ContentQuery {
            whole_word: true,
            ..text("caf")
        };
        let lines: Vec<_> = search_contents(dir.path(), query)
            .unwrap()
            .matches
            .into_iter()
            .filter(|hit| hit.path == "z.txt")
            .map(|hit| hit.line)
            .collect();
        assert_eq!(lines, [2]);
    }

    #[test]
    fn a_line_git_was_stopped_in_ends_on_a_whole_character() {
        // Git cut a coloured line inside a match of bytes, and a plain one inside a letter.
        let coloured = parse(b"a\x001\x00x\x1b[31mt\xc3\x1b[m", text("t"), true);
        assert_eq!(coloured.matches[0].text, "xt");
        let plain = parse(b"a\x001\x00x\xc3", text("x"), false);
        assert_eq!(plain.matches[0].text, "x");
    }
}
