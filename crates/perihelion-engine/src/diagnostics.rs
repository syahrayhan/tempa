//! An opt-in local diagnostic sink. There is no general-purpose logging API here:
//! the only accepted input is a fixed operation/outcome and a bucketed duration.
mod export;
mod storage;

pub use export::OtlpExport;

use crate::Engine;
use perihelion_store::Store;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PREF: &str = "local_diagnostics_v1";
const QUEUE: usize = 128;
pub const RETENTION_DAYS: u32 = 7;
pub const MAX_LOCAL_KIB: u64 = RETENTION_DAYS as u64 * storage::MAX_SLOT_BYTES / 1024;
const SCHEMA: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Operation {
    AgentConnect,
    FirstResponse,
    AgentTurn,
    ApprovalWait,
}

impl Operation {
    const ALL: [Self; 4] = [
        Self::AgentConnect,
        Self::FirstResponse,
        Self::AgentTurn,
        Self::ApprovalWait,
    ];
    const fn label(self) -> &'static str {
        match self {
            Self::AgentConnect => "Agent startup & handshake",
            Self::FirstResponse => "First assistant response",
            Self::AgentTurn => "Assistant turn",
            Self::ApprovalWait => "Approval wait",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Outcome {
    Success,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum DurationBucket {
    Under100Ms,
    Under500Ms,
    Under2s,
    Under10s,
    Under60s,
    Over60s,
}
impl DurationBucket {
    const LABELS: [&str; 6] = [
        "<100 ms",
        "100–499 ms",
        "0.5–<2 s",
        "2–<10 s",
        "10–<60 s",
        "60 s or more",
    ];
    fn bucket(elapsed: Duration) -> Self {
        match elapsed.as_millis() {
            0..=99 => Self::Under100Ms,
            100..=499 => Self::Under500Ms,
            500..=1999 => Self::Under2s,
            2000..=9999 => Self::Under10s,
            10000..=59999 => Self::Under60s,
            _ => Self::Over60s,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    schema: u8,
    utc_day: u32,
    /// Minutes since 1970, for `trace summary --since`; older samples have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    utc_minute: Option<u32>,
    operation: Operation,
    outcome: Outcome,
    duration_bucket: DurationBucket,
}

fn utc_minute() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |clock| {
            u32::try_from(clock.as_secs() / 60).unwrap_or(u32::MAX)
        })
}

fn utc_day() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |clock| {
            u32::try_from(clock.as_secs() / 86_400).unwrap_or(u32::MAX)
        })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stopwatch {
    revision: u64,
    started: Instant,
}

#[derive(Clone, Debug, Default)]
struct Stat {
    count: u64,
    failed: u64,
    cancelled: u64,
    durations: [u64; 6],
}
impl Stat {
    fn percentile(&self, percent: u64) -> &'static str {
        if self.count == 0 {
            return "—";
        }
        let rank = (self.count * percent).div_ceil(100);
        let mut cumulative = 0;
        for (count, label) in self.durations.into_iter().zip(DurationBucket::LABELS) {
            cumulative += count;
            if cumulative >= rank {
                return label;
            }
        }
        "—"
    }
}

/// Nothing in this report is copied until the user explicitly requests it.
/// The format is an aggregate, not a log dump, and takes no runtime strings.
#[derive(Clone, Debug, Default)]
pub struct DiagnosticSummary {
    enabled: bool,
    stats: [Stat; 4],
    dropped: u64,
    storage_failed: bool,
}
impl DiagnosticSummary {
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn has_samples(&self) -> bool {
        self.stats.iter().any(|stat| stat.count > 0)
    }
    pub fn storage_failed(&self) -> bool {
        self.storage_failed
    }
    pub fn redacted_text(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!(
            "Perihelion diagnostic summary v{SCHEMA}\nPerihelion {} · {} ({})\nLocal collection: {}\nRetention: up to {RETENTION_DAYS} days ({MAX_LOCAL_KIB} KiB max)\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            if self.enabled { "on" } else { "off" }
        );
        if !self.has_samples() {
            text.push_str("\nNo operation samples recorded.\n");
        }
        for (op, stat) in Operation::ALL
            .into_iter()
            .zip(&self.stats)
            .filter(|(_, stat)| stat.count > 0)
        {
            let _ = writeln!(
                text,
                "\n{}: {} recorded, {} failed, {} cancelled\n  p50 {}, p95 {}",
                op.label(),
                stat.count,
                stat.failed,
                stat.cancelled,
                stat.percentile(50),
                stat.percentile(95)
            );
        }
        if self.dropped > 0 {
            let _ = writeln!(text, "\nSamples not stored this launch: {}", self.dropped);
        }
        if self.storage_failed {
            text.push_str("\nLocal storage was not fully accessible.\n");
        }
        text
    }
    /// The busiest spans, as T3 Code's `t3 trace summary` prints them. A span is kept with
    /// its day and the bucket of its duration, so there are no times and no rate per minute.
    fn table(&self, limit: usize, window: &str) -> String {
        let mut spans: Vec<_> = Operation::ALL
            .into_iter()
            .zip(&self.stats)
            .filter(|(_, stat)| stat.count > 0)
            .collect();
        spans.sort_by_key(|(op, stat)| (Reverse(stat.count), op.label()));
        let total: u64 = spans.iter().map(|(_, stat)| stat.count).sum();
        let header = [
            "span",
            "count",
            "p50",
            "p90",
            "max",
            "interrupted",
            "failed",
        ];
        let mut table = vec![header.map(str::to_string)];
        table.extend(spans.iter().take(limit).map(|(op, stat)| {
            [
                op.label().to_string(),
                stat.count.to_string(),
                stat.percentile(50).to_string(),
                stat.percentile(90).to_string(),
                stat.percentile(100).to_string(),
                stat.cancelled.to_string(),
                stat.failed.to_string(),
            ]
        }));
        let widths: [usize; 7] = std::array::from_fn(|column| {
            (table.iter().map(|row| row[column].chars().count()))
                .max()
                .unwrap_or_default()
        });
        let plural = if total == 1 { "span" } else { "spans" };
        let mut text = format!("{total} {plural} recorded in the last {window}.\n");
        for row in table {
            let cells: Vec<String> = row
                .iter()
                .zip(widths)
                .enumerate()
                .map(|(column, (cell, width))| match column {
                    0 => format!("{cell:<width$}"),
                    _ => format!("{cell:>width$}"),
                })
                .collect();
            text.push('\n');
            text.push_str(&cells.join("  "));
        }
        let hidden = spans.len().saturating_sub(limit);
        if hidden > 0 {
            let names = if hidden == 1 { "name" } else { "names" };
            text.push_str(&format!(
                "\n\n{hidden} more span {names}. Use --limit to show more."
            ));
        }
        text
    }
    fn add(&mut self, event: Event) {
        let stat = &mut self.stats[event.operation as usize];
        stat.count += 1;
        stat.failed += u64::from(event.outcome == Outcome::Failed);
        stat.cancelled += u64::from(event.outcome == Outcome::Cancelled);
        stat.durations[event.duration_bucket as usize] += 1;
    }
}

/// What `perihelion trace summary` prints for the data folder `dir`. It only reads, so it
/// needs no running app. `since` is how far back to look and how it was written.
pub fn trace_summary(dir: &Path, limit: usize, since: Option<(u32, &str)>) -> io::Result<String> {
    let mut summary = DiagnosticSummary::default();
    let from = since.map(|(minutes, _)| utc_minute().saturating_sub(minutes));
    let read = storage::Slots::new(dir.to_path_buf()).read_events(utc_day(), |event| {
        if from.is_none_or(|from| event.utc_minute.is_some_and(|at| at >= from)) {
            summary.add(event);
        }
    });
    if !summary.has_samples() {
        read?;
        return Ok(format!(
            "No spans found in {}. Perihelion records them only while \
             \"Collect local operation diagnostics\" is on in Settings.",
            dir.join(storage::FOLDER).display()
        ));
    }
    let all = format!("{RETENTION_DAYS} days");
    let mut text = summary.table(limit, since.map_or(all.as_str(), |(_, window)| window));
    // One damaged file does not hide the others.
    if let Err(error) = read {
        text.push_str(&format!("\n\nNot every file could be read: {error}."));
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticControl {
    Preview,
    SetEnabled(bool),
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticError {
    Busy,
    Unavailable,
    CouldNotChangePreference,
    CouldNotClear,
}
impl std::fmt::Display for DiagnosticError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Busy => "Diagnostics are busy. Try again shortly.",
            Self::Unavailable => "Local diagnostics are unavailable.",
            Self::CouldNotChangePreference => "Could not save the local diagnostics preference.",
            Self::CouldNotClear => "Could not clear all local diagnostic files.",
        })
    }
}

pub type DiagnosticReply = Result<DiagnosticSummary, DiagnosticError>;
enum Command {
    Record(u64, Event),
    Control(DiagnosticControl, async_channel::Sender<DiagnosticReply>),
}

#[derive(Default)]
struct State {
    enabled: AtomicBool,
    revision: AtomicU64,
    dropped: AtomicU64,
}

pub(crate) struct Diagnostics {
    state: Arc<State>,
    tx: mpsc::SyncSender<Command>,
    unsent: std::sync::Mutex<export::Unsent>,
}
impl Diagnostics {
    fn start(dir: PathBuf, store: Arc<Store>) -> io::Result<Self> {
        let state = Arc::new(State::default());
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        std::thread::Builder::new()
            .name("perihelion-diagnostics".into())
            .spawn({
                let state = state.clone();
                move || run_worker(dir, store, state, rx)
            })?;
        Ok(Self {
            state,
            tx,
            unsent: Default::default(),
        })
    }
    fn stopwatch(&self) -> Option<Stopwatch> {
        let revision = self.state.revision.load(Ordering::Acquire);
        self.state
            .enabled
            .load(Ordering::Acquire)
            .then(|| Stopwatch {
                revision,
                started: Instant::now(),
            })
    }
    fn record(&self, watch: Stopwatch, operation: Operation, outcome: Outcome) {
        if !self.state.enabled.load(Ordering::Relaxed)
            || watch.revision != self.state.revision.load(Ordering::Relaxed)
        {
            return;
        }
        let event = Event {
            schema: SCHEMA,
            utc_day: utc_day(),
            utc_minute: Some(utc_minute()),
            operation,
            outcome,
            duration_bucket: DurationBucket::bucket(watch.started.elapsed()),
        };
        self.keep_for_export(event);
        if self
            .tx
            .try_send(Command::Record(watch.revision, event))
            .is_err()
        {
            self.state.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn run_worker(dir: PathBuf, store: Arc<Store>, state: Arc<State>, rx: mpsc::Receiver<Command>) {
    state.enabled.store(
        matches!(store.get_setting(PREF), Ok(Some(pref)) if pref == "true"),
        Ordering::Release,
    );
    let mut disk = storage::Slots::new(dir);
    let mut failed = disk.purge_expired(utc_day()).is_err();
    loop {
        match rx.recv_timeout(Duration::from_secs(60 * 60)) {
            Ok(Command::Record(revision, event)) => {
                if !state.enabled.load(Ordering::Relaxed)
                    || revision != state.revision.load(Ordering::Relaxed)
                {
                    continue;
                }
                match disk.append(event) {
                    Ok(true) => {}
                    Ok(false) => {
                        state.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        failed = true;
                        state.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            Ok(Command::Control(control, reply)) => {
                let result = match control {
                    DiagnosticControl::SetEnabled(on) => {
                        if store
                            .set_setting(PREF, if on { "true" } else { "false" })
                            .is_ok()
                        {
                            state.revision.fetch_add(1, Ordering::Release);
                            state.enabled.store(on, Ordering::Release);
                            Ok(())
                        } else {
                            Err(DiagnosticError::CouldNotChangePreference)
                        }
                    }
                    DiagnosticControl::Clear => {
                        state.revision.fetch_add(1, Ordering::Release);
                        state.dropped.store(0, Ordering::Relaxed);
                        failed = disk.clear().is_err();
                        if failed {
                            Err(DiagnosticError::CouldNotClear)
                        } else {
                            Ok(())
                        }
                    }
                    DiagnosticControl::Preview => Ok(()),
                };
                let result = result.map(|()| {
                    failed |= disk.purge_expired(utc_day()).is_err();
                    let mut summary = DiagnosticSummary {
                        enabled: state.enabled.load(Ordering::Relaxed),
                        dropped: state.dropped.load(Ordering::Relaxed),
                        storage_failed: failed,
                        ..DiagnosticSummary::default()
                    };
                    if disk
                        .read_events(utc_day(), |event| summary.add(event))
                        .is_err()
                    {
                        summary.storage_failed = true;
                    }
                    summary
                });
                let _ = reply.try_send(result);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                failed |= disk.purge_expired(utc_day()).is_err();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

impl Engine {
    /// Only the desktop initializes this worker; helpers and provider processes don't.
    pub fn start_local_diagnostics(&self) {
        self.inner.diagnostics.get_or_init(|| {
            Diagnostics::start(self.data_dir().to_path_buf(), self.store().clone()).ok()
        });
    }

    /// Controls take place on the diagnostic worker. Caller never waits on the UI thread.
    pub fn diagnostic_control(
        &self,
        control: DiagnosticControl,
    ) -> async_channel::Receiver<DiagnosticReply> {
        self.start_local_diagnostics();
        if matches!(control, DiagnosticControl::Clear)
            && let Some(diagnostics) = self.inner.diagnostics.get().and_then(Option::as_ref)
        {
            diagnostics.drop_unsent();
        }
        let (reply, response) = async_channel::bounded(1);
        let error = match self.inner.diagnostics.get().and_then(Option::as_ref) {
            Some(diagnostics) => match diagnostics
                .tx
                .try_send(Command::Control(control, reply.clone()))
            {
                Ok(()) => return response,
                Err(mpsc::TrySendError::Full(_)) => DiagnosticError::Busy,
                Err(mpsc::TrySendError::Disconnected(_)) => DiagnosticError::Unavailable,
            },
            None => DiagnosticError::Unavailable,
        };
        let _ = reply.try_send(Err(error));
        response
    }
    pub(crate) fn diagnostic_start(&self) -> Option<Stopwatch> {
        self.inner
            .diagnostics
            .get()
            .and_then(Option::as_ref)?
            .stopwatch()
    }
    pub(crate) fn diagnostic_finish(
        &self,
        watch: Option<Stopwatch>,
        op: Operation,
        result: Outcome,
    ) {
        if let Some(watch) = watch
            && let Some(diagnostics) = self.inner.diagnostics.get().and_then(Option::as_ref)
        {
            diagnostics.record(watch, op, result);
        }
    }
}

#[cfg(test)]
mod tests;
