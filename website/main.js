(() => {
  "use strict";
  const byId = (name) => document.getElementById(name);
  const all = (selector) => Array.from(document.querySelectorAll(selector));
  const steps = {
    plan: ["01 / PLAN", "Claude Code", "Plan mode", "The banner updates before the write completes. I’ll keep the editor responsive and move the “Saved” state after persistence succeeds.", "Opened worktree on fix/offline-drafts", "Ready to hand off", "PREVIEW", "PROJECT MEMORY", "Only report a save after the disk write succeeds.", "burst", "Claude Code → Codex"],
    handoff: ["02 / HANDOFF", "Codex", "Same thread", "I have the task and prior messages. I’ll update the save handler and cover the failed write in a test.", "Continued in the same worktree", "Context handed to Codex", "1 FILE CHANGED", "HANDOFF CONTEXT", "The next agent can see the original brief and the plan.", "terminal", "Codex · context received"],
    review: ["03 / REVIEW", "Codex", "Ready for review", "The “Saved” state now follows the completed write. The editor remains usable when access to disk fails.", "Diff ready for inline feedback", "Reviewing src/drafts.ts", "+1 / −1", "COMMENT · LINE 23", "What message should the user see if the write fails?", "diff", "Handoff complete"],
  };
  const app = byId("app");
  let frame;
  function demoStep(name) {
    const [step, agent, mode, message, event, runtime, count, label, note, glyph, card] = steps[name];
    app.dataset.step = name;
    all(".demo-buttons button").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.step === name)));
    [["demo-step", step], ["demo-agent", agent], ["demo-mode", mode], ["demo-message", message], ["demo-event", event], ["demo-runtime", runtime], ["demo-count", count], ["orbit-agent", card]].forEach(([id, value]) => { byId(id).textContent = value; });
    app.querySelector("#demo-avatar use").setAttribute("href", "#i-" + glyph);
    app.querySelector("#demo-comment span").lastChild.nodeValue = " " + label;
    app.querySelector("#demo-comment b").textContent = note;
    byId("demo-announcement").textContent = agent + ". " + runtime + ". " + note;
    app.classList.remove("changed");
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => { frame = requestAnimationFrame(() => app.classList.add("changed")); });
  }
  all(".demo-buttons button").forEach((b) => b.addEventListener("click", () => demoStep(b.dataset.step)));
  all(".filters button").forEach((b) => b.addEventListener("click", () => {
    const category = b.dataset.filter;
    all(".filters button").forEach((f) => f.setAttribute("aria-pressed", String(f === b)));
    const cards = all(".integration");
    cards.forEach((card) => { card.hidden = category !== "all" && card.dataset.category !== category; });
    byId("integration-count").textContent = cards.filter((card) => !card.hidden).length + " connections shown.";
  }));
  const memory = byId("change-memory");
  memory.addEventListener("click", () => {
    const changed = memory.getAttribute("aria-pressed") !== "true";
    memory.setAttribute("aria-pressed", String(changed));
    memory.closest(".memory-scene").classList.toggle("stale", changed);
    memory.querySelector("span").textContent = changed ? "Restore original code" : "Simulate a code change";
    byId("note-state").textContent = changed ? "NEEDS REVIEW" : "CURRENT";
    byId("memory-announce").textContent = changed ? "The code changed. The linked note needs review." : "Original code restored. The project note is current.";
    const line = byId("memory-line");
    line.textContent = changed ? "await queue.write(note);" : "await drafts.write(note);";
  });
  byId("copy").addEventListener("click", async () => {
    const code = byId("commands");
    try {
      await navigator.clipboard.writeText(code.textContent);
      byId("copy-status").textContent = "Commands copied.";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      byId("copy-status").textContent = "Commands selected. Use your device’s Copy action.";
    }
  });
  if (typeof IntersectionObserver === "function") {
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) { entry.target.classList.add("in-view"); observer.unobserve(entry.target); }
    }, { threshold: .5 });
    observer.observe(document.querySelector(".branch-visual"));
  }
  document.documentElement.classList.add("js");
})();
