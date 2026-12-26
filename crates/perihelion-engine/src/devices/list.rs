//! The hub's device list, completed with what it can't see: virtual devices
//! that never booted, and adb's devices when `avdmanager` fails. Follows T3
//! Code's `DeviceHubOperations`.

use serde::Deserialize;

use super::{Device, Platform};

/// The hub gives up on Android before it runs adb when `avdmanager` fails.
const AVDMANAGER_FAILED: &str = "[android-utils] Failed to run `avdmanager list avd`";
const MAX_WARNING: usize = 2000;

#[derive(Deserialize)]
pub(super) struct HubList {
    simulators: Vec<Device>,
    emulators: Vec<Device>,
    #[serde(default)]
    errors: Vec<HubProblem>,
}

#[derive(Deserialize)]
pub(super) struct HubProblem {
    pub message: String,
    #[serde(default)]
    pub error: Option<String>,
}

pub(super) struct Parsed {
    pub devices: Vec<Device>,
    pub warnings: Vec<String>,
    /// The hub listed no Android devices for want of `avdmanager`.
    pub avdmanager_failed: bool,
}

/// `android` and `emulators` say which tools this computer has: the hub's
/// failed probes are noise without them.
pub(super) fn parse(body: &[u8], android: bool, emulators: bool) -> Result<Parsed, String> {
    let list: HubList = serde_json::from_slice(body)
        .map_err(|e| format!("The device hub sent an unreadable device list: {e}"))?;
    let avdmanager_failed = list
        .errors
        .iter()
        .any(|problem| problem.message.starts_with(AVDMANAGER_FAILED));
    let warnings = list
        .errors
        .iter()
        .filter(|problem| {
            let message = problem.message.as_str();
            let detail = problem.error.as_deref().unwrap_or_default();
            !(!android && message.starts_with("[android-utils] "))
                && !(!emulators && message.starts_with(AVDMANAGER_FAILED))
                // CoreSimulator can keep deleted devices around.
                && !(message.starts_with("[apple-utils] Failed to read CoreSimulator plist at ")
                    && detail.contains("ENOENT"))
        })
        .map(warning)
        .collect();
    let mut devices = list.simulators;
    devices.extend(list.emulators);
    Ok(Parsed {
        devices,
        warnings,
        avdmanager_failed,
    })
}

/// The message and the error's lines before its stack.
fn warning(problem: &HubProblem) -> String {
    let head = problem
        .error
        .iter()
        .flat_map(|error| error.lines())
        .take_while(|line| !line.trim_start().starts_with("at "))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let text = format!("{} {head}", problem.message);
    text.trim().chars().take(MAX_WARNING).collect()
}

/// Adds the virtual devices `emulator -list-avds` knows and nothing listed.
pub(super) fn add_avds(devices: &mut Vec<Device>, output: &str) {
    // Log lines such as `INFO | ...` have spaces; AVD names never do.
    for name in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.contains(char::is_whitespace))
    {
        if !devices
            .iter()
            .any(|device| device.platform == Platform::Android && device.name == name)
        {
            devices.push(Device {
                id: name.to_owned(),
                name: name.to_owned(),
                version: "Android".to_owned(),
                platform: Platform::Android,
                booted: false,
                physical: false,
                source: String::new(),
            });
        }
    }
}

/// The online serials of `adb devices -l`, with the model when adb says it.
pub(super) fn adb_devices(output: &str) -> Vec<(String, Option<String>)> {
    output
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?;
            (words.next()? == "device").then(|| {
                let model = words
                    .find_map(|word| word.strip_prefix("model:"))
                    .map(|model| model.replace('_', " "));
                (serial.to_owned(), model)
            })
        })
        .collect()
}

/// What to do about the phones adb sees but cannot use.
pub(super) fn adb_hints(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?;
            let hint = match words.next()? {
                "unauthorized" => {
                    "Unlock this Android device, approve USB debugging, then refresh."
                }
                "offline" => "Reconnect the device or start its emulator, then refresh.",
                _ => return None,
            };
            Some(format!("{serial}: {hint}"))
        })
        .collect()
}

/// Running devices first, then by name; iOS before Android.
pub(super) fn sort(devices: &mut [Device]) {
    devices.sort_by(|a, b| {
        (a.platform as u8, !a.booted, &a.name, &a.version).cmp(&(
            b.platform as u8,
            !b.booted,
            &b.name,
            &b.version,
        ))
    });
}
