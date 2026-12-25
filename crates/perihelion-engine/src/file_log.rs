//! A small logger that appends to a file in the data folder.
//!
//! A Finder launch has no terminal, so without this every `log::warn!` in the
//! app is lost. Perihelion's own crates log from `info` up and everything else from
//! `warn` up; `PERIHELION_LOG` (`error`, `warn`, `info`, `debug` or `trace`) sets
//! the level for both. The file is moved to `<name>.1` once it passes
//! [`MAX_BYTES`], so it never grows without limit.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Size at which the log file is rotated.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Writes log records to a file; see the module docs.
pub struct FileLog {
    path: PathBuf,
    /// Level for every target when `PERIHELION_LOG` is set.
    level: Option<LevelFilter>,
    file: Mutex<Option<File>>,
    max_bytes: u64,
}

impl FileLog {
    /// A logger writing to `path`, with the level `level` names (as
    /// `PERIHELION_LOG` would), or the defaults when it is `None` or unknown.
    pub fn new(path: impl Into<PathBuf>, level: Option<&str>) -> Self {
        Self {
            path: path.into(),
            level: level.and_then(|level| level.trim().parse().ok()),
            file: Mutex::new(None),
            max_bytes: MAX_BYTES,
        }
    }

    #[cfg(test)]
    fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Whether a record at `level` from `target` is written.
    pub fn wants(&self, level: Level, target: &str) -> bool {
        let limit = self.level.unwrap_or(if is_perihelion(target) {
            LevelFilter::Info
        } else {
            LevelFilter::Warn
        });
        level <= limit
    }

    fn write_line(&self, line: &str) {
        let Ok(mut file) = self.file.lock() else {
            return;
        };
        let too_big = std::fs::metadata(&self.path).is_ok_and(|meta| meta.len() >= self.max_bytes);
        if too_big {
            *file = None;
            let _ = std::fs::rename(&self.path, rotated(&self.path));
        }
        if file.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            *file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        if let Some(file) = file.as_mut() {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.wants(metadata.level(), metadata.target())
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let line = format!(
            "{secs} {:<5} {}: {}\n",
            record.level(),
            record.target(),
            record.args()
        );
        self.write_line(&line);
    }

    fn flush(&self) {
        if let Ok(mut file) = self.file.lock()
            && let Some(file) = file.as_mut()
        {
            let _ = file.flush();
        }
    }
}

/// Installs a [`FileLog`] for `path` as the global logger, with the level in
/// `PERIHELION_LOG`. Does nothing when a logger is already installed.
pub fn install(path: &Path) {
    let level = std::env::var("PERIHELION_LOG").ok();
    let logger = FileLog::new(path, level.as_deref());
    let max = logger.level.unwrap_or(LevelFilter::Info);
    let logger: &'static FileLog = Box::leak(Box::new(logger));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(max);
    }
}

fn is_perihelion(target: &str) -> bool {
    target == "perihelion"
        || target.starts_with("perihelion_")
        || target.starts_with("perihelion::")
}

fn rotated(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".1");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perihelion_logs_info_and_others_only_warnings() {
        let logger = FileLog::new("unused.log", None);
        assert!(logger.wants(Level::Info, "perihelion_engine::turn"));
        assert!(logger.wants(Level::Info, "perihelion_desktop"));
        assert!(!logger.wants(Level::Debug, "perihelion_engine"));
        assert!(!logger.wants(Level::Info, "gpui::window"));
        assert!(logger.wants(Level::Warn, "gpui::window"));
        assert!(!logger.wants(Level::Info, "perihelionlike"));

        let verbose = FileLog::new("unused.log", Some(" debug "));
        assert!(verbose.wants(Level::Debug, "gpui"));
        assert!(!verbose.wants(Level::Trace, "perihelion_engine"));
        // An unknown level keeps the defaults.
        assert!(!FileLog::new("unused.log", Some("loud")).wants(Level::Info, "gpui"));
    }

    #[test]
    fn records_go_to_the_file_and_it_rotates_when_full() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/perihelion.log");
        let logger = FileLog::new(&path, None).with_max_bytes(64);
        let record = |message: &str| {
            logger.log(
                &Record::builder()
                    .level(Level::Warn)
                    .target("perihelion_engine")
                    .args(format_args!("{message}"))
                    .build(),
            );
        };
        record("first warning");
        logger.log(
            &Record::builder()
                .level(Level::Info)
                .target("gpui")
                .args(format_args!("noise"))
                .build(),
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("WARN  perihelion_engine: first warning"));
        assert!(!text.contains("noise"));

        record(&"x".repeat(80));
        record("after rotation");
        let rotated_text =
            std::fs::read_to_string(dir.path().join("logs/perihelion.log.1")).unwrap();
        assert!(rotated_text.contains("first warning"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("after rotation"));
        assert!(!text.contains("first warning"));
    }
}
