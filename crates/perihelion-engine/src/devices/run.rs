//! The device tools (`adb`, `emulator`, `xcrun`, `node`) where the devices are:
//! on this computer, or on the other side of SSH.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use super::{Env, Platform, host, process, toolchain};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Adb,
    Emulator,
    Xcrun,
    Node,
}

/// A tool that comes inside the installed hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Helper {
    AxSettings,
    SimCli,
}

pub(crate) trait Tools: Send + Sync {
    /// Runs `tool` to its end, ending it at `deadline` or once `cancelled` says so.
    fn run(
        &self,
        tool: Tool,
        args: &[&str],
        input: Option<&str>,
        deadline: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Output, String>;

    /// Where `helper` is on that computer. `root` is the local devices folder.
    fn helper(&self, root: &Path, helper: Helper) -> Option<String>;

    /// Writes a PNG of the screen to `path` on this computer.
    fn screenshot(&self, platform: Platform, id: &str, path: &Path) -> Result<(), String>;
}

/// Stdout of `tool`, or the first line it said went wrong.
pub(super) fn text(
    tools: &dyn Tools,
    tool: Tool,
    args: &[&str],
    deadline: Duration,
) -> Result<String, String> {
    let out = tools.run(tool, args, None, deadline, &|| false)?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| out.status.to_string(), str::to_owned))
}

/// The tools of this computer.
pub(super) struct Local(pub Env);

impl Tools for Local {
    fn run(
        &self,
        tool: Tool,
        args: &[&str],
        input: Option<&str>,
        deadline: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Output, String> {
        let program = match tool {
            Tool::Adb => host::android_sdk(&self.0).adb,
            Tool::Emulator => host::android_sdk(&self.0).emulator,
            Tool::Xcrun => self.0.program("xcrun"),
            Tool::Node => self.0.program("node"),
        }
        .ok_or("The device tool was not found.")?;
        let mut command = Command::new(program);
        command.args(args);
        process::run_while(command, input, deadline, cancelled)
    }

    fn helper(&self, root: &Path, helper: Helper) -> Option<String> {
        let file = match helper {
            Helper::AxSettings => "serve-sim/dist/simax/serve-sim-ax-settings",
            Helper::SimCli => "serve-sim/dist/serve-sim.js",
        };
        toolchain::vendor_file(root, file).map(|path| path.to_string_lossy().into_owned())
    }

    fn screenshot(&self, platform: Platform, id: &str, path: &Path) -> Result<(), String> {
        const TIMEOUT: Duration = Duration::from_secs(20);
        match platform {
            Platform::Ios => {
                let xcrun = self.0.program("xcrun").ok_or("xcrun was not found.")?;
                let mut command = Command::new(xcrun);
                command.args(["simctl", "io", id, "screenshot"]).arg(path);
                process::output(command, TIMEOUT).map(drop)
            }
            Platform::Android => {
                let adb = host::android_sdk(&self.0).adb.ok_or("adb was not found.")?;
                let mut command = Command::new(adb);
                command.args(["-s", id, "exec-out", "screencap", "-p"]);
                let bytes = process::output(command, TIMEOUT)?;
                std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
            }
        }
    }
}
