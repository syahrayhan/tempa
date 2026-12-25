//! What removing a worktree would lose, asked before Perihelion cleans one up.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::git::{Git, TempIndex};
use crate::submodules::{gitlinks_in, held_below, submodule_checkouts};

/// Files and folders git leaves in a worktree's git folder while a step waits.
/// The edits it holds then may not show in `status`, as with `--autostash`.
pub(crate) const UNFINISHED: [&str; 8] = [
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "MERGE_HEAD",
    "MERGE_AUTOSTASH",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
];

/// How many files and folders [`walk_for_repositories`] looks at before it
/// gives up.
pub(crate) const WALK_LIMIT: usize = 2_000_000;

/// Whether a repository of its own lies below the worktree at `dir`, a bare
/// one or one with a `.git` folder, ignored folders included: its commits and
/// stashes exist there alone. Folders with a `.git` file, as a submodule has,
/// are collected in `gitfiles`. Links are not followed. An error, also for a
/// folder too big to look through, means that nothing is known.
pub(crate) fn walk_for_repositories(
    dir: &Path,
    limit: usize,
    gitfiles: &mut Vec<PathBuf>,
) -> Result<bool> {
    let mut folders = vec![dir.to_path_buf()];
    let mut seen = 0;
    while let Some(folder) = folders.pop() {
        // What a bare repository has at its top.
        let mut bare = 0;
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            seen += 1;
            if seen > limit {
                return Err(Error::InvalidInput(format!(
                    "{} holds too many files to look through",
                    dir.display()
                )));
            }
            let name = entry.file_name();
            if ["HEAD", "objects", "refs"].iter().any(|part| name == *part) {
                bare += 1;
                if bare == 3 {
                    return Ok(true);
                }
            }
            // Any case: the disk of a Mac takes `.GIT` for `.git` too.
            if name.eq_ignore_ascii_case(".git") {
                // The worktree's own one is at the top.
                if folder != dir {
                    if !entry.file_type()?.is_file() {
                        return Ok(true);
                    }
                    gitfiles.push(folder.clone());
                }
            } else if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok(false)
}

const INITIALIZING: &str = "initializing";

/// The state of one worktree. Anything git cannot say is an error, and the
/// caller keeps the worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeSafety {
    /// Changed and untracked files that are not committed.
    pub uncommitted: usize,
    /// Files `assume-unchanged` or `skip-worktree` keep out of `status`.
    pub hidden: bool,
    /// A rebase, merge, cherry-pick, revert or bisect is not finished.
    pub unfinished: bool,
    /// Ignored files other than `node_modules`, such as `.env`.
    pub ignored: bool,
    /// A remote-tracking branch holds `HEAD`.
    pub pushed: bool,
    /// `HEAD` adds no commit to the default branch, local or `origin`'s.
    pub in_default: bool,
    /// The commit `HEAD` points at.
    pub head: String,
}

impl WorktreeSafety {
    /// Why removing the worktree would lose work that is not committed.
    pub fn local_work(&self) -> Option<&'static str> {
        if self.uncommitted > 0 {
            Some("It has uncommitted changes.")
        } else if self.hidden {
            Some("It has files marked assume-unchanged or skip-worktree.")
        } else if self.unfinished {
            Some("A rebase, merge, cherry-pick, revert or bisect is not finished.")
        } else {
            None
        }
    }

    /// Whether every commit is kept somewhere besides this worktree's branch.
    pub fn commits_are_safe(&self) -> bool {
        self.pushed || self.in_default
    }
}

/// `status` as git has it, whatever the user's settings hide from it.
pub(crate) fn status(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(
        Git::new(dir, ["status", "--porcelain", "--ignore-submodules=none"])
            .config("core.fsmonitor=false")
            .config("core.untrackedCache=false")
            .config("status.renames=false")
            .config("core.fileMode=true")
            .args(args)
            .run()?
            .text(),
    )
}

pub(crate) fn hidden(dir: &Path) -> Result<bool> {
    let out = Git::new(dir, ["ls-files", "-v", "-z"]).run()?.stdout;
    Ok(out.split(|byte| *byte == 0).any(|entry| {
        let Some((&tag, rest)) = entry.split_first() else {
            return false;
        };
        // Lowercase: assume-unchanged. `S`: skip-worktree, which a sparse
        // checkout also sets on the files it leaves off disk.
        tag.is_ascii_lowercase()
            || tag == b'S' && {
                let name = String::from_utf8_lossy(rest.get(1..).unwrap_or_default());
                name.contains('\u{FFFD}') || dir.join(&*name).symlink_metadata().is_ok()
            }
    }))
}

/// The git folder of the checkout `dir` itself: a worktree has its own.
pub fn git_dir(dir: &Path) -> Result<PathBuf> {
    let out = Git::new(dir, ["rev-parse", "--absolute-git-dir"]).run()?;
    Ok(PathBuf::from(out.text()))
}

fn unfinished(dir: &Path) -> Result<bool> {
    let git_dir = git_dir(dir)?;
    for name in UNFINISHED {
        if git_dir.join(name).try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether nothing in the worktree at `dir` is uncommitted, hidden from
/// `status`, held by an unfinished git step or only in a repository below it.
pub fn no_local_work(dir: &Path) -> Result<bool> {
    let clean = || -> Result<bool> {
        Ok(status(dir, &["--untracked-files=all"])?.is_empty()
            && !hidden(dir)?
            && !unfinished(dir)?)
    };
    // Again after the walk, which can take long.
    Ok(clean()? && held_below(dir)?.is_none() && clean()?)
}

/// The commits of `HEAD` that no branch, tag or remote-tracking branch holds:
/// only a detached `HEAD` has any.
pub fn unreferenced_commits(dir: &Path) -> Result<usize> {
    let count = Git::new(
        dir,
        [
            "rev-list",
            "--count",
            "HEAD",
            "--not",
            "--branches",
            "--tags",
            "--remotes",
        ],
    )
    .run()?
    .text();
    count
        .parse()
        .map_err(|_| Error::Parse(format!("not a commit count: {count:?}")))
}

/// Whether the worktree at `dir` may go: nothing exists only there (see
/// [`no_local_work`] and [`unreferenced_commits`]) and git has it not locked.
pub fn is_removable(dir: &Path) -> Result<bool> {
    Ok(!git_dir(dir)?.join("locked").try_exists()?
        && unreferenced_commits(dir)? == 0
        && no_local_work(dir)?)
}

/// A local branch that holds `HEAD`.
pub fn branch_holding_head(dir: &Path) -> Result<Option<String>> {
    let args = [
        "for-each-ref",
        "--contains=HEAD",
        "--format=%(refname:lstrip=2)",
        "refs/heads",
    ];
    let out = Git::new(dir, args).run()?.text();
    Ok(out.lines().next().map(str::to_owned))
}

/// Whether a remote-tracking branch holds `rev`, and whether it adds no
/// commit to one of `bases`.
fn elsewhere(dir: &Path, rev: &str, bases: &[String]) -> Result<(bool, bool)> {
    let args = ["branch", "--remotes", "--contains", rev];
    let pushed = !Git::new(dir, args).run()?.text().trim().is_empty();
    let mut in_base = false;
    for base in bases {
        // Exit 1: not an ancestor. 128: no such ref.
        let out = Git::new(dir, ["merge-base", "--is-ancestor", rev, base])
            .allow_exit(1)
            .allow_exit(128)
            .run()?;
        in_base |= out.code == 0;
    }
    Ok((pushed, in_base))
}

/// Whether losing the local branch `name` loses no commit: a remote or the
/// default branch has them all.
pub fn branch_is_safe(dir: &Path, name: &str, default_branch: &str) -> Result<bool> {
    let full = format!("refs/heads/{name}");
    let mut bases = vec![format!("refs/remotes/origin/{default_branch}")];
    if name != default_branch {
        bases.push(format!("refs/heads/{default_branch}"));
    }
    let (pushed, in_default) = elsewhere(dir, &full, &bases)?;
    Ok(pushed || in_default)
}

/// The commit local branch `name` stands for, when there is such a branch.
pub fn branch_tip(dir: &Path, name: &str) -> Result<Option<String>> {
    let full = format!("refs/heads/{name}");
    let out = Git::new(dir, ["rev-parse", "--verify", "--quiet", &full])
        .allow_exit(1)
        .run()?;
    Ok((out.code == 0).then(|| out.text().trim().to_owned()))
}

/// Puts `tip` under the local branch `name` unless that still holds it. A name
/// that now stands for other commits is left alone and a free one beside it is
/// taken. Returns the name `tip` is under.
pub fn keep_branch(dir: &Path, name: &str, tip: &str) -> Result<String> {
    let mut at = name.to_owned();
    for number in 2..100 {
        if branch_tip(dir, &at)?.is_none() {
            Git::new(dir, ["branch", "--no-track", &at, tip]).run()?;
            return Ok(at);
        }
        let full = format!("refs/heads/{at}");
        if elsewhere(dir, tip, &[full])?.1 {
            return Ok(at);
        }
        at = format!("{name}-{number}");
    }
    Err(Error::InvalidInput(format!(
        "no free branch name beside {name}"
    )))
}

/// Whether `dir` is, or holds at any depth, a repository or a checkout of one.
/// Links are not followed; an error means that nothing is known.
pub fn holds_repository(dir: &Path) -> Result<bool> {
    let mut gitfiles = Vec::new();
    Ok(dir.join(".git").symlink_metadata().is_ok()
        || walk_for_repositories(dir, WALK_LIMIT, &mut gitfiles)?
        || !gitfiles.is_empty())
}

/// Reads the safety of the worktree at `dir`, whose repository's default
/// branch is `default_branch`.
pub fn worktree_safety(dir: &Path, default_branch: &str) -> Result<WorktreeSafety> {
    let text = |args: &[&str]| -> Result<String> { Ok(Git::new(dir, args).run()?.text()) };
    let uncommitted = status(dir, &["--untracked-files=all"])?.lines().count();
    // Submodules too: their ignored files go with the worktree.
    let mut ignored = false;
    for folder in std::iter::once(dir.to_path_buf()).chain(submodule_checkouts(dir)?) {
        ignored |= status(&folder, &["--ignored", "--untracked-files=normal"])?
            .lines()
            .filter_map(|line| line.strip_prefix("!! "))
            .any(|path| Path::new(path).file_name() != Some("node_modules".as_ref()));
    }
    let bases = [
        format!("refs/heads/{default_branch}"),
        format!("refs/remotes/origin/{default_branch}"),
    ];
    let (pushed, in_default) = elsewhere(dir, "HEAD", &bases)?;
    Ok(WorktreeSafety {
        uncommitted,
        hidden: hidden(dir)?,
        unfinished: unfinished(dir)?,
        ignored,
        pushed,
        in_default,
        head: text(&["rev-parse", "HEAD"])?,
    })
}

/// Whether the worktree at `dir`, whose checkout may have stopped half way,
/// holds nothing besides what `HEAD` has: a file not written yet is no loss.
/// Anything git cannot say is an error, and the caller keeps the folder.
pub fn holds_only_checkout(dir: &Path) -> Result<bool> {
    if !dir.symlink_metadata()?.is_dir() {
        return Ok(false);
    }
    if !dir
        .join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.is_file())
    {
        // Never a worktree: only an empty folder holds nothing.
        return Ok(std::fs::read_dir(dir)?.next().is_none());
    }
    if lock_reason(dir)?.is_some_and(|reason| reason != INITIALIZING)
        || unreferenced_commits(dir)? > 0
        || unfinished(dir)?
        || held_below(dir)?.is_some()
    {
        return Ok(false);
    }
    // Staged, but perhaps no longer on disk.
    let staged = ["diff", "--cached", "--name-only", "--diff-filter=d", "HEAD"];
    if !Git::new(dir, staged).run()?.stdout.is_empty() {
        return Ok(false);
    }
    // Compared by content: the worktree's own index may not be written yet.
    let index = TempIndex::new(dir, false)?;
    let run = |args: &[&str]| {
        index
            .git(dir, args)
            .config("core.sparseCheckout=false")
            .config("core.fsmonitor=false")
            .config("core.untrackedCache=false")
            .config("core.fileMode=true")
            .config("status.renames=false")
            .run()
    };
    run(&["read-tree", "HEAD"])?;
    // Git looks at nothing in the folder of a submodule that is not filled.
    for slot in gitlinks_in(dir, &run(&["ls-files", "-s", "-z"])?.stdout)? {
        if slot.join(".git").symlink_metadata().is_err()
            && slot.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            && std::fs::read_dir(&slot)?.next().is_some()
        {
            return Ok(false);
        }
    }
    let status = [
        "status",
        "--porcelain",
        "--ignore-submodules=none",
        "--ignored",
        "--untracked-files=normal",
    ];
    let extra = run(&status)?.text();
    let mut checkouts = Vec::new();
    walk_for_repositories(dir, WALK_LIMIT, &mut checkouts)?;
    let mut lines: Vec<String> = extra.lines().map(str::to_owned).collect();
    for folder in checkouts {
        let ignored = self::status(&folder, &["--ignored", "--untracked-files=normal"])?;
        lines.extend(ignored.lines().map(str::to_owned));
    }
    // `text` trims the first line's leading space.
    Ok(lines.iter().all(|line| {
        line.trim_start().starts_with("D ")
            || line
                .strip_prefix("!! ")
                .is_some_and(|path| Path::new(path).file_name() == Some("node_modules".as_ref()))
    }))
}

/// Why git has the worktree at `dir` locked, when it does.
fn lock_reason(dir: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(git_dir(dir)?.join("locked")) {
        Ok(reason) => Ok(Some(reason.trim().to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Takes away the lock `git worktree add` holds while it works and leaves
/// behind when it is killed. Only for a process known to be gone; any other
/// lock stays.
pub fn unlock_initializing(dir: &Path) -> Result<()> {
    if lock_reason(dir)?.as_deref() == Some(INITIALIZING) {
        Git::new(dir, ["worktree", "unlock", "--"]).arg(dir).run()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holds_repository_within(dir: &Path, limit: usize) -> Result<bool> {
        let mut gitfiles = Vec::new();
        Ok(walk_for_repositories(dir, limit, &mut gitfiles)? || !gitfiles.is_empty())
    }

    #[test]
    fn a_walk_that_hits_its_limit_says_nothing_is_known() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        std::fs::write(tmp.path().join("a/b/c"), "").unwrap();
        assert!(!holds_repository_within(tmp.path(), 3).unwrap());
        assert!(holds_repository_within(tmp.path(), 2).is_err());
        std::fs::write(tmp.path().join("a/b/.git"), "gitdir: x").unwrap();
        assert!(holds_repository_within(tmp.path(), 9).unwrap());
    }

    #[test]
    fn a_bare_repository_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("cache/lib");
        std::fs::create_dir_all(bare.join("objects")).unwrap();
        std::fs::create_dir_all(bare.join("refs")).unwrap();
        assert!(!holds_repository_within(tmp.path(), 99).unwrap());
        std::fs::write(bare.join("HEAD"), "ref: refs/heads/main").unwrap();
        assert!(holds_repository_within(tmp.path(), 99).unwrap());
    }
}
