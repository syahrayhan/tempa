//! Low-level plumbing: running `git`, temporary index files and work-tree snapshots.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, thread};

use crate::{Error, Result};

/// Captured result of a finished git process.
pub(crate) struct Output {
    pub stdout: Vec<u8>,
    pub code: i32,
}

impl Output {
    /// Standard output as lossy UTF-8 with surrounding whitespace removed.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }

    /// Standard output as lossy UTF-8, untouched.
    pub fn raw_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Builder for one git invocation. Never goes through a shell.
pub(crate) struct Git<'a> {
    dir: &'a Path,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    config: Vec<String>,
    stdin: Option<Vec<u8>>,
    ok_codes: Vec<i32>,
}

impl<'a> Git<'a> {
    pub fn new<I, S>(dir: &'a Path, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self {
            dir,
            args: args
                .into_iter()
                .map(|a| a.as_ref().to_os_string())
                .collect(),
            envs: Vec::new(),
            config: Vec::new(),
            stdin: None,
            ok_codes: vec![0],
        }
    }

    /// Appends more arguments.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    /// Adds a `-c key=value` override.
    pub fn config(mut self, key_value: &str) -> Self {
        self.config.push(key_value.to_string());
        self
    }

    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    /// Treats `code` as a non-error exit status (for example `1` from `diff --quiet`).
    pub fn allow_exit(mut self, code: i32) -> Self {
        self.ok_codes.push(code);
        self
    }

    pub fn run(self) -> Result<Output> {
        let described = describe(&self.args);
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(self.dir)
            .args(["-c", "core.quotepath=off", "-c", "color.ui=never"]);
        for kv in &self.config {
            cmd.arg("-c").arg(kv);
        }
        cmd.args(&self.args);
        // Do not let a surrounding git invocation (a hook, for example) redirect us.
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_PREFIX",
        ] {
            cmd.env_remove(var);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LITERAL_PATHSPECS", "1");
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        cmd.stdin(if self.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        log::trace!("git {described}");
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::GitNotFound
            } else {
                Error::Io(e)
            }
        })?;
        // Feed stdin from a thread so a large patch cannot deadlock against stdout.
        let writer = match (self.stdin, child.stdin.take()) {
            (Some(data), Some(mut pipe)) => Some(thread::spawn(move || {
                let _ = pipe.write_all(&data);
            })),
            _ => None,
        };
        let out = child.wait_with_output()?;
        if let Some(w) = writer {
            let _ = w.join();
        }
        let code = out.status.code();
        match code {
            Some(c) if self.ok_codes.contains(&c) => Ok(Output {
                stdout: out.stdout,
                code: c,
            }),
            _ => Err(Error::Git {
                command: described,
                status: code,
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            }),
        }
    }
}

fn describe(args: &[OsString]) -> String {
    let joined = args
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() > 200 {
        let cut: String = joined.chars().take(200).collect();
        format!("{cut}...")
    } else {
        joined
    }
}

/// Returns true when a working `git` binary is on `PATH`.
pub fn is_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Makes `path` absolute without touching the file system.
pub(crate) fn absolute(path: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(path)?)
}

/// Returns the full SHA of `HEAD`, or `None` for a repository without commits.
pub(crate) fn head_sha(dir: &Path) -> Result<Option<String>> {
    let out = Git::new(dir, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .allow_exit(1)
        .run()?;
    Ok((out.code == 0).then(|| out.text()))
}

/// Returns the id of the empty tree for the repository's hash algorithm.
pub(crate) fn empty_tree(dir: &Path) -> Result<String> {
    Ok(Git::new(dir, ["hash-object", "-t", "tree", "--stdin"])
        .stdin(Vec::new())
        .run()?
        .text())
}

/// The tree-ish that represents "HEAD" for diffs: `HEAD`, or the empty tree when unborn.
pub(crate) fn diff_base(dir: &Path) -> Result<String> {
    match head_sha(dir)? {
        Some(_) => Ok("HEAD".to_string()),
        None => empty_tree(dir),
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A throwaway index file that lives next to the real one and is deleted on drop.
///
/// Using it via `GIT_INDEX_FILE` lets us stage and write trees without ever touching the
/// user's real index.
pub(crate) struct TempIndex {
    path: PathBuf,
}

impl TempIndex {
    /// Creates a temporary index. With `seed`, it starts as a copy of the real index so that
    /// git's stat cache keeps `git add -A` fast; otherwise it starts empty.
    pub fn new(dir: &Path, seed: bool) -> Result<Self> {
        let rel = Git::new(dir, ["rev-parse", "--git-path", "index"])
            .run()?
            .text();
        let real = absolute(&dir.join(rel))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            "tempa-index-{}-{}-{}",
            std::process::id(),
            nanos,
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = real.with_file_name(name);
        // Create the guard first so that a failed copy still cleans up after itself.
        let idx = Self { path };
        if seed && real.is_file() {
            fs::copy(&real, &idx.path)?;
        }
        Ok(idx)
    }

    /// A git invocation that uses this index.
    pub fn git<'a, I, S>(&self, dir: &'a Path, args: I) -> Git<'a>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Git::new(dir, args).env("GIT_INDEX_FILE", &self.path)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Writes a tree object that mirrors the current work tree (tracked, modified and untracked
/// files, honouring ignore rules) and returns its id. The real index is never modified.
pub(crate) fn snapshot_tree(dir: &Path) -> Result<String> {
    let idx = TempIndex::new(dir, true)?;
    idx.git(dir, ["add", "-A"]).run()?;
    Ok(idx.git(dir, ["write-tree"]).run()?.text())
}
