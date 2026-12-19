(() => {
  "use strict";
  const id = (name) => document.getElementById(name);
  const all = (selector) => Array.from(document.querySelectorAll(selector));
  const proof = id("workflow");
  const tabs = all(".steps a");
  const scenes = all(".capture");
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  const play = id("replay");
  let current = 0;
  let timer = null;
  let playing = false;
  function stop(resetLabel = true) {
    clearTimeout(timer);
    timer = null;
    playing = false;
    if (resetLabel) {
      id("replay-label").textContent = "Play walkthrough";
      play.firstElementChild.textContent = "▶";
    }
  }
  function select(i, focus) {
    current = i;
    proof.style.setProperty("--route-index", String(i));
    tabs.forEach((tab, n) => {
      let active = n === i;
      scenes[n].hidden = !active;
      scenes[n].classList.remove("reveal");
      tab.setAttribute("aria-selected", String(active));
      tab.tabIndex = active ? 0 : -1;
    });
    scenes[i].classList.add("reveal");
    if (focus) tabs[i].focus();
  }
  function readFragment() {
    const i = scenes.findIndex((s) => location.hash === "#" + s.id);
    if (i >= 0) select(i, false);
    return i;
  }
  function nextFrame() {
    timer = setTimeout(() => {
      if (!playing) return;
      if (current === scenes.length - 1) { stop(); return; }
      select(current + 1, false);
      nextFrame();
    }, 4600);
  }
  play.addEventListener("click", () => {
    if (playing) { stop(); return; }
    if (reduced.matches) return;
    select(0, false);
    playing = true;
    id("replay-label").textContent = "Pause walkthrough";
    play.firstElementChild.textContent = "Ⅱ";
    nextFrame();
  });
  function respectMotion() {
    play.hidden = reduced.matches;
    if (reduced.matches) stop();
  }
  respectMotion();
  reduced.addEventListener("change", respectMotion);
  document.addEventListener("visibilitychange", () => { if (document.hidden) stop(); });
  id("step-list").setAttribute("role", "tablist");
  tabs.forEach((tab, i) => {
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-controls", scenes[i].id);
    scenes[i].setAttribute("role", "tabpanel");
    scenes[i].setAttribute("aria-labelledby", tab.id);
    scenes[i].tabIndex = 0;
    tab.addEventListener("click", (event) => { event.preventDefault(); stop(); select(i, false); });
    tab.addEventListener("keydown", (event) => {
      const keys = { ArrowLeft:(i+tabs.length-1)%tabs.length, ArrowRight:(i+1)%tabs.length, Home:0, End:tabs.length-1 };
      if (Object.hasOwn(keys, event.key)) { event.preventDefault(); stop(); select(keys[event.key], true); }
      else if (event.key === " ") { event.preventDefault(); stop(); select(i, false); }
    });
  });
  if (readFragment() < 0) select(0, false);
  window.addEventListener("hashchange", () => { stop(); readFragment(); });
  if (typeof IntersectionObserver === "function") {
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) proof.classList.add("in-view");
      else if (playing) stop();
    }, { threshold: .18 });
    observer.observe(proof);
  }
  const filters = all(".filters button");
  const tools = all(".repo-list li");
  filters.forEach((button) => button.addEventListener("click", () => {
    filters.forEach((b) => b.setAttribute("aria-pressed", String(b === button)));
    tools.forEach((card) => { card.hidden = button.dataset.filter !== "all" && button.dataset.filter !== card.dataset.kind; });
    id("filter-status").textContent = tools.filter((card) => !card.hidden).length + " connections shown.";
  }));
  id("copy").addEventListener("click", async () => {
    const text = id("commands");
    try {
      await navigator.clipboard.writeText(text.textContent);
      id("copy-state").textContent = "Commands copied.";
    } catch {
      const range = document.createRange();range.selectNodeContents(text);
      const selection = window.getSelection();
      selection.removeAllRanges();selection.addRange(range);
      id("copy-state").textContent = "Commands selected. Use your device’s Copy action.";
    }
  });
  document.documentElement.classList.add("js");
})();