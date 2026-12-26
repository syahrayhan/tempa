//! Perihelion's own child processes: what they use and how to stop one.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A process Perihelion started, directly or through one it started.
#[derive(Debug, Clone, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// The program, plus the script an interpreter runs. Never the arguments,
    /// which can hold secrets.
    pub name: String,
    /// The share of one core, in percent.
    pub cpu: f32,
    pub memory_bytes: u64,
    pub age_secs: u64,
    /// Processor time used since it started.
    pub cpu_secs: f64,
    /// The start time as the system prints it. With `pid` it names one process
    /// even after the number is reused.
    pub started: String,
    /// The chat or terminal it works for; `None` is Perihelion itself.
    pub owner: Option<String>,
}

/// Every running process below this one.
///
/// Blocking: it runs `ps`.
pub fn child_processes() -> Result<Vec<Process>, String> {
    let mut all = processes_with_self()?;
    all.retain(|process| process.pid != std::process::id());
    Ok(all)
}

/// [`child_processes`] and this process.
///
/// Blocking: it runs `ps`.
pub fn processes_with_self() -> Result<Vec<Process>, String> {
    if cfg!(windows) {
        return Err("Listing processes is not supported on Windows.".into());
    }
    // Two reads: both `comm` and `command` may hold spaces, so each has to be
    // the last column of its own call.
    let (first, stats) = ps("pid=,ppid=,stat=,%cpu=,rss=,etime=,time=,lstart=,comm=")?;
    let (second, commands) = ps("pid=,command=")?;
    let commands: HashMap<u32, &str> = commands
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            Some((pid.parse().ok()?, command.trim_start()))
        })
        .collect();
    let all = stats
        .lines()
        .filter_map(|line| parse(line, &commands))
        .filter(|process| process.pid != first && process.pid != second)
        .collect();
    Ok(tree_of(all, std::process::id()))
}

/// The bytes `pid` has read from and written to disk since it started; `None`
/// where the system does not say.
#[cfg(target_os = "macos")]
pub fn disk_io(pid: u32) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: the buffer is the size that the V2 flavor writes.
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    // SAFETY: zeroed, and every field is a plain number.
    let info = (status == 0).then(|| unsafe { info.assume_init() })?;
    Some((info.ri_diskio_bytesread, info.ri_diskio_byteswritten))
}

/// The bytes `pid` has read from and written to disk since it started; `None`
/// where the system does not say.
#[cfg(not(target_os = "macos"))]
pub fn disk_io(pid: u32) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// Runs `ps` and returns its own process number with what it printed.
fn ps(columns: &str) -> Result<(u32, String), String> {
    let child = Command::new("ps")
        .args(["-axww", "-o", columns])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not list processes: {error}"))?;
    let pid = child.id();
    let output = child
        .wait_with_output()
        .map_err(|error| format!("Could not list processes: {error}"))?;
    if !output.status.success() {
        return Err("Could not list processes.".into());
    }
    Ok((pid, String::from_utf8_lossy(&output.stdout).into_owned()))
}

fn parse(line: &str, commands: &HashMap<u32, &str>) -> Option<Process> {
    let mut rest = line;
    let mut field = || {
        let text = rest.trim_start();
        let end = text.find(char::is_whitespace)?;
        let (value, tail) = text.split_at(end);
        rest = tail;
        Some(value)
    };
    let pid: u32 = field()?.parse().ok()?;
    let parent = field()?.parse().ok()?;
    // A zombie has ended; only its parent has not collected it yet.
    if field()?.starts_with('Z') {
        return None;
    }
    let cpu = field()?.parse().ok()?;
    let memory_kb: u64 = field()?.parse().ok()?;
    let age_secs = clock_secs(field()?)? as u64;
    let cpu_secs = clock_secs(field()?)?;
    let started = [field()?, field()?, field()?, field()?, field()?].join(" ");
    Some(Process {
        pid,
        parent,
        name: name(rest.trim(), commands.get(&pid).copied().unwrap_or("")),
        cpu,
        memory_bytes: memory_kb * 1024,
        age_secs,
        cpu_secs,
        started,
        owner: None,
    })
}

/// `[[days-]hours:]minutes:seconds`, the seconds with or without a fraction.
fn clock_secs(text: &str) -> Option<f64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse().ok()?, clock),
        None => (0u64, text),
    };
    let mut secs = 0.0;
    for part in clock.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days as f64 * 86_400.0 + secs)
}

fn name(program: &str, command: &str) -> String {
    let leaf = |path: &str| path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
    let program_name = leaf(program);
    if !matches!(
        program_name.as_str(),
        "node" | "bun" | "deno" | "python" | "python3" | "ruby" | "sh" | "bash" | "zsh"
    ) {
        return program_name;
    }
    let script = command.split_whitespace().skip(1).find(|word| {
        [".js", ".mjs", ".cjs", ".ts", ".py", ".rb", ".sh"]
            .iter()
            .any(|ext| word.ends_with(ext))
    });
    match script {
        Some(script) => format!("{program_name} {}", leaf(script)),
        None => program_name,
    }
}

fn tree_of(all: Vec<Process>, root: u32) -> Vec<Process> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in &all {
        children
            .entry(process.parent)
            .or_default()
            .push(process.pid);
    }
    let mut below = HashSet::new();
    let mut queue = vec![root];
    while let Some(parent) = queue.pop() {
        for pid in children.get(&parent).into_iter().flatten() {
            if *pid != root && below.insert(*pid) {
                queue.push(*pid);
            }
        }
    }
    all.into_iter()
        .filter(|process| process.pid == root || below.contains(&process.pid))
        .collect()
}

/// How long a process gets to leave before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);

/// How often the tree is listed again before stopping gives up on holding it
/// still.
const FREEZE_ROUNDS: u32 = 20;

/// Stops one process below this one, and every process below it. The parent is
/// signalled first, so that it cannot start a child again, and the list is read
/// until nothing new shows. The start time of each is read again right before
/// each signal, so a number that now means another process is left alone.
/// Perihelion's agents share its process group, so a group signal is not an option.
///
/// Blocking.
pub fn stop_process(pid: u32, started: &str) -> Result<(), String> {
    stop(|p| p.pid == pid && p.started == started, STOP_GRACE)
}

/// [`stop_process`] for a command this process started and has not collected
/// yet, so that its number is still its own; `grace` is how long it gets.
pub(crate) fn stop_child(pid: u32, grace: Duration) -> Result<(), String> {
    stop(|p| p.pid == pid, grace)
}

fn stop(target: impl Fn(&Process) -> bool, grace: Duration) -> Result<(), String> {
    let all = child_processes()?;
    let Some(target) = all.into_iter().find(|p| target(p)) else {
        return Err("That process has already ended.".into());
    };
    let mut tree = vec![target];
    // Held still first: a process that leaves takes the link to its children
    // with it, and one that stays may start new ones.
    let frozen = freeze(&mut tree);
    for process in &tree {
        send(process, "-TERM");
    }
    for process in &tree {
        send(process, "-CONT");
    }
    frozen?;
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && tree.iter().any(running) {
        std::thread::sleep(Duration::from_millis(100));
        // One may start another while it leaves.
        let known = tree.len();
        adopt(&mut tree)?;
        for process in &tree[known..] {
            send(process, "-TERM");
        }
    }
    if tree.iter().any(running) {
        // Killed whatever holding it still says.
        let frozen = freeze(&mut tree);
        for process in &tree {
            send(process, "-KILL");
        }
        frozen?;
        std::thread::sleep(Duration::from_millis(100));
    }
    if tree.iter().any(running) {
        return Err("Some processes below it are still running.".into());
    }
    Ok(())
}

/// Stops `tree` where it is, parents first, and everything below it.
fn freeze(tree: &mut Vec<Process>) -> Result<(), String> {
    for process in tree.iter() {
        send(process, "-STOP");
    }
    for _ in 0..FREEZE_ROUNDS {
        let known = tree.len();
        adopt(tree)?;
        if tree.len() == known {
            return Ok(());
        }
        for process in &tree[known..] {
            send(process, "-STOP");
        }
    }
    Err("It kept starting new processes.".into())
}

/// Adds the processes now listed below a member of `tree`. One whose parent
/// has gone is no longer below Perihelion; its number and start time still name it.
fn adopt(tree: &mut Vec<Process>) -> Result<(), String> {
    let all = child_processes()?;
    let mut next = 0;
    while next < tree.len() {
        if running(&tree[next]) {
            let parent = tree[next].pid;
            for child in all.iter().filter(|p| p.parent == parent) {
                if !tree
                    .iter()
                    .any(|p| p.pid == child.pid && p.started == child.started)
                {
                    tree.push(child.clone());
                }
            }
        }
        next += 1;
    }
    Ok(())
}

fn running(process: &Process) -> bool {
    started_at(process.pid).as_deref() == Some(process.started.as_str())
}

/// Signals `process` if its number still means it.
fn send(process: &Process, name: &str) {
    if running(process) {
        signal(process.pid, name);
    }
}

/// When the running process `pid` started, as `ps` prints it; `None` once it
/// has ended. Blocking.
pub fn started_at(pid: u32) -> Option<String> {
    let out = Command::new("ps")
        .args(["-o", "stat=,lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut fields = text.split_whitespace();
    // A zombie has ended; only its parent has not collected it yet.
    if fields.next()?.starts_with('Z') {
        return None;
    }
    Some(fields.collect::<Vec<_>>().join(" "))
}

fn signal(pid: u32, signal: &str) {
    // A failure means it ended in the meantime.
    let _ = Command::new("kill")
        .args([signal, &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32) -> Process {
        Process {
            pid,
            parent,
            name: String::new(),
            cpu: 0.0,
            memory_bytes: 0,
            age_secs: 0,
            cpu_secs: 0.0,
            started: String::new(),
            owner: None,
        }
    }

    #[test]
    fn strangers_are_not_listed() {
        let tree = tree_of(
            vec![
                process(1, 0),
                process(2, 1),
                process(3, 2),
                process(4, 2),
                process(9, 8),
            ],
            1,
        );
        assert_eq!(tree.iter().map(|p| p.pid).collect::<Vec<_>>(), [1, 2, 3, 4]);
    }

    #[test]
    fn a_line_of_ps_reads_and_an_interpreter_is_named_after_its_script() {
        let commands =
            HashMap::from([(7, "/Apps/My Tools/node /x/y/adapter.mjs --api-key=secret")]);
        let line = "  7     1 S    1.5  2048 1-02:03:04  2:05.50 Fri Dec 25 14:03:11 2026 /Apps/My Tools/node";
        let p = parse(line, &commands).expect("a process");
        assert_eq!(
            (p.pid, p.cpu, p.memory_bytes, p.age_secs, p.name.as_str()),
            (7, 1.5, 2_097_152, 93_784, "node adapter.mjs")
        );
        assert_eq!(p.started, "Fri Dec 25 14:03:11 2026");
        assert_eq!(p.cpu_secs, 125.5);
        assert!(parse(&line.replace(" S ", " Z "), &commands).is_none());
    }

    #[test]
    fn the_system_counts_this_processs_disk_traffic() {
        assert!(disk_io(std::process::id()).is_some());
        assert!(
            processes_with_self()
                .expect("list")
                .iter()
                .any(|p| p.pid == std::process::id())
        );
    }

    #[test]
    fn only_a_matching_child_is_stopped() {
        let mut child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let found = child_processes()
            .expect("list")
            .into_iter()
            .find(|p| p.pid == child.id())
            .expect("the child is listed");
        assert_eq!(found.name, "sleep");

        // Another start time is another process.
        assert!(stop_process(found.pid, "Thu Jan 1 00:00:00 1970").is_err());
        assert!(child.try_wait().expect("running").is_none());
        // Not below this process.
        assert!(stop_process(1, &found.started).is_err());

        stop_process(found.pid, &found.started).expect("stopped");
        assert!(!child.wait().expect("ended").success());
    }

    #[test]
    fn stopping_a_process_ends_those_below_it_too() {
        // One leaves when asked, one has to be killed.
        let script = "sleep 30 & (trap '' TERM; exec sleep 30) & wait";
        let mut child = Command::new("sh").args(["-c", script]).spawn().expect("sh");
        let deadline = Instant::now() + Duration::from_secs(10);
        let (parent, below) = loop {
            let all = child_processes().expect("list");
            let below: Vec<Process> = all
                .iter()
                .filter(|p| p.parent == child.id() && p.name == "sleep")
                .cloned()
                .collect();
            if below.len() == 2 {
                let parent = all.into_iter().find(|p| p.pid == child.id());
                break (parent.expect("the shell is listed"), below);
            }
            assert!(Instant::now() < deadline, "the shell starts its sleeps");
        };

        stop_process(parent.pid, &parent.started).expect("stopped");
        child.wait().expect("ended");
        std::thread::sleep(Duration::from_millis(200));
        for process in below {
            assert_eq!(started_at(process.pid), None, "{} lives on", process.pid);
        }
    }

    #[test]
    fn a_parent_that_restarts_its_child_leaves_nothing_behind() {
        // A number no other test run uses names this loop's sleeps.
        let secs = (400_000 + std::process::id()).to_string();
        let script = format!("while true; do sleep {secs}; done");
        let mut child = Command::new("sh")
            .args(["-c", &script])
            .spawn()
            .expect("sh");
        let sleeps = || -> Vec<String> {
            let (_, all) = ps("pid=,stat=,command=").expect("list");
            all.lines()
                .filter(|line| line.ends_with(&format!("sleep {secs}")))
                .filter(|line| {
                    !line
                        .split_whitespace()
                        .nth(1)
                        .is_some_and(|s| s.starts_with('Z'))
                })
                .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
                .collect()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while sleeps().is_empty() {
            assert!(Instant::now() < deadline, "the loop starts");
        }
        let parent = child_processes()
            .expect("list")
            .into_iter()
            .find(|p| p.pid == child.id())
            .expect("the shell is listed");

        let stopped = stop_process(parent.pid, &parent.started);
        std::thread::sleep(Duration::from_millis(300));
        let left = sleeps();
        for pid in &left {
            signal(pid.parse().expect("a pid"), "-KILL");
        }
        let _ = child.kill();
        let _ = child.wait();
        stopped.expect("stopped");
        assert_eq!(left, Vec::<String>::new());
    }
}
