//! Still screenshots through `simctl` and adb, saved for the chat. Blocking:
//! call from a background thread only.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Platform, process};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Captures the device screen to a new PNG in `dir`. `tool` is `xcrun` or
/// `adb`, by platform.
pub(super) fn screenshot(
    platform: Platform,
    id: &str,
    tool: Option<&Path>,
    dir: &Path,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let path = dir.join(format!("device-{}-{stamp}.png", sanitize(id)));
    let empty = "Device returned an empty screenshot";
    match platform {
        Platform::Ios => {
            let mut command = Command::new(tool.ok_or("xcrun was not found.")?);
            command.args(["simctl", "io", id, "screenshot"]).arg(&path);
            process::output(command, TIMEOUT)?;
            if std::fs::metadata(&path).map_or(true, |m| m.len() == 0) {
                return Err(empty.into());
            }
        }
        Platform::Android => {
            let mut command = Command::new(tool.ok_or("adb was not found.")?);
            command.args(["-s", id, "exec-out", "screencap", "-p"]);
            let bytes = process::output(command, TIMEOUT)?;
            if bytes.is_empty() {
                return Err(empty.into());
            }
            std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Ok(path)
}

/// Removes `device-*.png` files (not folders, not links) from `dir` and returns
/// how many. A missing folder counts as zero.
pub fn clear_screenshot_files(dir: &Path) -> Result<usize, String> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut removed = 0;
    for entry in read.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        if is_file && name.starts_with("device-") && name.ends_with(".png") {
            std::fs::remove_file(entry.path())
                .map_err(|e| format!("{}: {e}", entry.path().display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Keep only characters that are safe in a file name.
fn sanitize(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clears_only_device_screenshots() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::fs::create_dir_all(dir.join("device-dir.png")).unwrap();
        for f in [
            "device-a-1.png",
            "device-b-2.png",
            "notes.png",
            "device-c.txt",
        ] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert_eq!(clear_screenshot_files(dir).unwrap(), 2);
        assert!(dir.join("notes.png").exists());
        assert!(dir.join("device-c.txt").exists());
        assert!(dir.join("device-dir.png").is_dir());
        assert!(!dir.join("device-a-1.png").exists());
        assert_eq!(clear_screenshot_files(&dir.join("missing")).unwrap(), 0);
    }

    #[test]
    fn sanitize_keeps_file_names_safe() {
        assert_eq!(sanitize("emulator-5554"), "emulator-5554");
        assert_eq!(sanitize("192.168.1.2:5555"), "192_168_1_2_5555");
    }
}
