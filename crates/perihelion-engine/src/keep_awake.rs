//! Keeps the computer from sleeping while agents work: a child process holds
//! the operating system's sleep inhibitor. It watches Perihelion's own process, so
//! the hold ends even when Perihelion crashes.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Wait before another try when the inhibitor cannot start or exits by itself.
const RETRY: Duration = Duration::from_secs(60);

type CommandFor = fn(u32) -> Option<Command>;

/// Releases its hold when dropped.
pub struct KeepAwake {
    command: CommandFor,
    child: Option<Child>,
    failed: Option<Instant>,
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self {
            command: inhibitor,
            child: None,
            failed: None,
        }
    }
}

impl KeepAwake {
    /// Holds the inhibitor while `wanted`, and releases it at once otherwise.
    pub fn set(&mut self, wanted: bool) {
        if !wanted {
            self.release();
            self.failed = None;
            return;
        }
        if let Some(child) = &mut self.child {
            if matches!(child.try_wait(), Ok(None)) {
                return;
            }
            log::warn!("the sleep inhibitor stopped by itself");
            self.child = None;
            self.failed = Some(Instant::now());
        }
        if self.failed.is_some_and(|at| at.elapsed() < RETRY) {
            return;
        }
        let Some(mut command) = (self.command)(std::process::id()) else {
            return;
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        match command.spawn() {
            Ok(child) => self.child = Some(child),
            Err(error) => {
                log::warn!("couldn't keep the computer awake: {error}");
                self.failed = Some(Instant::now());
            }
        }
    }

    /// Whether an inhibitor process is running for Perihelion.
    pub fn holding(&self) -> bool {
        self.child.is_some()
    }

    /// The inhibitor's process id.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    fn release(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // The whole group: `systemd-inhibit` has a shell under it.
        crate::check::kill_group(child.id());
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.release();
    }
}

/// The command that inhibits sleep for as long as process `owner` lives.
/// `None` where Perihelion knows no way to do it.
fn inhibitor(owner: u32) -> Option<Command> {
    if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/caffeinate");
        command.args(["-i", "-w"]).arg(owner.to_string());
        Some(command)
    } else if cfg!(target_os = "linux") {
        let mut command = Command::new("systemd-inhibit");
        command
            .args([
                "--what=sleep",
                "--who=Perihelion",
                "--why=Agents are working",
                "--mode=block",
                "sh",
                "-c",
                "while kill -0 \"$0\" 2>/dev/null; do sleep 5; done",
            ])
            .arg(owner.to_string());
        Some(command)
    } else if cfg!(windows) {
        // ES_CONTINUOUS | ES_SYSTEM_REQUIRED, held until the script ends.
        let script = format!(
            "$t = Add-Type -Name Power -Namespace Perihelion -PassThru -MemberDefinition \
             '[DllImport(\"kernel32.dll\")] public static extern uint SetThreadExecutionState(uint f);'; \
             [void]$t::SetThreadExecutionState([uint32]2147483649); Wait-Process -Id {owner}"
        );
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        Some(command)
    } else {
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sleeper(_: u32) -> Option<Command> {
        let mut command = Command::new("sleep");
        command.arg("30");
        Some(command)
    }

    fn alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn holds_one_process_while_wanted_and_ends_it_at_once() {
        let mut awake = KeepAwake {
            command: sleeper,
            child: None,
            failed: None,
        };
        awake.set(false);
        assert!(!awake.holding());
        awake.set(true);
        let pid = awake.pid().unwrap();
        awake.set(true);
        assert_eq!(awake.pid(), Some(pid));
        awake.set(false);
        assert!(!awake.holding() && !alive(pid));
        awake.set(true);
        let pid = awake.pid().unwrap();
        drop(awake);
        assert!(!alive(pid));
    }

    #[test]
    fn a_missing_inhibitor_is_not_retried_at_once() {
        fn missing(_: u32) -> Option<Command> {
            Some(Command::new("/nonexistent/inhibitor"))
        }
        let mut awake = KeepAwake {
            command: missing,
            child: None,
            failed: None,
        };
        awake.set(true);
        assert!(!awake.holding() && awake.failed.is_some());
    }
}
