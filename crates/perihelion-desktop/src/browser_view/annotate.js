// WKWebView evaluates this function body in a dedicated, isolated world.
// Check again inside the frame before touching DOM (navigation may race Rust).
if (window !== window.top || location.origin !== origin) return null;
if (operation === "cancel") {
  if (globalThis.perihelionPicker?.request === request) globalThis.perihelionPicker.finish(null);
  return null;
}
// One slot with the element picker: starting either ends the other.
globalThis.perihelionPicker?.finish(null);
const href = location.href;
const parent = document.documentElement;
if (!parent) return null;
return new Promise((resolve) => {
  const overlay = document.createElement("div");
  overlay.style.cssText = "all:initial!important;position:fixed!important;inset:0!important;" +
    "display:block!important;z-index:2147483647!important;pointer-events:auto!important;cursor:crosshair!important";
  overlay.setAttribute("aria-hidden", "true");
  const box = document.createElement("div");
  box.style.cssText = "all:initial!important;position:fixed!important;display:none;" +
    "border:2px solid #3b82f6!important;background:rgba(59,130,246,.15)!important;box-sizing:border-box!important";
  overlay.append(box);
  let start = null;
  const timer = window.setTimeout(leave, 60000);
  const listeners = [
    ["mousedown", down], ["mousemove", move], ["mouseup", up], ["keydown", escape],
    ["pagehide", leave], ["popstate", leave], ["hashchange", leave],
  ];
  function finish(value) {
    window.clearTimeout(timer);
    for (const [type, listener] of listeners) window.removeEventListener(type, listener, true);
    overlay.remove();
    if (globalThis.perihelionPicker?.request === request) delete globalThis.perihelionPicker;
    if (value === null) return resolve(null);
    // Let the page repaint without the overlay before it is photographed.
    window.setTimeout(() => resolve(value), 50);
  }
  function leave() { finish(null); }
  function escape(event) {
    if (!event.isTrusted || event.key !== "Escape") return;
    event.preventDefault();
    event.stopImmediatePropagation();
    leave();
  }
  function area(event) {
    const clamp = (value, max) => Math.min(Math.max(value, 0), max);
    const x = clamp(event.clientX, window.innerWidth);
    const y = clamp(event.clientY, window.innerHeight);
    return [Math.min(start[0], x), Math.min(start[1], y), Math.abs(x - start[0]), Math.abs(y - start[1])];
  }
  function down(event) {
    if (!event.isTrusted || event.button !== 0 || event.target !== overlay) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    start = [event.clientX, event.clientY];
  }
  function move(event) {
    if (!start) return;
    const [x, y, width, height] = area(event);
    Object.assign(box.style, {
      display: "block", left: x + "px", top: y + "px", width: width + "px", height: height + "px",
    });
  }
  function up(event) {
    if (!event.isTrusted || event.button !== 0 || !start) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (location.href !== href) return leave();
    const picked = area(event);
    // A click, not a drag: keep waiting.
    if (picked[2] < 3 || picked[3] < 3) {
      start = null;
      box.style.display = "none";
      return;
    }
    finish(JSON.stringify(picked));
  }
  globalThis.perihelionPicker = { request, finish };
  for (const [type, listener] of listeners) window.addEventListener(type, listener, true);
  parent.append(overlay);
});
