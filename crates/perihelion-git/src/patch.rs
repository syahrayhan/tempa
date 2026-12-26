//! Unified-diff parsing and hunk-level revert.

use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::changes::{ChangeKind, FileChange, diff_file_bytes};
use crate::git::Git;
use crate::repo::Repo;
use crate::{Error, Result};

/// The role of a line inside a hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// An unchanged line (leading space).
    Context,
    /// An added line (leading `+`).
    Add,
    /// A removed line (leading `-`).
    Remove,
}

/// One line of a hunk, without its leading `' '`, `+` or `-`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// Context, add or remove.
    pub kind: DiffLineKind,
    /// Line content without the marker and without the line terminator.
    pub text: String,
}

/// One `@@ ... @@` hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// The complete header line, for example `@@ -1,3 +1,4 @@ fn main()`.
    pub header: String,
    /// First line of the hunk in the old file.
    pub old_start: u32,
    /// Number of old-file lines covered.
    pub old_lines: u32,
    /// First line of the hunk in the new file.
    pub new_start: u32,
    /// Number of new-file lines covered.
    pub new_lines: u32,
    /// The hunk body, without its `\ No newline at end of file` markers.
    pub lines: Vec<DiffLine>,
    /// Which of `lines` are followed by a `\ No newline at end of file` marker.
    pub unterminated: Vec<usize>,
}

/// All hunks of one file in a patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePatch {
    /// New path (the old path for deletions).
    pub path: String,
    /// The previous path when the file was renamed.
    pub old_path: Option<String>,
    /// Hunks in patch order. Empty for binary files and pure renames or mode changes.
    pub hunks: Vec<Hunk>,
}

/// Parses a unified diff in `git diff` format into per-file hunks.
///
/// Text before the first `diff --git` line is ignored. Hunk bodies are read by their declared
/// line counts, so content lines that look like headers cannot confuse the parser.
pub fn parse_patch(patch: &str) -> Vec<FilePatch> {
    parse_raw(patch).into_iter().map(|f| f.file).collect()
}

/// A patch with only the lines `start` to `end` of one file of `section` and `context` lines
/// around them, numbered as in `section`. `old_side` says the numbers are of the old version.
/// `None` when no hunk has those lines.
pub fn excerpt_patch(
    section: &str,
    old_side: bool,
    start: u32,
    end: u32,
    context: usize,
) -> Option<String> {
    let header = &section[..=section.find("\n@@ ")?];
    let file = parse_patch(section).into_iter().next()?;
    file.hunks.iter().find_map(|hunk| {
        // A side with no lines names the line before the hunk.
        let mut old = hunk.old_start + u32::from(hunk.old_lines == 0);
        let mut new = hunk.new_start + u32::from(hunk.new_lines == 0);
        let rows: Vec<(u32, u32, bool)> = hunk
            .lines
            .iter()
            .map(|line| {
                let has_old = line.kind != DiffLineKind::Add;
                let has_new = line.kind != DiffLineKind::Remove;
                let wanted = if old_side { old } else { new };
                let on_side = if old_side { has_old } else { has_new };
                let row = (old, new, on_side && (start..=end).contains(&wanted));
                old += u32::from(has_old);
                new += u32::from(has_new);
                row
            })
            .collect();
        let first = rows.iter().position(|row| row.2)?.saturating_sub(context);
        let last = (rows.iter().rposition(|row| row.2)? + context).min(rows.len() - 1);
        let shown = &hunk.lines[first..=last];
        let count = |other: DiffLineKind| shown.iter().filter(|l| l.kind != other).count() as u32;
        let (old_lines, new_lines) = (count(DiffLineKind::Add), count(DiffLineKind::Remove));
        let (old, new, _) = rows[first];
        let mut patch = format!(
            "{header}@@ -{},{old_lines} +{},{new_lines} @@\n",
            old - u32::from(old_lines == 0),
            new - u32::from(new_lines == 0),
        );
        for (ix, line) in shown.iter().enumerate() {
            patch.push(match line.kind {
                DiffLineKind::Add => '+',
                DiffLineKind::Remove => '-',
                DiffLineKind::Context => ' ',
            });
            patch.push_str(&line.text);
            patch.push('\n');
            if hunk.unterminated.contains(&(first + ix)) {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
        Some(patch)
    })
}

/// A parsed file plus where its lines are in the patch, to rebuild single-hunk patches.
struct RawFile {
    file: FilePatch,
    /// Header lines from `diff --git` up to the first hunk.
    header: Range<usize>,
    /// The lines of each hunk (header line, body, `\` markers).
    hunk_text: Vec<Range<usize>>,
}

fn parse_raw(patch: &str) -> Vec<RawFile> {
    let mut lines: Vec<&str> = patch.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let mut files = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(rest) = lines[i].strip_prefix("diff --git ") else {
            i += 1;
            continue;
        };
        let mut path = parse_git_header(rest).unwrap_or_default();
        let header = i;
        i += 1;
        let (mut rename_from, mut rename_to, mut minus, mut plus) = (None, None, None, None);
        while i < lines.len()
            && !lines[i].starts_with("@@ ")
            && !lines[i].starts_with("diff --git ")
        {
            let l = lines[i];
            if let Some(v) = l.strip_prefix("rename from ") {
                rename_from = Some(unquote(v));
            } else if let Some(v) = l.strip_prefix("rename to ") {
                rename_to = Some(unquote(v));
            } else if let Some(v) = l.strip_prefix("--- ") {
                minus = header_path(v, "a/");
            } else if let Some(v) = l.strip_prefix("+++ ") {
                plus = header_path(v, "b/");
            }
            i += 1;
        }
        let header = header..i;
        let mut old_path = None;
        if let Some(to) = rename_to {
            path = to;
            old_path = rename_from;
        } else if let Some(p) = plus.or(minus) {
            path = p;
        }

        let mut hunks = Vec::new();
        let mut hunk_text = Vec::new();
        while i < lines.len() && lines[i].starts_with("@@ ") {
            let Some((os, ol, ns, nl)) = parse_hunk_header(lines[i]) else {
                i += 1;
                continue;
            };
            let start = i;
            let mut hunk = Hunk {
                header: lines[i].to_string(),
                old_start: os,
                old_lines: ol,
                new_start: ns,
                new_lines: nl,
                lines: Vec::new(),
                unterminated: Vec::new(),
            };
            i += 1;
            let (mut old_rem, mut new_rem) = (ol, nl);
            while i < lines.len() && (old_rem > 0 || new_rem > 0) {
                let l = lines[i];
                match l.as_bytes().first() {
                    Some(b' ') | None => {
                        hunk.lines
                            .push(line(DiffLineKind::Context, l.get(1..).unwrap_or("")));
                        old_rem = old_rem.saturating_sub(1);
                        new_rem = new_rem.saturating_sub(1);
                    }
                    Some(b'-') => {
                        hunk.lines.push(line(DiffLineKind::Remove, &l[1..]));
                        old_rem = old_rem.saturating_sub(1);
                    }
                    Some(b'+') => {
                        hunk.lines.push(line(DiffLineKind::Add, &l[1..]));
                        new_rem = new_rem.saturating_sub(1);
                    }
                    Some(b'\\') => hunk.unterminated.push(hunk.lines.len()),
                    Some(_) => break,
                }
                i += 1;
            }
            while i < lines.len() && lines[i].starts_with('\\') {
                hunk.unterminated.push(hunk.lines.len());
                i += 1;
            }
            hunk_text.push(start..i);
            hunks.push(hunk);
        }
        files.push(RawFile {
            file: FilePatch {
                path,
                old_path,
                hunks,
            },
            header,
            hunk_text,
        });
    }
    files
}

fn line(kind: DiffLineKind, text: &str) -> DiffLine {
    DiffLine {
        kind,
        text: text.to_string(),
    }
}

/// Parses `@@ -a[,b] +c[,d] @@ ...` into `(a, b, c, d)`; omitted counts default to 1.
fn parse_hunk_header(header: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = header.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |s: &str| -> Option<(u32, u32)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (os, ol) = range(old)?;
    let (ns, nl) = range(new)?;
    Some((os, ol, ns, nl))
}

/// Best-effort path from `diff --git a/X b/X` (rename lines and `---`/`+++` override it later).
fn parse_git_header(rest: &str) -> Option<String> {
    if rest.starts_with('"') {
        let (_a, tail) = take_quoted(rest)?;
        let tail = tail.strip_prefix(' ')?;
        let b = if tail.starts_with('"') {
            take_quoted(tail)?.0
        } else {
            tail.to_string()
        };
        return Some(b.strip_prefix("b/").unwrap_or(&b).to_string());
    }
    // `a/X b/X` has length 2*len(X) + 5 when both names are equal.
    let n = rest.len();
    if n >= 5 && (n - 5).is_multiple_of(2) {
        let l = (n - 5) / 2;
        let a = rest.get(2..2 + l)?;
        let b = rest.get(n - l..)?;
        if rest.starts_with("a/") && rest.get(2 + l..5 + l) == Some(" b/") && a == b {
            return Some(b.to_string());
        }
    }
    let (_, b) = rest.split_once(" b/")?;
    Some(b.to_string())
}

/// Path of a `---`/`+++` line, or `None` for `/dev/null`.
fn header_path(value: &str, prefix: &str) -> Option<String> {
    let value = value.trim_end_matches('\t');
    if value == "/dev/null" {
        return None;
    }
    let p = unquote(value);
    Some(p.strip_prefix(prefix).map_or(p.clone(), str::to_string))
}

/// Splits a leading C-style quoted token off `s`, returning the decoded text and the rest.
fn take_quoted(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some((unquote(&s[..=i]), &s[i + 1..])),
            _ => i += 1,
        }
    }
    None
}

/// Decodes a git C-style quoted path (`"a\tb"`, octal escapes); other input is returned as is.
fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return s.to_string();
    };
    let b = inner.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1;
            match b[i] {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'a' => out.push(7),
                b'b' => out.push(8),
                b'f' => out.push(12),
                b'v' => out.push(11),
                b'"' => out.push(b'"'),
                b'\\' => out.push(b'\\'),
                b'0'..=b'7' => {
                    let mut v = 0u32;
                    let mut digits = 0;
                    while digits < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                        v = v * 8 + u32::from(b[i] - b'0');
                        i += 1;
                        digits += 1;
                    }
                    out.push((v & 0xff) as u8);
                    continue;
                }
                other => {
                    out.push(b'\\');
                    out.push(other);
                }
            }
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reverts one hunk of the current work-tree diff of `path` (relative to `HEAD`).
///
/// The hunk is taken from [`diff_file`] and reverse-applied to the work tree with
/// `git apply -R` fed on stdin; other hunks and the index are left alone. Hunk indices follow
/// the order of [`parse_patch`] for that diff, so re-fetch the diff after every revert.
///
/// `seen` is the hunk as the user saw it. A hunk that differs is left alone: the file changed
/// since, or it was renamed, where [`diff_file`] shows one whole new file.
///
/// # Errors
/// [`Error::HunkNotFound`] for an unknown index, another hunk than `seen` or an
/// unchanged/binary file;
/// [`Error::HunkNotUtf8`] when `seen` is given and the hunk adds bytes that are not UTF-8;
/// [`Error::Git`] when the hunk no longer applies.
pub fn revert_hunk(
    worktree: &Path,
    path: &str,
    hunk_index: usize,
    seen: Option<&Hunk>,
) -> Result<()> {
    let root = Repo::discover(worktree)?.root().to_path_buf();
    let patch = diff_file_bytes(&root, path)?;
    let files = parse_raw(&String::from_utf8_lossy(&patch));
    let not_found = || Error::HunkNotFound {
        path: path.to_string(),
        index: hunk_index,
    };
    let file = files
        .iter()
        .find(|f| f.file.path == path)
        .or(files.first())
        .ok_or_else(not_found)?;
    let hunk = file
        .hunk_text
        .get(hunk_index)
        .cloned()
        .ok_or_else(not_found)?;
    if seen.is_some_and(|seen| file.file.hunks.get(hunk_index) != Some(seen)) {
        return Err(not_found());
    }

    // From the bytes git wrote: a line that is not UTF-8 goes back as it was. Reading it
    // lossily keeps every line break, so the line numbers are the same.
    let lines: Vec<&[u8]> = patch.split(|byte| *byte == b'\n').collect();
    // shortcut: `seen` is text, where all bytes that are not UTF-8 look alike, so an edit
    // among them would be lost. Keep the raw bytes in `Hunk` to revert these too.
    // The mark that stands for them counts too: `seen` may have had such bytes in its place.
    let unreadable = |line: &&[u8]| {
        line.starts_with(b"+")
            && String::from_utf8_lossy(line).contains(char::REPLACEMENT_CHARACTER)
    };
    if seen.is_some() && lines[hunk.clone()].iter().any(unreadable) {
        return Err(Error::HunkNotUtf8);
    }
    let mut payload = Vec::new();
    for line in lines[file.header.clone()].iter().chain(&lines[hunk]) {
        payload.extend_from_slice(line);
        payload.push(b'\n');
    }
    Git::new(&root, ["apply", "-R", "--whitespace=nowarn", "-"])
        .stdin(payload)
        .run()?;
    Ok(())
}

/// `patch` with changes of whitespace alone shown as unchanged: at the start and end of each
/// run of replaced lines, a pair that differs only in whitespace becomes one context line. The
/// line numbers of both files stay as they were.
pub fn without_whitespace_changes(patch: &str) -> String {
    fn bare(line: &str) -> String {
        line[1..].split_whitespace().collect()
    }
    fn flush(out: &mut String, removed: &mut Vec<&str>, added: &mut Vec<&str>) {
        let pairs = removed.len().min(added.len());
        let head = (0..pairs)
            .take_while(|&i| bare(removed[i]) == bare(added[i]))
            .count();
        let tail = (0..pairs - head)
            .take_while(|&i| {
                bare(removed[removed.len() - 1 - i]) == bare(added[added.len() - 1 - i])
            })
            .count();
        let same = |out: &mut String, line: &str| {
            out.push(' ');
            out.push_str(&line[1..]);
        };
        added[..head].iter().for_each(|line| same(out, line));
        out.extend(removed[head..removed.len() - tail].iter().copied());
        out.extend(added[head..added.len() - tail].iter().copied());
        added[added.len() - tail..]
            .iter()
            .for_each(|line| same(out, line));
        removed.clear();
        added.clear();
    }

    // A run with a line that has no newline is left as it is.
    let mut out = String::with_capacity(patch.len());
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    let mut in_hunk = false;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            flush(&mut out, &mut removed, &mut added);
            in_hunk = true;
            out.push_str(line);
            continue;
        }
        if in_hunk && line.starts_with('-') && line.ends_with('\n') && added.is_empty() {
            removed.push(line);
        } else if in_hunk && line.starts_with('+') && line.ends_with('\n') {
            added.push(line);
        } else if line.starts_with('\\') {
            out.extend(removed.drain(..));
            out.extend(added.drain(..));
            out.push_str(line);
        } else {
            flush(&mut out, &mut removed, &mut added);
            out.push_str(line);
        }
    }
    flush(&mut out, &mut removed, &mut added);
    out
}

/// Cuts a multi-file patch into one text per `diff --git` section. Hunk lines start with a
/// space, `+`, `-` or `\`, so a line starting with `diff --git ` is always a file header.
pub fn split_patch_sections(patch: &str) -> Vec<String> {
    let mut sections: Vec<String> = Vec::new();
    for line in patch.split_inclusive('\n') {
        match sections.last_mut() {
            Some(last) if !line.starts_with("diff --git ") => last.push_str(line),
            _ if line.starts_with("diff --git ") => sections.push(line.to_string()),
            _ => {}
        }
    }
    sections
}

/// `name` as the one folder [`prefix_patch`] puts in front, quoted names included.
pub fn prefix_of(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '/' | '\\' | '"' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect()
}

/// `patch` with every file named under the folder `prefix`, so that the patches of
/// several repositories can be shown as one. Hunk lines stay as they are.
pub fn prefix_patch(patch: &str, prefix: &str) -> String {
    let prefix = prefix_of(prefix);
    // `value` is a path that starts with `side` (`a/`, `b/` or nothing), maybe quoted.
    let named = |value: &str, side: &str| {
        let (quote, rest) = match value.strip_prefix('"') {
            Some(rest) => ("\"", rest),
            None => ("", value),
        };
        match rest.strip_prefix(side) {
            Some(path) => format!("{quote}{side}{prefix}/{path}"),
            None => value.to_owned(),
        }
    };
    let mut out = String::with_capacity(patch.len());
    let mut in_hunk = false;
    for line in patch.split_inclusive('\n') {
        let text = line.trim_end_matches('\n');
        let end = &line[text.len()..];
        if let Some(rest) = text.strip_prefix("diff --git ") {
            in_hunk = false;
            let (from, to) = header_sides(rest);
            out.push_str(&format!(
                "diff --git {} {}{end}",
                named(from, "a/"),
                named(to, "b/")
            ));
            continue;
        }
        in_hunk |= text.starts_with("@@ ");
        // The header lines that name a file, and what each name starts with.
        let header = [
            ("--- ", "a/"),
            ("+++ ", "b/"),
            ("rename from ", ""),
            ("rename to ", ""),
            ("copy from ", ""),
            ("copy to ", ""),
        ]
        .into_iter()
        .filter(|_| !in_hunk)
        .find_map(|(key, side)| Some((key, side, text.strip_prefix(key)?)));
        match header {
            Some((key, side, path)) => {
                out.push_str(&format!("{key}{}{end}", named(path, side)));
            }
            None => out.push_str(line),
        }
    }
    out
}

/// The two names of a `diff --git` line. Git quotes odd characters but not spaces, so
/// equal names are told apart by their length.
fn header_sides(rest: &str) -> (&str, &str) {
    if rest.starts_with('"')
        && let Some((_, tail)) = take_quoted(rest)
    {
        let from = &rest[..rest.len() - tail.len()];
        return (from, tail.strip_prefix(' ').unwrap_or(tail));
    }
    let middle = rest.len().saturating_sub(1) / 2;
    let same = rest.get(2..middle) == rest.get(middle + 3..)
        && rest.get(middle..middle + 3) == Some(" b/");
    let at = match same {
        true => Some(middle),
        false => rest.find(" \"b/").or_else(|| rest.rfind(" b/")),
    };
    at.map_or((rest, ""), |at| (&rest[..at], &rest[at + 1..]))
}

/// The file list of a patch.
pub fn changes_from_patch(patch: &str) -> Vec<FileChange> {
    let mut changes = Vec::new();
    for section in split_patch_sections(patch) {
        let Some(file) = parse_patch(&section).into_iter().next() else {
            continue;
        };
        let (mut additions, mut deletions) = (0, 0);
        for line in file.hunks.iter().flat_map(|hunk| &hunk.lines) {
            match line.kind {
                DiffLineKind::Add => additions += 1,
                DiffLineKind::Remove => deletions += 1,
                _ => {}
            }
        }
        let binary = file.hunks.is_empty()
            && (section.contains("\nBinary files ") || section.contains("\nGIT binary patch"));
        let kind = if section.contains("\nnew file mode") {
            ChangeKind::Added
        } else if section.contains("\ndeleted file mode") {
            ChangeKind::Deleted
        } else if file.old_path.is_some() {
            ChangeKind::Renamed
        } else {
            ChangeKind::Modified
        };
        changes.push(FileChange {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            kind,
            additions,
            deletions,
            binary,
        });
    }
    changes
}

/// Whether `path` looks like a test or spec file.
pub fn is_test_path(path: &str) -> bool {
    let mut segments = path.split('/');
    let name = segments.next_back().unwrap_or("");
    if segments.any(|dir| {
        matches!(
            dir.to_lowercase().as_str(),
            "test" | "tests" | "spec" | "specs" | "__tests__"
        )
    }) {
        return true;
    }
    let lower = name.to_lowercase();
    let stem = name.split('.').next().unwrap_or(name);
    ["_test.", ".test.", "_spec.", ".spec."]
        .iter()
        .any(|marker| lower.contains(marker))
        || lower.starts_with("test_")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 111..222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,4 @@ fn first()
 a
-b
+B
 c
 d
@@ -20,3 +20,4 @@ fn second()
 x
+y
 z
 w
\\ No newline at end of file
diff --git a/old name.txt b/new name.txt
similarity index 90%
rename from old name.txt
rename to new name.txt
index 333..444 100644
--- a/old name.txt
+++ b/new name.txt
@@ -1 +1 @@
--- dashes
+++ plus
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 555..000
--- a/gone.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-one
-two
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
";

    #[test]
    fn parses_multi_file_patch() {
        let files = parse_patch(PATCH);
        assert_eq!(files.len(), 4);

        let lib = &files[0];
        assert_eq!(lib.path, "src/lib.rs");
        assert_eq!(lib.hunks.len(), 2);
        let h0 = &lib.hunks[0];
        assert_eq!(h0.header, "@@ -1,4 +1,4 @@ fn first()");
        assert_eq!(
            (h0.old_start, h0.old_lines, h0.new_start, h0.new_lines),
            (1, 4, 1, 4)
        );
        assert_eq!(h0.lines.len(), 5);
        assert_eq!(h0.lines[1], line(DiffLineKind::Remove, "b"));
        assert_eq!(h0.lines[2], line(DiffLineKind::Add, "B"));
        let h1 = &lib.hunks[1];
        assert_eq!(
            (h1.old_start, h1.old_lines, h1.new_start, h1.new_lines),
            (20, 3, 20, 4)
        );
        assert_eq!(h1.lines.len(), 4);

        let renamed = &files[1];
        assert_eq!(renamed.path, "new name.txt");
        assert_eq!(renamed.old_path.as_deref(), Some("old name.txt"));
        // Content lines that look like file headers stay inside the hunk.
        assert_eq!(
            renamed.hunks[0].lines[0],
            line(DiffLineKind::Remove, "-- dashes")
        );
        assert_eq!(
            renamed.hunks[0].lines[1],
            line(DiffLineKind::Add, "++ plus")
        );

        assert_eq!(files[2].path, "gone.txt");
        assert_eq!(files[2].hunks[0].new_lines, 0);
        assert_eq!(files[3].path, "img.png");
        assert!(files[3].hunks.is_empty());
    }

    #[test]
    fn round_trips_hunks_to_text() {
        let files = parse_patch(PATCH);
        let mut rebuilt = String::new();
        for h in &files[0].hunks {
            rebuilt.push_str(&h.header);
            rebuilt.push('\n');
            for l in &h.lines {
                rebuilt.push(match l.kind {
                    DiffLineKind::Context => ' ',
                    DiffLineKind::Add => '+',
                    DiffLineKind::Remove => '-',
                });
                rebuilt.push_str(&l.text);
                rebuilt.push('\n');
            }
        }
        let expected: String = PATCH
            .lines()
            .skip(4)
            .take_while(|l| !l.starts_with("diff --git"))
            .filter(|l| !l.starts_with('\\'))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(rebuilt, expected);
    }

    #[test]
    fn hunk_header_defaults_and_garbage() {
        assert_eq!(parse_hunk_header("@@ -3 +4,2 @@"), Some((3, 1, 4, 2)));
        assert_eq!(parse_hunk_header("@@ -0,0 +1,5 @@ ctx"), Some((0, 0, 1, 5)));
        assert_eq!(parse_hunk_header("@@ nonsense @@"), None);
        assert!(parse_patch("not a patch\n").is_empty());
        assert!(parse_patch("").is_empty());
    }

    #[test]
    fn unquotes_c_style_paths() {
        assert_eq!(unquote("\"a\\tb\""), "a\tb");
        assert_eq!(unquote("\"caf\\303\\251\""), "café");
        assert_eq!(unquote("plain name"), "plain name");
        let p = parse_patch("diff --git \"a/x\\ty\" \"b/x\\ty\"\nnew file mode 100644\n");
        assert_eq!(p[0].path, "x\ty");
    }

    const SINCE_PATCH: &str = "diff --git a/a.txt b/a.txt
index 111..222 100644
--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,2 @@
 keep
-old
+new
diff --git a/b.txt b/b.txt
new file mode 100644
index 0000000..333
--- /dev/null
+++ b/b.txt
@@ -0,0 +1,2 @@
+hello
+world
diff --git a/c.txt b/c.txt
deleted file mode 100644
index 444..0000000
--- a/c.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";

    #[test]
    fn detects_test_paths() {
        for path in [
            "tests/a.rs",
            "crates/x/tests/it.rs",
            "src/foo_test.go",
            "src/foo.test.ts",
            "src/foo.spec.ts",
            "spec/models/user_spec.rb",
            "test_utils.py",
            "app/FooTest.java",
            "src/__tests__/a.js",
        ] {
            assert!(is_test_path(path), "{path}");
        }
        for path in [
            "src/latest.rs",
            "src/inspector.rs",
            "crates/perihelion-desktop/src/review_view.rs",
            "README.md",
            "src/contest/mod.rs",
        ] {
            assert!(!is_test_path(path), "{path}");
        }
    }

    #[test]
    fn splits_a_checkpoint_patch_per_file() {
        let sections = split_patch_sections(SINCE_PATCH);
        assert_eq!(sections.len(), 3);
        assert!(sections[1].starts_with("diff --git a/b.txt"));
        assert_eq!(sections.concat(), SINCE_PATCH);
        assert!(split_patch_sections("").is_empty());
    }

    #[test]
    fn lists_changes_since_a_checkpoint() {
        let changes = changes_from_patch(SINCE_PATCH);
        let summary: Vec<_> = changes
            .iter()
            .map(|c| (c.path.as_str(), c.kind, c.additions, c.deletions))
            .collect();
        assert_eq!(
            summary,
            [
                ("a.txt", ChangeKind::Modified, 1, 1),
                ("b.txt", ChangeKind::Added, 2, 0),
                ("c.txt", ChangeKind::Deleted, 0, 1),
            ]
        );
    }

    #[test]
    fn whitespace_only_pairs_become_context_and_numbers_hold() {
        let patch = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n-  a\n-b\n-c \n\
                     +a\n+B\n+c\n";
        let quiet = without_whitespace_changes(patch);
        assert!(
            quiet.ends_with("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"),
            "{quiet}"
        );
        let lines = &parse_patch(&quiet)[0].hunks[0].lines;
        assert_eq!(lines.len(), 4);
        // Lines that only look like headers stay what they are.
        let dashes = "diff --git a/a b/a\n@@ -1 +1 @@\n--- x\n+++ x\n";
        assert_eq!(without_whitespace_changes(dashes), dashes);
    }

    #[test]
    fn an_excerpt_keeps_the_numbers_of_the_lines_it_cuts_out() {
        let section = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n\
                       @@ -10,5 +10,5 @@ fn a()\n one\n two\n-three\n+THREE\n four\n five\n";
        let cut = excerpt_patch(section, false, 12, 12, 1).unwrap();
        let hunk = &parse_patch(&cut)[0].hunks[0];
        // One line around, the removed line it replaces with it.
        assert_eq!((hunk.old_start, hunk.old_lines), (12, 2));
        assert_eq!((hunk.new_start, hunk.new_lines), (12, 2));
        let texts: Vec<&str> = hunk.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["three", "THREE", "four"]);
        // By the numbers of the old version.
        let old = excerpt_patch(section, true, 12, 12, 0).unwrap();
        assert_eq!(parse_patch(&old)[0].hunks[0].lines.len(), 1);
        assert_eq!(excerpt_patch(section, false, 40, 41, 3), None);
        // A new file has no old lines to number.
        let added = "diff --git a/b b/b\nnew file mode 100644\n--- /dev/null\n+++ b/b\n\
                     @@ -0,0 +1,3 @@\n+x\n+y\n+z\n";
        let cut = excerpt_patch(added, false, 2, 2, 0).unwrap();
        assert!(cut.ends_with("@@ -0,0 +2,1 @@\n+y\n"), "{cut}");
    }

    #[test]
    fn a_patch_is_moved_under_its_repository() {
        let patch = "diff --git a/a b/c.rs b/a b/c.rs\n--- a/a b/c.rs\t\n+++ b/a b/c.rs\t\n\
                     @@ -1 +1 @@\n--- a/x\n+++ b/x\n\
                     diff --git a/old.rs b/new.rs\nrename from old.rs\nrename to new.rs\n\
                     diff --git \"a/t\\tb\" \"b/t\\tb\"\nnew file mode 100644\n--- /dev/null\n\
                     +++ \"b/t\\tb\"\n@@ -0,0 +1 @@\n+hi\n";
        let changes = changes_from_patch(&prefix_patch(patch, "api"));
        let paths: Vec<_> = changes
            .iter()
            .map(|change| (change.path.as_str(), change.old_path.as_deref()))
            .collect();
        assert_eq!(
            paths,
            [
                ("api/a b/c.rs", None),
                ("api/new.rs", Some("api/old.rs")),
                ("api/t\tb", None),
            ]
        );
        assert_eq!((changes[0].additions, changes[0].deletions), (1, 1));
        // A hunk line that looks like a header stays, and a name cannot add folders.
        let moved = prefix_patch(patch, "../x\"y");
        assert!(moved.contains("\n--- a/x\n+++ b/x\n"));
        assert!(moved.starts_with("diff --git a/..-x-y/a b/c.rs b/..-x-y/a b/c.rs\n"));
    }
}
