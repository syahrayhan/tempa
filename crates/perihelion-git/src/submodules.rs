//! What lies below a worktree besides its own files. A linked worktree keeps
//! the repositories of its submodules in its own git folder, so removing it
//! removes them too: they may go only when everything in them is elsewhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::git::Git;
use crate::safety::{
    UNFINISHED, WALK_LIMIT, git_dir, hidden, no_local_work, status, walk_for_repositories,
};

const ANOTHER: &str = "It holds another git repository.";

/// Why what lies below the worktree at `dir` keeps it: another repository, or
/// a submodule holding something that exists only there. `None` when its
/// filled submodules, if any, can go with it. An error means nothing is known.
pub fn held_below(dir: &Path) -> Result<Option<&'static str>> {
    let mut checkouts = Vec::new();
    if walk_for_repositories(dir, WALK_LIMIT, &mut checkouts)? {
        return Ok(Some(ANOTHER));
    }
    let modules = git_dir(dir)?.join("modules");
    let repositories = module_git_dirs(&modules)?;
    // Each `.git` file below must name one of those, and nothing else.
    let mut checked_out = HashMap::new();
    for folder in &checkouts {
        let Some(named) = named_git_dir(folder)? else {
            return Ok(Some(ANOTHER));
        };
        if !repositories.contains(&named) || checked_out.insert(named, folder).is_some() {
            return Ok(Some(ANOTHER));
        }
    }
    for repository in &repositories {
        let checkout = checked_out.get(repository).map(|folder| folder.as_path());
        if let Some(reason) = only_here(repository, checkout)? {
            return Ok(Some(reason));
        }
    }
    // Git looks at nothing in the folder of a submodule that is not filled.
    for folder in std::iter::once(dir).chain(checkouts.iter().map(PathBuf::as_path)) {
        for slot in gitlinks(folder)? {
            if slot.join(".git").symlink_metadata().is_err()
                && slot.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                && std::fs::read_dir(&slot)?.next().is_some()
            {
                return Ok(Some("A folder where a submodule belongs holds files."));
            }
        }
    }
    Ok(None)
}

/// The filled submodules of the checkout at `dir`, nested ones too.
pub(crate) fn submodule_checkouts(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for slot in gitlinks(dir)? {
        if slot.join(".git").symlink_metadata().is_ok() {
            found.extend(submodule_checkouts(&slot)?);
            found.push(slot);
        }
    }
    Ok(found)
}

/// Empties the filled submodules of the worktree at `dir` and drops their
/// repositories, so that `git worktree remove` takes it without `--force`.
/// `git submodule deinit` is not used: it unregisters them in the config every
/// worktree shares, the main checkout's too.
///
/// # Errors
/// When anything below exists only there, or git has the worktree locked.
pub(crate) fn clear_submodules(dir: &Path) -> Result<()> {
    let git = git_dir(dir)?;
    let modules = git.join("modules");
    if !modules.try_exists()? {
        return Ok(());
    }
    // The same checks again, right before anything goes.
    if git.join("locked").try_exists()? || !no_local_work(dir)? {
        return Err(Error::InvalidInput(format!(
            "{} holds work that exists only there, or is locked",
            dir.display()
        )));
    }
    for slot in gitlinks(dir)? {
        if slot.join(".git").symlink_metadata().is_ok() {
            // An empty folder is how git has a submodule that is not filled.
            std::fs::remove_dir_all(&slot)?;
            std::fs::create_dir(&slot)?;
        }
    }
    std::fs::remove_dir_all(&modules)?;
    Ok(())
}

/// Where `dir`'s index expects submodules.
fn gitlinks(dir: &Path) -> Result<Vec<PathBuf>> {
    gitlinks_in(dir, &Git::new(dir, ["ls-files", "-s", "-z"]).run()?.stdout)
}

/// The submodule folders in the output of `ls-files -s -z`.
pub(crate) fn gitlinks_in(dir: &Path, listed: &[u8]) -> Result<Vec<PathBuf>> {
    listed
        .split(|byte| *byte == 0)
        // `160000 <oid> <stage>\t<path>` is a submodule.
        .filter(|entry| entry.starts_with(b"160000 "))
        .map(|entry| {
            let entry = std::str::from_utf8(entry)
                .map_err(|_| Error::Parse("a submodule path is not UTF-8".to_owned()))?;
            let (_, path) = entry
                .split_once('\t')
                .ok_or_else(|| Error::Parse(format!("not an index entry: {entry:?}")))?;
            Ok(dir.join(path))
        })
        .collect()
}

/// The repositories below `modules`, the nested ones of each included. A name
/// with a slash puts one a folder deeper.
fn module_git_dirs(modules: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = match modules.canonicalize() {
        Ok(modules) => vec![modules],
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error.into()),
    };
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_dir() {
                return Err(Error::Parse(format!(
                    "{} is not a submodule's repository",
                    path.display()
                )));
            }
            if path.join("HEAD").try_exists()? {
                if path.join("modules").try_exists()? {
                    folders.push(path.join("modules"));
                }
                found.push(path);
            } else {
                folders.push(path);
            }
        }
    }
    Ok(found)
}

/// The git folder the `.git` file in `folder` names.
fn named_git_dir(folder: &Path) -> Result<Option<PathBuf>> {
    let text = std::fs::read_to_string(folder.join(".git"))?;
    let Some(path) = text.trim().strip_prefix("gitdir: ") else {
        return Ok(None);
    };
    Ok(folder.join(path).canonicalize().ok())
}

/// What the submodule repository at `repository`, checked out at `checkout` if
/// it is, holds that exists nowhere else.
fn only_here(repository: &Path, checkout: Option<&Path>) -> Result<Option<&'static str>> {
    for name in UNFINISHED {
        if repository.join(name).try_exists()? {
            return Ok(Some("A merge or rebase is not finished in a submodule."));
        }
    }
    let others = repository.join("worktrees");
    if others.try_exists()? && std::fs::read_dir(others)?.next().is_some() {
        return Ok(Some("A submodule has worktrees of its own."));
    }
    // Without a checkout `core.worktree` can name a folder that is gone.
    let git = |args: &[&str]| {
        Git::new(repository, ["--git-dir=.", "--work-tree=."])
            .args(args)
            .allow_exit(1)
            .run()
    };
    if git(&["rev-parse", "--verify", "--quiet", "refs/stash"])?.code == 0 {
        return Ok(Some("A submodule has a stash."));
    }
    if !repository.join("logs/HEAD").try_exists()? {
        return Ok(Some("A submodule keeps no record of its earlier commits."));
    }
    // The reflog too: a commit `git submodule update` left behind, or one of a
    // deleted branch, is in no ref, and its objects go with the repository.
    // `--`: in the git folder `HEAD` is also a file.
    let ahead = git(&[
        "rev-list",
        "--count",
        "--all",
        "--reflog",
        "HEAD",
        "--not",
        "--remotes",
        "--",
    ])?;
    if ahead.code != 0 || ahead.text() != "0" {
        return Ok(Some("A submodule has commits that are on no remote."));
    }
    let changed = match checkout {
        Some(dir) => {
            if hidden(dir)? {
                return Ok(Some(
                    "A submodule has files marked assume-unchanged or skip-worktree.",
                ));
            }
            !status(dir, &["--untracked-files=all"])?.is_empty()
        }
        // What is staged is in its index alone.
        None => git(&["diff-index", "--cached", "--quiet", "HEAD", "--"])?.code != 0,
    };
    Ok(changed.then_some("A submodule has uncommitted changes."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Repo, init_submodules, is_removable, worktree_safety};

    fn git(dir: &Path, args: &[&str]) {
        Git::new(dir, args)
            .config("user.name=t")
            .config("user.email=t@example.com")
            .config("protocol.file.allow=always")
            .run()
            .unwrap();
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("file"), "a").unwrap();
        std::fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "init"]);
    }

    fn add(into: &Path, from: &Path, name: &str) {
        git(
            into,
            &["submodule", "add", "-q", from.to_str().unwrap(), name],
        );
        git(into, &["commit", "-q", "-m", "submodule"]);
    }

    /// A repository with `libs/mid`, which holds `leaf`.
    fn project(tmp: &Path) -> PathBuf {
        let (leaf, mid, root) = (tmp.join("leaf"), tmp.join("mid"), tmp.join("root"));
        repo(&leaf);
        repo(&mid);
        add(&mid, &leaf, "leaf");
        repo(&root);
        add(&root, &mid, "libs/mid");
        git(&root, &["submodule", "update", "-q", "--init"]);
        root
    }

    fn worktree(root: &Path, name: &str) -> PathBuf {
        let dir = root.parent().unwrap().join(name);
        let repo = Repo::discover(root).unwrap();
        repo.create_worktree(&dir, name, None).unwrap();
        init_submodules(&dir, true).unwrap();
        dir
    }

    #[test]
    fn filled_submodules_go_with_their_worktree_and_stay_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let dir = worktree(&root, "clean");
        assert!(dir.join("libs/mid/leaf/file").exists());
        assert_eq!(held_below(&dir).unwrap(), None);
        assert!(is_removable(&dir).unwrap());
        Repo::discover(&root)
            .unwrap()
            .remove_worktree(&dir, false)
            .unwrap();
        assert!(!dir.exists());
        // The main checkout's submodule is untouched.
        git(&root, &["config", "--get", "submodule.libs/mid.url"]);
        assert!(root.join("libs/mid/file").exists());
    }

    /// A name, and what is done in the worktree.
    type Case = (&'static str, fn(&Path));

    #[test]
    fn a_submodule_holding_the_only_copy_of_anything_keeps_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let cases: [Case; 12] = [
            ("untracked", |dir| {
                std::fs::write(dir.join("libs/mid/leaf/note"), "n").unwrap();
            }),
            ("branch", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["checkout", "-q", "-b", "work"]);
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&mid, &["checkout", "-q", "--detach", "origin/main"]);
            }),
            ("left behind", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(dir, &["submodule", "update", "-q"]);
            }),
            ("no reflog", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["config", "core.logAllRefUpdates", "false"]);
                git(&mid, &["reflog", "delete", "--rewrite", "HEAD@{0}"]);
                let logs = git_dir(&mid).unwrap().join("logs");
                std::fs::remove_dir_all(logs).unwrap();
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(dir, &["submodule", "update", "-q"]);
            }),
            ("deleted branch", |dir| {
                let leaf = dir.join("libs/mid/leaf");
                git(&leaf, &["checkout", "-q", "-b", "work"]);
                git(&leaf, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&leaf, &["checkout", "-q", "--detach", "origin/main"]);
                git(&leaf, &["branch", "-q", "-D", "work"]);
            }),
            ("tag", |dir| {
                let leaf = dir.join("libs/mid/leaf");
                git(&leaf, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&leaf, &["tag", "kept"]);
                git(&leaf, &["checkout", "-q", "--detach", "origin/main"]);
            }),
            ("stash", |dir| {
                let mid = dir.join("libs/mid");
                std::fs::write(mid.join("file"), "changed").unwrap();
                git(&mid, &["stash", "push", "-q"]);
            }),
            ("hidden", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["update-index", "--assume-unchanged", "file"]);
                std::fs::write(mid.join("file"), "changed").unwrap();
            }),
            ("not filled", |dir| {
                let leaf = dir.join("libs/mid/leaf");
                git(
                    &dir.join("libs/mid"),
                    &["submodule", "deinit", "-q", "leaf"],
                );
                std::fs::write(leaf.join("note"), "n").unwrap();
            }),
            ("inactive", |dir| {
                let mid = dir.join("libs/mid");
                let leaf = mid.join("leaf");
                git(&leaf, &["checkout", "-q", "-b", "work"]);
                git(&leaf, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&leaf, &["checkout", "-q", "--detach", "origin/main"]);
                git(&mid, &["submodule", "deinit", "-q", "-f", "leaf"]);
            }),
            ("nested repository", |dir| {
                repo(&dir.join("libs/mid/scratch.log"));
            }),
            ("extra worktree", |dir| {
                let other = dir.parent().unwrap().join("elsewhere");
                let mid = dir.join("libs/mid");
                git(
                    &mid,
                    &["worktree", "add", "-q", "--detach", other.to_str().unwrap()],
                );
            }),
        ];
        let repo = Repo::discover(&root).unwrap();
        for (name, change) in cases {
            let dir = worktree(&root, &name.replace(' ', "-"));
            change(&dir);
            assert!(!is_removable(&dir).unwrap(), "{name}");
            assert!(repo.remove_worktree(&dir, false).is_err(), "{name}");
            assert!(dir.join("libs/mid/file").exists(), "{name}");
        }
    }

    #[test]
    fn ignored_files_of_a_submodule_count_as_the_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let dir = worktree(&root, "logs");
        assert!(!worktree_safety(&dir, "main").unwrap().ignored);
        std::fs::write(dir.join("libs/mid/leaf/run.log"), "x").unwrap();
        assert!(worktree_safety(&dir, "main").unwrap().ignored);
    }
}
