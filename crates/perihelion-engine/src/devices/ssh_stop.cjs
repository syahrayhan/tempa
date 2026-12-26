// Kept on the device host: ends the hub once the connection that holds it ends.
const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const state = __dirname;
const read = (name) => {
  try {
    return fs.readFileSync(path.join(state, name), "utf8");
  } catch {
    return "";
  }
};
// A newer connection took the hub over.
if (read("holder") !== process.argv[2]) process.exit(0);
let hub;
try {
  hub = JSON.parse(read("hub.json"));
} catch {
  process.exit(0);
}
const command = spawnSync("ps", ["-p", String(hub.pid), "-o", "command="], { encoding: "utf8" });
// The pid may belong to someone else by now.
if (!command.stdout?.includes(hub.entryPath) || !command.stdout.includes(String(hub.port)))
  process.exit(0);
const running = () => {
  try {
    process.kill(hub.pid, 0);
    return true;
  } catch (error) {
    return error.code === "EPERM";
  }
};
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
(async () => {
  for (const signal of ["SIGTERM", "SIGKILL"]) {
    try {
      process.kill(hub.pid, signal);
    } catch {}
    const deadline = Date.now() + 2000;
    while (running() && Date.now() < deadline) await sleep(50);
    if (!running()) break;
  }
  fs.rmSync(path.join(state, "hub.json"), { force: true });
})();
