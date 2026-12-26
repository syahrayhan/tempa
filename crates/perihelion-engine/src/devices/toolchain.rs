//! The device hub npm package, installed at a pinned version into Perihelion's data
//! folder. The pins and the install steps follow T3 Code's `DeviceToolchain`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use super::process;

/// The device hub package and the version Perihelion was built for.
pub const DEVICE_HUB_PACKAGE: &str = "expo-device-hub";
pub const DEVICE_HUB_VERSION: &str = "0.26.1";

const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
/// The oldest Node the hub runs on.
const MIN_NODE: (u32, u32) = (22, 12);
const MARKER: &str = ".install-complete";

/// One install at a time.
static INSTALLING: Mutex<()> = Mutex::new(());

/// What is installed of the device hub, and what Perihelion wants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolVersions {
    pub required: &'static str,
    /// Complete installs, oldest first.
    pub installed: Vec<String>,
    /// The version of the running hub.
    pub running: Option<String>,
}

fn install_dir(root: &Path, version: &str) -> PathBuf {
    root.join("tools").join(DEVICE_HUB_PACKAGE).join(version)
}

/// The script Node runs to start the hub.
pub(super) fn entry_path(dir: &Path) -> PathBuf {
    dir.join("node_modules")
        .join(DEVICE_HUB_PACKAGE)
        .join("dist/server/cli.mjs")
}

/// A folder holds a usable install only with its entry script and a marker
/// written after npm finished: npm leaves entry files before it is done.
fn is_installed(dir: &Path, version: &str) -> bool {
    entry_path(dir).is_file()
        && std::fs::read_to_string(dir.join(MARKER)).is_ok_and(|marker| marker.trim() == version)
}

/// A tool that comes inside the installed hub, such as `serve-sim/dist/serve-sim.js`.
pub(super) fn vendor_file(root: &Path, relative: &str) -> Option<PathBuf> {
    Some(
        install_dir(root, DEVICE_HUB_VERSION)
            .join("node_modules")
            .join(DEVICE_HUB_PACKAGE)
            .join("vendor")
            .join(relative),
    )
    .filter(|path| path.is_file())
}

pub(super) fn installed_entry(root: &Path) -> Option<PathBuf> {
    let dir = install_dir(root, DEVICE_HUB_VERSION);
    is_installed(&dir, DEVICE_HUB_VERSION).then(|| entry_path(&dir))
}

pub(super) fn versions(root: &Path, running: bool) -> ToolVersions {
    let mut installed: Vec<String> = std::fs::read_dir(root.join("tools").join(DEVICE_HUB_PACKAGE))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            is_installed(&entry.path(), &name).then_some(name)
        })
        .collect();
    installed.sort();
    ToolVersions {
        required: DEVICE_HUB_VERSION,
        installed,
        running: running.then(|| DEVICE_HUB_VERSION.to_owned()),
    }
}

/// Removes what earlier runs left: staging folders of processes that are gone
/// and old hub versions. As T3 Code does, the version wanted, the last other
/// complete one and any a process runs from stay.
pub(super) fn prune(root: &Path) {
    let Some(running) = process::processes() else {
        return;
    };
    let named = |path: &str| running.iter().any(|(_, command)| command.contains(path));
    let mut old = Vec::new();
    let parent = root.join("tools").join(DEVICE_HUB_PACKAGE);
    for entry in std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
    {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let dir = entry.path();
        if let Some(pid) = name.strip_prefix(".staging-") {
            // npm can outlive the Perihelion that started it.
            let owned = pid
                .parse::<u32>()
                .is_ok_and(|pid| running.iter().any(|(other, _)| *other == pid));
            if !owned && !named(&dir.to_string_lossy()) {
                let _ = std::fs::remove_dir_all(&dir);
            }
        } else if name != DEVICE_HUB_VERSION && is_installed(&dir, &name) {
            let modified = dir.join(MARKER).metadata().and_then(|m| m.modified()).ok();
            old.push((modified, name, dir));
        }
    }
    if installed_entry(root).is_none() {
        return;
    }
    old.sort();
    old.pop();
    for (_, _, dir) in old {
        if !named(&format!("{}/", dir.display())) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn parse_node_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.trim().strip_prefix('v')?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Fails with what to do when `node` is missing or too old.
pub(super) fn check_node(node: Option<PathBuf>) -> Result<PathBuf, String> {
    let missing = "Device support needs Node.js, which was not found. Install Node.js 22.12 or newer from nodejs.org, restart Perihelion, then retry.";
    let node = node.ok_or(missing)?;
    let mut command = Command::new(&node);
    command.arg("--version");
    let out = process::output(command, Duration::from_secs(10))?;
    let text = String::from_utf8_lossy(&out);
    match parse_node_version(&text) {
        Some(version) if version >= MIN_NODE => Ok(node),
        _ => Err(format!(
            "Device support needs Node.js 22.12 or newer; {} is {}. Install a newer Node.js, restart Perihelion, then retry.",
            node.display(),
            text.trim()
        )),
    }
}

/// Installs the hub unless it is there, and returns its entry script. npm
/// works in a staging folder that replaces the install only when complete.
pub(super) fn ensure(
    root: &Path,
    npm: Option<PathBuf>,
    path: &std::ffi::OsStr,
    started: &dyn Fn(u32),
) -> Result<PathBuf, String> {
    let _one = INSTALLING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = installed_entry(root) {
        return Ok(entry);
    }
    let npm = npm.ok_or(
        "Device support needs npm, which was not found. Install npm (it comes with Node.js from nodejs.org), restart Perihelion, then retry.",
    )?;
    let dir = install_dir(root, DEVICE_HUB_VERSION);
    let parent = dir.parent().unwrap_or(root).to_owned();
    let staging = parent.join(format!(".staging-{}", std::process::id()));
    let fail = |step: &str, e: std::io::Error| {
        format!("Installing {DEVICE_HUB_PACKAGE} failed while {step}: {e}")
    };
    for old in [&dir, &staging] {
        match std::fs::remove_dir_all(old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(fail("removing an incomplete install", e));
            }
            _ => {}
        }
    }
    std::fs::create_dir_all(&staging).map_err(|e| fail("preparing the install directory", e))?;
    let installed = (|| {
        let mut command = Command::new(&npm);
        command
            .arg("install")
            .arg("--prefix")
            .arg(&staging)
            .args(["--no-fund", "--no-audit"])
            .arg(format!("{DEVICE_HUB_PACKAGE}@{DEVICE_HUB_VERSION}"))
            .env("PATH", path);
        let out = process::run_tracked(command, None, INSTALL_TIMEOUT, started)?;
        if !out.status.success() {
            return Err(format!(
                "Installing {DEVICE_HUB_PACKAGE} failed while running npm install ({}).",
                out.status
            ));
        }
        if !entry_path(&staging).is_file() {
            return Err(format!(
                "Installing {DEVICE_HUB_PACKAGE} failed while verifying the installed entry point."
            ));
        }
        std::fs::write(staging.join(MARKER), format!("{DEVICE_HUB_VERSION}\n"))
            .map_err(|e| fail("recording the completed install", e))?;
        if let Err(e) = std::fs::rename(&staging, &dir) {
            // Another Perihelion on this data folder may have published it first.
            if !is_installed(&dir, DEVICE_HUB_VERSION) {
                return Err(fail("publishing the install", e));
            }
        }
        Ok(entry_path(&dir))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    installed
}
