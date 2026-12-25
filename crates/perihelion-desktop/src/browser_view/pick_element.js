// WKWebView evaluates this function body in a dedicated, isolated world.
// Check again inside the frame before touching DOM (navigation may race Rust).
if (window !== window.top || location.origin !== origin) return null;
if (operation === "cancel") {
  if (globalThis.perihelionPicker?.request === request) globalThis.perihelionPicker.finish(null);
  return null;
}
globalThis.perihelionPicker?.finish(null);
const href = location.href;
const safeTags = new Set(tags.split(" "));
const parent = document.documentElement;
if (!parent) return null;
return new Promise((resolve) => {
  // Intercept the pick instead of clicking through to buttons, links or iframes.
  const overlay = document.createElement("div");
  overlay.style.cssText = "all:initial!important;position:fixed!important;inset:0!important;" +
    "display:block!important;z-index:2147483647!important;pointer-events:auto!important;cursor:crosshair!important";
  overlay.setAttribute("aria-hidden", "true");
  const timer = window.setTimeout(leave, 20000);
  function finish(value) {
    window.clearTimeout(timer);
    window.removeEventListener("click", pick, true);
    window.removeEventListener("keydown", escape, true);
    window.removeEventListener("pagehide", leave, true);
    window.removeEventListener("popstate", leave, true);
    window.removeEventListener("hashchange", leave, true);
    overlay.remove();
    if (globalThis.perihelionPicker?.request === request) delete globalThis.perihelionPicker;
    resolve(value);
  }
  function leave() { finish(null); }
  function escape(event) {
    if (!event.isTrusted || event.key !== "Escape") return;
    event.preventDefault();
    event.stopImmediatePropagation();
    leave();
  }
  function pick(event) {
    if (!event.isTrusted || event.button !== 0 || event.target !== overlay) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (location.href !== href) return leave();
    overlay.remove();
    let node = document.elementFromPoint(event.clientX, event.clientY);
    if (!(node instanceof Element) || node.ownerDocument !== document ||
        node.closest("input, textarea, select, option, iframe, frame, [contenteditable]")) {
      return leave();
    }

    // Only allowlisted HTML/SVG tags and bounded numeric ordinals. Do not
    // read text, form values, style, IDs, classes, URLs or other attributes.
    const parts = [];
    while (node && parts.length < Number(maxDepth)) {
      let index = 1;
      for (let prev = node.previousElementSibling; prev; prev = prev.previousElementSibling) {
        if (++index > Number(maxPosition)) return leave();
      }
      parts.unshift([safeTags.has(node.localName) ? node.localName : "*", index]);
      node = node.parentElement;
    }
    finish(JSON.stringify(parts));
  }
  globalThis.perihelionPicker = { request, finish };
  window.addEventListener("click", pick, true);
  window.addEventListener("keydown", escape, true);
  window.addEventListener("pagehide", leave, true);
  window.addEventListener("popstate", leave, true);
  window.addEventListener("hashchange", leave, true);
  parent.append(overlay);
});
