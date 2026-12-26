//! What this computer has for iOS Simulators and Android devices, and the
//! environment the hub runs in. Follows T3 Code's `LocalDeviceHost`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::process;

/// What a user sets in a shell profile to steer the Android tools.
const VARS: [&str; 6] = [
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "SERVE_EMU_FFMPEG",
    "EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS",
    "AGENT_DEVICE_DAEMON_BASE_URL",
    "AGENT_DEVICE_DAEMON_AUTH_TOKEN",
];

/// The environment tools are looked up in. Tests build their own.
#[derive(Clone, Debug, Default)]
pub struct Env {
    /// `PATH` of the login shell.
    pub path: OsString,
    pub home: PathBuf,
    pub android_home: Option<PathBuf>,
    pub android_sdk_root: Option<PathBuf>,
    /// The user's `EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS`.
    pub emulator_args: Option<String>,
    /// The user's `SERVE_EMU_FFMPEG`.
    pub ffmpeg: Option<PathBuf>,
    /// Where the user's `agent-device` leases from, and with what.
    pub machine_gateway: Option<MachineGateway>,
}

/// `AGENT_DEVICE_DAEMON_BASE_URL` and `AGENT_DEVICE_DAEMON_AUTH_TOKEN`.
#[derive(Clone)]
pub struct MachineGateway {
    pub base: String,
    pub token: String,
}

impl std::fmt::Debug for MachineGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachineGateway")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Env {
    /// The real environment. Waits for the login shell.
    pub(super) fn process() -> Self {
        Self {
            path: perihelion_acp::login_path().to_owned(),
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default(),
            ..Self::from_vars(|name| std::env::var_os(name), perihelion_acp::login_vars)
        }
    }

    /// The tool variables: Perihelion's own environment first, then the login
    /// shell's, which an app started from the Dock does not inherit.
    pub(super) fn from_vars(
        own: impl Fn(&str) -> Option<OsString>,
        login: impl FnOnce(&[&str]) -> HashMap<String, String>,
    ) -> Self {
        let own = |name: &str| own(name).filter(|value| !value.is_empty());
        let missing: Vec<&str> = VARS
            .into_iter()
            .filter(|name| own(name).is_none())
            .collect();
        let login = login(&missing);
        let var = |name: &str| own(name).or_else(|| login.get(name).map(OsString::from));
        Self {
            android_home: var("ANDROID_HOME").map(PathBuf::from),
            android_sdk_root: var("ANDROID_SDK_ROOT").map(PathBuf::from),
            emulator_args: var("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                .and_then(|args| args.into_string().ok()),
            ffmpeg: var("SERVE_EMU_FFMPEG").map(PathBuf::from),
            machine_gateway: {
                let text = |name| var(name).and_then(|value| value.into_string().ok());
                text("AGENT_DEVICE_DAEMON_BASE_URL")
                    .zip(text("AGENT_DEVICE_DAEMON_AUTH_TOKEN"))
                    .map(|(base, token)| MachineGateway { base, token })
            },
            ..Self::default()
        }
    }

    pub(super) fn program(&self, name: &str) -> Option<PathBuf> {
        std::env::split_paths(&self.path)
            .map(|dir| dir.join(name))
            .find(|file| is_executable(file))
    }
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidSdk {
    pub root: Option<PathBuf>,
    pub adb: Option<PathBuf>,
    pub emulator: Option<PathBuf>,
}

/// A stale `ANDROID_HOME` can name a partial SDK while a usable one sits
/// elsewhere: a complete SDK wins, then one with adb, then emulator alone.
pub(super) fn android_sdk(env: &Env) -> AndroidSdk {
    let inspect = |root: &Path| {
        let file = |relative: &str| Some(root.join(relative)).filter(|path| path.is_file());
        AndroidSdk {
            root: Some(root.to_owned()),
            adb: file("platform-tools/adb"),
            emulator: file("emulator/emulator"),
        }
    };
    let explicit: Vec<&PathBuf> = [&env.android_home, &env.android_sdk_root]
        .into_iter()
        .flatten()
        .collect();
    let mut candidates: Vec<PathBuf> = explicit.iter().map(|path| (*path).clone()).collect();
    candidates.push(env.home.join("Library/Android/sdk"));
    candidates.push(env.home.join("Android/Sdk"));
    let found: Vec<AndroidSdk> = candidates.iter().map(|root| inspect(root)).collect();
    let pick = |want: fn(&AndroidSdk) -> bool| found.iter().find(|sdk| want(sdk)).cloned();
    if let Some(sdk) = pick(|sdk| sdk.adb.is_some() && sdk.emulator.is_some())
        .or_else(|| pick(|sdk| sdk.adb.is_some()))
    {
        return sdk;
    }
    if let Some(adb) = env.program("adb") {
        let real = std::fs::canonicalize(&adb).unwrap_or(adb.clone());
        if let Some(root) = real.parent().and_then(Path::parent) {
            let sdk = inspect(root);
            if sdk.adb.is_some() || sdk.emulator.is_some() {
                return sdk;
            }
        }
        // A distribution package: adb alone is enough for phones.
        return AndroidSdk {
            root: real.parent().map(Path::to_owned),
            adb: Some(adb),
            emulator: None,
        };
    }
    pick(|sdk| sdk.emulator.is_some())
        .or_else(|| explicit.first().map(|root| inspect(root)))
        .unwrap_or_default()
}

/// Which platforms this computer can show, and what was found for them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostReport {
    pub xcrun: Option<PathBuf>,
    pub sdk: AndroidSdk,
    /// Android emulator video needs it; phones do not.
    pub ffmpeg: Option<PathBuf>,
    /// Why iOS Simulators can't be used, with the way out.
    pub ios_problem: Option<String>,
    /// Why Android devices can't be used.
    pub android_problem: Option<String>,
    /// Why Android emulators can't, while phones may.
    pub emulator_problem: Option<String>,
}

pub(super) fn report(env: &Env) -> HostReport {
    let xcrun = env.program("xcrun");
    let sdk = android_sdk(env);
    let ffmpeg = env
        .ffmpeg
        .clone()
        .filter(|path| is_executable(path))
        .or_else(|| env.program("ffmpeg"));
    let ios_problem = if !cfg!(target_os = "macos") {
        Some("iOS Simulators need macOS with Xcode.".to_owned())
    } else if xcrun.is_none() {
        Some("Xcode command line tools were not found.".to_owned())
    } else {
        None
    };
    let android_problem = match (&sdk.root, &sdk.adb) {
        (None, _) => Some(
            "Android SDK was not found. Install it with Android Studio or set ANDROID_HOME to your SDK directory."
                .to_owned(),
        ),
        (Some(root), None) => Some(format!(
            "Android SDK Platform-Tools are missing from {}. Install them in Android Studio's SDK Manager.",
            root.display()
        )),
        _ => None,
    };
    let emulator_problem = if android_problem.is_some() {
        None
    } else if sdk.emulator.is_none() {
        Some(
            "Android Emulator was not found. Install it in Android Studio's SDK Manager."
                .to_owned(),
        )
    } else if ffmpeg.is_none() {
        Some(
            "ffmpeg was not found. Android emulators need ffmpeg with libx264 on PATH, or SERVE_EMU_FFMPEG."
                .to_owned(),
        )
    } else {
        None
    };
    HostReport {
        xcrun,
        sdk,
        ffmpeg,
        ios_problem,
        android_problem,
        emulator_problem,
    }
}

/// `PATH` with the SDK's tools first.
pub(super) fn tool_path(env: &Env, sdk: &AndroidSdk) -> OsString {
    let mut dirs: Vec<PathBuf> = [&sdk.adb, &sdk.emulator]
        .into_iter()
        .flatten()
        .filter_map(|file| file.parent().map(Path::to_owned))
        .collect();
    dirs.extend(std::env::split_paths(&env.path));
    std::env::join_paths(dirs).unwrap_or_else(|_| env.path.clone())
}

/// The hub's headless `-gpu auto` picks software rendering even on a Mac with a
/// GPU, and older emulators refuse the camera mode it wires by default. The
/// user's own arguments come last, so they win.
pub(super) fn emulator_args(env: &Env, sdk: &AndroidSdk) -> Option<String> {
    sdk.emulator
        .as_ref()
        .and_then(|emulator| {
            let mut args = Vec::new();
            if cfg!(any(target_os = "macos", target_os = "windows")) {
                args.push("-gpu host".to_owned());
            }
            for facing in ["front", "back"] {
                let mut command = Command::new(emulator);
                command.arg(format!("-help-camera-{facing}"));
                let Ok(out) = process::run(command, None, Duration::from_secs(5)) else {
                    continue;
                };
                let help = [out.stdout, out.stderr].concat();
                let help = String::from_utf8_lossy(&help);
                if out.status.success() && help.contains("emulated") && !help.contains("imagefile")
                {
                    args.push(format!("-camera-{facing} emulated"));
                }
            }
            args.extend(env.emulator_args.clone().filter(|args| !args.is_empty()));
            (!args.is_empty()).then(|| args.join(" "))
        })
        .or_else(|| env.emulator_args.clone())
}
