//! What a model is shown to write commit and pull request text, and the
//! rename of a branch nobody else has seen.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::git::{Git, TempIndex, absolute, diff_base};
use crate::{Error, Repo, Result};

/// Bytes of a patch that are read; the prompt keeps less.
const PATCH_BYTES: u64 = 200 * 1024;
/// Bytes of a list of files that are read.
const LIST_BYTES: u64 = 64 * 1024 * 1024;
/// Files whose content goes into one excerpt.
const PATCH_FILES: usize = 400;
/// Tracked secret files that a changed file is compared with.
const SECRET_FILES: usize = 2000;
/// Commits that are searched for what secret files held before.
const PAST_COMMITS: &str = "5000";
/// The ids of an empty file, which tells nothing about a secret.
const EMPTY_FILES: [&str; 2] = [
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
];

/// The changes a model is asked to describe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeContext {
    /// Commit subjects, oldest last; empty for uncommitted work.
    pub commits: String,
    /// The changed files.
    pub summary: String,
    /// The diff, without files that look like they hold secrets.
    pub patch: String,
}

/// Whether the content of `path` must never be sent to a model.
pub fn is_secret_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.starts_with(".env")
        || name.starts_with("id_rsa")
        || name.starts_with("id_dsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("secrets.")
        || matches!(
            name.as_str(),
            "credentials"
                | "credentials.json"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
        )
        || [
            ".env",
            ".pem",
            ".key",
            ".p12",
            ".pfx",
            ".jks",
            ".keystore",
            ".p8",
            ".ppk",
        ]
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// The paths of a `--name-status -z` list whose content may be sent. A secret
/// file that was renamed or copied takes its other name with it, and so does a
/// file that `holds_secret`.
fn sendable(listed: &str, holds_secret: impl Fn(&str) -> bool) -> Vec<&str> {
    let mut fields = listed.split('\0').filter(|field| !field.is_empty());
    let (mut paths, mut secret) = (Vec::new(), HashSet::new());
    while let Some(status) = fields.next() {
        let count = if status.starts_with(['R', 'C']) { 2 } else { 1 };
        let names: Vec<&str> = fields.by_ref().take(count).collect();
        if names
            .iter()
            .any(|name| is_secret_path(name) || holds_secret(name))
        {
            secret.extend(names);
        } else {
            paths.extend(names);
        }
    }
    // A pathspec takes everything below it too, so a folder that replaced a
    // file (or the other way round) would bring the secrets inside it.
    let parents: HashSet<&str> = secret
        .iter()
        .flat_map(|path| path.match_indices('/').map(|(at, _)| &path[..at]))
        .collect();
    let mut seen = HashSet::new();
    paths.retain(|path| !secret.contains(path) && !parents.contains(path) && seen.insert(*path));
    paths
}

/// The folder that git names files from; a chat may work in one below it.
fn top(worktree: &Path) -> Result<PathBuf> {
    Ok(Repo::discover(absolute(worktree)?)?.root().to_path_buf())
}

/// Each path of `ls-files --stage -z` or `ls-tree -r -z`, with its content's id.
fn contents(listed: &str) -> impl Iterator<Item = (&str, &str)> {
    listed.split('\0').filter_map(|line| {
        let (meta, path) = line.split_once('\t')?;
        Some((path, meta.split(' ').find(|field| field.len() >= 40)?))
    })
}

/// The ids of every content that a secret file had in the history of `revs`: it
/// may have moved to another name, or changed since it was copied. `None` when
/// git cannot say in time.
fn past_secret_ids(dir: &Path, revs: [&str; 2]) -> Option<HashSet<String>> {
    let mut ids = HashSet::new();
    // One at a time: a long history must not push the other out of the count.
    for rev in revs {
        let raw = Git::new(
            dir,
            [
                "log",
                "--raw",
                "-z",
                "-m",
                "--no-renames",
                "--no-abbrev",
                "--no-show-signature",
                "--format=",
                "--ignore-missing",
                "-n",
                PAST_COMMITS,
                rev,
                "--",
            ],
        )
        // `-m` alone leaves it to the user's settings which parents are compared.
        .config("log.diffMerges=separate")
        .timeout(Duration::from_secs(15))
        .limit(LIST_BYTES)
        .run()
        .inspect_err(|error| log::warn!("no patch for written text: {error}"))
        .ok()?
        .raw_text();
        if raw.len() as u64 > LIST_BYTES {
            log::warn!("no patch for written text: the history is too long to search");
            return None;
        }
        // `:<mode> <mode> <old id> <new id> <status>`, then the path.
        let mut fields = raw.split('\0');
        while let Some(field) = fields.next() {
            let Some(meta) = field.trim_start().strip_prefix(':') else {
                continue;
            };
            if fields.next().is_some_and(is_secret_path) {
                let both = meta.split(' ').filter(|field| field.len() >= 40);
                ids.extend(both.map(str::to_owned));
            }
        }
    }
    Some(ids)
}

/// The patch of `args` (a diff selection) over the files that are not secret.
/// `before` and `after` are git commands that list the files of either side,
/// `known` one that lists files whose secrets count as well, like those in the
/// history of `revs`.
fn patch(
    dir: &Path,
    index: Option<&TempIndex>,
    args: &[&str],
    [before, after, known]: [&[&str]; 3],
    revs: [&str; 2],
) -> Result<String> {
    let git = |args: Vec<&str>| match index {
        Some(index) => index.git(dir, args),
        None => Git::new(dir, args),
    };
    let diff = |flags: &[&str], paths: &[&str]| {
        // A submodule is one line: the user's settings may ask for its files.
        let mut all = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
        ];
        all.extend(flags);
        all.extend(args);
        all.push("--");
        all.extend(paths);
        git(all)
    };
    // Low thresholds: a renamed secret that was edited is still one.
    let names = ["--name-status", "-z", "-M20%", "-C20%", "-l0"];
    let read = |command: Git| Ok::<_, Error>(command.limit(LIST_BYTES).run()?.raw_text());
    let listed = read(diff(&names, &[]))?;
    let (before, after) = (read(git(before.to_vec()))?, read(git(after.to_vec()))?);
    let known = read(git(known.to_vec()))?;
    let Some(past) = past_secret_ids(dir, revs) else {
        return Ok(String::new());
    };
    let secrets: Vec<&str> = contents(&after)
        .map(|(path, _)| path)
        .filter(|path| is_secret_path(path))
        .collect();
    // A cut list could hide a secret below a listed folder.
    if [&listed, &before, &after, &known]
        .iter()
        .any(|list| list.len() as u64 > LIST_BYTES)
        || secrets.len() > SECRET_FILES
    {
        log::warn!("no patch for written text: too many files to search");
        return Ok(String::new());
    }
    // Git calls a secret written over another file a change of that file.
    let secret_ids: HashSet<&str> = contents(&before)
        .chain(contents(&after))
        .chain(contents(&known))
        .filter_map(|(path, id)| is_secret_path(path).then_some(id))
        .chain(past.iter().map(String::as_str))
        .collect();
    // A patch quotes what a file held before as well.
    let sides: [HashMap<&str, &str>; 2] = [&before, &after].map(|side| contents(side).collect());
    let holds_secret = |path: &str| {
        let mut ids = sides.iter().filter_map(|side| side.get(path));
        ids.any(|id| secret_ids.contains(id) && !EMPTY_FILES.contains(id))
    };
    let mut files = sendable(&listed, holds_secret);
    files.truncate(PATCH_FILES);
    // Git finds the copy of a file that did not change only when it is asked
    // to look at that file too.
    // shortcut: a copy of a secret that git does not track, an edited one that
    // was written over another file or committed before, and one whose secret
    // is only on another branch, more than `PAST_COMMITS` back or before the
    // start of a shallow clone are not recognised; compare the lines with
    // those of every secret file when that matters.
    let again;
    if !files.is_empty() && !secrets.is_empty() {
        let mut names = names.to_vec();
        names.push("--find-copies-harder");
        files.extend(&secrets);
        again = read(diff(&names, &files))?;
        files = sendable(&again, holds_secret);
    }
    // No path at all would mean every path.
    if files.is_empty() {
        return Ok(String::new());
    }
    Ok(diff(&["--no-renames"], &files)
        .limit(PATCH_BYTES)
        .run()?
        .raw_text())
}

/// What a commit of `worktree` would take: what is staged with `staged_only`,
/// else every change. `None` when there is nothing. The real index is not
/// touched.
pub fn commit_context(worktree: &Path, staged_only: bool) -> Result<Option<ChangeContext>> {
    let dir = top(worktree)?;
    let index = if staged_only {
        None
    } else {
        let index = TempIndex::new(&dir, true)?;
        index.git(&dir, ["add", "-A"]).run()?;
        Some(index)
    };
    let base = diff_base(&dir)?;
    let selection = ["--cached", base.as_str()];
    let names = ["diff", "--no-renames", "--name-status", "--cached", &base];
    let summary = match &index {
        Some(index) => index.git(&dir, names),
        None => Git::new(&dir, names),
    }
    .limit(PATCH_BYTES)
    .run()?
    .text();
    if summary.is_empty() {
        return Ok(None);
    }
    Ok(Some(ChangeContext {
        commits: String::new(),
        summary,
        patch: patch(
            &dir,
            index.as_ref(),
            &selection,
            [
                &["ls-tree", "-r", "-z", &base],
                &["ls-files", "--stage", "-z"],
                &["ls-files", "--stage", "-z"],
            ],
            ["HEAD", "MERGE_HEAD"],
        )?,
    }))
}

/// What the current branch changed since it left `base`, committed work only.
/// `None` when it has no commit of its own.
pub fn range_context(worktree: &Path, base: &str) -> Result<Option<ChangeContext>> {
    let dir = top(worktree)?;
    check_ref(base)?;
    let commits = Git::new(
        &dir,
        [
            "log",
            "--oneline",
            "--no-decorate",
            "--no-show-signature",
            "-n",
            "200",
            &format!("{base}..HEAD"),
            "--",
        ],
    )
    .run()?
    .text();
    if commits.is_empty() {
        return Ok(None);
    }
    let range = format!("{base}...HEAD");
    let summary = Git::new(&dir, ["diff", "--stat", "--no-ext-diff", &range, "--"])
        .limit(PATCH_BYTES)
        .run()?
        .text();
    // What `base...HEAD` compares with; `base` itself may have moved on.
    let fork = Git::new(&dir, ["merge-base", base, "HEAD"]).run()?.text();
    let patch = patch(
        &dir,
        None,
        &[&range],
        [
            &["ls-tree", "-r", "-z", &fork],
            &["ls-tree", "-r", "-z", "HEAD"],
            &["ls-tree", "-r", "-z", base],
        ],
        ["HEAD", base],
    )?;
    Ok(Some(ChangeContext {
        commits,
        summary,
        patch,
    }))
}

/// Subjects of the latest commits, the newest first.
pub fn recent_commit_subjects(worktree: &Path) -> Result<Vec<String>> {
    let dir = absolute(worktree)?;
    let out = Git::new(
        &dir,
        [
            "log",
            "-n",
            "20",
            "--no-merges",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--pretty=format:%s",
        ],
    )
    .limit(16 * 1024)
    .run()?
    .text();
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// The repository's pull request template as `base` has it, so the branch
/// under review cannot rewrite it.
pub fn pull_request_template(worktree: &Path, base: &str) -> Option<String> {
    let dir = absolute(worktree).ok()?;
    check_ref(base).ok()?;
    [
        ".github/PULL_REQUEST_TEMPLATE.md",
        ".github/pull_request_template.md",
        "PULL_REQUEST_TEMPLATE.md",
        "pull_request_template.md",
        "docs/PULL_REQUEST_TEMPLATE.md",
        "docs/pull_request_template.md",
        ".gitlab/merge_request_templates/Default.md",
    ]
    .into_iter()
    .find_map(|path| {
        Git::new(&dir, ["show", &format!("{base}:{path}")])
            .limit(32 * 1024)
            .run()
            .ok()
            .map(|out| out.text())
            .filter(|text| !text.is_empty())
    })
}

fn check_ref(name: &str) -> Result<()> {
    crate::branch::check_ref_arg(name, "branch")
}

/// Whether `refs/<kind>/<pattern>` names anything.
fn has_ref(dir: &Path, pattern: &str) -> Result<bool> {
    Ok(!Git::new(dir, ["for-each-ref", "--count=1", pattern])
        .env("GIT_LITERAL_PATHSPECS", "0")
        .run()?
        .text()
        .is_empty())
}

fn taken(dir: &Path, name: &str) -> Result<bool> {
    Ok(has_ref(dir, &format!("refs/heads/{name}"))?
        || has_ref(dir, &format!("refs/remotes/*/{name}"))?)
}

/// Whether `branch` was never pushed: no upstream and no remote branch of its
/// name.
pub fn unpushed(worktree: &Path, branch: &str) -> Result<bool> {
    let dir = absolute(worktree)?;
    check_ref(branch)?;
    let upstream = Git::new(&dir, ["config", "--get", &format!("branch.{branch}.merge")])
        .allow_exit(1)
        .run()?;
    Ok(upstream.code == 1 && !has_ref(&dir, &format!("refs/remotes/*/{branch}"))?)
}

/// Renames the checked-out branch `from` to `to`, with `-2`, `-3` … when the
/// name is taken. `None`, and nothing changes, when the folder is on another
/// branch or `from` was pushed.
pub fn rename_unpushed_branch(worktree: &Path, from: &str, to: &str) -> Result<Option<String>> {
    let dir = absolute(worktree)?;
    check_ref(to)?;
    if crate::is_protected_branch(to) {
        return Ok(None);
    }
    let repo = crate::Repo::discover(&dir)?;
    if repo.current_branch()?.as_deref() != Some(from) || !unpushed(&dir, from)? {
        return Ok(None);
    }
    let mut name = to.to_owned();
    for suffix in 2.. {
        if !taken(&dir, &name)? {
            break;
        }
        if suffix > 50 {
            return Err(Error::InvalidInput(format!("`{to}` is taken")));
        }
        name = format!("{to}-{suffix}");
    }
    Git::new(&dir, ["branch", "-m", from, &name]).run()?;
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        Git::new(dir, args).run().unwrap();
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"]);
        git(path, &["config", "user.email", "t@example.com"]);
        git(path, &["config", "user.name", "T"]);
        git(path, &["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join("a.txt"), "one\n").unwrap();
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "feat: start"]);
        dir
    }

    #[test]
    fn secret_files_are_named_but_never_quoted() {
        let dir = repo();
        let path = dir.path();
        std::fs::write(path.join("a.txt"), "two\n").unwrap();
        std::fs::write(path.join(".env.local"), "TOKEN=hunter2\n").unwrap();
        std::fs::write(path.join("server.pem"), "PRIVATE hunter3\n").unwrap();

        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.summary.contains(".env.local"));
        assert!(all.patch.contains("+two"));
        assert!(!all.patch.contains("hunter"), "{}", all.patch);
        // The real index was not touched.
        assert_eq!(commit_context(path, true).unwrap(), None);

        git(path, &["add", ".env.local"]);
        let staged = commit_context(path, true).unwrap().unwrap();
        assert_eq!(staged.patch, "");

        for name in [
            "a/.ENV",
            "prod.env",
            "x/id_rsa.pub",
            "id_dsa",
            "k.P12",
            "secrets.yaml",
        ] {
            assert!(is_secret_path(name), "{name}");
        }
        assert!(!is_secret_path("src/environment.rs"));
    }

    #[test]
    fn a_folder_that_replaces_a_file_keeps_its_secrets_home() {
        let dir = repo();
        let path = dir.path();
        std::fs::write(path.join("deploy"), "old script\n").unwrap();
        std::fs::create_dir(path.join("conf")).unwrap();
        std::fs::write(path.join("conf/.env"), "TOKEN=hunter2\n").unwrap();
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "deploy"]);
        std::fs::remove_file(path.join("deploy")).unwrap();
        std::fs::create_dir(path.join("deploy")).unwrap();
        std::fs::write(path.join("deploy/.env"), "TOKEN=hunter3\n").unwrap();
        std::fs::remove_dir_all(path.join("conf")).unwrap();
        std::fs::write(path.join("conf"), "new settings\n").unwrap();
        std::fs::write(path.join("a.txt"), "two\n").unwrap();

        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.patch.contains("+two"));
        assert!(!all.patch.contains("hunter"), "{}", all.patch);
    }

    #[test]
    fn a_renamed_or_copied_secret_is_left_out_under_both_names() {
        let dir = repo();
        let path = dir.path();
        let body = "A=1\nB=2\nC=3\nTOKEN=hunter2\n";
        std::fs::write(path.join(".env"), body).unwrap();
        std::fs::write(path.join("plain.txt"), "p=1\nq=2\nr=3\npassword=hunter3\n").unwrap();
        std::fs::write(path.join("id_rsa"), "k=1\nl=2\nm=3\nhunter4\n").unwrap();
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "secrets"]);
        git(path, &["checkout", "-qb", "work"]);
        // Out of a secret name, into one, and copied while the source changes.
        git(path, &["mv", ".env", "settings.txt"]);
        git(path, &["mv", "plain.txt", "prod.env"]);
        std::fs::copy(path.join("id_rsa"), path.join("notes.txt")).unwrap();
        std::fs::write(path.join("id_rsa"), "k=1\nl=2\nm=3\nhunter4\nn=5\n").unwrap();
        std::fs::write(path.join("a.txt"), "two\n").unwrap();

        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.patch.contains("+two"));
        assert!(!all.patch.contains("hunter"), "{}", all.patch);
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "moved"]);
        let range = range_context(path, "main").unwrap().unwrap();
        assert!(range.patch.contains("+two"));
        assert!(!range.patch.contains("hunter"), "{}", range.patch);
    }

    #[test]
    fn a_copy_of_an_unchanged_secret_is_left_out() {
        let dir = repo();
        let path = dir.path();
        std::fs::write(path.join(".env"), "A=1\nB=2\nTOKEN=hunter2\n").unwrap();
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "secrets"]);
        std::fs::copy(path.join(".env"), path.join("notes.txt")).unwrap();
        std::fs::write(path.join("a.txt"), "two\n").unwrap();

        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.patch.contains("+two"));
        assert!(!all.patch.contains("hunter"), "{}", all.patch);
    }

    #[test]
    fn a_secret_written_over_another_file_is_left_out() {
        for moved in [false, true] {
            let dir = repo();
            let path = dir.path();
            std::fs::write(path.join(".env"), "A=1\nTOKEN=hunter2\n").unwrap();
            std::fs::write(path.join("config.txt"), "size=1\n").unwrap();
            git(path, &["add", "-A"]);
            git(path, &["commit", "-qm", "secrets"]);
            git(path, &["checkout", "-qb", "work"]);
            std::fs::copy(path.join(".env"), path.join("config.txt")).unwrap();
            if moved {
                std::fs::remove_file(path.join(".env")).unwrap();
            }
            std::fs::write(path.join("a.txt"), "two\n").unwrap();

            let all = commit_context(path, false).unwrap().unwrap();
            assert!(all.patch.contains("+two"));
            assert!(!all.patch.contains("hunter"), "{}", all.patch);
            git(path, &["add", "-A"]);
            git(path, &["commit", "-qm", "moved"]);
            let range = range_context(path, "main").unwrap().unwrap();
            assert!(range.patch.contains("+two"));
            assert!(!range.patch.contains("hunter"), "{}", range.patch);
        }
    }

    #[test]
    fn a_secret_that_left_its_name_before_either_side_is_left_out() {
        // On `main`, which then changes it, or only on the branch.
        for on_main in [true, false] {
            let dir = repo();
            let path = dir.path();
            let write = |name: &str, text: &str| std::fs::write(path.join(name), text).unwrap();
            write("config.txt", "size=1\n");
            if on_main {
                write(".env", "A=1\nTOKEN=hunter2\n");
            }
            git(path, &["add", "-A"]);
            git(path, &["commit", "-qm", "settings"]);
            git(path, &["checkout", "-qb", "work"]);
            if !on_main {
                write(".env", "A=1\nTOKEN=hunter2\n");
                git(path, &["add", "-A"]);
                git(path, &["commit", "-qm", "token"]);
            }
            git(path, &["mv", "-f", ".env", "config.txt"]);
            write("a.txt", "two\n");
            git(path, &["commit", "-qam", "move"]);
            git(path, &["checkout", "-q", "main"]);
            write("b.txt", "new\n");
            if on_main {
                write(".env", "A=1\nTOKEN=hunter3\n");
            }
            git(path, &["add", "-A"]);
            git(path, &["commit", "-qm", "rotate"]);
            git(path, &["checkout", "-q", "work"]);

            let range = range_context(path, "main").unwrap().unwrap();
            assert!(range.patch.contains("+two"));
            assert!(!range.patch.contains("hunter"), "{}", range.patch);
        }
    }

    #[test]
    fn taking_the_copy_of_a_secret_away_does_not_quote_it() {
        for delete in [true, false] {
            let dir = repo();
            let path = dir.path();
            std::fs::write(path.join(".env"), "A=1\nTOKEN=hunter2\n").unwrap();
            std::fs::copy(path.join(".env"), path.join("config.txt")).unwrap();
            git(path, &["add", "-A"]);
            git(path, &["commit", "-qm", "copied"]);
            if delete {
                std::fs::remove_file(path.join("config.txt")).unwrap();
            } else {
                std::fs::write(path.join("config.txt"), "size=1\n").unwrap();
            }
            std::fs::write(path.join("a.txt"), "two\n").unwrap();

            let all = commit_context(path, false).unwrap().unwrap();
            assert!(all.patch.contains("+two"));
            assert!(!all.patch.contains("hunter"), "{}", all.patch);
        }
    }

    /// Writes `files` (an empty text removes one) and commits them.
    fn commit(path: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let file = path.join(name);
            if text.is_empty() {
                std::fs::remove_file(file).unwrap();
            } else {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, text).unwrap();
            }
        }
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "step"]);
    }

    #[test]
    fn a_copy_below_a_folder_that_changed_places_with_a_file_is_left_out() {
        let dir = repo();
        let path = dir.path();
        let token = "A=1\nTOKEN=hunter2\n";
        commit(path, &[(".env", token), ("conf/x.txt", token)]);
        std::fs::remove_dir_all(path.join("conf")).unwrap();
        std::fs::write(path.join("conf"), "size=1\n").unwrap();
        std::fs::write(path.join("a.txt"), "two\n").unwrap();
        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.patch.contains("+two"));
        assert!(!all.patch.contains("hunter"), "{}", all.patch);
    }

    #[test]
    fn what_a_secret_held_in_an_earlier_commit_is_left_out() {
        let token = "A=1\nTOKEN=hunter2\n";
        // The secret moved to another name, or was changed after a copy.
        let moved: &[(&str, &str)] = &[("config.txt", token), (".env", "")];
        let rotated: &[(&str, &str)] = &[(".env", "TOKEN=new\n")];
        for (start, then) in [
            (&[(".env", token)][..], moved),
            (&[(".env", token), ("config.txt", token)][..], rotated),
        ] {
            let dir = repo();
            let path = dir.path();
            commit(path, start);
            commit(path, then);
            git(path, &["checkout", "-qb", "work"]);
            std::fs::remove_file(path.join("config.txt")).unwrap();
            std::fs::write(path.join("a.txt"), "two\n").unwrap();
            let all = commit_context(path, false).unwrap().unwrap();
            assert!(all.patch.contains("+two"));
            assert!(!all.patch.contains("hunter"), "{}", all.patch);
            commit(path, &[]);
            let range = range_context(path, "main").unwrap().unwrap();
            assert!(range.patch.contains("+two"));
            assert!(!range.patch.contains("hunter"), "{}", range.patch);
        }
    }

    #[test]
    fn a_merge_that_changed_the_secret_does_not_hide_its_copy() {
        for setting in ["combined", "off", "remerge"] {
            let dir = repo();
            let path = dir.path();
            git(path, &["config", "log.diffMerges", setting]);
            git(path, &["checkout", "-qb", "work"]);
            commit(path, &[("b.txt", "b\n")]);
            let token = "A=1\nTOKEN=hunter2\n";
            // Only the two merge commits change the secret.
            for (theirs, secret) in [("c.txt", token), ("e.txt", "TOKEN=new\n")] {
                git(path, &["checkout", "-q", "main"]);
                commit(path, &[(theirs, "new\n")]);
                git(path, &["checkout", "-q", "work"]);
                git(path, &["merge", "-q", "--no-commit", "main"]);
                commit(path, &[(".env", secret)]);
                if secret == token {
                    commit(path, &[("d.txt", token)]);
                }
            }
            let range = range_context(path, "main").unwrap().unwrap();
            assert!(range.patch.contains("b.txt"));
            assert!(
                !range.patch.contains("hunter"),
                "{setting}: {}",
                range.patch
            );
        }
    }

    #[test]
    fn a_secret_that_only_the_base_branch_ever_had_is_left_out() {
        let dir = repo();
        let path = dir.path();
        git(path, &["branch", "work"]);
        commit(path, &[(".env", "TOKEN=hunter2\n")]);
        commit(path, &[(".env", "TOKEN=new\n")]);
        git(path, &["checkout", "-q", "work"]);
        commit(
            path,
            &[("config.txt", "TOKEN=hunter2\n"), ("a.txt", "two\n")],
        );
        let range = range_context(path, "main").unwrap().unwrap();
        assert!(range.patch.contains("+two"));
        assert!(!range.patch.contains("hunter"), "{}", range.patch);
    }

    #[test]
    fn a_long_base_history_does_not_hide_a_secret_of_the_branch() {
        let dir = repo();
        let path = dir.path();
        git(path, &["checkout", "-qb", "work"]);
        commit(path, &[(".env", "TOKEN=hunter2\n")]);
        commit(path, &[(".env", "TOKEN=new\n")]);
        commit(
            path,
            &[("config.txt", "TOKEN=hunter2\n"), ("a.txt", "two\n")],
        );
        // Newer commits than those of the branch, as many as are searched.
        let commits = (0..PAST_COMMITS.parse().unwrap()).map(|n: usize| {
            let from = if n == 0 { "from refs/heads/main^0\n" } else { "" };
            format!("commit refs/heads/main\ncommitter T <t@example.com> 4000000000 +0000\ndata 0\n{from}\n")
        });
        let mut import = std::process::Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stream: String = commits.collect();
        std::io::Write::write_all(&mut import.stdin.take().unwrap(), stream.as_bytes()).unwrap();
        assert!(import.wait().unwrap().success());
        let range = range_context(path, "main").unwrap().unwrap();
        assert!(range.patch.contains("+two"));
        assert!(!range.patch.contains("hunter"), "{}", range.patch);
    }

    #[test]
    fn an_empty_secret_file_hides_no_other_file() {
        let dir = repo();
        let path = dir.path();
        std::fs::write(path.join(".env.example"), "").unwrap();
        std::fs::write(path.join("init.py"), "").unwrap();
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "empty"]);
        std::fs::write(path.join("init.py"), "import os\n").unwrap();
        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.patch.contains("+import os"), "{}", all.patch);
    }

    #[test]
    fn a_chat_in_a_folder_of_the_repository_still_quotes_its_changes() {
        let dir = repo();
        let below = dir.path().join("app");
        std::fs::create_dir(&below).unwrap();
        std::fs::write(below.join("b.txt"), "new\n").unwrap();
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        let all = commit_context(&below, false).unwrap().unwrap();
        assert!(all.patch.contains("+new") && all.patch.contains("+two"));
    }

    #[test]
    fn the_files_of_a_submodule_are_never_quoted() {
        let (dir, inner) = (repo(), repo());
        let (path, inner) = (dir.path(), inner.path());
        let url = inner.to_str().unwrap();
        let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
        git(path, &[&add[..], &[url, "sub"]].concat());
        git(path, &["commit", "-qm", "sub"]);
        // The user asks git for the changes inside submodules.
        git(path, &["config", "diff.submodule", "diff"]);
        let sub = path.join("sub");
        git(&sub, &["config", "user.email", "t@example.com"]);
        git(&sub, &["config", "user.name", "T"]);
        std::fs::write(sub.join(".env"), "TOKEN=hunter2\n").unwrap();
        git(&sub, &["add", "-A"]);
        git(&sub, &["commit", "-qm", "token"]);

        let all = commit_context(path, false).unwrap().unwrap();
        assert!(all.patch.contains("Subproject commit"), "{}", all.patch);
        assert!(!all.patch.contains("hunter"), "{}", all.patch);
    }

    #[test]
    fn a_branch_is_renamed_only_while_unpushed_and_never_over_another() {
        let dir = repo();
        let path = dir.path();
        git(path, &["branch", "perihelion/add-search"]);
        git(path, &["checkout", "-qb", "perihelion/new-chat-abc123"]);
        std::fs::write(path.join("a.txt"), "two\n").unwrap();
        git(path, &["commit", "-qam", "more"]);

        let range = range_context(path, "main").unwrap().unwrap();
        assert!(range.commits.contains("more"));
        assert!(range.patch.contains("+two"));
        assert_eq!(
            recent_commit_subjects(path).unwrap(),
            ["more", "feat: start"]
        );

        assert_eq!(
            rename_unpushed_branch(path, "perihelion/other", "perihelion/x").unwrap(),
            None
        );
        assert_eq!(
            rename_unpushed_branch(path, "perihelion/new-chat-abc123", "perihelion/add-search")
                .unwrap(),
            Some("perihelion/add-search-2".to_owned())
        );
        git(
            path,
            &[
                "update-ref",
                "refs/remotes/origin/perihelion/add-search-2",
                "HEAD",
            ],
        );
        assert!(!unpushed(path, "perihelion/add-search-2").unwrap());
        assert_eq!(
            rename_unpushed_branch(path, "perihelion/add-search-2", "perihelion/y").unwrap(),
            None
        );
    }
}
