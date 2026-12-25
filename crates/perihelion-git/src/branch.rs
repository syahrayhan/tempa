//! Branch name helpers, plus listing, checkout and creation of branches.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::git::{Git, absolute};
use crate::{Error, Result};

/// Maximum length of a sanitized branch name.
const MAX_BRANCH_LEN: usize = 48;

/// Turns a free-form title into a safe branch name.
///
/// The result is lowercase ASCII made of `a-z`, `0-9` and single dashes, at most 48 characters,
/// never empty (falls back to `task`) and always valid per `git check-ref-format --branch`.
/// Every other character, including slashes and non-ASCII letters, acts as a separator.
pub fn sanitize_branch_name(title: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    out.truncate(MAX_BRANCH_LEN);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("task");
    }
    out
}

/// Returns true for branches the app should warn about before committing (`main`, `master`,
/// `trunk`). A leading `refs/heads/` is ignored.
pub fn is_protected_branch(name: &str) -> bool {
    let name = name.strip_prefix("refs/heads/").unwrap_or(name);
    matches!(name, "main" | "master" | "trunk")
}

/// One branch, local or remote-tracking, as shown in a branch picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    /// Local branches: the plain name (`feature/x`). Remote ones: `origin/<name>`.
    pub name: String,
    /// True for the branch `HEAD` points at.
    pub is_current: bool,
    /// True for `refs/remotes/origin/*` branches that have no local branch of the same name.
    pub is_remote: bool,
    /// Short name of the configured upstream (`origin/feature/x`), local branches only.
    pub upstream: Option<String>,
    /// Commits on the local branch that its upstream lacks.
    pub ahead: u32,
    /// Commits on the upstream that the local branch lacks.
    pub behind: u32,
}

/// Lists local branches and `origin` remote-tracking branches (without `origin/HEAD`).
///
/// A remote branch is omitted when a local branch with the same short name exists.
pub fn list_branches(dir: &Path) -> Result<Vec<BranchInfo>> {
    let dir = absolute(dir)?;
    let out = Git::new(
        &dir,
        [
            "for-each-ref",
            "--format=%(refname)%00%(HEAD)%00%(upstream:short)%00%(upstream)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .run()?;
    let text = out.raw_text();
    let mut locals = Vec::new();
    let mut remotes = Vec::new();
    for line in text.lines() {
        let mut f = line.split('\0');
        let (Some(refname), Some(head), Some(up_short), Some(up_full)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return Err(Error::Parse(format!("for-each-ref line: {line:?}")));
        };
        if let Some(name) = refname.strip_prefix("refs/heads/") {
            let (ahead, behind) = if up_full.is_empty() {
                (0, 0)
            } else {
                ahead_behind(&dir, refname, up_full)
            };
            locals.push(BranchInfo {
                name: name.to_string(),
                is_current: head == "*",
                is_remote: false,
                upstream: (!up_short.is_empty()).then(|| up_short.to_string()),
                ahead,
                behind,
            });
        } else if let Some(name) = refname.strip_prefix("refs/remotes/origin/")
            && name != "HEAD"
        {
            remotes.push(name.to_string());
        }
    }
    for name in remotes {
        if locals.iter().any(|b| b.name == name) {
            continue;
        }
        locals.push(BranchInfo {
            name: format!("origin/{name}"),
            is_current: false,
            is_remote: true,
            upstream: None,
            ahead: 0,
            behind: 0,
        });
    }
    Ok(locals)
}

/// The names a branch can be compared with: every local branch and every remote-tracking one
/// (as `origin/main`), the newest commit first. Quicker than [`list_branches`], which also
/// counts how far each branch is from its upstream.
pub fn comparison_refs(dir: &Path) -> Result<Vec<String>> {
    let out = Git::new(
        &absolute(dir)?,
        [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .run()?;
    Ok(out
        .raw_text()
        .lines()
        .filter_map(|line| {
            line.strip_prefix("refs/heads/").or_else(|| {
                line.strip_prefix("refs/remotes/")
                    .filter(|name| !name.ends_with("/HEAD"))
            })
        })
        .map(str::to_owned)
        .collect())
}

/// `(ahead, behind)` of `local` against `upstream`; `(0, 0)` when git cannot tell (for example
/// the upstream branch was deleted).
fn ahead_behind(dir: &Path, local: &str, upstream: &str) -> (u32, u32) {
    let range = format!("{local}...{upstream}");
    let Ok(out) = Git::new(dir, ["rev-list", "--left-right", "--count"])
        .arg(range)
        .run()
    else {
        return (0, 0);
    };
    let text = out.text();
    let mut it = text.split_whitespace().map(|n| n.parse::<u32>());
    match (it.next(), it.next()) {
        (Some(Ok(a)), Some(Ok(b))) => (a, b),
        _ => (0, 0),
    }
}

/// Rejects empty values and values git would parse as an option.
pub(crate) fn check_ref_arg(value: &str, what: &str) -> Result<()> {
    if value.trim().is_empty() || value.starts_with('-') || value.contains('\0') {
        return Err(Error::InvalidInput(format!("invalid {what}: {value:?}")));
    }
    Ok(())
}

fn ref_exists(dir: &Path, full_ref: &str) -> Result<bool> {
    Ok(Git::new(dir, ["show-ref", "--verify", "--quiet"])
        .arg(full_ref)
        .allow_exit(1)
        .run()?
        .code
        == 0)
}

/// Switches to an existing branch.
///
/// Accepts a local name, `origin/<name>` or a bare name that only exists on `origin`; the
/// latter two create a local tracking branch (or reuse the local one that already exists).
///
/// # Errors
/// [`Error::InvalidInput`] for an empty name or one starting with `-`; [`Error::Git`] when
/// git refuses (unknown branch, conflicting local changes).
pub fn checkout_branch(dir: &Path, name: &str) -> Result<()> {
    check_ref_arg(name, "branch name")?;
    let dir = absolute(dir)?;
    let mut track: Option<String> = None;
    let mut target = name.to_string();
    if !ref_exists(&dir, &format!("refs/heads/{name}"))? {
        if let Some(short) = name.strip_prefix("origin/") {
            if ref_exists(&dir, &format!("refs/remotes/{name}"))? {
                if ref_exists(&dir, &format!("refs/heads/{short}"))? {
                    target = short.to_string();
                } else {
                    track = Some(name.to_string());
                }
            }
        } else if ref_exists(&dir, &format!("refs/remotes/origin/{name}"))? {
            track = Some(format!("origin/{name}"));
        }
    }
    match track {
        Some(remote) => Git::new(&dir, ["checkout", "--quiet", "--track"])
            .timeout(crate::git::LONG_TIMEOUT)
            .arg(remote)
            .run()?,
        None => Git::new(&dir, ["checkout", "--quiet"])
            .timeout(crate::git::LONG_TIMEOUT)
            .arg(target)
            .arg("--")
            .run()?,
    };
    Ok(())
}

/// Creates a branch and switches to it (`git checkout -b <name> [<start_point>]`).
///
/// # Errors
/// [`Error::InvalidInput`] for names that are not valid branch names or a bad start point.
pub fn create_branch(dir: &Path, name: &str, start_point: Option<&str>) -> Result<()> {
    check_ref_arg(name, "branch name")?;
    let dir = absolute(dir)?;
    let valid = Git::new(&dir, ["check-ref-format"])
        .arg(format!("refs/heads/{name}"))
        .allow_exit(1)
        .run()?
        .code
        == 0;
    if !valid {
        return Err(Error::InvalidInput(format!(
            "invalid branch name: {name:?}"
        )));
    }
    let mut git = Git::new(&dir, ["checkout", "--quiet", "-b"])
        .timeout(crate::git::LONG_TIMEOUT)
        .arg(name);
    if let Some(start) = start_point {
        check_ref_arg(start, "start point")?;
        git = git.arg(start);
    }
    git.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_basic_and_edge_cases() {
        assert_eq!(
            sanitize_branch_name("Fix the Login Bug!"),
            "fix-the-login-bug"
        );
        assert_eq!(
            sanitize_branch_name("feature/add--thing"),
            "feature-add-thing"
        );
        assert_eq!(
            sanitize_branch_name("  --Leading and trailing--  "),
            "leading-and-trailing"
        );
        assert_eq!(sanitize_branch_name("café au lait ☕"), "caf-au-lait");
        assert_eq!(sanitize_branch_name("日本語"), "task");
        assert_eq!(sanitize_branch_name(""), "task");
        assert_eq!(sanitize_branch_name("///"), "task");
        assert_eq!(sanitize_branch_name("a.lock"), "a-lock");
        assert_eq!(sanitize_branch_name("..hidden"), "hidden");
        assert_eq!(sanitize_branch_name("snake_case_name"), "snake-case-name");
    }

    #[test]
    fn sanitize_truncates_without_trailing_dash() {
        let long = "word ".repeat(40);
        let s = sanitize_branch_name(&long);
        assert!(s.len() <= 48);
        assert!(!s.ends_with('-') && !s.starts_with('-'));
        // A dash exactly at the cut position must be trimmed.
        let title = format!("{} tail", "a".repeat(47));
        let s = sanitize_branch_name(&title);
        assert_eq!(s, "a".repeat(47));
    }

    #[test]
    fn protected_branches() {
        assert!(is_protected_branch("main"));
        assert!(is_protected_branch("master"));
        assert!(is_protected_branch("trunk"));
        assert!(is_protected_branch("refs/heads/main"));
        assert!(!is_protected_branch("feature/main"));
        assert!(!is_protected_branch("Main"));
        assert!(!is_protected_branch(""));
    }
}
