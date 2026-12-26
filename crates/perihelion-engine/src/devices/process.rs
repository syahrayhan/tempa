//! Short commands with a deadline, and process groups. Blocking: call from a
//! background thread only.

use std::io::{Read, Write as _};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Signals every process of the group Perihelion started with `pid` as its leader.
/// `kill(1)` keeps the engine free of a libc dependency.
pub(super) fn signal_group(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .args([format!("-{signal}"), "--".into(), format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Makes the child lead its own process group, so [`signal_group`] reaches its
/// helpers and nothing else.
pub(super) fn own_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Asks the group to end and kills what is left after `grace`.
pub(super) fn end_group(child: &mut Child, grace: Duration) {
    signal_group(child.id(), "TERM");
    let deadline = Instant::now() + grace;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    signal_group(child.id(), "KILL");
    let _ = child.kill();
    let _ = child.wait();
}

/// Every process and its command line, `None` when `ps` can't say.
pub(super) fn processes() -> Option<Vec<(u32, String)>> {
    let mut command = Command::new("ps");
    command.args(["-ax", "-ww", "-o", "pid=,command="]);
    let out = output(command, Duration::from_secs(5)).ok()?;
    Some(
        String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| {
                let (pid, command) = line.trim_start().split_once(' ')?;
                Some((pid.parse().ok()?, command.trim_start().to_owned()))
            })
            .collect(),
    )
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

/// Runs `command` to its end, or kills its group after `timeout`. `input` goes
/// to stdin, so a secret never shows in the process list.
pub(super) fn run(
    command: Command,
    input: Option<&str>,
    timeout: Duration,
) -> Result<Output, String> {
    run_tracked(command, input, timeout, &|_| {})
}

/// [`run`], telling `started` the group, so it can be ended from outside.
pub(super) fn run_tracked(
    command: Command,
    input: Option<&str>,
    timeout: Duration,
    started: &dyn Fn(u32),
) -> Result<Output, String> {
    run_group(command, input, timeout, started, &|| false)
}

/// [`run`], ending the group as soon as `cancelled` says so.
pub(super) fn run_while(
    command: Command,
    input: Option<&str>,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Output, String> {
    run_group(command, input, timeout, &|_| {}, cancelled)
}

pub(super) fn run_group(
    mut command: Command,
    input: Option<&str>,
    timeout: Duration,
    started: &dyn Fn(u32),
    cancelled: &dyn Fn() -> bool,
) -> Result<Output, String> {
    own_group(&mut command);
    let name = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("{name}: {e}"))?;
    started(child.id());
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A command that exits without reading stdin is not an error here.
        let _ = stdin.write_all(input.as_bytes());
    }
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| format!("{name}: {e}"))? {
            Some(status) => break status,
            None if cancelled() => {
                end_group(&mut child, Duration::ZERO);
                return Err(format!("{name} was cancelled"));
            }
            None if Instant::now() >= deadline => {
                end_group(&mut child, Duration::ZERO);
                return Err(format!(
                    "{name} did not finish within {} s",
                    timeout.as_secs()
                ));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // A helper that kept a pipe open (the adb server) must not stall the caller.
    let grace = Duration::from_secs(2);
    Ok(Output {
        status,
        stdout: stdout.recv_timeout(grace).unwrap_or_default(),
        stderr: stderr.recv_timeout(grace).unwrap_or_default(),
    })
}

/// [`run`], giving stdout, or the first line of stderr when the command fails.
pub(super) fn output(command: Command, timeout: Duration) -> Result<Vec<u8>, String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = run(command, None, timeout)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let reason = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| out.status.to_string(), str::to_owned);
    Err(format!("{name}: {reason}"))
}
