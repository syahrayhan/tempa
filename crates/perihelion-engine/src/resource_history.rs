//! What Perihelion and the programs it started used over the last hour. Kept in
//! memory only, and filled only while the process list or the history is shown.

use std::collections::{HashMap, VecDeque};
use std::sync::MutexGuard;

use perihelion_acp::processes::Process;
use perihelion_core::{TimestampMs, now_ms};

use crate::Engine;

const RETENTION_MS: i64 = 60 * 60 * 1000;
/// After a longer pause the counters start afresh, so that what was used in it
/// is not put on one sample.
const GAP_MS: i64 = 10_000;
/// The processes listed for a window, the busiest first.
const LISTED: usize = 20;
/// The processes kept of one sample: so many of the most CPU, memory and disk
/// traffic. Its totals count all of them.
/// shortcut: with hundreds of busy processes a steady one below the first ten
/// is not listed; keep a sum per process and bar if that ever matters.
const KEPT: [usize; 3] = [10, 10, 5];

/// A period of the history, and the length of one bar in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceWindow {
    pub minutes: u32,
    pub bucket_secs: u32,
}

/// The periods T3 Code offers.
pub const RESOURCE_WINDOWS: [ResourceWindow; 4] = [
    ResourceWindow {
        minutes: 5,
        bucket_secs: 15,
    },
    ResourceWindow {
        minutes: 15,
        bucket_secs: 30,
    },
    ResourceWindow {
        minutes: 30,
        bucket_secs: 60,
    },
    ResourceWindow {
        minutes: 60,
        bucket_secs: 120,
    },
];

/// Totals over all processes; CPU in percent of one core.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ResourceBucket {
    pub cpu_average: f32,
    pub cpu_peak: f32,
    pub memory_peak: u64,
    pub read: u64,
    pub written: u64,
}

/// What one process used in the window.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceProcess {
    pub pid: u32,
    pub name: String,
    pub owner: Option<String>,
    pub cpu_secs: f64,
    pub cpu_peak: f32,
    pub memory_peak: u64,
    pub read: u64,
    pub written: u64,
    pub samples: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ResourceHistory {
    /// The whole window as one bar.
    pub total: ResourceBucket,
    /// Oldest first; one without samples is all zeros.
    pub buckets: Vec<ResourceBucket>,
    pub processes: Vec<ResourceProcess>,
}

/// A process at one sample, with what it used since the sample before.
struct Used {
    key: (u32, String),
    name: String,
    owner: Option<String>,
    cpu: f32,
    memory: u64,
    cpu_secs: f64,
    read: u64,
    written: u64,
}

struct Sample {
    at: TimestampMs,
    cpu: f32,
    memory: u64,
    read: u64,
    written: u64,
    /// The top ones only, see [`KEPT`].
    processes: Vec<Used>,
}

/// What a process is ranked by, the second to break a tie.
type Weight = fn(&Used) -> (f64, f64);

/// The processes of a sample worth listing.
fn busiest(used: Vec<Used>) -> Vec<Used> {
    let mut keep = vec![false; used.len()];
    let mut order: Vec<usize> = (0..used.len()).collect();
    let weights: [Weight; 3] = [
        |u| (u.cpu_secs, f64::from(u.cpu)),
        |u| (u.memory as f64, 0.0),
        |u| ((u.read + u.written) as f64, 0.0),
    ];
    for (weight, count) in weights.into_iter().zip(KEPT) {
        order.sort_by(|&a, &b| {
            let (a, b) = (weight(&used[a]), weight(&used[b]));
            b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1))
        });
        for &index in order.iter().take(count) {
            keep[index] = true;
        }
    }
    let mut keep = keep.into_iter();
    used.into_iter()
        .filter(|_| keep.next() == Some(true))
        .collect()
}

#[derive(Default)]
pub(crate) struct ResourceLog {
    samples: VecDeque<Sample>,
    /// CPU seconds and bytes read and written, as last seen.
    counters: HashMap<(u32, String), (f64, u64, u64)>,
}

impl ResourceLog {
    pub(crate) fn record(
        &mut self,
        at: TimestampMs,
        processes: &[Process],
        disk_io: impl Fn(u32) -> Option<(u64, u64)>,
    ) {
        if self
            .samples
            .back()
            .is_none_or(|last| !(0..=GAP_MS).contains(&(at - last.at)))
        {
            self.counters.clear();
        }
        let mut counters = HashMap::new();
        let used: Vec<Used> = processes
            .iter()
            .map(|process| {
                let key = (process.pid, process.started.clone());
                let (read, written) = disk_io(process.pid).unwrap_or_default();
                let now = (process.cpu_secs, read, written);
                let before = self.counters.get(&key).copied().unwrap_or(now);
                counters.insert(key.clone(), now);
                Used {
                    key,
                    name: process.name.clone(),
                    owner: process.owner.clone(),
                    cpu: process.cpu,
                    memory: process.memory_bytes,
                    cpu_secs: (now.0 - before.0).max(0.0),
                    read: now.1.saturating_sub(before.1),
                    written: now.2.saturating_sub(before.2),
                }
            })
            .collect();
        self.counters = counters;
        // A clock that went back leaves samples from the future; drop them.
        self.samples
            .retain(|sample| sample.at <= at && at - sample.at < RETENTION_MS);
        self.samples.push_back(Sample {
            at,
            cpu: used.iter().fold(0.0, |sum, p| sum + p.cpu),
            memory: used.iter().map(|p| p.memory).sum(),
            read: used.iter().map(|p| p.read).sum(),
            written: used.iter().map(|p| p.written).sum(),
            processes: busiest(used),
        });
    }

    pub(crate) fn history(&self, now: TimestampMs, window: ResourceWindow) -> ResourceHistory {
        let span = i64::from(window.minutes) * 60_000;
        let step = i64::from(window.bucket_secs) * 1000;
        let start = now - span;
        let mut buckets = vec![ResourceBucket::default(); (span / step) as usize];
        let mut counts = vec![0u32; buckets.len()];
        let mut total = ResourceBucket::default();
        let mut total_count = 0u32;
        let mut processes: HashMap<&(u32, String), ResourceProcess> = HashMap::new();
        for sample in &self.samples {
            if sample.at < start || sample.at > now {
                continue;
            }
            let index = (((sample.at - start) / step) as usize).min(buckets.len() - 1);
            let Sample {
                cpu,
                memory,
                read,
                written,
                ..
            } = *sample;
            for bucket in [&mut buckets[index], &mut total] {
                // A sum until the count is known.
                bucket.cpu_average += cpu;
                bucket.cpu_peak = bucket.cpu_peak.max(cpu);
                bucket.memory_peak = bucket.memory_peak.max(memory);
                bucket.read += read;
                bucket.written += written;
            }
            counts[index] += 1;
            total_count += 1;
            for used in &sample.processes {
                let row = processes
                    .entry(&used.key)
                    .or_insert_with(|| ResourceProcess {
                        pid: used.key.0,
                        name: used.name.clone(),
                        owner: None,
                        cpu_secs: 0.0,
                        cpu_peak: 0.0,
                        memory_peak: 0,
                        read: 0,
                        written: 0,
                        samples: 0,
                    });
                row.owner.clone_from(&used.owner);
                row.cpu_secs += used.cpu_secs;
                row.cpu_peak = row.cpu_peak.max(used.cpu);
                row.memory_peak = row.memory_peak.max(used.memory);
                row.read += used.read;
                row.written += used.written;
                row.samples += 1;
            }
        }
        for (bucket, count) in buckets.iter_mut().zip(counts) {
            bucket.cpu_average /= count.max(1) as f32;
        }
        total.cpu_average /= total_count.max(1) as f32;
        let mut processes: Vec<_> = processes.into_values().collect();
        processes.sort_by(|a, b| {
            b.cpu_secs
                .total_cmp(&a.cpu_secs)
                .then(b.memory_peak.cmp(&a.memory_peak))
                .then(a.pid.cmp(&b.pid))
        });
        processes.truncate(LISTED);
        ResourceHistory {
            total,
            buckets,
            processes,
        }
    }
}

impl Engine {
    pub(crate) fn resource_log(&self) -> MutexGuard<'_, ResourceLog> {
        self.inner
            .resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// What was sampled in the last `window`. Each [`Engine::processes`] call
    /// is one sample.
    pub fn resource_history(&self, window: ResourceWindow) -> ResourceHistory {
        self.resource_log().history(now_ms(), window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, cpu: f32, memory_bytes: u64, cpu_secs: f64) -> Process {
        Process {
            pid,
            parent: 1,
            name: format!("p{pid}"),
            cpu,
            memory_bytes,
            age_secs: 0,
            cpu_secs,
            started: "then".into(),
            owner: None,
        }
    }

    #[test]
    fn the_history_holds_an_hour_of_peaks_averages_and_traffic() {
        let five = RESOURCE_WINDOWS[0];
        let mut log = ResourceLog::default();
        let start = 1_000_000_000;
        // The first sight of a counter is not traffic.
        log.record(start, &[process(2, 10.0, 100, 5.0)], |_| Some((1000, 2000)));
        log.record(
            start + 2000,
            &[process(2, 30.0, 300, 6.5), process(3, 5.0, 50, 9.0)],
            |pid| Some(if pid == 2 { (1500, 2100) } else { (7, 7) }),
        );
        let history = log.history(start + 2000, five);
        assert_eq!(history.buckets.len(), 20);
        assert_eq!(history.total, history.buckets[19]);
        assert_eq!(
            history.total,
            ResourceBucket {
                cpu_average: 22.5,
                cpu_peak: 35.0,
                memory_peak: 350,
                read: 500,
                written: 100,
            }
        );
        let first = &history.processes[0];
        assert_eq!(
            (first.pid, first.cpu_secs, first.cpu_peak, first.memory_peak),
            (2, 1.5, 30.0, 300)
        );
        assert_eq!((first.read, first.written, first.samples), (500, 100, 2));

        // What was used during a pause is not put on the sample after it.
        log.record(start + 600_000, &[process(2, 1.0, 1, 100.0)], |_| {
            Some((9000, 9000))
        });
        let history = log.history(start + 600_000, five);
        assert_eq!((history.total.read, history.total.written), (0, 0));
        assert_eq!(history.processes[0].cpu_secs, 0.0);
        assert_eq!(history.processes[0].samples, 1);
        // The hour still has the earlier two; more than an hour later it does not.
        let hour = RESOURCE_WINDOWS[3];
        assert_eq!(log.history(start + 600_000, hour).total.cpu_peak, 35.0);
        log.record(start + RETENTION_MS + 700_000, &[], |_| None);
        assert_eq!(log.samples.len(), 1);
    }

    #[test]
    fn a_sample_keeps_its_top_processes_and_counts_all_of_them() {
        let mut log = ResourceLog::default();
        let all: Vec<Process> = (0..500)
            .map(|pid| process(pid, pid as f32, u64::from(500 - pid), 0.0))
            .collect();
        log.record(1_000, &all, |_| None);
        let sample = &log.samples[0];
        assert_eq!(sample.processes.len(), 20);
        assert_eq!(sample.memory, (1..=500).sum::<u64>());
        let history = log.history(1_000, RESOURCE_WINDOWS[0]);
        assert_eq!(history.total.cpu_peak, (0..500).sum::<u32>() as f32);
        assert!(history.processes.iter().any(|p| p.pid == 499));
    }
}
