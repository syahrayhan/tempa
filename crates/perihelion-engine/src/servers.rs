//! What a chat's processes serve: the TCP ports they listen on.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};

use perihelion_acp::processes::{Process, child_processes};

/// A process of a chat that listens on a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub pid: u32,
    /// With `pid`, names one process for `stop_process`.
    pub started: String,
    pub name: String,
    pub port: u16,
    /// It runs in or below one of the terminals. Chats in one folder share
    /// those, so it may have been started while another of them was open.
    pub from_terminal: bool,
}

/// The processes below `agents`, and those in or below `terminals`. An agent
/// itself is never one: stopping it would end the chat's turn.
fn of_the_chat<'a>(all: &'a [Process], agents: &[u32], terminals: &[u32]) -> Vec<&'a Process> {
    let parents: HashMap<u32, u32> = all.iter().map(|p| (p.pid, p.parent)).collect();
    all.iter()
        .filter(|process| {
            if agents.contains(&process.pid) {
                return false;
            }
            let mut pid = process.pid;
            // Bounded, so a cycle from a reused number cannot hang.
            for _ in 0..=parents.len() {
                if terminals.contains(&pid) || agents.contains(&pid) {
                    return true;
                }
                let Some(parent) = parents.get(&pid) else {
                    break;
                };
                pid = *parent;
            }
            false
        })
        .collect()
}

/// The `(pid, port)` pairs in what `lsof -Fpn` printed, each once.
fn listening(output: &str) -> Vec<(u32, u16)> {
    let mut pid = None;
    let mut seen = HashSet::new();
    let mut ports = Vec::new();
    for line in output.lines() {
        if let Some(number) = line.strip_prefix('p') {
            pid = number.parse().ok();
        } else if let Some(address) = line.strip_prefix('n')
            && let Some(pid) = pid
            && let Some(port) = address
                .rsplit_once(':')
                .and_then(|(_, port)| port.parse().ok())
            && seen.insert((pid, port))
        {
            ports.push((pid, port));
        }
    }
    ports
}

/// The servers of a chat whose agents run as `agents` and whose terminals as
/// `terminals`, by port. Empty where the system has no `lsof`.
///
/// Blocking: it runs `ps` and `lsof`.
pub fn listening_servers(agents: &[u32], terminals: &[u32]) -> Result<Vec<Server>, String> {
    if agents.is_empty() && terminals.is_empty() {
        return Ok(Vec::new());
    }
    let all = child_processes()?;
    let mine = of_the_chat(&all, agents, terminals);
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    let in_terminals: HashSet<u32> = of_the_chat(&all, &[], terminals)
        .iter()
        .map(|p| p.pid)
        .collect();
    let pids: Vec<String> = mine.iter().map(|p| p.pid.to_string()).collect();
    let lsof = if cfg!(target_os = "macos") {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    // It fails when nothing listens, so only what it printed counts.
    let output = Command::new(lsof)
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fpn", "-p"])
        .arg(pids.join(","))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("Could not list servers: {error}"))?;
    let mut servers: Vec<Server> = listening(&String::from_utf8_lossy(&output.stdout))
        .into_iter()
        .filter_map(|(pid, port)| {
            let process = mine.iter().find(|p| p.pid == pid)?;
            Some(Server {
                pid,
                started: process.started.clone(),
                name: process.name.clone(),
                port,
                from_terminal: in_terminals.contains(&pid),
            })
        })
        .collect();
    servers.sort_by_key(|server| (server.port, server.pid));
    Ok(servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_chats_processes_count_and_never_its_agent() {
        let process = |pid, parent| Process {
            pid,
            parent,
            name: String::new(),
            cpu: 0.0,
            memory_bytes: 0,
            age_secs: 0,
            cpu_secs: 0.0,
            started: String::new(),
            owner: None,
        };
        // 10 is the agent, 20 a terminal, 30 someone else's.
        let all = [
            process(10, 1),
            process(11, 10),
            process(12, 11),
            process(20, 1),
            process(21, 20),
            process(30, 1),
            process(31, 30),
        ];
        let pids: Vec<u32> = of_the_chat(&all, &[10], &[20])
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, [11, 12, 20, 21]);
    }

    #[test]
    fn ports_are_read_once_each() {
        let said = "p11\nf3\nn*:3000\nf4\nn[::1]:3000\np12\nf5\nn127.0.0.1:5173\nnnonsense\n";
        assert_eq!(listening(said), [(11, 3000), (12, 5173)]);
        assert!(listening("").is_empty());
    }

    /// A server started below a terminal is found, and stopping it by number
    /// and start time ends it and nothing else.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_server_below_a_terminal_is_listed_and_stopped() {
        use perihelion_acp::processes::stop_process;
        use std::time::{Duration, Instant};

        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut shell = Command::new("/bin/sh")
            .args(["-c", &format!("/usr/bin/nc -l 127.0.0.1 {port}; sleep 30")])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let found = loop {
            let found = listening_servers(&[], &[shell.id()]).unwrap();
            if !found.is_empty() {
                break found;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "no server");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].port, port);
        assert!(found[0].from_terminal);
        assert!(stop_process(found[0].pid, "another start time").is_err());
        stop_process(found[0].pid, &found[0].started).unwrap();
        assert!(listening_servers(&[], &[shell.id()]).unwrap().is_empty());
        assert!(shell.try_wait().unwrap().is_none(), "the terminal stays");
        let _ = shell.kill();
        let _ = shell.wait();
    }
}
