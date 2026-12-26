//! Short commands with a deadline, and process groups. Blocking: call from a
//! background thread only.

use std::io::{Read, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Signals the one process `pid`, whatever its group.
pub(super) fn signal(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .args([format!("-{signal}"), "--".into(), pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The folder `pid` works in, `None` when the system won't say.
pub(super) fn cwd(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    return std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
    #[cfg(not(target_os = "linux"))]
    {
        let mut command = Command::new("/usr/sbin/lsof");
        command.args(["-a", "-d", "cwd", "-Fn", "-p", &pid.to_string()]);
        let out = output(command, Duration::from_secs(5)).ok()?;
        String::from_utf8_lossy(&out)
            .lines()
            .find_map(|line| line.strip_prefix('n'))
            .map(PathBuf::from)
    }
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

/// Reads `pipe` to its end, or to just past `limit`, which sets `over`.
fn drain(
    pipe: Option<impl Read + Send + 'static>,
    limit: usize,
    over: &Arc<AtomicBool>,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let over = over.clone();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe
                .take((limit as u64).saturating_add(1))
                .read_to_end(&mut bytes);
            if bytes.len() > limit {
                over.store(true, Ordering::SeqCst);
            }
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
    run_group(command, input, timeout, usize::MAX, started, &|| false)
}

/// [`run`], ending the group as soon as `cancelled` says so.
pub(super) fn run_while(
    command: Command,
    input: Option<&str>,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Output, String> {
    run_group(command, input, timeout, usize::MAX, &|_| {}, cancelled)
}

/// The most general one: more than `limit` bytes on stdout or stderr is an
/// error and ends the group.
pub(super) fn run_group(
    mut command: Command,
    input: Option<&str>,
    timeout: Duration,
    limit: usize,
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
    let over = Arc::new(AtomicBool::new(false));
    let stdout = drain(child.stdout.take(), limit, &over);
    let stderr = drain(child.stderr.take(), limit, &over);
    let too_much = || format!("{name} printed more than {limit} bytes");
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| format!("{name}: {e}"))? {
            Some(status) => break status,
            None if over.load(Ordering::SeqCst) => {
                end_group(&mut child, Duration::ZERO);
                return Err(too_much());
            }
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
    let out = Output {
        status,
        stdout: stdout.recv_timeout(grace).unwrap_or_default(),
        stderr: stderr.recv_timeout(grace).unwrap_or_default(),
    };
    // It may have ended before the loop saw the flag.
    if over.load(Ordering::SeqCst) {
        signal_group(child.id(), "KILL");
        return Err(too_much());
    }
    Ok(out)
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
