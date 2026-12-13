//! Device panel: lists iOS Simulators and Android devices/emulators, boots a
//! simulator, takes a screenshot of the selected device and previews it. The
//! owner decides what to do with `AttachScreenshot` and `Close`.
//!
//! Every external command (`xcrun`, `adb`, `open`) runs on a background
//! thread. A missing tool only empties its own half of the list.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, EventEmitter, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, Window, div, img,
    prelude::FluentBuilder as _, px,
};

use crate::theme;

/// Events emitted by [`DeviceView`].
#[derive(Clone, Debug)]
pub enum DeviceEvent {
    Close,
    /// Attach this screenshot file to the agent composer.
    AttachScreenshot(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicePlatform {
    IosSimulator,
    Android,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedDevice {
    /// Simulator UDID or adb serial.
    pub id: String,
    pub name: String,
    pub platform: DevicePlatform,
    /// `Booted` / `Shutdown` for simulators, the adb state (`device`,
    /// `offline`, `unauthorized`) for Android.
    pub state: String,
    /// `iOS 17.5`, `Android Emulator`, ...
    pub runtime: String,
}

impl DetectedDevice {
    fn is_online(&self) -> bool {
        match self.platform {
            DevicePlatform::IosSimulator => self.state == "Booted",
            DevicePlatform::Android => self.state == "device",
        }
    }
}

struct Shot {
    path: PathBuf,
    image: Arc<Image>,
    device_name: String,
}

pub struct DeviceView {
    screenshot_dir: PathBuf,
    devices: Vec<DetectedDevice>,
    selected: Option<String>,
    loading: bool,
    /// Label of the running device action, if any.
    busy: Option<&'static str>,
    /// Last outcome: text and whether it is an error.
    status: Option<(String, bool)>,
    shot: Option<Shot>,
    _refresh_task: Task<()>,
    _action_task: Task<()>,
}

impl EventEmitter<DeviceEvent> for DeviceView {}

impl DeviceView {
    pub fn new(screenshot_dir: PathBuf, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            screenshot_dir,
            devices: Vec::new(),
            selected: None,
            loading: false,
            busy: None,
            status: None,
            shot: None,
            _refresh_task: Task::ready(()),
            _action_task: Task::ready(()),
        };
        this.refresh(cx);
        this
    }

    /// Re-detect devices without blocking the UI.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        cx.notify();
        self._refresh_task = cx.spawn(async move |this, cx| {
            let devices = cx.background_spawn(async { detect_devices() }).await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                let keep = this
                    .selected
                    .as_ref()
                    .is_some_and(|id| devices.iter().any(|d| &d.id == id));
                if !keep {
                    this.selected = devices.first().map(|d| d.id.clone());
                }
                this.devices = devices;
                cx.notify();
            });
        });
    }

    fn selected_device(&self) -> Option<&DetectedDevice> {
        let id = self.selected.as_ref()?;
        self.devices.iter().find(|d| &d.id == id)
    }

    fn boot_selected(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.selected_device().cloned() else {
            return;
        };
        if device.platform != DevicePlatform::IosSimulator || self.busy.is_some() {
            return;
        }
        self.busy = Some("Opening simulator");
        self.status = None;
        cx.notify();
        self._action_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { boot_simulator(&device) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(()) => {
                        this.status = Some(("Simulator opened".into(), false));
                        this.refresh(cx);
                    }
                    Err(e) => this.status = Some((e, true)),
                }
                cx.notify();
            });
        });
    }

    fn take_screenshot(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.selected_device().cloned() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Capturing screenshot");
        self.status = None;
        cx.notify();
        let dir = self.screenshot_dir.clone();
        self._action_task = cx.spawn(async move |this, cx| {
            let name = device.name.clone();
            let result = cx
                .background_spawn(async move { capture_screenshot(&device, &dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok((path, bytes)) => {
                        this.shot = Some(Shot {
                            path,
                            image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
                            device_name: name,
                        });
                        this.status = Some(("Screenshot captured".into(), false));
                    }
                    Err(e) => this.status = Some((e, true)),
                }
                cx.notify();
            });
        });
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        if let Some(shot) = &self.shot {
            cx.emit(DeviceEvent::AttachScreenshot(shot.path.clone()));
        }
    }

    fn render_row(&self, ix: usize, device: &DetectedDevice, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let selected = self.selected.as_deref() == Some(device.id.as_str());
        let id = device.id.clone();
        let dot = if device.is_online() {
            palette.added
        } else {
            palette.text_faint
        };
        let state = match (device.platform, device.state.as_str()) {
            (DevicePlatform::Android, "device") => "Online",
            (_, other) => other,
        };
        h_flex()
            .id(("device-row", ix))
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .when(selected, |this| this.bg(cx.theme().list_active))
            .hover(|this| this.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id.clone());
                cx.notify();
            }))
            .child(
                Icon::new(IconName::Smartphone)
                    .small()
                    .text_color(palette.text_secondary),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .truncate()
                            .child(SharedString::from(device.name.clone())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(palette.text_faint)
                            .child(SharedString::from(format!("{} - {state}", device.runtime))),
                    ),
            )
            .child(div().flex_none().size(px(8.)).rounded_full().bg(dot))
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let rows: Vec<AnyElement> = self
            .devices
            .iter()
            .enumerate()
            .map(|(ix, d)| self.render_row(ix, d, cx))
            .collect();
        let empty = rows.is_empty() && !self.loading;
        v_flex()
            .id("device-list")
            .w(px(260.))
            .flex_none()
            .h_full()
            .min_h_0()
            .p_2()
            .gap_0p5()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(cx.theme().border)
            .children(rows)
            .when(self.loading && self.devices.is_empty(), |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .p_2()
                        .text_sm()
                        .text_color(palette.text_faint)
                        .child(Spinner::new().small())
                        .child("Looking for devices"),
                )
            })
            .when(empty, |this| {
                this.child(
                    div()
                        .p_2()
                        .text_sm()
                        .text_color(palette.text_faint)
                        .child("No devices found. Boot a simulator or connect an Android device."),
                )
            })
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let device = self.selected_device();
        let is_ios = device.is_some_and(|d| d.platform == DevicePlatform::IosSimulator);
        let ready = device.is_some() && self.busy.is_none();
        let title = device.map_or_else(|| "No device selected".to_string(), |d| d.name.clone());
        let preview: AnyElement =
            match &self.shot {
                Some(shot) => v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.text_faint).child(
                        SharedString::from(format!(
                            "{} - {}",
                            shot.device_name,
                            shot.path.display()
                        )),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(palette.inset)
                            .p_2()
                            .child(
                                img(shot.image.clone())
                                    .size_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                    .into_any_element(),
                None => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(palette.text_faint)
                    .child("Take a screenshot to preview it here")
                    .into_any_element(),
            };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(title)),
                    )
                    .when(is_ios, |this| {
                        this.child(
                            Button::new("device-boot")
                                .small()
                                .icon(IconName::Play)
                                .label("Open Simulator")
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, _, cx| this.boot_selected(cx))),
                        )
                    })
                    .child(
                        Button::new("device-shot")
                            .small()
                            .primary()
                            .icon(IconName::Camera)
                            .label("Screenshot")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.take_screenshot(cx))),
                    )
                    .child(
                        Button::new("device-attach")
                            .small()
                            .icon(IconName::Paperclip)
                            .label("Attach to Chat")
                            .disabled(self.shot.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.attach(cx))),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .h(px(20.))
                    .text_xs()
                    .when_some(self.busy, |this, label| {
                        this.child(Spinner::new().small())
                            .child(div().text_color(palette.text_secondary).child(label))
                    })
                    .when(self.busy.is_none(), |this| {
                        this.when_some(self.status.clone(), |this, (text, error)| {
                            this.child(
                                div()
                                    .truncate()
                                    .text_color(if error {
                                        palette.removed
                                    } else {
                                        palette.added
                                    })
                                    .child(SharedString::from(text)),
                            )
                        })
                    }),
            )
            .child(preview)
            .into_any_element()
    }
}

impl Render for DeviceView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.render_list(cx);
        let detail = self.render_detail(cx);
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .h(px(38.))
                    .px_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().text_sm().font_medium().child("Devices"))
                    .child(
                        Button::new("device-refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip("Refresh devices")
                            .disabled(self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        Button::new("device-close")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DeviceEvent::Close))),
                    ),
            )
            .child(h_flex().flex_1().min_h_0().child(list).child(detail))
    }
}

// ---------------------------------------------------------------------------
// Detection and actions. Everything below is blocking: call from a background
// task only.
// ---------------------------------------------------------------------------

/// Run `program` and return its stdout, or a one-line error.
fn run(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        Err(format!("{program} {}: {}", args.join(" "), line.trim()))
    }
}

/// `adb` on `PATH`, else the usual Android SDK locations (a GUI app often
/// starts without the shell `PATH`).
fn adb_program() -> String {
    let mut roots: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|k| std::env::var_os(k).map(PathBuf::from))
        .collect();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(Path::new(&home).join("Library/Android/sdk"));
    }
    roots
        .into_iter()
        .map(|r| r.join("platform-tools/adb"))
        .find(|p| p.is_file())
        .map_or_else(|| "adb".to_string(), |p| p.to_string_lossy().into_owned())
}

fn detect_devices() -> Vec<DetectedDevice> {
    let mut devices = Vec::new();
    if cfg!(target_os = "macos")
        && let Ok(out) = run(
            "xcrun",
            &["simctl", "list", "devices", "available", "--json"],
        )
    {
        devices.extend(parse_simctl_devices_json(&String::from_utf8_lossy(&out)));
    }
    if let Ok(out) = run(&adb_program(), &["devices", "-l"]) {
        devices.extend(parse_adb_devices_output(&String::from_utf8_lossy(&out)));
    }
    // Stable: online devices first, order inside each group is kept.
    devices.sort_by_key(|d| !d.is_online());
    devices
}

fn boot_simulator(device: &DetectedDevice) -> Result<(), String> {
    if device.state != "Booted"
        && let Err(e) = run("xcrun", &["simctl", "boot", &device.id])
        && !e.contains("current state: Booted")
    {
        return Err(e);
    }
    run("open", &["-a", "Simulator"]).map(|_| ())
}

/// Capture the device screen to a new PNG in `dir`; returns its path and bytes.
fn capture_screenshot(device: &DetectedDevice, dir: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let path = dir.join(format!("device-{}-{stamp}.png", sanitize(&device.id)));
    let bytes = match device.platform {
        DevicePlatform::IosSimulator => {
            run(
                "xcrun",
                &[
                    "simctl",
                    "io",
                    &device.id,
                    "screenshot",
                    &path.to_string_lossy(),
                ],
            )?;
            std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?
        }
        DevicePlatform::Android => {
            let bytes = run(
                &adb_program(),
                &["-s", &device.id, "exec-out", "screencap", "-p"],
            )?;
            std::fs::write(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            bytes
        }
    };
    if bytes.is_empty() {
        return Err("Device returned an empty screenshot".into());
    }
    Ok((path, bytes))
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

// ---------------------------------------------------------------------------
// Pure parsers.
// ---------------------------------------------------------------------------

/// `com.apple.CoreSimulator.SimRuntime.iOS-17-5` -> `iOS 17.5`.
fn runtime_label(key: &str) -> String {
    let tail = key.rsplit('.').next().unwrap_or(key);
    let mut parts = tail.split('-');
    let os = parts.next().unwrap_or(tail);
    let version: Vec<&str> = parts.collect();
    if version.is_empty() {
        os.to_string()
    } else {
        format!("{os} {}", version.join("."))
    }
}

/// Parse `xcrun simctl list devices available --json`. Booted devices come
/// first, then by name. Bad JSON gives an empty list.
pub fn parse_simctl_devices_json(json: &str) -> Vec<DetectedDevice> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(runtimes) = root.get("devices").and_then(|d| d.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, list) in runtimes {
        let runtime = runtime_label(key);
        for device in list.as_array().into_iter().flatten() {
            let text = |field: &str| device.get(field).and_then(|v| v.as_str());
            let (Some(udid), Some(name)) = (text("udid"), text("name")) else {
                continue;
            };
            if device.get("isAvailable").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            out.push(DetectedDevice {
                id: udid.to_string(),
                name: name.to_string(),
                platform: DevicePlatform::IosSimulator,
                state: text("state").unwrap_or("Unknown").to_string(),
                runtime: runtime.clone(),
            });
        }
    }
    out.sort_by(|a, b| {
        (a.state != "Booted")
            .cmp(&(b.state != "Booted"))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.runtime.cmp(&b.runtime))
    });
    out
}

/// Parse `adb devices -l`: `<serial> <state> ... model:<name> ...`.
pub fn parse_adb_devices_output(output: &str) -> Vec<DetectedDevice> {
    output
        .lines()
        .filter_map(|line| {
            let mut tokens = line.split_whitespace();
            let serial = tokens.next()?;
            let state = tokens.next()?;
            // Header and daemon chatter ("List of devices attached", "* daemon ...").
            if serial == "List" || serial.starts_with('*') {
                return None;
            }
            let prop = |key: &str| {
                line.split_whitespace()
                    .find_map(|t| t.strip_prefix(key))
                    .map(|v| v.replace('_', " "))
            };
            let name = prop("model:")
                .or_else(|| prop("device:"))
                .unwrap_or_else(|| serial.to_string());
            let runtime = if serial.starts_with("emulator-") {
                "Android Emulator"
            } else {
                "Android Device"
            };
            Some(DetectedDevice {
                id: serial.to_string(),
                name,
                platform: DevicePlatform::Android,
                state: state.to_string(),
                runtime: runtime.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMCTL: &str = r#"{
      "devices": {
        "com.apple.CoreSimulator.SimRuntime.iOS-17-5": [
          {"udid": "AAA", "name": "iPhone 15", "state": "Shutdown", "isAvailable": true},
          {"udid": "BBB", "name": "iPhone 15 Pro", "state": "Booted", "isAvailable": true}
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-16-4": [
          {"udid": "CCC", "name": "iPad Air", "state": "Shutdown"},
          {"udid": "DDD", "name": "Broken", "state": "Shutdown", "isAvailable": false}
        ],
        "com.apple.CoreSimulator.SimRuntime.tvOS-17-0": []
      }
    }"#;

    #[test]
    fn simctl_parses_and_sorts_booted_first() {
        let devices = parse_simctl_devices_json(SIMCTL);
        let ids: Vec<&str> = devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["BBB", "CCC", "AAA"]);
        assert_eq!(devices[0].state, "Booted");
        assert_eq!(devices[0].runtime, "iOS 17.5");
        assert_eq!(devices[1].runtime, "iOS 16.4");
        assert!(
            devices
                .iter()
                .all(|d| d.platform == DevicePlatform::IosSimulator)
        );
    }

    #[test]
    fn simctl_bad_json_is_empty() {
        assert!(parse_simctl_devices_json("not json").is_empty());
        assert!(parse_simctl_devices_json("{}").is_empty());
    }

    #[test]
    fn adb_parses_devices() {
        let out = "* daemon not running; starting now at tcp:5037\n\
                   * daemon started successfully\n\
                   List of devices attached\n\
                   emulator-5554          device product:sdk_gphone64 model:sdk_gphone64_arm64 device:emu64a transport_id:1\n\
                   R5CT1234ABC            unauthorized usb:1-1 transport_id:2\n\
                   0123456789             offline model:Pixel_7 device:panther\n\
                   \n";
        let devices = parse_adb_devices_output(out);
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].id, "emulator-5554");
        assert_eq!(devices[0].name, "sdk gphone64 arm64");
        assert_eq!(devices[0].state, "device");
        assert_eq!(devices[0].runtime, "Android Emulator");
        assert_eq!(devices[1].name, "R5CT1234ABC");
        assert_eq!(devices[1].state, "unauthorized");
        assert_eq!(devices[1].runtime, "Android Device");
        assert_eq!(devices[2].name, "Pixel 7");
        assert!(
            devices
                .iter()
                .all(|d| d.platform == DevicePlatform::Android)
        );
    }

    #[test]
    fn adb_empty_output_is_empty() {
        assert!(parse_adb_devices_output("List of devices attached\n\n").is_empty());
        assert!(parse_adb_devices_output("").is_empty());
    }

    #[test]
    fn sanitize_keeps_file_names_safe() {
        assert_eq!(sanitize("emulator-5554"), "emulator-5554");
        assert_eq!(sanitize("192.168.1.2:5555"), "192_168_1_2_5555");
    }
}
