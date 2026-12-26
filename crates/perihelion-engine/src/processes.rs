//! What a child process works for: the chat or terminal that started it.

use std::collections::HashMap;

use perihelion_acp::processes::{Process, disk_io, processes_with_self};
use perihelion_core::{ThreadId, now_ms};

use crate::Engine;

/// What a process the app started itself belongs to.
#[derive(Debug, Clone)]
pub enum ProcessOwner {
    Chat(ThreadId),
    Named(String),
}

/// Gives each process the owner of the closest ancestor (or itself) that has one.
fn assign_owners(processes: &mut [Process], roots: &HashMap<u32, String>) {
    let parents: HashMap<u32, u32> = processes.iter().map(|p| (p.pid, p.parent)).collect();
    for process in processes {
        let mut pid = process.pid;
        // Bounded, so a cycle from a reused number cannot hang.
        for _ in 0..=parents.len() {
            if let Some(owner) = roots.get(&pid) {
                process.owner = Some(owner.clone());
                break;
            }
            let Some(parent) = parents.get(&pid) else {
                break;
            };
            pid = *parent;
        }
    }
}

impl Engine {
    /// The child processes with the chat or terminal each works for, the
    /// biggest first.
    ///
    /// Blocking.
    pub fn processes(&self, roots: &[(u32, ProcessOwner)]) -> Result<Vec<Process>, String> {
        let mut processes = processes_with_self()?;
        let roots = roots
            .iter()
            .map(|(pid, owner)| {
                let label = match owner {
                    ProcessOwner::Chat(id) => self
                        .thread_of(id)
                        .map_or_else(|_| "A chat".to_string(), |thread| thread.title),
                    ProcessOwner::Named(name) => name.clone(),
                };
                (*pid, label)
            })
            .collect();
        assign_owners(&mut processes, &roots);
        self.resource_log().record(now_ms(), &processes, disk_io);
        processes.retain(|p| p.pid != std::process::id());
        processes.sort_by_key(|p| std::cmp::Reverse(p.memory_bytes));
        Ok(processes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_reach_down_the_tree() {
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
        let mut below = [process(2, 1), process(3, 2), process(4, 2)];
        assign_owners(&mut below, &HashMap::from([(3, "Fix the bug".to_string())]));
        let owners: Vec<_> = below.iter().map(|p| p.owner.as_deref()).collect();
        assert_eq!(owners, [None, Some("Fix the bug"), None]);
    }
}
