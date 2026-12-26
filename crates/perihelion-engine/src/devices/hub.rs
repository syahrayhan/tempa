//! What a running hub is asked, wherever it runs. Follows T3 Code's
//! `DeviceHubOperations`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use super::sources::Host;
use super::{
    ADB_TIMEOUT, ANDROID_BOOT_COMPLETED_TIMEOUT, ANDROID_BOOT_TIMEOUT, ANDROID_SHUTDOWN_TIMEOUT,
    Device, HubAccess, IOS_BOOT_TIMEOUT, LIST_TIMEOUT, Listing, Platform, Tool, http, list, run,
};

pub(super) fn call(
    hub: &HubAccess,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let body = body.map(|body| body.to_string());
    let answer = http::request(
        hub.port,
        method,
        path,
        Some(&hub.token),
        body.as_deref(),
        timeout,
    )?;
    if (200..300).contains(&answer.status) {
        Ok(answer.body)
    } else {
        let why = serde_json::from_slice::<serde_json::Value>(&answer.body)
            .ok()
            .and_then(|body| Some(body["error"].as_str()?.chars().take(500).collect()));
        Err(match why {
            Some::<String>(why) => format!("The device hub answered {}: {why}", answer.status),
            None => format!("The device hub answered {}.", answer.status),
        })
    }
}

/// A hub action, which says `ok: false` with why when it failed.
fn action(
    hub: &HubAccess,
    path: &str,
    body: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, (String, serde_json::Value)> {
    let failed = |e: String| (e, serde_json::Value::Null);
    let answer = call(hub, "POST", path, Some(body), timeout).map_err(failed)?;
    let value: serde_json::Value = serde_json::from_slice(&answer)
        .map_err(|e| failed(format!("The device hub sent an unreadable answer: {e}")))?;
    if value["ok"] == true {
        return Ok(value);
    }
    let mut reason: Vec<&str> = value["error"].as_str().into_iter().collect();
    for problem in value["errors"].as_array().into_iter().flatten() {
        reason.extend(problem["message"].as_str());
    }
    let reason = reason.join(" ").chars().take(2000).collect::<String>();
    let reason = if reason.is_empty() {
        "The device hub refused.".to_owned()
    } else {
        reason
    };
    Err((reason, value))
}

fn adb(host: &Host, args: &[&str]) -> Result<String, String> {
    run::text(host.tools.as_ref(), Tool::Adb, args, ADB_TIMEOUT)
}

pub(super) fn list(host: &Host) -> Result<Listing, String> {
    let body = call(&host.access, "GET", "/api/devices", None, LIST_TIMEOUT)?;
    let mut parsed = list::parse(&body, host.android, host.emulators)?;
    if host.android {
        // The hub lists only what is usable; adb says why a phone is not.
        match adb(host, &["devices", "-l"]) {
            Ok(listed) => {
                if parsed.avdmanager_failed {
                    parsed.devices.extend(adb_listing(host, &listed));
                }
                parsed.warnings.extend(list::adb_hints(&listed));
            }
            Err(_) if parsed.avdmanager_failed => parsed
                .warnings
                .push("Could not list Android devices (adb devices -l).".into()),
            Err(_) => {}
        }
    }
    if host.emulators {
        match run::text(
            host.tools.as_ref(),
            Tool::Emulator,
            &["-list-avds"],
            ADB_TIMEOUT,
        ) {
            Ok(avds) => list::add_avds(&mut parsed.devices, &avds),
            Err(e) => parsed.warnings.push(format!(
                "Could not list Android virtual devices. Discovered devices remain available. {e}"
            )),
        }
    }
    list::sort(&mut parsed.devices);
    Ok(Listing {
        devices: parsed.devices,
        warnings: parsed.warnings,
        sources: Vec::new(),
    })
}

fn adb_listing(host: &Host, listed: &str) -> Vec<Device> {
    list::adb_devices(listed)
        .into_iter()
        .map(|(serial, model)| {
            let emulator = serial.starts_with("emulator-");
            let avd = emulator
                .then(|| adb(host, &["-s", &serial, "emu", "avd", "name"]).ok())
                .flatten()
                .and_then(|out| out.lines().next().map(|name| name.trim().to_owned()));
            Device {
                name: avd.or(model).unwrap_or_else(|| serial.clone()),
                id: serial,
                version: "Android".into(),
                platform: Platform::Android,
                booted: true,
                physical: !emulator,
                source: String::new(),
            }
        })
        .collect()
}

pub(super) fn open(host: &Host, device: &Device, cancel: &AtomicBool) -> Result<Device, String> {
    let mut opened = device.clone();
    match device.platform {
        Platform::Ios => {
            if !device.booted {
                boot(host, device)?;
            }
            // Attaches the capture helper, and is harmless when it runs.
            action(
                &host.access,
                "/vendor/serve-sim/grid/api/start",
                json!({ "udid": device.id }),
                IOS_BOOT_TIMEOUT,
            )
            .map_err(|(e, _)| e)?;
        }
        Platform::Android if !device.booted => {
            opened.id = boot(host, device)?;
            wait_for_android(host, &opened.id, cancel);
        }
        Platform::Android => {}
    }
    opened.booted = true;
    Ok(opened)
}

fn boot(host: &Host, device: &Device) -> Result<String, String> {
    let timeout = match device.platform {
        Platform::Ios => IOS_BOOT_TIMEOUT,
        Platform::Android => ANDROID_BOOT_TIMEOUT,
    };
    let body = json!({ "platform": device.platform, "id": device.id, "name": device.name });
    match action(&host.access, "/api/devices/boot", body, timeout) {
        Ok(result) => Ok(result["serial"]
            .as_str()
            .or_else(|| result["id"].as_str())
            .unwrap_or(&device.id)
            .to_owned()),
        Err((reason, result)) => {
            // The hub leaves an emulator running when it gave up on it.
            if let Some(serial) = result["serial"]
                .as_str()
                .filter(|serial| serial.starts_with("emulator-"))
            {
                let _ = adb(host, &["-s", serial, "emu", "kill"]);
            }
            Err(reason)
        }
    }
}

/// Waits for an emulator to finish booting, and warms its video capture.
/// Both degrade: the panel can still reconnect.
fn wait_for_android(host: &Host, serial: &str, cancel: &AtomicBool) {
    if !serial.starts_with("emulator-") {
        return;
    }
    let deadline = Instant::now() + ANDROID_BOOT_COMPLETED_TIMEOUT;
    while Instant::now() < deadline && !cancel.load(Ordering::SeqCst) {
        let booted = adb(
            host,
            &["-s", serial, "shell", "getprop", "sys.boot_completed"],
        );
        if booted.is_ok_and(|out| out.trim() == "1") {
            let _ = call(
                &host.access,
                "GET",
                &format!("/vendor/serve-emu/health?device={serial}"),
                None,
                Duration::from_secs(60),
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

/// Powers the device off.
pub(super) fn shutdown(host: &Host, device: &Device) -> Result<(), String> {
    let result = match device.platform {
        // serve-sim closes its capture session before shutting down.
        Platform::Ios => action(
            &host.access,
            "/vendor/serve-sim/grid/api/shutdown",
            json!({ "udid": device.id }),
            ANDROID_SHUTDOWN_TIMEOUT,
        ),
        Platform::Android => action(
            &host.access,
            "/api/devices/shutdown",
            json!({ "platform": device.platform, "id": device.id }),
            ANDROID_SHUTDOWN_TIMEOUT,
        ),
    };
    let Err((reason, _)) = result else {
        return Ok(());
    };
    // A retry after it already went off is not a failure.
    let off = match device.platform {
        Platform::Ios => list(host).is_ok_and(|listing| {
            listing
                .devices
                .iter()
                .any(|other| other.id == device.id && !other.booted)
        }),
        Platform::Android => {
            device.id.starts_with("emulator-")
                && adb(host, &["devices"]).is_ok_and(|out| {
                    !out.lines()
                        .any(|line| line.split_whitespace().next() == Some(&device.id))
                })
        }
    };
    if off { Ok(()) } else { Err(reason) }
}
