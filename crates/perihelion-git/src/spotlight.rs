//! Spotlight: showing a worktree's work in the project's own checkout, so a
//! dev server, IDE or simulator that runs from the project folder sees it,
//! then taking it back out again.
//!
//! Turning it on needs a clean project checkout. The worktree's tracked
//! files are diffed against the checkout's `HEAD` and applied there, and its
//! untracked files are copied in. Turning it off reverses that same patch and
//! removes the copied files, which leaves the checkout as it was.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::git::{Git, LONG_TIMEOUT};
use crate::repo::Repo;
use crate::{Error, Result};

/// What turning a spotlight on did, kept so it can be undone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpotlightRecord {
    /// The checkout's `HEAD` when the spotlight went on.
    pub base: String,
    /// The binary patch that was applied to the checkout.
    pub patch: Vec<u8>,
    /// Tracked files the patch changed.
    pub patched: usize,
    /// Untracked files copied into the checkout, relative to its root.
    pub copied: Vec<String>,
    /// A fingerprint of each copied file as copied, in the order of
    /// `copied` (see [`file_fingerprint`]). Turning the spotlight off keeps a
    /// file whose fingerprint changed, because someone edited it. Empty for
    /// records saved before fingerprints existed.
    pub copied_fingerprints: Vec<String>,
}

impl SpotlightRecord {
    /// How many files the spotlight shows.
    pub fn files(&self) -> usize {
        self.patched + self.copied.len()
    }
}

/// A fingerprint of the file at `path` (64-bit FNV-1a of its bytes and
/// length), or `None` when it can't be read.
pub fn file_fingerprint(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(format!("{hash:016x}-{}", bytes.len()))
}

/// Lines of `git status --porcelain` for `dir`, untracked files included.
fn dirty_entries(dir: &Path) -> Result<usize> {
    let out = Git::new(
        dir,
        ["status", "--porcelain", "-z", "--untracked-files=normal"],
    )
    .arg("--ignore-submodules=all")
    .run()?
    .stdout;
    Ok(out
        .split(|b| *b == 0)
        .filter(|entry| entry.len() > 3)
        .count())
}

fn safe_relative(name: &[u8]) -> Option<PathBuf> {
    let rel = PathBuf::from(String::from_utf8_lossy(name).into_owned());
    let unsafe_path = rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)));
    (!unsafe_path).then_some(rel)
}

/// Shows the work of the worktree at `worktree` in the checkout at `checkout`.
///
/// # Errors
/// When `checkout` has uncommitted changes (nothing is touched then), when
/// both paths are the same checkout, or when the patch does not apply.
pub fn spotlight_on(worktree: &Path, checkout: &Path) -> Result<SpotlightRecord> {
    let from = Repo::discover(worktree)?.root().to_path_buf();
    let to = Repo::discover(checkout)?.root().to_path_buf();
    if from == to {
        return Err(Error::InvalidInput(
            "the worktree and the project folder are the same checkout".into(),
        ));
    }
    let dirty = dirty_entries(&to)?;
    if dirty > 0 {
        return Err(Error::InvalidInput(format!(
            "the project folder has {dirty} uncommitted change(s); commit or stash them first"
        )));
    }
    let base = String::from_utf8_lossy(&Git::new(&to, ["rev-parse", "HEAD"]).run()?.stdout)
        .trim()
        .to_owned();

    let diff_args = [
        "diff",
        base.as_str(),
        "--binary",
        "--no-ext-diff",
        "--no-color",
        "--ignore-submodules=all",
    ];
    let patch = Git::new(&from, diff_args)
        .timeout(LONG_TIMEOUT)
        .run()?
        .stdout;
    let patched = if patch.is_empty() {
        0
    } else {
        let names = Git::new(&from, ["diff", base.as_str(), "--name-only", "-z"])
            .arg("--ignore-submodules=all")
            .run()?
            .stdout;
        Git::new(&to, ["apply", "--binary", "--whitespace=nowarn", "-"])
            .stdin(patch.clone())
            .timeout(LONG_TIMEOUT)
            .run()?;
        names.split(|b| *b == 0).filter(|n| !n.is_empty()).count()
    };

    let untracked = Git::new(&from, ["ls-files", "-z", "--others", "--exclude-standard"])
        .run()?
        .stdout;
    let mut copied = Vec::new();
    let mut fingerprints = Vec::new();
    for name in untracked.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let Some(rel) = safe_relative(name) else {
            continue;
        };
        let (source, dest) = (from.join(&rel), to.join(&rel));
        if fs::symlink_metadata(&dest).is_ok() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&source) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if let Some(parent) = dest.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            log::warn!("could not create {}: {error}", parent.display());
            continue;
        }
        match fs::copy(&source, &dest) {
            Ok(_) => {
                copied.push(rel.to_string_lossy().replace('\\', "/"));
                fingerprints.push(file_fingerprint(&dest).unwrap_or_default());
            }
            Err(error) => log::warn!("could not copy {}: {error}", rel.display()),
        }
    }
    Ok(SpotlightRecord {
        base,
        patch,
        patched,
        copied,
        copied_fingerprints: fingerprints,
    })
}

/// Takes a spotlight back out of the checkout at `checkout`.
///
/// A copied file that was edited in the project folder since is kept, and
/// its name is returned, so ending a spotlight never throws away work.
///
/// # Errors
/// When the reverse patch no longer applies, for example because a spotlit
/// file was edited in the project folder. Nothing is removed then.
pub fn spotlight_off(checkout: &Path, record: &SpotlightRecord) -> Result<Vec<String>> {
    let to = Repo::discover(checkout)?.root().to_path_buf();
    if !record.patch.is_empty() {
        Git::new(&to, ["apply", "-R", "--binary", "--whitespace=nowarn", "-"])
            .stdin(record.patch.clone())
            .timeout(LONG_TIMEOUT)
            .run()?;
    }
    let mut kept = Vec::new();
    for (ix, name) in record.copied.iter().enumerate() {
        let Some(rel) = safe_relative(name.as_bytes()) else {
            continue;
        };
        let path = to.join(&rel);
        if let Some(expected) = record.copied_fingerprints.get(ix).filter(|f| !f.is_empty())
            && let Some(now) = file_fingerprint(&path)
            && &now != expected
        {
            kept.push(name.clone());
            continue;
        }
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("could not remove {}: {error}", path.display());
            continue;
        }
        // Remove directories the copy created, as far up as they are empty.
        let mut dir = path.parent();
        while let Some(parent) = dir {
            if parent == to || fs::remove_dir(parent).is_err() {
                break;
            }
            dir = parent.parent();
        }
    }
    Ok(kept)
}
