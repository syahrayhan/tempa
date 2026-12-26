//! The unified diff of a pull request / merge request, or of one of its commits.

use std::path::Path;

use serde_json::Value;

use crate::git::{NETWORK_TIMEOUT, absolute};
use crate::pr::{
    PrHost, cli_failed, json_array, opt_str, parse_json, run_cli_raw, run_cli_with_timeout,
};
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
    /// Files that are listed without their lines, which the host did not send.
    pub omitted: Vec<OmittedPatch>,
}

/// A changed file GitHub named but gave no patch for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmittedPatch {
    pub path: String,
    pub additions: u32,
    pub deletions: u32,
}

/// Most files GitLab lists for one commit.
const COMMIT_FILES: usize = 100;
/// Most files GitHub lists for one pull request.
const PULL_FILES: usize = 3000;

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

/// One changed file as a host describes it.
#[derive(Default)]
struct Entry {
    old: String,
    new: String,
    diff: String,
    added: bool,
    deleted: bool,
    renamed: bool,
    /// What the host says it holds, to tell when a file changed that came without its lines.
    blob: String,
    /// It changed, but no line of it did: a picture, or its rights.
    textless: bool,
}

/// Builds a patch from per-file answers. Files whose path would break a patch header are left
/// out and reported as `true`; the places in `files` of those without lines are listed.
fn patch_of(files: &[Entry]) -> (String, bool, Vec<usize>) {
    let mut patch = String::new();
    let mut left_out = false;
    let mut bare = Vec::new();
    for (ix, file) in files.iter().enumerate() {
        let Entry { old, new, diff, .. } = file;
        if [old, new]
            .iter()
            .any(|p| p.is_empty() || p.chars().any(|c| c.is_control() || c == '"'))
        {
            left_out = true;
            continue;
        }
        patch.push_str(&format!("diff --git a/{old} b/{new}\n"));
        if file.added {
            patch.push_str("new file mode 100644\n");
        } else if file.deleted {
            patch.push_str("deleted file mode 100644\n");
        } else if file.renamed {
            patch.push_str(&format!("rename from {old}\nrename to {new}\n"));
        }
        if diff.is_empty() {
            if !file.blob.is_empty() && file.blob.chars().all(|c| c.is_ascii_hexdigit()) {
                patch.push_str(&format!("index 0000000..{}\n", file.blob));
            }
            if file.textless {
                patch.push_str(&format!("Binary files a/{old} and b/{new} differ\n"));
            }
            bare.push(ix);
            continue;
        }
        let from = if file.added {
            "/dev/null".to_string()
        } else {
            format!("a/{old}")
        };
        let to = if file.deleted {
            "/dev/null".to_string()
        } else {
            format!("b/{new}")
        };
        patch.push_str(&format!("--- {from}\n+++ {to}\n{diff}"));
        if !diff.ends_with('\n') {
            patch.push('\n');
        }
    }
    (patch, left_out, bare)
}

/// GitLab's per-file answer as a patch, and whether something of it is missing.
fn patch_from_gitlab(files: &[Value]) -> (String, bool) {
    let entries: Vec<Entry> = files
        .iter()
        .map(|file| {
            let flag = |key: &str| file.get(key).and_then(Value::as_bool).unwrap_or(false);
            Entry {
                old: opt_str(file, "old_path"),
                new: opt_str(file, "new_path"),
                diff: opt_str(file, "diff"),
                added: flag("new_file"),
                deleted: flag("deleted_file"),
                renamed: flag("renamed_file"),
                ..Entry::default()
            }
        })
        .collect();
    let (patch, left_out, bare) = patch_of(&entries);
    // Too large or binary; a pure rename has no lines either.
    let missing = bare.iter().any(|&ix| !entries[ix].renamed);
    (patch, left_out || missing)
}

/// What git calls a file without content, with SHA-1 and SHA-256.
const EMPTY_BLOBS: [&str; 2] = [
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
];

/// GitHub's list of a pull request's files as a diff.
fn diff_from_github(files: &[Value]) -> (String, bool, Vec<OmittedPatch>) {
    let count = |file: &Value, key: &str| {
        let count = file.get(key).and_then(Value::as_u64).unwrap_or(0);
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    let entries: Vec<Entry> = files
        .iter()
        .map(|file| {
            let (new, status) = (opt_str(file, "filename"), opt_str(file, "status"));
            let old = Some(opt_str(file, "previous_filename"))
                .filter(|old| !old.is_empty())
                .unwrap_or_else(|| new.clone());
            Entry {
                old,
                new,
                diff: opt_str(file, "patch"),
                added: status == "added",
                deleted: status == "removed",
                renamed: status == "renamed" || status == "copied",
                blob: opt_str(file, "sha"),
                textless: count(file, "changes") == 0
                    && !matches!(opt_str(file, "status").as_str(), "renamed" | "copied")
                    && !EMPTY_BLOBS.contains(&opt_str(file, "sha").as_str()),
            }
        })
        .collect();
    let (patch, left_out, bare) = patch_of(&entries);
    let omitted = bare
        .iter()
        // An empty file, a picture and a pure rename have no lines to leave out.
        .filter(|&&ix| count(&files[ix], "changes") != 0)
        .map(|&ix| OmittedPatch {
            path: entries[ix].new.clone(),
            additions: count(&files[ix], "additions"),
            deletions: count(&files[ix], "deletions"),
        })
        .collect();
    (patch, left_out || files.len() >= PULL_FILES, omitted)
}

/// Reads the files of a pull request page by page, for one too big to diff as a whole.
fn github_files(dir: &Path, repo: &RepoId, number: u64) -> Result<Vec<Value>> {
    let path = format!("repos/{}/pulls/{number}/files?per_page=100", repo.path);
    let args = ["api", "--hostname", &repo.domain, "--paginate", &path].map(String::from);
    let out = run_cli_with_timeout(dir, "gh", &args, NETWORK_TIMEOUT)?
        .ok_or_else(|| Error::InvalidInput("`gh` CLI not found on PATH".to_string()))?;
    if out.code != Some(0) {
        return Err(cli_failed("gh", "api files", &out));
    }
    // One list, or one per page, one after the other.
    let mut files = Vec::new();
    for page in serde_json::Deserializer::from_str(&out.stdout).into_iter::<Vec<Value>>() {
        files.extend(page.map_err(|error| Error::Parse(format!("bad list of files: {error}")))?);
    }
    Ok(files)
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
    if let Some(forge) = crate::forge::forge(repository.host) {
        return forge.diff(&dir, repository, number, commit);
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
            omitted: Vec::new(),
        });
    }
    let before = head_of(&dir, repository, number)?;
    let (mut partial, mut omitted) = (false, Vec::new());
    let patch = if github {
        let slug = format!("{domain}/{}", repository.path);
        let args = ["pr", "diff", &n, "-R", &slug, "--color", "never"];
        match read_patch(&dir, "gh", &args, number) {
            // GitHub refuses a diff of more than 20,000 lines or 300 files.
            Err(Error::InvalidInput(why))
                if why.contains("too_large") || why.contains("exceeded the maximum") =>
            {
                let files = github_files(&dir, repository, number)?;
                let patch;
                (patch, partial, omitted) = diff_from_github(&files);
                patch
            }
            read => read?,
        }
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
        partial,
        omitted,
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

    #[test]
    fn github_files_make_a_patch_and_say_which_lines_are_missing() {
        let files = json_array(
            r#"[
              {"filename":"a.rs","status":"modified","sha":"abc1","patch":"@@ -1 +1 @@\n-a\n+b"},
              {"filename":"p.rs","previous_filename":"o.rs","status":"renamed","changes":0},
              {"filename":"big.rs","status":"modified","sha":"abc2","additions":9000,
               "deletions":2,"changes":9002},
              {"filename":"gone.rs","status":"removed","patch":"@@ -1 +0,0 @@\n-x"},
              {"filename":"empty","status":"added",
               "sha":"e69de29bb2d1d6434b8b29ae775ad8c2e48c5391","changes":0},
              {"filename":"run.sh","status":"modified","sha":"abc3","changes":0}
            ]"#,
        )
        .unwrap();
        let (patch, partial, omitted) = diff_from_github(&files);
        assert!(!partial);
        let changes = crate::changes_from_patch(&patch);
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            ["a.rs", "p.rs", "big.rs", "gone.rs", "empty", "run.sh"]
        );
        assert_eq!(changes[4].kind, crate::ChangeKind::Added);
        assert_eq!(changes[1].old_path.as_deref(), Some("o.rs"));
        assert_eq!(changes[3].kind, crate::ChangeKind::Deleted);
        // Only the last one changed in a way that has no lines to show.
        let binary: Vec<bool> = changes.iter().map(|c| c.binary).collect();
        assert_eq!(binary, [false, false, false, false, false, true]);
        let big = OmittedPatch {
            path: "big.rs".into(),
            additions: 9000,
            deletions: 2,
        };
        assert_eq!(omitted, [big]);
        let many = vec![files[0].clone(); PULL_FILES];
        assert!(diff_from_github(&many).1);
    }
}
