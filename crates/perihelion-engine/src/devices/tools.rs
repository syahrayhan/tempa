//! What the Tools drawer reads from a device and changes on it, with `simctl`,
//! `adb` and the hub. Follows T3 Code's `DeviceActions` and `deviceHubApi`.
//! Everything here blocks: call from a background thread.
//!
//! Every value a user typed is its own argument. Only `adb shell` hands its
//! words to a shell (on the device), so [`shell_word`] quotes each of them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use super::{Device, Devices, Helper, Platform, Tool, Tools, http, hub, is_landscape_native};

const ADB_DEADLINE: Duration = Duration::from_secs(10);
/// The first `simctl spawn` after a boot is slow.
const SIMCTL_DEADLINE: Duration = Duration::from_secs(20);
const HUB_DEADLINE: Duration = Duration::from_secs(5);
/// The hub tries `uiautomator` up to three times, 8 s each.
const ANDROID_FRAMES_DEADLINE: Duration = Duration::from_secs(30);
/// Before a dropped event stream is opened again.
const STREAM_PAUSE: Duration = Duration::from_secs(2);
/// The hinge moves before the emulator answers.
const FOLD_DEADLINE: Duration = Duration::from_secs(12);
const MAX_FRAMES: usize = 500;
const MAX_EVENTS: usize = 100;

/// A foldable emulator's hinge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fold {
    pub supported: bool,
    /// `None` while it is at neither end, or unknown.
    pub closed: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextSize {
    Small,
    Default,
    Large,
    ExtraLarge,
}

impl TextSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Default, Self::Large, Self::ExtraLarge];

    fn ios(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Default => "large",
            Self::Large => "extra-extra-large",
            Self::ExtraLarge => "accessibility-large",
        }
    }

    fn android(self) -> &'static str {
        match self {
            Self::Small => "0.85",
            Self::Default => "1.0",
            Self::Large => "1.15",
            Self::ExtraLarge => "1.3",
        }
    }

    fn from_ios(category: &str) -> Self {
        if let Some(size) = Self::ALL.into_iter().find(|size| size.ios() == category) {
            return size;
        }
        if category.starts_with("accessibility") {
            Self::ExtraLarge
        } else if ["extra-small", "small", "medium"].contains(&category) {
            Self::Small
        } else if category.contains("extra") {
            Self::Large
        } else {
            Self::Default
        }
    }

    fn from_android(scale: f32) -> Self {
        if scale <= 0.9 {
            Self::Small
        } else if scale >= 1.25 {
            Self::ExtraLarge
        } else if scale >= 1.1 {
            Self::Large
        } else {
            Self::Default
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    ReduceMotion,
    IncreaseContrast,
    ReduceTransparency,
    ShowBorders,
    VoiceOver,
    Network,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFilter {
    None,
    Grayscale,
    RedGreen,
    GreenRed,
    BlueYellow,
}

impl ColorFilter {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Grayscale,
        Self::RedGreen,
        Self::GreenRed,
        Self::BlueYellow,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Grayscale => "grayscale",
            Self::RedGreen => "red-green",
            Self::GreenRed => "green-red",
            Self::BlueYellow => "blue-yellow",
        }
    }
}

/// Clockwise from the natural side of a portrait device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Portrait,
    LandscapeLeft,
    UpsideDown,
    LandscapeRight,
}

impl Orientation {
    pub const ALL: [Self; 4] = [
        Self::Portrait,
        Self::LandscapeLeft,
        Self::UpsideDown,
        Self::LandscapeRight,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Camera,
    Microphone,
    Photos,
    Contacts,
    Calendar,
    Reminders,
    Location,
    Notifications,
    Motion,
    MediaLibrary,
    FaceId,
}

impl Permission {
    const ALL: [Self; 11] = [
        Self::Camera,
        Self::Microphone,
        Self::Photos,
        Self::Contacts,
        Self::Calendar,
        Self::Reminders,
        Self::Location,
        Self::Notifications,
        Self::Motion,
        Self::MediaLibrary,
        Self::FaceId,
    ];

    /// What `platform` can grant, in the order shown.
    pub fn on(platform: Platform) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(move |p| platform == Platform::Ios || !p.android().is_empty())
    }

    fn key(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Photos => "photos",
            Self::Contacts => "contacts",
            Self::Calendar => "calendar",
            Self::Reminders => "reminders",
            Self::Location => "location",
            Self::Notifications => "notifications",
            Self::Motion => "motion",
            Self::MediaLibrary => "media-library",
            Self::FaceId => "faceid",
        }
    }

    fn android(self) -> &'static [&'static str] {
        match self {
            Self::Camera => &["android.permission.CAMERA"],
            Self::Microphone => &["android.permission.RECORD_AUDIO"],
            Self::Photos => &[
                "android.permission.READ_MEDIA_IMAGES",
                "android.permission.READ_EXTERNAL_STORAGE",
            ],
            Self::Contacts => &[
                "android.permission.READ_CONTACTS",
                "android.permission.WRITE_CONTACTS",
            ],
            Self::Calendar => &[
                "android.permission.READ_CALENDAR",
                "android.permission.WRITE_CALENDAR",
            ],
            Self::Location => &[
                "android.permission.ACCESS_FINE_LOCATION",
                "android.permission.ACCESS_COARSE_LOCATION",
            ],
            Self::Notifications => &["android.permission.POST_NOTIFICATIONS"],
            Self::Motion => &["android.permission.ACTIVITY_RECOGNITION"],
            Self::Reminders | Self::MediaLibrary | Self::FaceId => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Grant,
    Revoke,
    Reset,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeviceAction {
    Appearance {
        dark: bool,
    },
    TextSize(TextSize),
    Toggle(Toggle, bool),
    LiquidGlass {
        tinted: bool,
    },
    ColorFilter(ColorFilter),
    Orientation(Orientation),
    SetLocation {
        latitude: f64,
        longitude: f64,
    },
    ClearLocation,
    Permission {
        app: String,
        permission: Permission,
        decision: Decision,
    },
    OpenUrl(String),
    Launch(String),
    Terminate(String),
    SendPush {
        app: String,
        text: String,
    },
}

impl DeviceAction {
    fn supported(&self, platform: Platform) -> bool {
        let ios = platform == Platform::Ios;
        match self {
            Self::Toggle(Toggle::Network, _) | Self::Orientation(_) => !ios,
            Self::Toggle(toggle, _) => ios || *toggle == Toggle::ReduceMotion,
            Self::LiquidGlass { .. } | Self::ColorFilter(_) | Self::SendPush { .. } => ios,
            Self::Permission {
                permission,
                decision,
                ..
            } => ios || (!permission.android().is_empty() && *decision != Decision::Reset),
            _ => true,
        }
    }

    /// Trims what was typed, and refuses what a tool could read as an option.
    fn checked(&self) -> Result<Self, String> {
        let mut action = self.clone();
        let word = match &mut action {
            Self::Permission { app, .. } | Self::Launch(app) | Self::Terminate(app) => Some(app),
            Self::OpenUrl(url) => Some(url),
            Self::SendPush { app, text } => {
                if text.trim().is_empty() {
                    return Err("Enter the alert text.".into());
                }
                *text = text.trim().to_owned();
                Some(app)
            }
            Self::SetLocation {
                latitude,
                longitude,
            } => {
                if !(latitude.abs() <= 90. && longitude.abs() <= 180.) {
                    return Err("Enter a latitude within 90 and a longitude within 180.".into());
                }
                None
            }
            _ => None,
        };
        if let Some(word) = word {
            *word = word.trim().to_owned();
            if word.is_empty() || word.starts_with('-') || word.contains('\0') {
                return Err("Enter an app ID or a URL that does not start with a dash.".into());
            }
        }
        Ok(action)
    }
}

/// What was read from the device. `None` is a value that could not be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceSettings {
    pub dark: Option<bool>,
    pub text_size: Option<TextSize>,
    pub reduce_motion: Option<bool>,
    pub increase_contrast: Option<bool>,
    pub reduce_transparency: Option<bool>,
    pub show_borders: Option<bool>,
    pub voice_over: Option<bool>,
    pub tinted_glass: Option<bool>,
    pub color_filter: Option<ColorFilter>,
    pub network: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceDetail {
    pub settings: DeviceSettings,
    /// Bundle id or package of the app in front.
    pub foreground: Option<String>,
}

/// An accessibility element, in parts of the shown screen.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScreenFrame {
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEventLine {
    /// `HH:MM:SS`
    pub time: String,
    pub summary: String,
}

/// One drawer's requests: they end when `cancel` is set or devices turn off.
struct Run<'a> {
    devices: &'a Devices,
    tools: Arc<dyn Tools>,
    cancel: &'a AtomicBool,
    stops: u64,
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
            || self.devices.closed.load(Ordering::SeqCst)
            || self.devices.stops.load(Ordering::SeqCst) != self.stops
    }

    /// Runs `tool`, giving its stdout or what it said went wrong.
    fn command(
        &self,
        tool: Tool,
        args: &[&str],
        input: Option<&str>,
        deadline: Duration,
    ) -> Result<String, String> {
        if self.cancelled() {
            return Err("The request was cancelled.".into());
        }
        let out = self
            .tools
            .run(tool, args, input, deadline, &|| self.cancelled())?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        // `adb emu` reports failures as `KO:` and still exits with 0.
        if out.status.success() && !stdout.starts_with("KO:") {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        // `simctl` puts the reason under its first line, so keep every line.
        let message = stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Err(if message.is_empty() {
            out.status.to_string()
        } else {
            message.chars().take(500).collect()
        })
    }

    /// `xcrun simctl <verb> <udid> <rest>`.
    fn simctl(&self, udid: &str, args: &[&str], input: Option<&str>) -> Result<String, String> {
        let mut full = vec!["simctl", args[0], udid];
        full.extend_from_slice(&args[1..]);
        self.command(Tool::Xcrun, &full, input, SIMCTL_DEADLINE)
    }

    /// The accessibility settings tool that comes with the hub, run in the simulator.
    fn ax_settings(&self, udid: &str, args: &[&str]) -> Result<String, String> {
        let helper = self
            .tools
            .helper(&self.devices.root, Helper::AxSettings)
            .ok_or("The accessibility helper is missing from the device hub.")?;
        self.simctl(udid, &[&["spawn", &helper][..], args].concat(), None)
    }

    fn adb(&self, serial: &str, args: &[&str]) -> Result<String, String> {
        let full = [&["-s", serial][..], args].concat();
        self.command(Tool::Adb, &full, None, ADB_DEADLINE)
    }

    fn shell(&self, serial: &str, args: &[&str]) -> Result<String, String> {
        let words: Vec<String> = args.iter().map(|word| shell_word(word)).collect();
        let mut full = vec!["shell"];
        full.extend(words.iter().map(String::as_str));
        self.adb(serial, &full)
    }

    fn ios(&self, udid: &str, action: &DeviceAction) -> Result<(), String> {
        let on_off = |on: bool| if on { "on" } else { "off" };
        match action {
            DeviceAction::Appearance { dark } => {
                let value = if *dark { "dark" } else { "light" };
                self.simctl(udid, &["ui", "appearance", value], None)
            }
            DeviceAction::TextSize(size) => {
                self.simctl(udid, &["ui", "content_size", size.ios()], None)
            }
            DeviceAction::Toggle(Toggle::IncreaseContrast, on) => {
                let value = if *on { "enabled" } else { "disabled" };
                self.simctl(udid, &["ui", "increase_contrast", value], None)
            }
            DeviceAction::Toggle(toggle, on) => {
                let option = match toggle {
                    Toggle::ReduceMotion => "reduce-motion",
                    Toggle::ReduceTransparency => "reduce-transparency",
                    Toggle::ShowBorders => "show-borders",
                    _ => "voiceover",
                };
                self.ax_settings(udid, &["set", option, on_off(*on)])
            }
            DeviceAction::LiquidGlass { tinted } => {
                let value = if *tinted { "tinted" } else { "clear" };
                self.ax_settings(udid, &["set", "liquid-glass", value])
            }
            DeviceAction::ColorFilter(filter) => {
                self.ax_settings(udid, &["set", "color-filter", filter.key()])
            }
            DeviceAction::SetLocation {
                latitude,
                longitude,
            } => {
                let at = format!("{latitude},{longitude}");
                self.simctl(udid, &["location", "set", &at], None)
            }
            DeviceAction::ClearLocation => self.simctl(udid, &["location", "clear"], None),
            DeviceAction::Permission {
                app,
                permission,
                decision,
            } => {
                let decision = match decision {
                    Decision::Grant => "grant",
                    Decision::Revoke => "revoke",
                    Decision::Reset => "reset",
                };
                if *permission == Permission::Notifications {
                    // `simctl` lacks it; serve-sim edits the simulator's own list.
                    let cli = self
                        .tools
                        .helper(&self.devices.root, Helper::SimCli)
                        .ok_or("The permission helper is missing from the device hub.")?;
                    let args = [
                        &cli,
                        "permissions",
                        decision,
                        permission.key(),
                        app,
                        "-d",
                        udid,
                    ];
                    self.command(Tool::Node, &args, None, SIMCTL_DEADLINE)
                } else {
                    self.simctl(udid, &["privacy", decision, permission.key(), app], None)
                }
            }
            DeviceAction::OpenUrl(url) => self.simctl(udid, &["openurl", url], None),
            DeviceAction::Launch(app) => self.simctl(udid, &["launch", app], None),
            DeviceAction::Terminate(app) => self.simctl(udid, &["terminate", app], None),
            DeviceAction::SendPush { app, text } => {
                let payload = json!({ "aps": { "alert": text } }).to_string();
                self.simctl(udid, &["push", app, "-"], Some(&payload))
            }
            DeviceAction::Orientation(_) => return Err(unsupported()),
        }
        .map(drop)
    }

    fn android(&self, serial: &str, action: &DeviceAction) -> Result<(), String> {
        match action {
            DeviceAction::Appearance { dark } => {
                let value = if *dark { "yes" } else { "no" };
                self.shell(serial, &["cmd", "uimode", "night", value])?;
            }
            DeviceAction::TextSize(size) => {
                self.shell(
                    serial,
                    &["settings", "put", "system", "font_scale", size.android()],
                )?;
            }
            DeviceAction::Toggle(Toggle::Network, on) => {
                let state = if *on { "enable" } else { "disable" };
                self.shell(serial, &["svc", "wifi", state])?;
                self.shell(serial, &["svc", "data", state])?;
            }
            DeviceAction::Toggle(Toggle::ReduceMotion, on) => {
                let scale = if *on { "0" } else { "1" };
                for key in [
                    "animator_duration_scale",
                    "transition_animation_scale",
                    "window_animation_scale",
                ] {
                    self.shell(serial, &["settings", "put", "global", key, scale])?;
                }
            }
            DeviceAction::Orientation(to) => self.orient(serial, *to)?,
            DeviceAction::SetLocation {
                latitude,
                longitude,
            } => {
                let (lon, lat) = (longitude.to_string(), latitude.to_string());
                self.adb(serial, &["emu", "geo", "fix", &lon, &lat])?;
            }
            // The emulator cannot clear a location.
            DeviceAction::ClearLocation => {}
            DeviceAction::Permission {
                app,
                permission,
                decision,
            } => {
                let verb = if *decision == Decision::Grant {
                    "grant"
                } else {
                    "revoke"
                };
                // `pm` refuses a permission the app does not declare, and Photos lists
                // the old and the new one, so it fails only when none applied.
                let results: Vec<_> = permission
                    .android()
                    .iter()
                    .map(|name| self.shell(serial, &["pm", verb, app, name]))
                    .collect();
                if results.iter().all(Result::is_err)
                    && let Some(Err(error)) = results.into_iter().next()
                {
                    return Err(error);
                }
            }
            DeviceAction::OpenUrl(url) => {
                let view = "android.intent.action.VIEW";
                self.shell(serial, &["am", "start", "-a", view, "-d", url])?;
            }
            DeviceAction::Launch(app) => {
                let launcher = "android.intent.category.LAUNCHER";
                self.shell(serial, &["monkey", "-p", app, "-c", launcher, "1"])?;
            }
            DeviceAction::Terminate(app) => {
                self.shell(serial, &["am", "force-stop", app])?;
            }
            _ => return Err(unsupported()),
        }
        Ok(())
    }

    /// An emulator turns for real by tilting its sensor; a phone by locking the rotation.
    fn orient(&self, serial: &str, to: Orientation) -> Result<(), String> {
        let size = self.shell(serial, &["wm", "size"]).unwrap_or_default();
        // A device that is wide by nature counts a quarter turn further.
        let turns = (to as usize + if is_landscape_native(&size) { 3 } else { 0 }) % 4;
        if serial.starts_with("emulator-") {
            self.shell(
                serial,
                &["settings", "put", "system", "accelerometer_rotation", "1"],
            )?;
            self.shell(serial, &["cmd", "window", "user-rotation", "free"])?;
            let gravity = ["0:9.81:0", "9.81:0:0", "0:-9.81:0", "-9.81:0:0"][turns];
            self.adb(serial, &["emu", "sensor", "set", "acceleration", gravity])?;
        } else {
            let turns = turns.to_string();
            self.shell(serial, &["cmd", "window", "user-rotation", "lock", &turns])?;
        }
        Ok(())
    }

    fn ios_settings(&self, udid: &str) -> DeviceSettings {
        let ui = |option: &str| {
            self.simctl(udid, &["ui", option], None)
                .ok()
                .map(|out| out.trim().to_lowercase())
                .filter(|out| !out.is_empty())
        };
        let (appearance, size, contrast, status) = std::thread::scope(|scope| {
            let appearance = scope.spawn(|| ui("appearance"));
            let size = scope.spawn(|| ui("content_size"));
            let contrast = scope.spawn(|| ui("increase_contrast"));
            let status = self
                .ax_settings(udid, &["status"])
                .ok()
                .and_then(|out| serde_json::from_str::<Value>(&out).ok())
                .unwrap_or_default();
            (
                appearance.join().unwrap_or_default(),
                size.join().unwrap_or_default(),
                contrast.join().unwrap_or_default(),
                status,
            )
        });
        let on_off = |key: &str| match status[key].as_str() {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        };
        DeviceSettings {
            dark: match appearance.as_deref() {
                Some("dark") => Some(true),
                Some("light") => Some(false),
                _ => None,
            },
            // `unknown` and `unsupported` are answers too, not sizes.
            text_size: size
                .filter(|size| !size.starts_with("un"))
                .map(|size| TextSize::from_ios(&size)),
            increase_contrast: match contrast.as_deref() {
                Some("enabled") => Some(true),
                Some("disabled") => Some(false),
                _ => None,
            },
            reduce_motion: on_off("reduce-motion"),
            reduce_transparency: on_off("reduce-transparency"),
            show_borders: on_off("show-borders"),
            voice_over: on_off("voiceover"),
            tinted_glass: match status["liquid-glass"].as_str() {
                Some("tinted") => Some(true),
                Some("clear") => Some(false),
                _ => None,
            },
            color_filter: ColorFilter::ALL
                .into_iter()
                .find(|filter| status["color-filter"] == filter.key()),
            network: None,
        }
    }

    fn android_detail(&self, serial: &str) -> DeviceDetail {
        let read = |args: &[&str]| self.shell(serial, args).ok().map(|s| s.trim().to_owned());
        let (night, scale, animator, wifi, window) = std::thread::scope(|scope| {
            let night = scope.spawn(|| read(&["cmd", "uimode", "night"]));
            let scale = scope.spawn(|| read(&["settings", "get", "system", "font_scale"]));
            let animator =
                scope.spawn(|| read(&["settings", "get", "global", "animator_duration_scale"]));
            let wifi = scope.spawn(|| read(&["settings", "get", "global", "wifi_on"]));
            // API 36 dropped focus from `dumpsys window windows`; use the whole dump.
            let window = read(&["dumpsys", "window"]);
            (
                night.join().unwrap_or_default(),
                scale.join().unwrap_or_default(),
                animator.join().unwrap_or_default(),
                wifi.join().unwrap_or_default(),
                window,
            )
        });
        let number = |text: Option<String>| text.and_then(|text| text.parse::<f32>().ok());
        DeviceDetail {
            settings: DeviceSettings {
                dark: night.and_then(|night| {
                    if night.contains("yes") {
                        Some(true)
                    } else {
                        night.contains("no").then_some(false)
                    }
                }),
                text_size: number(scale).map(TextSize::from_android),
                reduce_motion: number(animator).map(|scale| scale == 0.),
                network: match wifi.as_deref() {
                    Some("1") => Some(true),
                    Some("0") => Some(false),
                    _ => None,
                },
                ..DeviceSettings::default()
            },
            foreground: window.as_deref().and_then(focused_package),
        }
    }
}

fn unsupported() -> String {
    "This device does not support that.".into()
}

/// `adb shell` joins its arguments without escaping before the device's shell
/// reads them.
fn shell_word(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// The package of `mCurrentFocus=Window{1f2 u0 com.app/com.app.Main}` in `dumpsys window`.
fn focused_package(dump: &str) -> Option<String> {
    dump.lines().find_map(|line| {
        let (_, after) = line
            .split_once("mCurrentFocus=")
            .or_else(|| line.split_once("mFocusedApp="))?;
        let mut words = after.split_once('{')?.1.split(' ');
        let (_, user, component) = (words.next()?, words.next()?, words.next()?);
        user.starts_with('u')
            .then(|| component.split_once('/'))?
            .map(|(package, _)| package.to_owned())
    })
}

/// The elements of `serve-sim`'s tree, sized by the first root.
fn ios_frames(tree: &Value) -> Vec<ScreenFrame> {
    fn visit(node: &Value, screen: (f64, f64), out: &mut Vec<ScreenFrame>) {
        let frame = &node["frame"];
        if out.len() >= MAX_FRAMES || !frame.is_object() {
            return;
        }
        let number = |key: &str| frame[key].as_f64().unwrap_or(0.);
        let (width, height) = (number("width"), number("height"));
        let covers = (width - screen.0).abs() < 0.5 && (height - screen.1).abs() < 0.5;
        if !covers && width > 0. && height > 0. {
            out.push(ScreenFrame {
                label: node["AXLabel"].as_str().unwrap_or_default().to_owned(),
                x: number("x") / screen.0,
                y: number("y") / screen.1,
                width: width / screen.0,
                height: height / screen.1,
            });
        }
        for child in node["children"].as_array().into_iter().flatten() {
            visit(child, screen, out);
        }
    }
    let roots = tree.as_array().map_or(&[][..], Vec::as_slice);
    let side = |key: &str| {
        roots
            .first()
            .and_then(|root| root["frame"][key].as_f64())
            .unwrap_or(1.)
            .max(1.)
    };
    let screen = (side("width"), side("height"));
    let mut out = Vec::new();
    for root in roots {
        visit(root, screen, &mut out);
    }
    out
}

/// The elements of `serve-emu`'s nodes: the first is the screen.
fn android_frames(tree: &Value) -> Vec<ScreenFrame> {
    let mut nodes = tree["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["bounds"].is_object());
    let Some(root) = nodes.next() else {
        return Vec::new();
    };
    let side = |key: &str| root["bounds"][key].as_f64().unwrap_or(1.).max(1.);
    let (screen_width, screen_height) = (side("right"), side("bottom"));
    nodes
        .filter_map(|node| {
            let at = |key: &str, or: f64| node["bounds"][key].as_f64().unwrap_or(or);
            let (left, top) = (at("left", 0.), at("top", 0.));
            let width = (at("right", left) - left) / screen_width;
            let height = (at("bottom", top) - top) / screen_height;
            let label = ["text", "contentDescription"]
                .into_iter()
                .find_map(|key| node[key].as_str().filter(|text| !text.is_empty()))
                .unwrap_or_default();
            let wanted = !(width >= 0.95 && height >= 0.9)
                && (!label.is_empty() || node["clickable"] == true);
            wanted.then(|| ScreenFrame {
                label: label.to_owned(),
                x: left / screen_width,
                y: top / screen_height,
                width,
                height,
            })
        })
        .take(MAX_FRAMES)
        .collect()
}

/// A device id as one segment of a hub path.
fn segment(id: &str) -> Result<&str, String> {
    let ok = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c));
    ok.then_some(id)
        .ok_or_else(|| "This device has an unexpected id.".into())
}

impl Devices {
    /// One GET of the hub the device is on.
    fn ask(&self, device: &Device, path: &str, deadline: Duration) -> Result<Vec<u8>, String> {
        let host = self.host_of(&device.source)?;
        hub::call(&host.access, "GET", path, None, deadline)
    }

    fn run_for<'a>(&'a self, tools: Arc<dyn Tools>, cancel: &'a AtomicBool) -> Run<'a> {
        Run {
            devices: self,
            tools,
            cancel,
            stops: self.stops.load(Ordering::SeqCst),
        }
    }

    /// Makes one change on a running device. `cancel` ends a command under way.
    pub fn act(
        &self,
        device: &Device,
        action: &DeviceAction,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if !action.supported(device.platform) {
            return Err(unsupported());
        }
        let action = action.checked()?;
        let run = self.run_for(self.tools_of(&device.source)?, cancel);
        match device.platform {
            Platform::Ios => run.ios(&device.id, &action),
            Platform::Android => run.android(&device.id, &action),
        }
    }

    /// The settings, and on Android the app in front, as far as they can be read.
    pub fn detail(&self, device: &Device, cancel: &AtomicBool) -> DeviceDetail {
        let Ok(tools) = self.tools_of(&device.source) else {
            return DeviceDetail::default();
        };
        let run = self.run_for(tools, cancel);
        match device.platform {
            // The simulator's app comes from [`Devices::watch_foreground`].
            Platform::Ios => DeviceDetail {
                settings: run.ios_settings(&device.id),
                foreground: None,
            },
            Platform::Android => run.android_detail(&device.id),
        }
    }

    /// Follows the simulator app in front on one stream, as T3 Code's
    /// `EventSource` does, opened again after a pause when the hub drops it.
    /// Blocks until `stop` is set or devices are turned off.
    pub fn watch_foreground(
        &self,
        device: &Device,
        stop: &AtomicBool,
        mut on_app: impl FnMut(Option<String>),
    ) {
        let Ok(udid) = segment(&device.id) else {
            return;
        };
        let path = format!("/vendor/serve-sim/appstate?device={udid}");
        let Ok(tools) = self.tools_of(&device.source) else {
            return;
        };
        let run = self.run_for(tools, stop);
        while !run.cancelled() {
            if let Some(hub) = self.access_for(&device.source) {
                let stopped = || run.cancelled();
                http::events(hub.port, &path, &hub.token, &stopped, |data| {
                    let Ok(app) = serde_json::from_str::<Value>(data) else {
                        return;
                    };
                    match app.get("bundleId") {
                        Some(Value::String(id)) => on_app((!id.is_empty()).then(|| id.clone())),
                        Some(Value::Null) => on_app(None),
                        _ => {}
                    }
                });
            }
            let again = Instant::now() + STREAM_PAUSE;
            while !run.cancelled() && Instant::now() < again {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// The accessibility elements on screen.
    pub fn frames(&self, device: &Device) -> Result<Vec<ScreenFrame>, String> {
        let id = segment(&device.id)?;
        let (path, deadline) = match device.platform {
            Platform::Ios => (format!("/vendor/serve-sim/helper/{id}/ax"), HUB_DEADLINE),
            Platform::Android => (
                format!("/vendor/serve-emu/api/accessibility?device={id}"),
                ANDROID_FRAMES_DEADLINE,
            ),
        };
        let body = self.ask(device, &path, deadline)?;
        let tree: Value = serde_json::from_slice(&body)
            .map_err(|e| format!("Could not read the device accessibility tree: {e}"))?;
        Ok(match device.platform {
            Platform::Ios => ios_frames(&tree),
            Platform::Android => android_frames(&tree),
        })
    }

    /// The simulator's newest events, oldest first.
    pub fn event_log(&self, device: &Device) -> Result<Vec<DeviceEventLine>, String> {
        let udid = segment(&device.id)?;
        let path = format!("/vendor/serve-sim/api/event-log?device={udid}&limit={MAX_EVENTS}");
        let body = self.ask(device, &path, HUB_DEADLINE)?;
        let log: Value = serde_json::from_slice(&body)
            .map_err(|e| format!("Could not read the event log: {e}"))?;
        let events = log["events"].as_array().map_or(&[][..], Vec::as_slice);
        let newest = &events[events.len().saturating_sub(MAX_EVENTS)..];
        Ok(newest
            .iter()
            .map(|event| {
                let text = |key: &str| event[key].as_str();
                DeviceEventLine {
                    time: text("timestamp")
                        .and_then(|at| at.get(11..19))
                        .unwrap_or_default()
                        .to_owned(),
                    summary: text("summary")
                        .or_else(|| text("msg"))
                        .unwrap_or_default()
                        .chars()
                        .take(300)
                        .collect(),
                }
            })
            .collect())
    }

    /// Reads an Android device's hinge, or folds (`Some(true)`) or unfolds it.
    pub fn fold(&self, device: &Device, close: Option<bool>) -> Result<Fold, String> {
        let id = segment(&device.id)?;
        let path = format!("/vendor/serve-emu/api/fold?device={id}");
        let body = close
            .map(|close| json!({ "posture": if close { "closed" } else { "opened" } }).to_string());
        let hub = self.host_of(&device.source)?.access;
        let started = Instant::now();
        let answer = http::request(
            hub.port,
            if body.is_some() { "POST" } else { "GET" },
            &path,
            Some(&hub.token),
            body.as_deref(),
            FOLD_DEADLINE,
        )
        .map_err(|error| {
            if started.elapsed() >= FOLD_DEADLINE {
                "Fold command timed out.".into()
            } else {
                error
            }
        })?;
        let value: Value = serde_json::from_slice(&answer.body).unwrap_or_default();
        if !(200..300).contains(&answer.status) {
            return Err(value["error"].as_str().map_or_else(
                || format!("Fold command failed ({}).", answer.status),
                |error| error.chars().take(500).collect(),
            ));
        }
        match value["fold"]["supported"].as_bool() {
            Some(supported) if value["ok"] == true => Ok(Fold {
                supported,
                closed: match value["fold"]["posture"].as_str() {
                    Some("closed") => Some(true),
                    Some("opened") => Some(false),
                    _ => None,
                },
            }),
            _ => Err("Unexpected Android fold response.".into()),
        }
    }
}
