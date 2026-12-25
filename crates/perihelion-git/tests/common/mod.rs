//! Shared helpers: throwaway repositories built with the system `git`.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

pub struct TestRepo {
    _tmp: TempDir,
    pub root: PathBuf,
}

/// Creates an empty repository on branch `main`, or returns `None` (with a note) when git is
/// not installed so the calling test can skip.
pub fn init() -> Option<TestRepo> {
    if !perihelion_git::is_git_available() {
        eprintln!("skipping: `git` is not installed");
        return None;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = TestRepo { _tmp: tmp, root };
    repo.git(&["init", "-q", "-b", "main"]);
    repo.git(&["config", "user.name", "Test User"]);
    repo.git(&["config", "user.email", "test@example.com"]);
    repo.git(&["config", "commit.gpgsign", "false"]);
    repo.git(&["config", "core.autocrlf", "false"]);
    Some(repo)
}

/// Like [`init`] but with one commit containing `README.md` and `.gitignore` (`*.log`).
pub fn init_with_commit() -> Option<TestRepo> {
    let repo = init()?;
    repo.write(".gitignore", "*.log\n");
    repo.write("README.md", "hello\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "initial"]);
    Some(repo)
}

impl TestRepo {
    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write(&self, rel: &str, content: &str) {
        self.write_bytes(rel, content.as_bytes());
    }

    pub fn write_bytes(&self, rel: &str, content: &[u8]) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.path(rel).exists()
    }

    /// Runs git in the repository and returns trimmed stdout; panics on failure.
    pub fn git(&self, args: &[&str]) -> String {
        run_git(&self.root, args)
    }

    /// Commits everything with the given message and returns the new HEAD sha.
    pub fn commit_all(&self, msg: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }
}

pub fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Binds a [`TestRepo`] or returns from the test when git is unavailable.
#[macro_export]
macro_rules! repo {
    () => {
        match $crate::common::init() {
            Some(r) => r,
            None => return,
        }
    };
    (committed) => {
        match $crate::common::init_with_commit() {
            Some(r) => r,
            None => return,
        }
    };
}
