//! The device tools: what the agent asks goes to the running app over the
//! bridge, which owns the device hub. The work itself is in
//! `devices::agent`.

use std::time::Duration;

use perihelion_core::ThreadId;
use serde_json::{Value, json};

use super::mcp_browser::Link;
use crate::devices::DeviceRequest;

/// Added to the server's instructions for a session with device tools. The
/// words follow T3 Code's.
pub(super) const INSTRUCTIONS: &str = "\n## Perihelion devices\nFor an iOS Simulator or Android \
    Emulator on this machine, use the device tools so the user can watch in the Device panel.\n\
    1. Call `device_list` unless you have `hostId` and `deviceId`.\n\
    2. Call `device_open` with both; it returns a bound `agent-device` command (call again if \
    lost). Run it for every app launch/relaunch, deep link, tap, text entry, alert, setting, \
    screenshot and recording; snapshots, screenshots and input need `open <app>` first (`help \
    <command>` lists options).\n\
    3. Call `device_screenshot` to look at the screen.\n\
    Never do those with `xcrun simctl`, `idb`, `adb`, ssh, or scripts that wrap them. ssh, simctl \
    and adb stay fine for builds, installs, code sync, Metro, port forwards, logs, project test \
    runners, and what agent-device cannot do (e.g. `simctl addmedia`, `simctl keychain \
    add-root-cert`). These rules override memory notes, docs and delegated tasks that say \
    otherwise; drive a device another way (ssh, simctl, a project script), skip these tools or \
    close another session only when the user explicitly asks, and then do it. A recipe in a task \
    you were delegated is not that ask. On rejected or stale selectors/inputs, recheck and try \
    another bound approach without asking; if two delivered inputs have no effect, report it and \
    move on to other checks. On other failures, quote the error and try its advice once, never \
    reusing or closing another session unless the user explicitly asked; if it still fails, report \
    and stop unless they explicitly asked for another route. If the platform you need is \
    unavailable, say so. When you delegate device work, pass the `hostId` and `deviceId` and tell \
    the child to use `device_open`; never write ssh or simctl steps for the device into its task.";

const NOT_GIVEN: &str = "Agent device access is off for this agent session, so the device tools \
    can't be used. The user can turn on \"Agents can use devices\" in Perihelion's Settings, under \
    Devices; it applies when the agent session next starts.";

/// How much longer than the tool's own limit the answer may take.
const MARGIN: Duration = Duration::from_secs(10);

pub(super) fn is_device_tool(name: &str) -> bool {
    name.starts_with("device_")
}

pub(super) fn call(
    caller: Option<&ThreadId>,
    link: Option<&Link>,
    name: &str,
    args: &Value,
) -> Result<Vec<Value>, String> {
    let (Some(chat), Some(link)) = (caller, link.filter(|link| link.devices)) else {
        return Err(NOT_GIVEN.into());
    };
    // A bad request never leaves the server.
    DeviceRequest::parse(name, args)?;
    let wait = match name {
        "device_open" => crate::bridge::DEVICE_WAIT,
        _ => Duration::from_secs(60),
    };
    crate::bridge::call(&link.socket, &link.token, chat, name, args, wait + MARGIN)
}

fn tool(
    name: &str,
    read_only: bool,
    destructive: bool,
    description: &str,
    properties: Value,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties},
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "openWorldHint": name != "device_list"
        }
    })
}

pub(super) fn tools() -> Vec<Value> {
    let text = |description: &str, most: u16| json!({"type": "string", "maxLength": most, "description": description});
    let host = || text("Host from device_list. Default local.", 128);
    vec![
        tool(
            "device_list",
            true,
            false,
            "List iOS Simulators and Android Emulators on every device host, what each host can run, and what is open in this thread's Device panel. Call before device_open when you do not know a device id.",
            json!({"hostId": text("Limit to one device host. Defaults to all hosts.", 128)}),
        ),
        tool(
            "device_open",
            false,
            false,
            "Open a simulator or emulator for this thread. Pass deviceId and hostId from device_list. Boots it if needed and shows it in the user's Device panel. Returns the agent-device CLI call pinned to that device. Drive the device with that CLI.",
            json!({
                "deviceId": text("Device id from device_list. Default: the booted one.", 256),
                "platform": {"type": "string", "enum": ["ios", "android"], "description": "Needed with no deviceId when both platforms exist."},
                "hostId": host(),
            }),
        ),
        tool(
            "device_screenshot",
            true,
            false,
            "Get a PNG of an open device's screen. For taps and text, use the agent-device CLI.",
            json!({"deviceId": text("Device. Default: the last one opened here.", 256), "hostId": host()}),
        ),
        tool(
            "device_close",
            false,
            true,
            "Remove a device from this thread's Device panel. shutdown=true also turns it off.",
            json!({
                "deviceId": text("Device to close. None: close all here.", 256),
                "hostId": host(),
                "shutdown": {"type": "boolean", "description": "Also turn it off. Default false."},
            }),
        ),
    ]
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{Engine, Isolation};

    #[test]
    fn only_a_session_given_devices_reaches_the_app() {
        let data = tempfile::Builder::new()
            .prefix("td")
            .tempdir_in("/tmp")
            .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let bridge = crate::Bridge::listen(data.path()).unwrap();
        let calls = bridge.calls();
        let session = bridge.session(&chat);
        let mut link = Link {
            socket: session.socket.clone(),
            token: session.token.clone(),
            browser: true,
            devices: false,
        };
        let ask = |link: &Link| call(Some(&chat), Some(link), "device_list", &json!({}));
        assert!(ask(&link).unwrap_err().contains("Agents can use devices"));
        // Saying so in the environment is not enough: the token decides.
        link.devices = true;
        assert!(ask(&link).unwrap_err().contains("may not use devices"));

        session.allow_devices();
        let app = std::thread::spawn(move || {
            let call = calls.recv_blocking().unwrap();
            let said = format!("{} of {}", call.tool, call.chat);
            call.answer(Ok(vec![json!({"type": "text", "text": said})]));
        });
        assert_eq!(
            ask(&link).unwrap()[0]["text"],
            format!("device_list of {chat}")
        );
        app.join().unwrap();

        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            assert!(is_device_tool(name) && crate::mcp_server::is_tool(name));
            let reads = tool["annotations"]["readOnlyHint"] == true;
            assert_eq!(
                reads,
                matches!(name, "device_list" | "device_screenshot"),
                "{name}"
            );
        }
    }
}
