//! Which window is in front, and its picture by macOS's `screencapture`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use perihelion_core::ItemId;

pub const SCREENCAPTURE: &str = "/usr/sbin/screencapture";
pub const MAX_WIDTH: u32 = 2560;
pub const MAX_HEIGHT: u32 = 1600;
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BYTES: u64 = 50 * 1024 * 1024;
const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub id: u32,
    pub title: String,
    pub bounds: Bounds,
    pub alpha: f64,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    #[error("Allow Screen Recording in System Settings, then restart Perihelion.")]
    NotAllowed,
    #[error("The active window is not available for capture.")]
    NoWindow,
    #[error("Capturing the window timed out.")]
    TimedOut,
    #[error("Could not capture the active window.")]
    Failed,
}

const STRIP_RATIO: f64 = 0.25;

/// The window to capture among an app's windows, front to back: not the
/// screen-sharing badge and not an untitled helper strip at the edge of a
/// window behind it.
pub fn front_window(windows: &[Window]) -> Option<usize> {
    let visible = |w: &Window| w.alpha > 0. && w.bounds.width > 0. && w.bounds.height > 0.;
    windows.iter().enumerate().find_map(|(at, window)| {
        if !visible(window) {
            return None;
        }
        let b = window.bounds;
        if window.title == "Window" && b.width < 100. && b.height < 28. {
            return None;
        }
        if !window.title.trim().is_empty() {
            return Some(at);
        }
        let strip = windows[at + 1..]
            .iter()
            .filter(|w| visible(w))
            .any(|other| {
                let o = other.bounds;
                (b.x == o.x
                    && b.width == o.width
                    && b.y <= o.y
                    && o.y - b.y <= o.height * STRIP_RATIO
                    && b.height <= b.width * STRIP_RATIO
                    && b.height <= o.height * STRIP_RATIO)
                    || (b.y == o.y
                        && b.height == o.height
                        && b.x <= o.x
                        && o.x - b.x <= o.width * STRIP_RATIO
                        && b.width <= b.height * STRIP_RATIO
                        && b.width <= o.width * STRIP_RATIO)
            });
        (!strip).then_some(at)
    })
}

/// macOS captures an attached window as its whole group, so asking for a
/// browser's link bubble gives the browser window: the window the picture of
/// `width` by `height` pixels shows. `scale` is the pixels per point at a place.
pub fn captured_window(
    windows: &[Window],
    front: usize,
    (width, height): (u32, u32),
    scale: impl Fn(&Bounds) -> f64,
) -> Window {
    let chosen = &windows[front];
    let a = chosen.bounds;
    let points = |b: &Bounds| {
        let scale = scale(b);
        (f64::from(width) / scale, f64::from(height) / scale)
    };
    let (w, h) = points(&a);
    if w <= a.width + 2. && h <= a.height + 2. {
        return chosen.clone();
    }
    let area = |w: &Window| w.bounds.width * w.bounds.height;
    let mut captured = chosen;
    for candidate in &windows[front + 1..] {
        let b = candidate.bounds;
        let group_width = (a.x + a.width).max(b.x + b.width) - a.x.min(b.x);
        let group_height = (a.y + a.height).max(b.y + b.height) - a.y.min(b.y);
        let (w, h) = points(&b);
        if area(candidate) > area(captured) && group_width <= w + 2. && group_height <= h + 2. {
            captured = candidate;
        }
    }
    captured.clone()
}

/// A folder only this user can read, removed with what is in it.
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("perihelion-snapshot-{}", ItemId::generate()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The PNG of the window `id`, taken by `program` (`screencapture`).
pub fn screenshot(program: &Path, id: u32) -> Result<Vec<u8>, CaptureError> {
    screenshot_within(program, id, TIMEOUT)
}

fn screenshot_within(program: &Path, id: u32, limit: Duration) -> Result<Vec<u8>, CaptureError> {
    let dir = PrivateDir::new().map_err(|_| CaptureError::Failed)?;
    let file = dir.0.join("window.png");
    let mut child = Command::new(program)
        .args(["-l", &id.to_string(), "-o", "-x", "-t", "png"])
        .arg(&file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| CaptureError::Failed)?;
    let until = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match other {
                    Ok(_) => CaptureError::TimedOut,
                    Err(_) => CaptureError::Failed,
                });
            }
        }
    };
    let size = std::fs::metadata(&file).map_or(0, |meta| meta.len());
    if !status.success() || size > MAX_BYTES {
        return Err(CaptureError::Failed);
    }
    let bytes = std::fs::read(&file).map_err(|_| CaptureError::Failed)?;
    if !bytes.starts_with(&PNG) {
        return Err(CaptureError::Failed);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u32, title: &str, (x, y, width, height): (f64, f64, f64, f64)) -> Window {
        Window {
            id,
            title: title.into(),
            bounds: Bounds {
                x,
                y,
                width,
                height,
            },
            alpha: 1.,
        }
    }

    #[test]
    fn helpers_and_badges_are_not_the_front_window() {
        let badge = window(1, "Window", (0., 0., 66., 20.));
        let strip = window(2, "", (100., 90., 800., 30.));
        let real = window(3, "Notes", (100., 100., 800., 600.));
        assert_eq!(
            front_window(&[badge.clone(), strip.clone(), real.clone()]),
            Some(2)
        );
        let hidden = Window {
            alpha: 0.,
            ..real.clone()
        };
        assert_eq!(front_window(&[hidden, badge]), None);
        // An untitled window that is no strip of another is itself the content.
        assert_eq!(
            front_window(&[window(4, "", (0., 0., 500., 400.))]),
            Some(0)
        );
    }

    #[test]
    fn a_bubble_stands_for_the_window_captured_with_it() {
        let bubble = window(1, "", (99., 650., 200., 30.));
        let browser = window(2, "Page", (100., 100., 800., 600.));
        let windows = [bubble, browser];
        assert_eq!(captured_window(&windows, 0, (400, 60), |_| 2.).id, 1);
        assert_eq!(captured_window(&windows, 0, (1602, 1200), |_| 2.).id, 2);
    }

    #[cfg(unix)]
    #[test]
    fn the_picture_is_checked_timed_and_not_kept() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let fake = |body: &str| {
            let path = dir.path().join(ItemId::generate().to_string());
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let seen = dir.path().join("seen");
        // $7 is the file asked for; its folder is the private one.
        let good = fake(&format!(
            "echo \"$1 $2 $3 $4 $5 $6\" > {0}; dirname \"$7\" >> {0}; \
             ls -ld \"$(dirname \"$7\")\" >> {0}; printf '\\211PNG\\r\\n\\032\\nrest' > \"$7\"",
            seen.display()
        ));
        let bytes = screenshot(&good, 42).unwrap();
        assert!(bytes.starts_with(&PNG));
        let seen = std::fs::read_to_string(seen).unwrap();
        let mut lines = seen.lines();
        assert_eq!(lines.next(), Some("-l 42 -o -x -t png"));
        assert!(!Path::new(lines.next().unwrap()).exists());
        assert!(lines.next().unwrap().starts_with("drwx------"));
        assert_eq!(
            screenshot(&fake("echo text > \"$7\""), 1),
            Err(CaptureError::Failed)
        );
        assert_eq!(screenshot(&fake("exit 1"), 1), Err(CaptureError::Failed));
        assert_eq!(
            screenshot_within(&fake("sleep 5"), 1, Duration::from_millis(200)),
            Err(CaptureError::TimedOut)
        );
    }
}
