//! Recognize analyzer records in the existing bounded check output. Unknown output
//! stays plain text; parsing a record never opens a file or runs another command.
use std::path::{Component, Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Warning => "Warning",
            Self::Info => "Info",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CheckProblem {
    pub severity: Severity,
    /// Relative to the checkout in which the command ran.
    pub path: String,
    /// Analyzer coordinates are one-based, with columns in UTF-16 code units.
    pub line: u32,
    pub column: u32,
    pub code: String,
    pub message: String,
}

pub(super) fn parse(output: &str, root: &Path) -> Vec<CheckProblem> {
    let mut seen = std::collections::HashSet::new();
    let canonical = root.canonicalize().ok();
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let mut problem = if ["ERROR|", "WARNING|", "INFO|"]
                .iter()
                .any(|prefix| line.starts_with(prefix))
            {
                machine(line)?
            } else {
                flutter(line)?
            };
            let path = Path::new(&problem.path);
            let path = if path.is_absolute() {
                path.strip_prefix(root)
                    .ok()
                    .or_else(|| path.strip_prefix(canonical.as_ref()?).ok())?
            } else {
                path.strip_prefix(".").unwrap_or(path)
            };
            if path.as_os_str().is_empty()
                || !path
                    .components()
                    .all(|c| matches!(c, Component::Normal(s) if !s.eq_ignore_ascii_case(".git")))
            {
                return None;
            }
            problem.path = path.to_str()?.to_owned();
            (problem.line > 0
                && problem.column > 0
                && !problem.code.is_empty()
                && !problem.message.is_empty()
                && seen.insert(problem.clone()))
            .then_some(problem)
        })
        .collect()
}

fn severity(text: &str) -> Option<Severity> {
    match text {
        "ERROR" | "error" => Some(Severity::Error),
        "WARNING" | "warning" => Some(Severity::Warning),
        "INFO" | "info" => Some(Severity::Info),
        _ => None,
    }
}

/// Dart's machine format escapes literal pipes and backslashes.
fn machine(line: &str) -> Option<CheckProblem> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '|' if fields.len() == 8 => return None,
            '|' => fields.push(String::new()),
            '\\' => fields.last_mut()?.push(chars.next()?),
            c => fields.last_mut()?.push(c),
        }
    }
    let [level, _kind, code, path, line, column, length, message]: [String; 8] =
        fields.try_into().ok()?;
    length.parse::<u32>().ok()?;
    Some(CheckProblem {
        severity: severity(&level)?,
        path,
        line: line.parse().ok()?,
        column: column.parse().ok()?,
        code,
        message,
    })
}

/// Flutter's non-interactive, uncolored analyzer output; split from the right
/// so separators in the human-readable message are preserved.
fn flutter(line: &str) -> Option<CheckProblem> {
    let separator = if line.contains(" • ") {
        " • "
    } else {
        " - "
    };
    let (level, rest) = line.split_once(separator)?;
    let (rest, code) = rest.rsplit_once(separator)?;
    let (message, loc) = rest.rsplit_once(separator)?;
    let (loc, column) = loc.rsplit_once(':')?;
    let (path, line) = loc.rsplit_once(':')?;
    Some(CheckProblem {
        severity: severity(level)?,
        path: path.to_owned(),
        line: line.parse().ok()?,
        column: column.parse().ok()?,
        code: code.to_owned(),
        message: message.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn machine_and_flutter_keep_only_navigable_worktree_locations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let machine = format!(
            r"ERROR|COMPILE_TIME_ERROR|NAME|{}/lib/a\|b.dart|12|3|4|x\|y\\z",
            root.display()
        );
        let output = format!(
            "{machine}\n{machine}\n warning • a • b • ./lib/b.dart:3:4 • another\ninfo - note - lib/x.dart:1:2 - lint\nerror • outside • /outside.dart:1:2 • x\nerror • nope • ../b.dart:1:2 • x\nerror • nope • .git/config:1:2 • x\nerror • nope • x:0:2 • x\nERROR|BAD|FEW\n99 issues!"
        );
        let p = parse(&output, root);
        assert_eq!(p.len(), 3);
        assert_eq!(
            (&*p[0].path, p[0].line, p[0].column, &*p[0].message),
            ("lib/a|b.dart", 12, 3, r"x|y\z")
        );
        assert_eq!(p[1].severity, Severity::Warning);
        assert_eq!(p[1].message, "a • b");
        assert_eq!(p[1].path, "lib/b.dart");
        assert_eq!(p[2].severity, Severity::Info);
    }
}
