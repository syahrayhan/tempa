//! The project's check script (`scripts.check` in `perihelion.json`): run after a
//! turn that changed files, and over and over in goal mode, so failures go
//! back to the agent instead of waiting for the user to spot them.

mod problems;
pub use problems::{CheckProblem, Severity};

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use perihelion_core::{ItemKind, ThreadId};

use crate::engine::Engine;
use crate::error::Result;

/// How long a check may run before it is stopped and counted as failed.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Characters of output kept from the end of a check's output.
const OUTPUT_TAIL: usize = 12_000;

/// How a run of the check script went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckOutcome {
    /// The worktree in which these problem locations were reported.
    pub workdir: PathBuf,
    pub problems: Vec<CheckProblem>,
    /// The script that ran.
    pub command: String,
    /// Whether it exited with status 0 in time.
    pub passed: bool,
    /// Its exit status; `None` when it was stopped or never started.
    pub exit_code: Option<i32>,
    /// The end of its output (standard output, then standard error).
    pub output: String,
    /// Whether it ran past [`CHECK_TIMEOUT`] and was stopped.
    pub timed_out: bool,
    /// How long it took.
    pub duration: Duration,
}

impl CheckOutcome {
    /// The message that hands a failed check back to the agent.
    pub fn failure_prompt(&self) -> String {
        let why = if self.timed_out {
            "timed out".to_string()
        } else {
            match self.exit_code {
                Some(code) => format!("failed with exit code {code}"),
                None => "could not run".to_string(),
            }
        };
        format!(
            "The project's check `{}` {why}. Fix the cause and keep going until it passes. \
             Its output ends with:\n\n```\n{}\n```",
            self.command,
            self.output.trim_end()
        )
    }

    /// The last `lines` lines of the output, for a short preview.
    pub fn tail(&self, lines: usize) -> String {
        let all: Vec<&str> = self.output.trim_end().lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}

/// Keeps the last [`OUTPUT_TAIL`] characters of `text`, on a character
/// boundary.
fn keep_tail(text: &str) -> String {
    if text.len() <= OUTPUT_TAIL {
        return text.to_string();
    }
    let mut start = text.len() - OUTPUT_TAIL;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// Runs `script` through the user's login shell in `workdir` with `env`
/// added, waiting at most `timeout`.
pub fn run_check_script(
    script: &str,
    workdir: &Path,
    env: &[(String, String)],
    timeout: Duration,
) -> CheckOutcome {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string());
    run_shell(&shell, &["-lc"], script, workdir, env, timeout)
}

/// [`run_check_script`] in `shell`. Stops also when the git step it is part of
/// is cancelled.
pub(crate) fn run_shell(
    shell: &str,
    flags: &[&str],
    script: &str,
    workdir: &Path,
    env: &[(String, String)],
    timeout: Duration,
) -> CheckOutcome {
    let started = Instant::now();
    let failed = |output: String| CheckOutcome {
        workdir: workdir.into(),
        problems: Vec::new(),
        command: script.to_string(),
        passed: false,
        exit_code: None,
        output,
        timed_out: false,
        duration: started.elapsed(),
    };
    let mut command = Command::new(shell);
    command
        .args(flags)
        .arg(script)
        .current_dir(workdir)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Its own process group, so a timeout reaches everything the script
    // started, not just the shell.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("could not start {shell}: {error}")),
    };
    // Read both pipes while the script runs so a chatty one never blocks.
    // The text arrives on a channel so a process that escaped the group and
    // still holds a pipe can't keep the check waiting.
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        rx
    };
    let out = reader(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = reader(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) if perihelion_git::cancelled() => {
                kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    // Whatever the script left running in the background is part of the
    // check, and would otherwise hold the pipes open.
    kill_group(child.id());
    let grace = Instant::now() + PIPE_GRACE;
    let collect = |rx: std::sync::mpsc::Receiver<String>| {
        rx.recv_timeout(grace.saturating_duration_since(Instant::now()))
            .unwrap_or_default()
    };
    let mut output = collect(out);
    let err = collect(err);
    if !err.trim().is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&err);
    }
    let exit_code = status.and_then(|s| s.code());
    let output = keep_tail(&output);
    CheckOutcome {
        workdir: workdir.into(),
        problems: problems::parse(&output, workdir),
        command: script.to_string(),
        passed: !timed_out && status.is_some_and(|s| s.success()),
        exit_code,
        output,
        timed_out,
        duration: started.elapsed(),
    }
}

/// How long to wait for a check's output once its process group is gone.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Kills the process group led by `pid` (a no-op if it is already gone).
pub(crate) fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-9", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
}

impl Engine {
    /// Runs the project's check script for `thread_id` when there is one and
    /// either `always` is set (goal mode) or the thread's latest turn changed
    /// files. `None` means no check ran, which includes a check the user
    /// has not allowed yet (see [`Engine::trust_project_scripts`]).
    pub fn check_after_turn(
        &self,
        thread_id: &ThreadId,
        always: bool,
    ) -> Result<Option<CheckOutcome>> {
        let thread = self.thread_of(thread_id)?;
        let scripts = self.worktree_scripts(&thread)?;
        let Some(check) = scripts.check else {
            return Ok(None);
        };
        if !scripts.trusted {
            return Ok(None);
        }
        if !always {
            let items = self.inner.store.list_items(thread_id)?;
            let last = items.iter().map(|item| item.run_ordinal).max().unwrap_or(0);
            let changed = items
                .iter()
                .any(|item| item.run_ordinal == last && item.kind == ItemKind::FileChange);
            if !changed {
                return Ok(None);
            }
        }
        let workdir = self.workdir(&thread)?;
        let _use = self.use_folder(&workdir)?;
        Ok(Some(run_check_script(
            &check,
            &workdir,
            &scripts.env,
            CHECK_TIMEOUT,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passing_and_a_failing_check() {
        let dir = tempfile::tempdir().unwrap();
        let env = vec![("PERIHELION_TEST_VALUE".to_string(), "hello".to_string())];
        let ok = run_check_script(
            "echo \"$PERIHELION_TEST_VALUE\"",
            dir.path(),
            &env,
            Duration::from_secs(30),
        );
        assert!(ok.passed, "{ok:?}");
        assert_eq!(ok.exit_code, Some(0));
        assert!(ok.output.contains("hello"));

        let bad = run_check_script(
            "echo out; echo boom >&2; exit 3",
            dir.path(),
            &[],
            Duration::from_secs(30),
        );
        assert!(!bad.passed);
        assert_eq!(bad.exit_code, Some(3));
        assert!(bad.output.contains("out") && bad.output.contains("boom"));
        let prompt = bad.failure_prompt();
        assert!(prompt.contains("exit code 3"), "{prompt}");
        assert!(prompt.contains("boom"));
        assert_eq!(bad.tail(1), "boom");
    }

    #[test]
    fn a_slow_check_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let slow = run_check_script("sleep 5", dir.path(), &[], Duration::from_millis(200));
        assert!(slow.timed_out && !slow.passed);
        assert!(slow.duration < Duration::from_secs(4));
        assert!(slow.failure_prompt().contains("timed out"));
    }

    #[test]
    fn a_slow_check_with_children_is_stopped() {
        // `sleep` runs as the shell's child here, holding the output pipe.
        let dir = tempfile::tempdir().unwrap();
        let slow = run_check_script(
            "echo started; sleep 20; true",
            dir.path(),
            &[],
            Duration::from_millis(200),
        );
        assert!(slow.timed_out && !slow.passed);
        assert!(
            slow.duration < Duration::from_secs(10),
            "{:?}",
            slow.duration
        );
        assert!(slow.output.contains("started"));
    }

    #[test]
    fn a_background_process_does_not_hold_up_a_finished_check() {
        let dir = tempfile::tempdir().unwrap();
        let done = run_check_script(
            "echo ok; sleep 20 &",
            dir.path(),
            &[],
            Duration::from_secs(30),
        );
        assert!(done.passed, "{done:?}");
        assert!(
            done.duration < Duration::from_secs(10),
            "{:?}",
            done.duration
        );
        assert_eq!(done.output.trim(), "ok");
    }

    #[test]
    fn long_output_keeps_its_end() {
        let long = format!("{}END", "x".repeat(OUTPUT_TAIL * 2));
        let kept = keep_tail(&long);
        assert!(kept.ends_with("END"));
        assert!(kept.chars().count() <= OUTPUT_TAIL + 1);
    }
}
