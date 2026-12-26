// Runs on the device host over SSH with nothing but Node.js, read from stdin.
// Adapted from T3 Code's sshDevice.raw.cjs (MIT, Copyright (c) 2026 T3 Tools Inc.).
// `owner`, `mode`, `holder`, `hubVersion`, `claimMs` and `stopSource` are prepended.
const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const net = require("node:net");
const { spawn, spawnSync } = require("node:child_process");
const root = path.join(os.homedir(), ".perihelion", "device");
const state = path.join(root, "hosts", owner);
const PACKAGE = "expo-device-hub";
const ENTRY = "dist/server/cli.mjs";
const run = (command, args, options = {}) =>
  spawnSync(command, args, { encoding: "utf8", timeout: 30000, ...options });
const read = (file) => {
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch {
    return null;
  }
};
const write = (file, value) => {
  const tmp = file + "." + process.pid;
  fs.writeFileSync(tmp, value, { mode: 0o600 });
  fs.renameSync(tmp, file);
};
const toolDir = (version) => path.join(root, "tools", PACKAGE + "@" + version);
const installed = (version) => {
  const dir = toolDir(version);
  try {
    return (
      fs.readFileSync(path.join(dir, ".install-complete"), "utf8").trim() === version &&
      fs.existsSync(path.join(dir, "node_modules", PACKAGE, ENTRY))
    );
  } catch {
    return false;
  }
};
const versions = () => {
  let names = [];
  try {
    names = fs.readdirSync(path.join(root, "tools"));
  } catch {}
  return names
    .filter((name) => name.startsWith(PACKAGE + "@"))
    .map((name) => name.slice(PACKAGE.length + 1))
    .filter((version) => /^[0-9]+\.[0-9]+\.[0-9]+$/.test(version) && installed(version))
    .sort();
};
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const healthy = async (port) => {
  try {
    return (await fetch("http://127.0.0.1:" + port + "/readyz", { signal: AbortSignal.timeout(2000) }))
      .ok;
  } catch {
    return false;
  }
};
const port = () =>
  new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const value = server.address().port;
      server.close(() => resolve(value));
    });
  });
async function acquireLock(lock, complete = () => false) {
  const deadline = Date.now() + 600000;
  const token = process.pid + ":" + require("node:crypto").randomUUID();
  const held = () => {
    try {
      return fs.readlinkSync(lock);
    } catch (error) {
      if (error.code === "ENOENT") return null;
      throw error;
    }
  };
  while (true) {
    try {
      // Publishing the PID and token is atomic; suspension cannot leave an incomplete owner.
      fs.symlinkSync(token, lock);
      return () => {
        if (held() === token) fs.unlinkSync(lock);
      };
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
      if (complete()) return null;
      const previous = held();
      if (previous === null) continue;
      const pid = Number(previous.split(":")[0]);
      if (!Number.isSafeInteger(pid) || pid <= 0)
        throw Error("Invalid device lock at " + lock, { cause: error });
      try {
        process.kill(pid, 0);
      } catch (error) {
        if (error.code === "ESRCH" && held() === previous) {
          try {
            fs.unlinkSync(lock);
          } catch (error) {
            if (error.code !== "ENOENT") throw error;
          }
          continue;
        }
      }
      if (Date.now() > deadline)
        throw Error(
          "Device operation is locked at " +
            lock +
            ". Check the other installer before removing the lock.",
          { cause: error },
        );
      await sleep(500);
    }
  }
}
async function install() {
  const dir = toolDir(hubVersion);
  const file = path.join(dir, "node_modules", PACKAGE, ENTRY);
  if (installed(hubVersion)) return file;
  fs.mkdirSync(path.dirname(dir), { recursive: true });
  const release = await acquireLock(dir + ".lock", () => installed(hubVersion));
  if (!release) return file;
  let staging;
  try {
    if (installed(hubVersion)) return file;
    staging = fs.mkdtempSync(path.join(path.dirname(dir), ".install-"));
    const result = run(
      "npm",
      ["install", "--prefix", staging, "--no-fund", "--no-audit", PACKAGE + "@" + hubVersion],
      { timeout: 600000, maxBuffer: 8 * 1024 * 1024 },
    );
    if (result.status !== 0)
      throw Error(
        "Installing " + PACKAGE + ": " + (result.error?.message || result.stderr?.slice(-2000)),
      );
    if (!fs.existsSync(path.join(staging, "node_modules", PACKAGE, ENTRY)))
      throw Error("Missing installed entry for " + PACKAGE);
    fs.writeFileSync(path.join(staging, ".install-complete"), hubVersion);
    fs.rmSync(dir, { recursive: true, force: true });
    fs.renameSync(staging, dir);
    return file;
  } finally {
    if (staging) fs.rmSync(staging, { recursive: true, force: true });
    release();
  }
}
(async () => {
  const [major, minor] = process.versions.node.split(".").map(Number);
  if (major < 22 || (major === 22 && minor < 12))
    throw Error("Node 22.12 or newer is required on the device host.");
  if (run("npm", ["--version"]).status !== 0)
    throw Error("npm is missing from the non-interactive SSH PATH.");
  const ios = process.platform === "darwin" && run("xcrun", ["simctl", "help"]).status === 0;
  // The SSH shell setup chose ANDROID_HOME, so later commands use the SDK accepted here.
  const sdk = process.env.ANDROID_HOME;
  const executable = (relative) => {
    try {
      const file = path.join(sdk, relative);
      fs.accessSync(file, fs.constants.X_OK);
      return fs.statSync(file).isFile();
    } catch {
      return false;
    }
  };
  const androidReason = !sdk
    ? "Android SDK was not found. Install it with Android Studio or set ANDROID_HOME on the SSH host."
    : !executable("platform-tools/adb")
      ? "Android SDK Platform-Tools are missing from " +
        sdk +
        ". Install them in Android Studio SDK Manager."
      : !executable("emulator/emulator")
        ? "Android Emulator is missing from " + sdk + ". Install it in Android Studio SDK Manager."
        : !executable("cmdline-tools/latest/bin/avdmanager")
          ? "Android SDK Command-line Tools (latest) are missing from " +
            sdk +
            ". Install them in Android Studio SDK Manager."
          : run(path.join(sdk, "platform-tools", "adb"), ["version"]).status !== 0
            ? "adb in " + sdk + " failed to run. Reinstall Android SDK Platform-Tools."
            : null;
  const android = androidReason === null;
  const platforms = [
    {
      platform: "ios",
      available: ios,
      ...(!ios ? { reason: "iOS needs macOS with Xcode and working xcrun simctl." } : {}),
    },
    { platform: "android", available: android, ...(!android ? { reason: androidReason } : {}) },
  ];
  if (mode === "probe") {
    console.log(JSON.stringify({ platforms, installed: versions() }));
    return;
  }
  if (!ios && !android) throw Error(platforms.map((p) => p.reason).join(" "));
  fs.mkdirSync(state, { recursive: true, mode: 0o700 });
  // Serialize starts for this owner.
  const releaseHost = await acquireLock(path.join(state, "runtime.lock"));
  try {
    write(path.join(state, "stop.cjs"), stopSource);
    // Who holds the hub now: an older connection that ends late leaves it alone.
    write(path.join(state, "holder"), holder);
    const hubFile = path.join(state, "hub.json");
    const hubEntry = await install();
    // Only a Mac can list Apple simulators.
    const hubPlatform = process.platform === "darwin" ? undefined : "android";
    const cameraArgs = android
      ? ["front", "back"].flatMap((facing) => {
          const emulator = path.join(sdk, "emulator", "emulator");
          const help = run(emulator, ["-help-camera-" + facing], { timeout: 5000 });
          const text = (help.stdout || "") + "\n" + (help.stderr || "");
          // The hub's imagefile camera mode is not supported by every installed SDK emulator.
          return help.status === 0 && /\bemulated\b/.test(text) && !/\bimagefile\b/.test(text)
            ? ["-camera-" + facing, "emulated"]
            : [];
        })
      : [];
    const emulatorExtraArgs = [
      // Headless -gpu auto selects software rendering even on GPU-equipped Macs.
      android && process.platform === "darwin" ? "-gpu host" : "",
      ...cameraArgs,
      process.env.EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS,
    ]
      .filter(Boolean)
      .join(" ");
    let hub = read(hubFile);
    if (
      !hub ||
      hub.owner !== owner ||
      !hub.token ||
      hub.entryPath !== hubEntry ||
      hub.emulatorExtraArgs !== emulatorExtraArgs ||
      !(await healthy(hub.port))
    ) {
      if (hub) run(process.execPath, [path.join(state, "stop.cjs"), holder]);
      for (let attempt = 0; attempt < 5; attempt++) {
        const hubPort = await port();
        // The hub prints the session token it generates, so its log is private and read from here on.
        const logFile = path.join(state, "hub.log");
        const log = fs.openSync(logFile, "a", 0o600);
        fs.fchmodSync(log, 0o600);
        const logStart = fs.fstatSync(log).size;
        // logStart is a byte offset, so cut the log before decoding any multibyte text in it.
        const announced = () =>
          /\btoken=([\w.~-]+)/.exec(
            fs.readFileSync(logFile).subarray(logStart).toString("utf8"),
          )?.[1];
        const child = spawn(
          process.execPath,
          [
            hubEntry,
            "--port",
            String(hubPort),
            "--host",
            "127.0.0.1",
            "--require-token",
            "--hide-sidebar",
            "--hide-boot-device",
            ...(hubPlatform ? ["--platform", hubPlatform] : []),
          ],
          {
            cwd: state,
            detached: true,
            stdio: ["ignore", log, log],
            env: {
              ...process.env,
              EXPO_DEVICE_HUB_STATE_DIR: state,
              EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS: emulatorExtraArgs,
              FORCE_COLOR: "0",
              NO_COLOR: "1",
            },
          },
        );
        try {
          await new Promise((resolve, reject) => {
            child.once("spawn", resolve);
            child.once("error", reject);
          });
        } finally {
          fs.closeSync(log);
        }
        child.unref();
        hub = { owner, pid: child.pid, port: hubPort, entryPath: hubEntry, emulatorExtraArgs };
        write(hubFile, JSON.stringify(hub));
        const deadline = Date.now() + 30000;
        let listening = false;
        while (child.exitCode === null && child.signalCode === null) {
          if ((await healthy(hub.port)) && (hub.token = announced())) {
            write(hubFile, JSON.stringify(hub));
            listening = true;
            break;
          }
          if (Date.now() > deadline) {
            run(process.execPath, [path.join(state, "stop.cjs"), holder]);
            throw Error("Device hub did not become ready. See " + logFile);
          }
          await sleep(200);
        }
        if (listening) break;
        // Port reservation and binding happen in different processes. Retry an early exit.
        fs.rmSync(hubFile, { force: true });
        if (attempt === 4) throw Error("Device hub exited before becoming ready. See " + logFile);
      }
    }
    console.log(
      JSON.stringify({
        platforms,
        installed: versions(),
        hubPort: hub.port,
        hubToken: hub.token,
      }),
    );
  } finally {
    // The connection may be gone before its tunnel is up: nothing else would end the hub.
    if (read(path.join(state, "hub.json")))
      spawn(process.execPath, [path.join(state, "stop.cjs"), holder, String(claimMs)], {
        detached: true,
        stdio: "ignore",
      }).unref();
    releaseHost();
  }
})().catch((error) => {
  console.error(error.message);
  process.exitCode = 1;
});
