//! The unified diff of a pull request / merge request, or of one of its commits.

use std::path::Path;

use serde_json::Value;

use crate::git::absolute;
use crate::pr::{PrHost, cli_failed, json_array, opt_str, parse_json, run_cli_raw};
use crate::pr_actions::{check_sha, encode, read_live};
use crate::pr_detail::{RepoId, read_cli};
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrDiff {
    pub patch: String,
    /// The commit this is the diff of: the head of the pull request, or the one asked for.
    pub head: String,
    /// The host left files out.
    pub partial: bool,
}

/// Most files GitLab lists for one commit.
const COMMIT_FILES: usize = 100;

/// Reads a command's output as printed: a diff's trailing spaces are lines.
fn read_patch(dir: &Path, program: &str, args: &[&str], number: u64) -> Result<String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let out = run_cli_raw(dir, program, &args)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code == Some(0) {
        return Ok(out.stdout);
    }
    if out.stderr.contains("404 Not Found") {
        return Err(Error::PrNotFound(number));
    }
    Err(cli_failed(program, &args[..2].join(" "), &out))
}

/// The head commit the host holds right now.
fn head_of(dir: &Path, repo: &RepoId, number: u64) -> Result<String> {
    if repo.host == PrHost::GitHub {
        return Ok(opt_str(&read_live(dir, repo, number)?, "headRefOid"));
    }
    let path = format!("projects/{}/merge_requests/{number}", encode(&repo.path));
    let answer = read_cli(
        dir,
        "glab",
        &["api", "--hostname", &repo.domain, &path],
        number,
    )?;
    Ok(opt_str(&parse_json(&answer)?, "sha"))
}

/// Builds a patch from GitLab's per-file answer. Files whose path would break a patch header are
/// left out and reported as `true`.
fn patch_from_gitlab(files: &[Value]) -> (String, bool) {
    let mut patch = String::new();
    let mut left_out = false;
    for file in files {
        let (old, new) = (opt_str(file, "old_path"), opt_str(file, "new_path"));
        if [&old, &new]
            .iter()
            .any(|p| p.is_empty() || p.chars().any(|c| c.is_control() || c == '"'))
        {
            left_out = true;
            continue;
        }
        let diff = opt_str(file, "diff");
        let flag = |key: &str| file.get(key).and_then(Value::as_bool).unwrap_or(false);
        patch.push_str(&format!("diff --git a/{old} b/{new}\n"));
        if flag("new_file") {
            patch.push_str("new file mode 100644\n");
        } else if flag("deleted_file") {
            patch.push_str("deleted file mode 100644\n");
        } else if flag("renamed_file") {
            patch.push_str(&format!("rename from {old}\nrename to {new}\n"));
        }
        if diff.is_empty() {
            // Too large or binary; a pure rename has no lines either.
            left_out |= !flag("renamed_file");
            continue;
        }
        let from = if flag("new_file") {
            "/dev/null".to_string()
        } else {
            format!("a/{old}")
        };
        let to = if flag("deleted_file") {
            "/dev/null".to_string()
        } else {
            format!("b/{new}")
        };
        patch.push_str(&format!("--- {from}\n+++ {to}\n{diff}"));
        if !diff.ends_with('\n') {
            patch.push('\n');
        }
    }
    (patch, left_out)
}

/// The diff of pull request `number`, or of one of its commits.
///
/// Blocking. The head is read before and after, so the answer names the commit it belongs to.
///
/// # Errors
/// [`Error::PrNotFound`], or [`Error::InvalidInput`] when the CLI is missing or fails, or when
/// the pull request gets new commits while its diff is read.
pub fn pr_diff(
    dir: &Path,
    repository: &RepoId,
    number: u64,
    commit: Option<&str>,
) -> Result<PrDiff> {
    let dir = absolute(dir)?;
    if let Some(sha) = commit {
        check_sha(sha)?;
    }
    let n = number.to_string();
    let domain = repository.domain.as_str();
    let github = match repository.host {
        PrHost::GitHub => true,
        PrHost::GitLab => false,
        _ => {
            return Err(Error::InvalidInput(
                "not a GitHub or GitLab repository".to_string(),
            ));
        }
    };
    if let Some(sha) = commit {
        let (patch, partial) = if github {
            let path = format!("repos/{}/commits/{sha}", repository.path);
            let accept = "Accept: application/vnd.github.diff";
            let args = ["api", "--hostname", domain, &path, "-H", accept];
            (read_patch(&dir, "gh", &args, number)?, false)
        } else {
            let path = format!(
                "projects/{}/repository/commits/{sha}/diff?per_page={COMMIT_FILES}",
                encode(&repository.path)
            );
            let args = ["api", "--hostname", domain, &path];
            let files = json_array(&read_cli(&dir, "glab", &args, number)?)?;
            let (patch, left_out) = patch_from_gitlab(&files);
            (patch, left_out || files.len() == COMMIT_FILES)
        };
        return Ok(PrDiff {
            patch,
            head: sha.to_string(),
            partial,
        });
    }
    let before = head_of(&dir, repository, number)?;
    let patch = if github {
        let slug = format!("{domain}/{}", repository.path);
        let args = ["pr", "diff", &n, "-R", &slug, "--color", "never"];
        read_patch(&dir, "gh", &args, number)?
    } else {
        let url = format!("https://{domain}/{}", repository.path);
        let args = ["mr", "diff", &n, "-R", &url, "--raw", "--color=never"];
        read_patch(&dir, "glab", &args, number)?
    };
    if head_of(&dir, repository, number)? != before {
        return Err(Error::InvalidInput(
            "New commits were pushed while the diff was read.".to_string(),
        ));
    }
    Ok(PrDiff {
        patch,
        head: before,
        partial: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitlab_files_make_a_patch_that_parses() {
        let files = json_array(
            r#"[
              {"old_path":"a.rs","new_path":"a.rs","diff":"@@ -1 +1 @@\n-a\n+b\n"},
              {"old_path":"n.rs","new_path":"n.rs","new_file":true,"diff":"@@ -0,0 +1 @@\n+x"},
              {"old_path":"o.rs","new_path":"p.rs","renamed_file":true,"diff":""},
              {"old_path":"big","new_path":"big","diff":""},
              {"old_path":"x\ny","new_path":"x\ny","diff":"@@ -1 +1 @@\n-a\n+b\n"}
            ]"#,
        )
        .unwrap();
        let (patch, left_out) = patch_from_gitlab(&files);
        assert!(left_out);
        let changes = crate::changes_from_patch(&patch);
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["a.rs", "n.rs", "p.rs", "big"]);
        assert_eq!((changes[1].additions, changes[1].deletions), (1, 0));
        assert_eq!(changes[2].old_path.as_deref(), Some("o.rs"));
    }
}
