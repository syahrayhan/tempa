//! Copying uncommitted work from one checkout into another.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::git::{Git, LONG_TIMEOUT};
use crate::repo::Repo;
use crate::{Error, Result};

/// What [`carry_changes`] brought over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CarriedChanges {
    /// Tracked files whose staged or unstaged edits were applied.
    pub patched: usize,
    /// Untracked, non-ignored files that were copied.
    pub copied: usize,
}

impl CarriedChanges {
    /// Total number of files brought over.
    pub fn files(&self) -> usize {
        self.patched + self.copied
    }
}

/// Brings the uncommitted changes of the checkout at `from` into the checkout at `to`.
///
/// Staged and unstaged edits to tracked files are applied as one patch against `HEAD`
/// (`git diff HEAD --binary` then `git apply`), and untracked files that are not ignored are
/// copied. `to` should have the same `HEAD` commit as `from`, which is the case for a worktree
/// just created from it. `from` is never modified. A file that already exists in `to` is not
/// overwritten when copying untracked files.
///
/// # Errors
/// When either path is not inside a work tree, or the patch does not apply in `to`. On a
/// failed patch nothing has been copied yet.
pub fn carry_changes(from: &Path, to: &Path) -> Result<CarriedChanges> {
    let from = Repo::discover(from)?.root().to_path_buf();
    let to = Repo::discover(to)?.root().to_path_buf();
    if from == to {
        return Err(Error::InvalidInput(
            "cannot carry changes into the same checkout".to_string(),
        ));
    }

    let patch = Git::new(
        &from,
        [
            "diff",
            "HEAD",
            "--binary",
            "--no-ext-diff",
            "--no-color",
            "--ignore-submodules=all",
        ],
    )
    .timeout(LONG_TIMEOUT)
    .run()?
    .stdout;
    let patched = if patch.is_empty() {
        0
    } else {
        let names = Git::new(&from, ["diff", "HEAD", "--name-only", "-z"])
            .arg("--ignore-submodules=all")
            .run()?
            .stdout;
        write_left_out(&from, &to)?;
        Git::new(&to, ["apply", "--binary", "--whitespace=nowarn", "-"])
            .stdin(patch)
            .timeout(LONG_TIMEOUT)
            .run()?;
        names.split(|b| *b == 0).filter(|n| !n.is_empty()).count()
    };

    let untracked = Git::new(&from, ["ls-files", "-z", "--others", "--exclude-standard"])
        .run()?
        .stdout;
    let mut copied = 0;
    for name in untracked.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let rel = PathBuf::from(String::from_utf8_lossy(name).into_owned());
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        match copy_entry(&from.join(&rel), &to.join(&rel)) {
            Ok(true) => copied += 1,
            Ok(false) => {}
            Err(error) => log::warn!("could not copy {}: {error}", rel.display()),
        }
    }
    Ok(CarriedChanges { patched, copied })
}

/// Writes the edited files a sparse checkout at `to` left off disk, so their
/// edits have somewhere to go. They stay, outside the patterns, as changes.
fn write_left_out(from: &Path, to: &Path) -> Result<()> {
    // `S <path>`: left out of the checkout.
    let listed = Git::new(to, ["ls-files", "-t", "-z"]).run()?.stdout;
    let left_out: HashSet<&[u8]> = listed
        .split(|b| *b == 0)
        .filter_map(|entry| entry.strip_prefix(b"S "))
        .collect();
    if left_out.is_empty() {
        return Ok(());
    }
    // Without renames, so that the old name of a moved file is there too.
    let changed = Git::new(from, ["diff", "HEAD", "--name-only", "--no-renames", "-z"])
        .arg("--ignore-submodules=all")
        .run()?
        .stdout;
    let mut wanted = Vec::new();
    for name in changed.split(|b| *b == 0) {
        if left_out.contains(name) {
            wanted.extend_from_slice(name);
            wanted.push(0);
        }
    }
    if wanted.is_empty() {
        return Ok(());
    }
    for args in [
        ["update-index", "--no-skip-worktree", "-z", "--stdin"].as_slice(),
        ["checkout-index", "-f", "-z", "--stdin"].as_slice(),
    ] {
        Git::new(to, args).stdin(wanted.clone()).run()?;
    }
    Ok(())
}

/// Copies one file or symlink, creating parent directories. `Ok(false)` when the
/// destination already exists or the source is neither.
fn copy_entry(source: &Path, dest: &Path) -> std::io::Result<bool> {
    if fs::symlink_metadata(dest).is_ok() {
        return Ok(false);
    }
    let meta = fs::symlink_metadata(source)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(fs::read_link(source)?, dest)?;
            return Ok(true);
        }
        #[cfg(not(unix))]
        return Ok(false);
    }
    if meta.is_file() {
        fs::copy(source, dest)?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Checkout;

    #[test]
    fn an_edit_outside_the_sparse_patterns_comes_along() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("r");
        fs::create_dir_all(root.join("src")).unwrap();
        let git = |args: &[&str]| {
            Git::new(&root, args)
                .config("user.name=t")
                .config("user.email=t@example.com")
                .run()
                .unwrap();
        };
        git(&["init", "-q"]);
        for path in ["src/a", "out.txt", "gone.txt"] {
            fs::write(root.join(path), "one\n").unwrap();
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
        let to = tmp.path().join("wt");
        let how = Checkout {
            sparse: Some("/src/\n"),
            fast: false,
        };
        let repo = Repo::discover(&root).unwrap();
        repo.create_worktree_with(&to, "side", None, how).unwrap();
        fs::write(root.join("out.txt"), "two\n").unwrap();
        fs::remove_file(root.join("gone.txt")).unwrap();

        let carried = carry_changes(&root, &to).unwrap();
        assert_eq!(carried.patched, 2);
        assert_eq!(fs::read_to_string(to.join("out.txt")).unwrap(), "two\n");
        assert!(!to.join("gone.txt").exists());
    }
}
