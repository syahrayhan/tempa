//! The end of the app's own log, for Settings → Diagnostics, as T3 Code shows its
//! server logs and recent failures there.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// How much of the log is read: enough for hundreds of lines.
const READ_BYTES: u64 = 128 * 1024;
const MOST_LINES: usize = 200;
const MOST_FAILURES: usize = 50;
const MOST_LINE_CHARS: usize = 600;

/// Newest first, each entry with its local time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogTail {
    pub lines: Vec<String>,
    /// The warnings and errors among them and a little further back.
    pub failures: Vec<String>,
}

/// The end of the file at `path`, without a cut first line.
fn end_of(path: &Path, most: u64) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let from = file.metadata()?.len().saturating_sub(most);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(most).read_to_end(&mut bytes)?;
        if from > 0 {
            let cut = bytes
                .iter()
                .position(|b| *b == b'\n')
                .map_or(0, |at| at + 1);
            bytes.drain(..cut);
        }
        Ok(bytes)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// `<seconds> <LEVEL> <target>: <message>`, as [`crate::file_log`] writes it.
fn entry_start(line: &str) -> Option<(i64, &str)> {
    let (seconds, rest) = line.split_once(' ')?;
    let known = ["ERROR", "WARN ", "INFO ", "DEBUG", "TRACE"];
    known
        .iter()
        .any(|level| rest.starts_with(level))
        .then(|| seconds.parse().ok().map(|seconds| (seconds, rest)))?
}

fn local_time(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds).map_or_else(
        |_| seconds.to_string(),
        |at| {
            at.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        },
    )
}

/// The newest entries of the log in `data_dir`, with any login in a URL taken
/// out. Reads a bounded part of the file; call it off the UI thread.
pub fn log_tail(data_dir: &Path) -> LogTail {
    let path = data_dir.join("perihelion.log");
    let mut text = end_of(&path, READ_BYTES);
    // Just rotated: the lines before are in the old file.
    let room = READ_BYTES.saturating_sub(text.len() as u64);
    if room > 0 {
        text.insert_str(0, &end_of(&data_dir.join("perihelion.log.1"), room));
    }
    let mut entries: Vec<(bool, String)> = Vec::new();
    for line in text.lines() {
        match entry_start(line) {
            Some((seconds, rest)) => entries.push((
                rest.starts_with("ERROR") || rest.starts_with("WARN"),
                format!("{} {rest}", local_time(seconds)),
            )),
            // A message of several lines.
            None => {
                if let Some((_, entry)) = entries.last_mut() {
                    entry.push('\n');
                    entry.push_str(line);
                }
            }
        }
    }
    let shown = |entry: &str| -> String {
        let clean = perihelion_git::redact_urls(entry);
        clean.chars().take(MOST_LINE_CHARS).collect()
    };
    let newest = || entries.iter().rev();
    LogTail {
        lines: newest().take(MOST_LINES).map(|(_, e)| shown(e)).collect(),
        failures: newest()
            .filter(|(failed, _)| *failed)
            .take(MOST_FAILURES)
            .map(|(_, e)| shown(e))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_entries_come_first_with_logins_taken_out() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(log_tail(dir.path()), LogTail::default());
        std::fs::write(
            dir.path().join("perihelion.log.1"),
            "1700000000 INFO  perihelion: older\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("perihelion.log"),
            "1700000001 ERROR perihelion_git: fetch https://me:pw@example.com/r failed\n  \
             second line\n1700000002 INFO  perihelion: newest\n",
        )
        .unwrap();
        let tail = log_tail(dir.path());
        assert_eq!(tail.lines.len(), 3);
        assert!(tail.lines[0].ends_with("INFO  perihelion: newest"));
        assert!(tail.lines[2].ends_with("older"));
        assert_eq!(tail.failures.len(), 1);
        assert!(tail.failures[0].contains("https://example.com/r failed\n  second line"));
        assert!(!tail.failures[0].contains("pw"));

        let long = "1700000003 WARN  perihelion: x\n".repeat(20_000);
        std::fs::write(dir.path().join("perihelion.log"), long).unwrap();
        let tail = log_tail(dir.path());
        assert_eq!((tail.lines.len(), tail.failures.len()), (200, 50));
    }
}
