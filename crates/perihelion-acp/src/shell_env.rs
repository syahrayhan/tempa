//! The login shell's `PATH` and program lookup over it.
//!
//! A GUI app started from the Dock or Finder inherits a bare `PATH`, so tools
//! installed through Homebrew, npm or the vendor installers are not found.
//! Only `PATH` is taken from the login shell; nothing else is captured.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// How long the login shell gets to print its `PATH`.
#[cfg(unix)]
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for output pipes after the child ended; a grandchild may
/// keep them open.
const PIPE_GRACE: Duration = Duration::from_millis(500);
#[cfg(unix)]
const MARKER: &str = "__PERIHELION_PATH__";

/// Directories tools commonly live in, appended after the shell's `PATH`.
fn extra_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.extend([".local/bin", ".cargo/bin", ".bun/bin"].map(|d| home.join(d)));
    }
    dirs
}

/// The text between the two markers of the login shell's output.
#[cfg(unix)]
fn parse_marked(output: &str) -> Option<&str> {
    let rest = &output[output.find(MARKER)? + MARKER.len()..];
    Some(&rest[..rest.find(MARKER)?])
}

#[cfg(unix)]
fn shell_path() -> Option<OsString> {
    let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty())?;
    let mut command = Command::new(shell);
    command
        .args(["-ilc", &format!("printf \"{MARKER}%s{MARKER}\" \"$PATH\"")])
        .stdin(Stdio::null());
    // Kill the group afterwards: an rc file may have started a daemon that
    // keeps the output pipe open.
    let output = run(&mut command, LOGIN_SHELL_TIMEOUT, true).ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    parse_marked(&text)
        .filter(|p| !p.is_empty())
        .map(OsString::from)
}

#[cfg(not(unix))]
fn shell_path() -> Option<OsString> {
    None
}

/// Login `PATH`, inherited `PATH` and the extra directories, deduplicated in
/// that order. Relative entries are dropped: they would resolve against
/// whatever the working directory is.
fn merge_paths(login: Option<OsString>, inherited: Option<OsString>) -> OsString {
    let mut seen: Vec<PathBuf> = Vec::new();
    let dirs = [login, inherited]
        .into_iter()
        .flatten()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain(extra_dirs());
    for dir in dirs {
        if dir.is_absolute() && !seen.contains(&dir) {
            seen.push(dir);
        }
    }
    std::env::join_paths(seen).unwrap_or_default()
}

static LOGIN_PATH: OnceLock<OsString> = OnceLock::new();

/// The `PATH` to run vendor CLIs and agents with: the login shell's `PATH`
/// merged with the inherited one and the usual tool directories.
///
/// Computed once; the first call can take a few seconds (it starts the login
/// shell), so warm it up from a background thread.
pub fn login_path() -> &'static OsStr {
    LOGIN_PATH.get_or_init(|| {
        let inherited = std::env::var_os("PATH");
        if cfg!(unix) {
            merge_paths(shell_path(), inherited)
        } else {
            inherited.unwrap_or_default()
        }
    })
}

/// [`login_path`] when it is ready, else the inherited `PATH` and the usual
/// tool directories. Never waits for the login shell: safe on the UI thread.
fn current_path() -> OsString {
    LOGIN_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| merge_paths(None, std::env::var_os("PATH")))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The text between each pair of markers, in order.
#[cfg(unix)]
fn parse_each(output: &str) -> impl Iterator<Item = &str> {
    output.split(MARKER).skip(1).step_by(2)
}

/// The values of `names` in the user's login shell, from one run of it: an
/// `export` in a shell profile does not reach an app started from the Dock.
/// Unset names and names that are not plain variable names are left out. Starts
/// the shell, so call it off the UI thread.
#[cfg(unix)]
pub fn login_vars(names: &[&str]) -> HashMap<String, String> {
    let names: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .collect();
    let Some(shell) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) else {
        return HashMap::new();
    };
    if names.is_empty() {
        return HashMap::new();
    }
    let script: String = names
        .iter()
        .map(|name| format!("printf \"{MARKER}%s{MARKER}\" \"${name}\";"))
        .collect();
    let mut command = Command::new(shell);
    command.args(["-ilc", &script]).stdin(Stdio::null());
    let Ok(output) = run(&mut command, LOGIN_SHELL_TIMEOUT, true) else {
        return HashMap::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    names
        .into_iter()
        .zip(parse_each(&text))
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[cfg(not(unix))]
pub fn login_vars(_names: &[&str]) -> HashMap<String, String> {
    HashMap::new()
}

/// Find `program`: itself when it contains a path separator and is an
/// executable file, else the first match over [`login_path`].
pub fn resolve_program(program: &str) -> Option<PathBuf> {
    resolve_in(program, login_path())
}

/// Like [`resolve_program`] but never waits for the login shell; see
/// [`current_path`]. For availability checks on the UI thread.
pub fn resolve_program_nowait(program: &str) -> Option<PathBuf> {
    resolve_in(program, &current_path())
}

fn resolve_in(program: &str, paths: &OsStr) -> Option<PathBuf> {
    let candidate = Path::new(program);
    if candidate.components().count() > 1 {
        return is_executable(candidate).then(|| candidate.to_path_buf());
    }
    let suffix = std::env::consts::EXE_SUFFIX;
    std::env::split_paths(paths).find_map(|dir| {
        let plain = dir.join(program);
        if is_executable(&plain) {
            return Some(plain);
        }
        let suffixed = dir.join(format!("{program}{suffix}"));
        (!suffix.is_empty() && is_executable(&suffixed)).then_some(suffixed)
    })
}

/// Output of one pipe, filled by a reader thread. What was read stays
/// available even when the pipe never reaches end of file.
struct Capture {
    buf: Arc<Mutex<Vec<u8>>>,
    eof: mpsc::Receiver<()>,
}

fn drain(mut pipe: impl Read + Send + 'static) -> Capture {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (tx, eof) = mpsc::channel();
    let shared = Arc::clone(&buf);
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(());
    });
    Capture { buf, eof }
}

impl Capture {
    /// Wait for end of file until `deadline`, then take what was read.
    fn collect(self, deadline: Instant) -> Vec<u8> {
        let _ = self
            .eof
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        std::mem::take(&mut *self.buf.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Kill every process of the group `pgid`. Uses `kill(1)` to stay free of a
/// libc dependency.
#[cfg(unix)]
pub(crate) fn kill_group(pgid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// How long an installer gets to undo its work before it is killed.
const UNDO_GRACE: Duration = Duration::from_secs(10);
/// The same when the app quits, which cannot wait long.
const QUIT_GRACE: Duration = Duration::from_secs(2);

/// Stops a [`run_cancellable`] command and everything it started: asked
/// first, killed after a grace period.
#[derive(Debug, Default)]
pub struct Cancel {
    stop: AtomicBool,
    running: AtomicU32,
}

impl Cancel {
    /// Returns at once; the thread running the command ends it.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// [`Self::cancel`], and ends the command before returning: for app quit,
    /// which leaves that thread no time.
    pub fn cancel_now(&self) {
        self.cancel();
        let pid = self.running.load(Ordering::SeqCst);
        if pid != 0 {
            end_tree(pid, QUIT_GRACE);
        }
    }

    pub fn cancelled(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Waits for `child`, which leads its own process group, and ends it with
    /// all it started once cancelled or after `timeout`.
    pub(crate) fn wait(&self, child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
        self.running.store(child.id(), Ordering::SeqCst);
        let deadline = Instant::now() + timeout;
        let outcome = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if !self.cancelled() && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(50));
                }
                failed => {
                    end_tree(child.id(), QUIT_GRACE);
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(failed
                        .err()
                        .unwrap_or_else(|| io::ErrorKind::TimedOut.into()));
                }
            }
        };
        // The child is reaped: its id may be reused from here on.
        self.running.store(0, Ordering::SeqCst);
        if self.cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        outcome
    }
}

/// Ends `pid`, a child of this process that was not collected yet, with all it
/// started: Homebrew, for one, gives its commands process groups of their own.
fn end_tree(pid: u32, grace: Duration) {
    #[cfg(unix)]
    {
        let _ = crate::processes::stop_child(pid, grace);
        // What had already left the tree but not the group.
        kill_group(pid);
    }
    #[cfg(not(unix))]
    let _ = (pid, grace);
}

/// How much output a long command keeps.
const OUTPUT_TAIL: usize = 10_000;

fn trim_to_tail(buf: &Mutex<Vec<u8>>) {
    let mut buf = buf.lock().unwrap_or_else(PoisonError::into_inner);
    let excess = buf.len().saturating_sub(OUTPUT_TAIL);
    buf.drain(..excess);
}

/// `line` without control characters and terminal colour codes.
fn plain(line: &str) -> impl Iterator<Item = char> {
    let mut escape = false;
    line.chars().filter(move |&c| {
        if escape {
            // `ESC [ … letter`; a shorter sequence loses only its `ESC`.
            escape = c == '[' || !c.is_ascii_alphabetic();
            return false;
        }
        escape = c == '\x1b';
        !c.is_control()
    })
}

/// The last printed line of `buf`, as [`plain`] text.
fn last_line(buf: &Mutex<Vec<u8>>) -> Option<String> {
    let buf = buf.lock().unwrap_or_else(PoisonError::into_inner);
    String::from_utf8_lossy(&buf)
        .split(['\n', '\r'])
        .map(|line| plain(line).take(200).collect::<String>())
        .rfind(|line| !line.trim().is_empty())
}

/// [`run_with_timeout`] for a command the user can watch and stop: `progress`
/// gets the latest line of output, and only the last part of it is kept.
pub(crate) fn run_cancellable(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &Cancel,
    progress: &dyn Fn(String),
) -> io::Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if cancel.cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    cancel.running.store(child.id(), Ordering::SeqCst);
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let mut shown = String::new();
    let outcome = loop {
        if let Some(status) = child.try_wait()? {
            break Ok(status);
        }
        let stopped = cancel.cancelled();
        if stopped || Instant::now() >= deadline {
            end_tree(child.id(), UNDO_GRACE);
            let _ = child.kill();
            let _ = child.wait();
            break Err(stopped);
        }
        for capture in [&stderr, &stdout].into_iter().flatten() {
            trim_to_tail(&capture.buf);
        }
        if let Some(line) = [&stdout, &stderr]
            .into_iter()
            .flatten()
            .find_map(|capture| last_line(&capture.buf))
            && line != shown
        {
            shown.clone_from(&line);
            progress(line);
        }
        thread::sleep(Duration::from_millis(50));
    };
    // The child is reaped: its id may be reused from here on.
    cancel.running.store(0, Ordering::SeqCst);
    // A killed child is reported as stopped, not as a failed command.
    if cancel.cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let status = match outcome {
        Ok(status) => status,
        Err(true) => return Err(io::ErrorKind::Interrupted.into()),
        Err(false) => {
            // What it said before the time was up goes with the error.
            let grace = Instant::now() + PIPE_GRACE;
            let said = [stdout, stderr]
                .into_iter()
                .flatten()
                .map(|capture| String::from_utf8_lossy(&capture.collect(grace)).into_owned())
                .collect::<String>();
            return Err(io::Error::new(io::ErrorKind::TimedOut, said.trim()));
        }
    };
    let grace = Instant::now() + PIPE_GRACE;
    let collect = |capture: Option<Capture>| capture.map(|c| c.collect(grace)).unwrap_or_default();
    Ok(Output {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
    })
}

/// Run `cmd` to completion, capturing stdout and stderr. The child is killed
/// and reaped after `timeout`, and the call then fails with
/// [`io::ErrorKind::TimedOut`].
///
/// On Unix the child leads its own process group and a timeout kills the
/// whole group, so helpers it started do not outlive the call.
pub(crate) fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> io::Result<Output> {
    run(cmd, timeout, false)
}

/// [`run_with_timeout`]; with `kill_group_on_exit` the child's process group
/// is also killed after a normal exit (shortcut: the group id could be reused
/// by another process in the microseconds after the child is reaped).
fn run(cmd: &mut Command, timeout: Duration, kill_group_on_exit: bool) -> io::Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("command did not finish within {} s", timeout.as_secs()),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    #[cfg(unix)]
    if kill_group_on_exit {
        kill_group(child.id());
    }
    #[cfg(not(unix))]
    let _ = kill_group_on_exit;
    let grace = Instant::now() + PIPE_GRACE;
    let collect = |capture: Option<Capture>| capture.map(|c| c.collect(grace)).unwrap_or_default();
    Ok(Output {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn several_values_are_read_from_one_output() {
        let out = format!("rc noise{MARKER}a\nb{MARKER}{MARKER}{MARKER}{MARKER}c{MARKER}tail");
        assert_eq!(parse_each(&out).collect::<Vec<_>>(), ["a\nb", "", "c"]);
    }

    #[cfg(unix)]
    #[test]
    fn marked_path_is_extracted() {
        assert_eq!(
            parse_marked("noise\n__PERIHELION_PATH__/a:/b__PERIHELION_PATH__tail"),
            Some("/a:/b")
        );
        assert_eq!(parse_marked("__PERIHELION_PATH__/a"), None);
        assert_eq!(parse_marked("no markers"), None);
    }

    #[test]
    fn merge_dedupes_and_keeps_order() {
        let merged = merge_paths(Some("/x:/y".into()), Some("/y:/z".into()));
        let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(
            &dirs[..3],
            [
                PathBuf::from("/x"),
                PathBuf::from("/y"),
                PathBuf::from("/z")
            ]
        );
        assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
        let mut unique = dirs.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), dirs.len());
    }

    #[test]
    fn merge_drops_relative_entries() {
        let merged = merge_paths(Some("bin:/x:.".into()), Some("../y:/z".into()));
        let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert!(dirs.iter().all(|d| d.is_absolute()), "{dirs:?}");
        assert_eq!(&dirs[..2], [PathBuf::from("/x"), PathBuf::from("/z")]);
    }

    #[test]
    fn login_path_includes_inherited_entries() {
        let login: Vec<PathBuf> = std::env::split_paths(login_path()).collect();
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&inherited).filter(|d| d.is_absolute()) {
            assert!(login.contains(&dir), "{}", dir.display());
        }
    }

    #[test]
    fn resolve_handles_paths_and_missing_programs() {
        let exe = std::env::current_exe().expect("current exe");
        assert_eq!(
            resolve_program(&exe.to_string_lossy()).as_deref(),
            Some(exe.as_path())
        );
        assert!(resolve_program("/definitely/not/here/perihelion-agent").is_none());
        assert!(resolve_program("perihelion-definitely-not-installed").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_finds_a_program_in_the_given_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("perihelion-tool");
        std::fs::write(&tool, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let plain = dir.path().join("perihelion-plain");
        std::fs::write(&plain, "x").expect("write");
        let paths = std::env::join_paths([dir.path()]).expect("join");
        assert_eq!(resolve_in("perihelion-tool", &paths), Some(tool));
        assert_eq!(
            resolve_in("perihelion-plain", &paths),
            None,
            "not executable"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_captures_output_and_kills_slow_commands() {
        let out = run_with_timeout(
            Command::new("sh").args(["-c", "echo out; echo err >&2"]),
            Duration::from_secs(5),
        )
        .expect("runs");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");

        let started = Instant::now();
        let err = run_with_timeout(
            Command::new("sh").args(["-c", "sleep 30"]),
            Duration::from_millis(200),
        )
        .expect_err("times out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn output_read_before_a_lingering_grandchild_is_kept() {
        // The background `sleep` holds the pipes open past the child's exit.
        let started = Instant::now();
        let out = run_with_timeout(
            Command::new("sh").args(["-c", "echo out; echo err >&2; sleep 20 &"]),
            Duration::from_secs(30),
        )
        .expect("runs");
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
        // Far below the grandchild's 20 s: the pipe grace ended the wait.
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("survivor");
        let script = format!("(sleep 3; touch '{}') & sleep 30", marker.display());
        let err = run_with_timeout(
            Command::new("sh").args(["-c", &script]),
            Duration::from_millis(200),
        )
        .expect_err("times out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        thread::sleep(Duration::from_millis(3500));
        assert!(!marker.exists(), "grandchild outlived the timeout");
    }

    #[cfg(unix)]
    #[test]
    fn group_is_killed_after_a_normal_exit_when_asked() {
        let out = run(
            Command::new("sh").args(["-c", "sleep 30 & echo $!"]),
            Duration::from_secs(30),
            true,
        )
        .expect("runs");
        let pid: i32 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("background pid");
        // The background sleep shared the group, so it must be gone soon.
        let deadline = Instant::now() + Duration::from_secs(20);
        let alive = || {
            Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        while alive() {
            assert!(Instant::now() < deadline, "background child survived");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_command_dies_with_what_it_started_and_reports_progress() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("survivor");
        let script = format!(
            "echo downloading; (sleep 3; touch '{}') & sleep 30",
            marker.display()
        );
        let cancel = Arc::new(Cancel::default());
        let seen = Mutex::new(Vec::new());
        let stop = Arc::clone(&cancel);
        let error = run_cancellable(
            Command::new("sh").args(["-c", &script]),
            Duration::from_secs(20),
            &cancel,
            &|line| {
                seen.lock().expect("lines").push(line);
                stop.cancel();
            },
        )
        .expect_err("cancelled");
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(*seen.lock().expect("lines"), ["downloading"]);
        thread::sleep(Duration::from_millis(3500));
        assert!(!marker.exists(), "grandchild outlived the cancel");
        // A cancelled handle starts nothing.
        let again = run_cancellable(
            Command::new("sh").args(["-c", "exit 0"]),
            Duration::from_secs(5),
            &cancel,
            &|_| {},
        );
        assert!(again.is_err());
    }

    /// Homebrew starts its commands in process groups of their own.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_command_takes_what_left_its_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("survivor");
        let script = format!(
            "perl -e 'setpgrp(0, 0); sleep 2; open F, \">\", $ARGV[0]' '{}' & \
             sleep 0.5; echo downloading; sleep 30",
            marker.display()
        );
        let cancel = Cancel::default();
        run_cancellable(
            Command::new("sh").args(["-c", &script]),
            Duration::from_secs(20),
            &cancel,
            &|_| cancel.cancel(),
        )
        .expect_err("cancelled");
        thread::sleep(Duration::from_millis(2500));
        assert!(!marker.exists(), "it outlived the cancel");
    }

    #[cfg(unix)]
    #[test]
    fn a_stopped_command_is_asked_before_it_is_killed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("rolled-back");
        let script = format!(
            "trap \"echo done >'{}'; exit 1\" TERM; echo downloading; \
             while :; do sleep 0.1; done",
            marker.display()
        );
        let cancel = Cancel::default();
        run_cancellable(
            Command::new("sh").args(["-c", &script]),
            Duration::from_secs(20),
            &cancel,
            &|_| cancel.cancel(),
        )
        .expect_err("cancelled");
        assert!(marker.exists(), "it had no chance to roll back");
    }

    #[cfg(unix)]
    #[test]
    fn output_is_plain_and_kept_when_the_time_is_up() {
        let seen = Mutex::new(Vec::new());
        let error = run_cancellable(
            Command::new("sh").args(["-c", "printf '\\033[32mfetched\\033[0m\\n'; sleep 30"]),
            Duration::from_secs(1),
            &Cancel::default(),
            &|line| seen.lock().expect("lines").push(line),
        )
        .expect_err("time is up");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(*seen.lock().expect("lines"), ["fetched"]);
        assert!(error.to_string().contains("fetched"), "{error}");
    }

    #[test]
    fn current_path_never_blocks_and_resolves_inherited_dirs() {
        let path = current_path();
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
        assert!(resolve_program_nowait("/definitely/not/here/perihelion-agent").is_none());
    }
}
