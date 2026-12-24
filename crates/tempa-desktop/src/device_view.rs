//! Device panel: lists iOS Simulators and Android devices/emulators, boots a
//! simulator, takes a screenshot of the selected device and previews it. The
//! owner decides what to do with `AttachScreenshot` and `Close`.
//!
//! Every external command (`xcrun`, `adb`, `emulator`, `open`) runs on a background
//! thread. Discovery reports each source independently; one failure does not hide other targets.

use crate::motion::{Button, Surface};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, live_region::LiveRegion, spinner::Spinner, v_flex,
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
    fn key(&self) -> (DevicePlatform, String) {
        (self.platform, self.id.clone())
    }

    fn capture_hint(&self) -> Option<&'static str> {
        match (self.platform, self.state.as_str()) {
            _ if self.is_online() => None,
            (DevicePlatform::Android, "unauthorized") => {
                Some("Unlock this Android device, approve USB debugging, then refresh.")
            }
            (DevicePlatform::Android, _) => {
                Some("Reconnect the device or start its emulator, then refresh.")
            }
            (DevicePlatform::IosSimulator, "Shutdown") => {
                Some("Open this simulator, wait for it to boot, then refresh.")
            }
            (DevicePlatform::IosSimulator, _) => {
                Some("Wait until the simulator is booted, then refresh.")
            }
        }
    }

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
    source: DetectedDevice,
}

#[derive(Default)]
enum SourceState {
    #[default]
    Checking,
    Ready,
    Failed(String),
    Unsupported,
}

#[derive(Default)]
struct Discovery {
    devices: Vec<DetectedDevice>,
    simctl: SourceState,
    adb: SourceState,
}

pub struct DeviceView {
    screenshot_dir: PathBuf,
    discovery: Discovery,
    /// Android Virtual Devices from `emulator -list-avds`, bootable on demand.
    avds: Vec<String>,
    selected: Option<(DevicePlatform, String)>,
    loading: bool,
    /// Label of the running device action, if any.
    busy: Option<&'static str>,
    /// Last outcome: text and whether it is an error.
    status: Option<(SharedString, bool)>,
    action_motion: Surface<SharedString>,
    shot: Option<Shot>,
    _refresh_task: Task<()>,
    _action_task: Task<()>,
}

impl EventEmitter<DeviceEvent> for DeviceView {}

impl DeviceView {
    pub fn new(screenshot_dir: PathBuf, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(screenshot_dir);
        this.refresh(cx);
        this
    }

    fn empty(screenshot_dir: PathBuf) -> Self {
        Self {
            screenshot_dir,
            discovery: Discovery::default(),
            avds: Vec::new(),
            selected: None,
            loading: false,
            busy: None,
            status: None,
            action_motion: Surface::default(),
            shot: None,
            _refresh_task: Task::ready(()),
            _action_task: Task::ready(()),
        }
    }

    /// Re-detect devices without blocking the UI.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        cx.notify();
        self._refresh_task = cx.spawn(async move |this, cx| {
            let (discovery, avds) = cx
                .background_spawn(async { (detect_devices(), detect_avds()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.avds = avds;
                this.discovery = discovery;
                if this.selected_device().is_none() {
                    this.selected = this.discovery.devices.first().map(DetectedDevice::key);
                }
                cx.notify();
            });
        });
    }

    fn selected_device(&self) -> Option<&DetectedDevice> {
        let (platform, id) = self.selected.as_ref()?;
        self.discovery
            .devices
            .iter()
            .find(|d| d.platform == *platform && &d.id == id)
    }

    fn selected_shot(&self) -> Option<&Shot> {
        let device = self.selected_device()?;
        self.shot
            .as_ref()
            .filter(|shot| shot.source.platform == device.platform && shot.source.id == device.id)
    }

    fn can_capture(&self) -> bool {
        !self.loading
            && self.busy.is_none()
            && self
                .selected_device()
                .is_some_and(DetectedDevice::is_online)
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
                    Err(e) => this.action_failed(e),
                }
                cx.notify();
            });
        });
    }

    /// Starts `emulator -avd <name>` without waiting for it.
    fn boot_avd(&mut self, name: String, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Starting emulator");
        self.status = None;
        cx.notify();
        self._action_task = cx.spawn(async move |this, cx| {
            let label = name.clone();
            let result = cx
                .background_spawn(async move { boot_avd_detached(&name) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(()) => {
                        this.status = Some((format!("Emulator {label} is starting").into(), false));
                        this.refresh(cx);
                    }
                    Err(e) => this.action_failed(e),
                }
                cx.notify();
            });
        });
    }

    /// Deletes the `device-*.png` files in the screenshot folder.
    fn clear_screenshots(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Clearing screenshots");
        self.status = None;
        cx.notify();
        let dir = self.screenshot_dir.clone();
        self._action_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { clear_screenshot_files(&dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(count) => {
                        if this.shot.as_ref().is_some_and(|s| !s.path.exists()) {
                            this.shot = None;
                        }
                        let noun = if count == 1 {
                            "screenshot"
                        } else {
                            "screenshots"
                        };
                        this.status = Some((format!("Removed {count} {noun}").into(), false));
                    }
                    Err(e) => this.action_failed(e),
                }
                cx.notify();
            });
        });
    }

    fn take_screenshot(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.selected_device().cloned() else {
            return;
        };
        if !self.can_capture() {
            return;
        }
        self.busy = Some("Capturing screenshot");
        self.status = None;
        cx.notify();
        let dir = self.screenshot_dir.clone();
        self._action_task = cx.spawn(async move |this, cx| {
            let source = device.clone();
            let result = cx
                .background_spawn(async move { capture_screenshot(&device, &dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok((path, bytes)) => {
                        this.status = Some((
                            format!(
                                "Captured {} · {} ({})",
                                source.name, source.runtime, source.id
                            )
                            .into(),
                            false,
                        ));
                        this.shot = Some(Shot {
                            path,
                            image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
                            source,
                        });
                    }
                    Err(e) => this.action_failed(e),
                }
                cx.notify();
            });
        });
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_none()
            && let Some(shot) = self.selected_shot()
        {
            cx.emit(DeviceEvent::AttachScreenshot(shot.path.clone()));
        }
    }

    fn render_row(&self, ix: usize, device: &DetectedDevice, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let key = device.key();
        let selected = self.selected.as_ref() == Some(&key);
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
            .test_support()
            .items_center()
            .gap_2p5()
            .px_3()
            .py_2()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .when(selected, |this| this.bg(cx.theme().list_active))
            .hover(|this| this.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(key.clone());
                this.status = None;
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

    fn render_source(&self, platform: DevicePlatform, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let (label, state, empty, setup) = match platform {
            DevicePlatform::IosSimulator => (
                "iOS · simctl",
                &self.discovery.simctl,
                "No simulators. Add one in Xcode’s Devices and Simulators, then refresh.",
                "In Xcode → Settings → Locations, select Command Line Tools, then refresh.",
            ),
            DevicePlatform::Android => (
                "Android · adb",
                &self.discovery.adb,
                "No targets. Connect a USB-debugging device or boot an emulator, then refresh.",
                "Check Platform-Tools in Android Studio’s SDK Manager. For a nonstandard SDK, relaunch Tempa with ANDROID_HOME set.",
            ),
        };
        let empty_source = !self
            .discovery
            .devices
            .iter()
            .any(|d| d.platform == platform);
        let (readiness, hint) = match state {
            SourceState::Checking => ("Checking…", None),
            SourceState::Ready => ("Ready", empty_source.then_some(empty)),
            SourceState::Failed(_) => ("Unavailable", Some(setup)),
            SourceState::Unsupported => (
                "Not supported",
                Some("iOS simulator discovery requires macOS."),
            ),
        };
        v_flex()
            .pt_2()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .font_medium()
                    .child(format!("{label} · {readiness}")),
            )
            .when_some(hint, |this, hint| {
                this.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(hint),
                )
            })
            .when_some(
                match state {
                    SourceState::Failed(reason) => Some(reason.as_str()),
                    _ => None,
                },
                |this, reason| {
                    this.child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(palette.text_faint)
                            .child(reason.to_string()),
                    )
                },
            )
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let rows: Vec<_> = self
            .discovery
            .devices
            .iter()
            .enumerate()
            .map(|(ix, d)| self.render_row(ix, d, cx))
            .collect();
        let avd_rows: Vec<AnyElement> = self
            .avds
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let boot = name.clone();
                h_flex()
                    .items_center()
                    .gap_2p5()
                    .px_3()
                    .py_2()
                    .child(
                        Icon::new(IconName::Smartphone)
                            .small()
                            .text_color(palette.text_faint),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .truncate()
                                    .child(SharedString::from(name.clone())),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_faint)
                                    .child("Android AVD"),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("avd-boot-{ix}")))
                            .small()
                            .icon(IconName::Play)
                            .label("Boot Emulator")
                            .disabled(self.busy.is_some())
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.boot_avd(boot.clone(), cx)),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        let has_avds = !avd_rows.is_empty();
        let ios = self.render_source(DevicePlatform::IosSimulator, cx);
        let android = self.render_source(DevicePlatform::Android, cx);
        v_flex()
            .id("device-list")
            .w(theme::layout::inspector_list_w())
            .flex_none()
            .h_full()
            .min_h_0()
            .p_3()
            .gap_1()
            .bg(cx.theme().sidebar)
            .overflow_y_scroll()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(ios)
            .child(android)
            .when(!rows.is_empty(), |this| {
                this.child(
                    div()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .text_color(palette.text_faint)
                        .child("Detected targets"),
                )
            })
            .children(rows)
            .when(has_avds, |this| {
                this.child(
                    div()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .text_color(palette.text_faint)
                        .child("Available emulators"),
                )
                .children(avd_rows)
            })
            .into_any_element()
    }

    fn action_failed(&mut self, reason: String) {
        self.status = Some((format!("Device action failed: {reason}").into(), true));
    }

    fn render_action_status(&mut self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let (text, color) = match (self.busy, &self.status) {
            (Some(label), _) => (Some(label.into()), palette.text_secondary),
            (None, Some((text, error))) => (
                Some(text.clone()),
                if *error {
                    cx.theme().danger
                } else {
                    palette.added
                },
            ),
            (None, None) => (None, palette.text_secondary),
        };
        // Clearing the row is immediate. A redraw (including a device refresh)
        // should never restart the acknowledgement of an unchanged result.
        let visible = text.is_some();
        let opacity = self
            .action_motion
            .frame_if(text.clone(), visible, window, cx)
            .opacity();
        h_flex()
            .items_center()
            .gap_2()
            .h(px(20.))
            .text_xs()
            .opacity(opacity)
            .when(self.busy.is_some(), |row| row.child(Spinner::new().small()))
            .child(
                LiveRegion::new("device-action-status", text.unwrap_or_default())
                    .min_w_0()
                    .truncate()
                    .text_color(color),
            )
            .into_any_element()
    }

    fn render_detail(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let status = self.render_action_status(window, cx);
        let palette = theme::palette(cx);
        let device = self.selected_device();
        let is_ios = device.is_some_and(|d| d.platform == DevicePlatform::IosSimulator);
        let shot = self.selected_shot();
        let title = device.map_or_else(|| "No device selected".to_string(), |d| d.name.clone());
        let preview: AnyElement =
            match shot {
                Some(shot) => v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.text_faint).child(
                        SharedString::from(format!(
                            "Last capture: {} · {} ({})",
                            shot.source.name, shot.source.runtime, shot.source.id
                        )),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(palette.text_faint)
                            .child(shot.path.display().to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(palette.inset)
                            .p_3()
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
                    .child(if device.is_none() {
                        "Select a target to preview its screenshots."
                    } else if device.is_some_and(DetectedDevice::is_online) {
                        "No screenshot for this target. Choose Screenshot to capture one."
                    } else {
                        "No screenshot for this target."
                    })
                    .into_any_element(),
            };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .p_5()
            .gap_3()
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
                                .disabled(self.busy.is_some() || self.loading)
                                .on_click(cx.listener(|this, _, _, cx| this.boot_selected(cx))),
                        )
                    })
                    .child(
                        Button::new("device-shot")
                            .small()
                            .primary()
                            .icon(IconName::Camera)
                            .label("Screenshot")
                            .disabled(!self.can_capture())
                            .on_click(cx.listener(|this, _, _, cx| this.take_screenshot(cx))),
                    )
                    .child(
                        Button::new("device-attach")
                            .small()
                            .icon(IconName::Paperclip)
                            .label("Attach to Chat")
                            .disabled(shot.is_none() || self.busy.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.attach(cx))),
                    ),
            )
            .child(status)
            .when_some(
                device.and_then(DetectedDevice::capture_hint),
                |this, hint| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(palette.text_secondary)
                            .child(hint),
                    )
                },
            )
            .child(preview)
            .into_any_element()
    }
}

impl Render for DeviceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.render_list(cx);
        let detail = self.render_detail(window, cx);
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(
                theme::layout::panel_header(cx)
                    .gap_2()
                    .child(div().flex_1().text_sm().font_medium().child("Devices"))
                    .child(
                        Button::new("device-clear-shots")
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .label("Clear screenshots")
                            .tooltip("Delete saved device screenshots")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.clear_screenshots(cx))),
                    )
                    .child(
                        Button::new("device-refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip("Refresh devices")
                            .accessibility_label("Refresh devices")
                            .loading(self.loading)
                            .disabled(self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        Button::new("device-close")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip("Close")
                            .accessibility_label("Close Devices")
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
        let reason = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map_or_else(|| out.status.to_string(), str::to_owned);
        Err(format!("{program} {}: {reason}", args.join(" ")))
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

/// The `emulator` binary: `PATH`, then the usual Android SDK locations. `None` when the SDK is
/// not installed.
fn emulator_program() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("emulator"))
            .collect::<Vec<_>>()
    });
    let mut roots: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|k| std::env::var_os(k).map(PathBuf::from))
        .collect();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(Path::new(&home).join("Library/Android/sdk"));
    }
    on_path
        .chain(roots.into_iter().map(|r| r.join("emulator/emulator")))
        .find(|p| p.is_file())
}

/// Names of the Android Virtual Devices; empty when `emulator` is missing or fails.
fn detect_avds() -> Vec<String> {
    let Some(program) = emulator_program() else {
        return Vec::new();
    };
    run(&program.to_string_lossy(), &["-list-avds"])
        .map(|out| parse_avd_list(&String::from_utf8_lossy(&out)))
        .unwrap_or_default()
}

/// Spawns `emulator -avd <name>` with no terminal attached and returns at once.
fn boot_avd_detached(name: &str) -> Result<(), String> {
    use std::process::Stdio;
    let program = emulator_program().ok_or("Android emulator not found. Set ANDROID_HOME.")?;
    let mut child = Command::new(&program)
        .args(["-avd", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    // Reap the child when the emulator exits, without holding a pool thread for hours.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Removes `device-*.png` files (not folders, not links) from `dir` and returns how many.
/// A missing folder counts as zero.
fn clear_screenshot_files(dir: &Path) -> Result<usize, String> {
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

fn detect_devices() -> Discovery {
    let simctl = cfg!(target_os = "macos").then(|| {
        run(
            "xcrun",
            &["simctl", "list", "devices", "available", "--json"],
        )
        .and_then(|out| read_simctl_devices(&String::from_utf8_lossy(&out)))
    });
    let adb = run(&adb_program(), &["devices", "-l"])
        .map(|out| parse_adb_devices_output(&String::from_utf8_lossy(&out)));
    Discovery::from_results(simctl, adb)
}

impl Discovery {
    fn from_results(
        simctl: Option<Result<Vec<DetectedDevice>, String>>,
        adb: Result<Vec<DetectedDevice>, String>,
    ) -> Self {
        let mut devices: Vec<DetectedDevice> = Vec::new();
        let mut collect = |result| match result {
            Ok(mut targets) => {
                devices.append(&mut targets);
                SourceState::Ready
            }
            Err(reason) => SourceState::Failed(reason),
        };
        let simctl = simctl.map_or(SourceState::Unsupported, &mut collect);
        let adb = collect(adb);
        devices.sort_by_key(|d| !d.is_online());
        Self {
            devices,
            simctl,
            adb,
        }
    }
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
    read_simctl_devices(json).unwrap_or_default()
}

fn read_simctl_devices(json: &str) -> Result<Vec<DetectedDevice>, String> {
    let root: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Invalid simctl output: {e}"))?;
    let runtimes = root
        .get("devices")
        .and_then(|d| d.as_object())
        .ok_or("Invalid simctl output: missing device list")?;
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
    Ok(out)
}

/// Parse `emulator -list-avds`: one name per line. Log lines such as `INFO | ...` contain
/// spaces, and AVD names never do, so they are dropped.
fn parse_avd_list(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains(char::is_whitespace))
        .map(str::to_string)
        .collect()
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
    fn discovery_reports_each_tool_independently() {
        let bad = read_simctl_devices("not json");
        let ready_empty = read_simctl_devices(r#"{"devices":{}}"#);
        let targets = parse_adb_devices_output("synthetic-1 device model:Fixture");
        let one = Discovery::from_results(Some(bad), Ok(targets));
        assert!(matches!(one.simctl, SourceState::Failed(_)));
        assert!(matches!(one.adb, SourceState::Ready));
        assert_eq!(one.devices.len(), 1);
        let other = Discovery::from_results(Some(ready_empty), Err("adb missing".into()));
        assert!(matches!(other.simctl, SourceState::Ready));
        assert!(matches!(other.adb, SourceState::Failed(_)));
        assert!(other.devices.is_empty());
        let none = Discovery::from_results(None, Ok(vec![]));
        assert!(matches!(none.simctl, SourceState::Unsupported));
        assert!(matches!(none.adb, SourceState::Ready));
    }

    #[gpui_kit::test]
    fn device_action_status_follows_the_real_clear_without_replaying(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("device-test.png");
        std::fs::write(&shot, b"fixture").unwrap();
        let mut panel = None;
        cx.update(gpui_kit::init);
        let frame = cx.open_window(size(px(1024.), px(720.)), |w, cx| {
            let view = cx.new(|_| DeviceView::empty(dir.path().into()));
            panel = Some(view.clone());
            Root::new(view, w, cx)
        });
        let panel = panel.unwrap();
        for reduced in [false, true] {
            cx.update_window(frame.into(), |_, w, app| {
                app.set_reduce_motion(reduced);
                if reduced {
                    // Use a file as the directory to exercise an actual I/O failure.
                    let invalid = dir.path().join("not-a-directory");
                    std::fs::write(&invalid, b"keep").unwrap();
                    panel.update(app, |view, _| view.screenshot_dir = invalid);
                }
                w.render_frame(app);
                w.click("device-clear-shots", app);
                w.render_frame(app);
                assert_eq!(panel.read(app).busy, Some("Clearing screenshots"));
                assert_eq!(w.find("device-clear-shots").disabled(), Some(true));
                assert_eq!(panel.read(app).action_motion.opacity() == 1., reduced);
                for _ in 0..16 {
                    if w.find("device-close").focused() == Some(true) {
                        break;
                    }
                    w.focus_next(app);
                    w.render_frame(app);
                }
                assert_eq!(w.find("device-close").focused(), Some(true));
                if let Some(tree) = w.debug_a11y_tree_json() {
                    assert!(
                        tree.contains(r#""value": "Clearing screenshots""#),
                        "{tree}"
                    );
                }
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                assert_eq!(w.find("device-close").focused(), Some(true));
                assert!(panel.read(app).busy.is_none());
                let (message, failed) = panel.read(app).status.as_ref().unwrap();
                assert_eq!(*failed, reduced);
                if reduced {
                    assert!(message.starts_with("Device action failed: "));
                } else {
                    assert_eq!(message.as_ref(), "Removed 1 screenshot");
                    assert!(!shot.exists());
                }
                if let Some(tree) = w.debug_a11y_tree_json() {
                    assert!(tree.contains(&format!(r#""value": "{message}""#)), "{tree}");
                }
                assert_ne!(w.find("device-clear-shots").disabled(), Some(true));
                assert_eq!(panel.read(app).action_motion.opacity() == 1., reduced);
            })
            .unwrap();
            cx.background_executor
                .advance_clock(Duration::from_millis(200));
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                w.render_frame(app);
                assert_eq!(panel.read(app).action_motion.opacity(), 1.);
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn capture_and_attach_follow_the_selected_target(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use std::{cell::RefCell, rc::Rc};

        let dir = tempfile::tempdir().unwrap();
        let attached = Rc::new(RefCell::new(Vec::new()));
        let path = dir.path().join("fixture.png");
        let mut panel = None;
        cx.update(gpui_kit::init);
        let frame = cx.open_window(size(px(1120.), px(740.)), |w, cx| {
            // Deliberately duplicate the name AND serial across platforms.
            // No subprocess, attached device, or simulator is used in this fixture.
            let mut view = DeviceView::empty(dir.path().into());
            let a = DetectedDevice {
                id: "synthetic-A".into(),
                name: "Fixture".into(),
                platform: DevicePlatform::IosSimulator,
                state: "Shutdown".into(),
                runtime: "iOS".into(),
            };
            let b = DetectedDevice {
                platform: DevicePlatform::Android,
                state: "device".into(),
                runtime: "Android".into(),
                ..a.clone()
            };
            let c = DetectedDevice {
                state: "unauthorized".into(),
                id: "synthetic-C".into(),
                ..b.clone()
            };
            let d = DetectedDevice {
                state: "offline".into(),
                id: "synthetic-D".into(),
                ..b.clone()
            };
            view.selected = Some(b.key());
            view.discovery = Discovery::from_results(Some(Ok(vec![a])), Ok(vec![b.clone(), c, d]));
            view.shot = Some(Shot {
                path: path.clone(),
                source: b,
                image: Arc::new(Image::from_bytes(
                    ImageFormat::Png,
                    include_bytes!("../assets/logo.png").to_vec(),
                )),
            });
            let entity = cx.new(|_| view);
            let captured = attached.clone();
            cx.subscribe(&entity, move |_, _, event, _| {
                if let DeviceEvent::AttachScreenshot(path) = event {
                    captured.borrow_mut().push(path.clone());
                }
            })
            .detach();
            panel = Some(entity.clone());
            Root::new(entity, w, cx)
        });
        let panel = panel.unwrap();
        cx.update_window(frame.into(), |_, w, app| {
            w.render_frame(app);
            assert_ne!(w.find("device-shot").disabled(), Some(true));
            assert_ne!(w.find("device-attach").disabled(), Some(true));
            w.click("device-attach", app);
            for index in [1usize, 2, 3] {
                w.click(("device-row", index), app);
                assert_eq!(w.find("device-shot").disabled(), Some(true));
                assert_eq!(w.find("device-attach").disabled(), Some(true));
                assert!(panel.read(app).selected_shot().is_none());
                assert!(
                    panel
                        .read(app)
                        .selected_device()
                        .unwrap()
                        .capture_hint()
                        .is_some()
                );
                w.click("device-attach", app);
            }
            w.click(("device-row", 0usize), app);
            assert_eq!(panel.read(app).selected_shot().unwrap().path, path);
            w.click("device-attach", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(attached.borrow().as_slice(), [path.clone(), path]);
    }

    #[test]
    fn avd_list_skips_log_lines() {
        let out = "INFO    | Storing crashdata in: /tmp/x\nPixel_7_API_34\n\n  Pixel_Tablet \n";
        assert_eq!(parse_avd_list(out), ["Pixel_7_API_34", "Pixel_Tablet"]);
        assert!(parse_avd_list("").is_empty());
    }

    #[test]
    fn clears_only_device_screenshots() {
        let dir = std::env::temp_dir().join(format!("tempa-device-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("device-dir.png")).unwrap();
        for f in [
            "device-a-1.png",
            "device-b-2.png",
            "notes.png",
            "device-c.txt",
        ] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert_eq!(clear_screenshot_files(&dir).unwrap(), 2);
        assert!(dir.join("notes.png").exists());
        assert!(dir.join("device-c.txt").exists());
        assert!(dir.join("device-dir.png").is_dir());
        assert!(!dir.join("device-a-1.png").exists());
        assert_eq!(clear_screenshot_files(&dir.join("missing")).unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sanitize_keeps_file_names_safe() {
        assert_eq!(sanitize("emulator-5554"), "emulator-5554");
        assert_eq!(sanitize("192.168.1.2:5555"), "192_168_1_2_5555");
    }
}
