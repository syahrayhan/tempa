/* The walkthrough is a local illustration. No agent or service is contacted. */
(() => {
  "use strict";
  const byId = (id) => document.getElementById(id);
  const tabs = Array.from(byId("step-nav").querySelectorAll("a"));
  const scenes = Array.from(document.querySelectorAll(".scene"));
  const actions = Array.from(document.querySelectorAll("[data-action]"));
  const bench = byId("bench");
  const finder = byId("finder");
  const query = byId("query");
  const results = Array.from(finder.querySelectorAll("[data-go]"));
  const stepNames = ["Handoff", "Worktree", "Review", "Memory"];
  const keywords = ["agent switch provider conversation context Claude Codex", "branch checkout Git parallel", "diff patch inline comment code line", "symbol project note stale change"];
  const states = [
    ["Pass to Codex", "Switch back to Claude Code", "Active agent: Claude Code", "Active agent: Codex · using the handed-off conversation"],
    ["Create worktree", "Reset worktree", "Main checkout unchanged", "Worktree created · main checkout unchanged"],
    ["Send inline comment", "Reset comment", "Comment draft", "Comment sent to the agent with its file and line"],
    ["Simulate code change", "Restore original code", "Linked to saveDraft", "Implementation changed · check the linked project note"]
  ];
  function select(index, focus) {
    tabs.forEach((tab, i) => {
      const chosen = i === index;
      tab.setAttribute("aria-selected", String(chosen));
      tab.tabIndex = chosen ? 0 : -1;
      scenes[i].hidden = !chosen;
    });
    if (focus) tabs[index].focus();
  }
  byId("step-nav").setAttribute("role", "tablist");
  tabs.forEach((tab, i) => {
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-controls", scenes[i].id);
    scenes[i].setAttribute("role", "tabpanel");
    scenes[i].setAttribute("aria-labelledby", tab.id);
    scenes[i].tabIndex = 0;
    tab.addEventListener("click", (event) => { event.preventDefault(); select(i, false); });
    tab.addEventListener("keydown", (event) => {
      const destinations = { ArrowRight: (i + 1) % tabs.length, ArrowLeft: (i + tabs.length - 1) % tabs.length, Home: 0, End: tabs.length - 1 };
      if (Object.hasOwn(destinations, event.key)) {
        event.preventDefault();
        select(destinations[event.key], true);
      }
      if (event.key === " ") { event.preventDefault(); select(i, false); }
    });
  });
  function readFragment() {
    const index = scenes.findIndex((scene) => "#" + scene.id === window.location.hash);
    if (index >= 0) select(index, false);
    return index;
  }
  if (readFragment() < 0) select(0, false);
  window.addEventListener("hashchange", readFragment);
  actions.forEach((button, i) => {
    let changed = false;
    button.addEventListener("click", () => {
      changed = !changed;
      button.firstChild.nodeValue = states[i][changed ? 1 : 0] + " ";
      byId("output-" + i).textContent = states[i][changed ? 3 : 2];
      if (i === 0) byId("handoff-state").textContent = changed ? "Received the task brief and history" : "Ready to take the thread";
      if (i === 1) byId("tree-state").textContent = changed ? "Checked out in a separate directory" : "Proposed thread worktree";
      if (i === 3) byId("memory-state").textContent = changed ? "Needs review" : "Current";
    });
  });
  byId("theme").addEventListener("change", (event) => { bench.dataset.theme = event.target.value; });
  function filter() {
    const term = query.value.trim().toLowerCase();
    results.forEach((button, i) => {
      button.hidden = !(stepNames[i] + " " + keywords[i] + " " + button.textContent).toLowerCase().includes(term);
    });
    byId("no-matches").hidden = results.some((button) => !button.hidden);
  }
  function openFinder() {
    query.value = "";
    filter();
    finder.showModal();
    query.focus();
  }
  if (typeof finder.showModal === "function") {
    byId("palette-trigger").addEventListener("click", openFinder);
    document.addEventListener("keydown", (event) => {
      if (event.defaultPrevented || event.ctrlKey || event.altKey || event.metaKey || event.key !== "/" || finder.open || event.target.closest("input,textarea,select,[contenteditable=true]")) return;
      event.preventDefault();
      openFinder();
    });
    byId("close-finder").addEventListener("click", () => finder.close());
    query.addEventListener("input", filter);
    query.addEventListener("keydown", (event) => {
      const first = results.find((button) => !button.hidden);
      if (first && (event.key === "ArrowDown" || event.key === "Enter")) {
        event.preventDefault();
        if (event.key === "Enter") first.click();
        else first.focus();
      }
    });
    results.forEach((button, i) => button.addEventListener("click", () => {
      finder.close();
      select(i, true);
    }));
  } else {
    byId("palette-trigger").hidden = true;
  }
  byId("copy").addEventListener("click", async () => {
    const code = byId("commands");
    try {
      await navigator.clipboard.writeText(code.textContent);
      byId("copy-state").textContent = "Commands copied to clipboard.";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      byId("copy-state").textContent = "Commands selected. Use your device’s Copy action.";
    }
  });
  document.documentElement.classList.add("js");
})();
