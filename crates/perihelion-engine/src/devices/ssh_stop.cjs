// Kept on the device host: ends the hub once the connection that holds it ends.
// Given milliseconds as well, it waits them and then ends a hub no tunnel claimed.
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
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
(async () => {
  const claimMs = Number(process.argv[3]);
  if (claimMs) {
    await sleep(claimMs);
    if (read("claimed") === process.argv[2]) return;
  }
  // A newer connection took the hub over.
  if (read("holder") !== process.argv[2]) return;
  let hub;
  try {
    hub = JSON.parse(read("hub.json"));
  } catch {
    return;
  }
  const command = spawnSync("ps", ["-p", String(hub.pid), "-o", "command="], { encoding: "utf8" });
  // The pid may belong to someone else by now.
  if (!command.stdout?.includes(hub.entryPath) || !command.stdout.includes(String(hub.port)))
    return;
  const running = () => {
    try {
      process.kill(hub.pid, 0);
      return true;
    } catch (error) {
      return error.code === "EPERM";
    }
  };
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
