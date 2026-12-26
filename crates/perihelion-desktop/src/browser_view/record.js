// Recording dressing, in the client world so the page cannot replace what it calls: hides what
// password and card fields hold, and draws the pointer, presses and keys over the page.
// Arguments: op ("start" or "stop"), keys and mouse ("1" or "0"), color.
globalThis.perihelionRecording?.();
if (op !== "start") return "ok";

const undo = [];
const listen = (target, type, handler) => {
  target.addEventListener(type, handler, { capture: true, passive: true });
  undo.push(() => target.removeEventListener(type, handler, { capture: true }));
};

// shortcut: a frame from another origin cannot be reached, so what it holds is recorded as
// drawn; hide such frames whole if sign-in frames turn out to be recorded.
const SECRET = /^current-password$|^cc-(number|csc|exp)|^one-time-code$/;
// Once a secret field, always one: "Show password" turns it into text.
const secrets = new WeakSet();
const isSecret = (element) => {
  if (!/^(INPUT|TEXTAREA|SELECT)$/.test(element.tagName)) return false;
  const tokens = (element.getAttribute("autocomplete") || "").toLowerCase().split(/\s+/);
  if (element.type === "password" || tokens.some((token) => SECRET.test(token))) secrets.add(element);
  return secrets.has(element) || Boolean(globalThis.perihelionSecrets?.has(element));
};
const HIDE = ["color", "-webkit-text-fill-color"];
const hide = (element) => {
  if (element.style.getPropertyValue(HIDE[1]) === "transparent") return;
  for (const name of [...HIDE, "text-shadow"]) {
    const before = element.style.getPropertyValue(name);
    const priority = element.style.getPropertyPriority(name);
    element.style.setProperty(name, name === "text-shadow" ? "none" : "transparent", "important");
    undo.push(() => element.style.setProperty(name, before, priority));
  }
};

const watched = new WeakSet();
const scan = (root) => {
  if (!watched.has(root)) {
    watched.add(root);
    const observer = new MutationObserver(() => scan(root));
    observer.observe(root, { subtree: true, childList: true, attributes: true });
    undo.push(() => observer.disconnect());
    if (root.nodeType === 9) listen(root, "keydown", keydown), listen(root, "keyup", keyup);
    // A frame that navigates changes nothing the observer sees.
    listen(root, "load", () => scan(root));
  }
  for (const element of root.querySelectorAll("*")) {
    if (isSecret(element)) hide(element);
    if (element.shadowRoot) scan(element.shadowRoot);
    if (element.tagName === "IFRAME") {
      try {
        if (element.contentDocument) scan(element.contentDocument);
      } catch (_) {}
    }
  }
};

const overlay = (css) => {
  const element = document.createElement("div");
  element.setAttribute("aria-hidden", "true");
  element.popover = "manual";
  element.style.cssText =
    "margin:0;padding:0;border:0;overflow:visible;inset:auto;position:fixed;background:transparent;" +
    "pointer-events:none;z-index:2147483647;" + css;
  document.documentElement.appendChild(element);
  try {
    element.showPopover();
  } catch (_) {}
  undo.push(() => element.remove());
  return element;
};

let badge = null;
let expires = 0;
const clearBadge = () => {
  clearTimeout(expires);
  badge?.remove();
  badge = null;
};
// What can hold a closed shadow root: its focused field cannot be seen, so while one of these
// has the focus no key is drawn. Custom elements are told by their name. BODY can hold one too,
// but it also has the focus when nothing has, and then shortcuts are to be drawn.
const HOSTS = /^(ARTICLE|ASIDE|BLOCKQUOTE|DIV|FOOTER|H[1-6]|HEADER|MAIN|NAV|P|SECTION|SPAN)$/;
// A frame may hold a field whose kind cannot be seen.
const sensitive = (event) => {
  let element = event.target.ownerDocument?.activeElement ?? document.activeElement;
  while (element?.shadowRoot?.activeElement) element = element.shadowRoot.activeElement;
  return Boolean(element) &&
    (element.tagName === "IFRAME" || element.tagName.includes("-") || isSecret(element) ||
      (!element.shadowRoot && !element.isContentEditable && HOSTS.test(element.tagName)));
};
const NAMES = {
  Enter: "↵", Tab: "⇥", Backspace: "⌫", Delete: "⌦", Escape: "Esc", ArrowUp: "↑",
  ArrowDown: "↓", ArrowLeft: "←", ArrowRight: "→", " ": "Space",
};
function keydown(event) {
  if (keys !== "1") return;
  if (sensitive(event) || ["Dead", "Process", "Unidentified", ""].includes(event.key)) {
    return clearBadge();
  }
  let label =
    (event.ctrlKey ? "⌃" : "") + (event.altKey ? "⌥" : "") +
    (event.shiftKey ? "⇧" : "") + (event.metaKey ? "⌘" : "");
  if (!["Control", "Alt", "Shift", "Meta"].includes(event.key)) {
    label += NAMES[event.key] ?? (event.key.length === 1 ? event.key.toUpperCase() : event.key);
  }
  clearBadge();
  badge = overlay(
    "left:50%;bottom:24px;transform:translateX(-50%);height:54px;line-height:54px;padding:0 18px;" +
      "border-radius:14px;background:rgba(32,32,34,.86);color:white;white-space:nowrap;" +
      "font:500 26px/54px system-ui,sans-serif;",
  );
  badge.textContent = label;
}
function keyup() {
  clearTimeout(expires);
  expires = setTimeout(clearBadge, 900);
}

// A snapshot has no pointer in it, so one is drawn.
const pointer = overlay("left:0;top:0;width:16px;height:24px;display:none;");
const NS = "http://www.w3.org/2000/svg";
const svg = document.createElementNS(NS, "svg");
for (const [name, value] of [["width", 16], ["height", 24], ["viewBox", "0 0 16 24"]]) {
  svg.setAttribute(name, value);
}
const arrow = document.createElementNS(NS, "path");
for (const [name, value] of [
  ["d", "M1 1v18l4-4 4 8 3-1.5-4-8H15Z"], ["fill", "black"], ["stroke", "white"],
  ["stroke-width", "1.5"], ["stroke-linejoin", "round"],
]) {
  arrow.setAttribute(name, value);
}
svg.appendChild(arrow);
pointer.appendChild(svg);

let ring = null;
const place = (event) => {
  ring.style.left = `${event.clientX - 22}px`;
  ring.style.top = `${event.clientY - 22}px`;
};
listen(window, "pointermove", (event) => {
  pointer.style.display = "block";
  pointer.style.transform = `translate(${event.clientX}px, ${event.clientY}px)`;
  if (ring) place(event);
});
listen(window, "pointerdown", (event) => {
  if (mouse !== "1") return;
  ring?.remove();
  ring = overlay("width:40px;height:40px;border-radius:50%;border-width:2px;border-style:solid;");
  ring.style.borderColor = color;
  ring.style.background = `color-mix(in srgb, ${color} 15%, transparent)`;
  place(event);
});
listen(window, "pointerup", () => {
  const released = ring;
  ring = null;
  released?.animate(
    [{ opacity: 0.9, transform: "scale(1)" }, { opacity: 0, transform: "scale(1.5)" }],
    { duration: 600, fill: "forwards" },
  ).finished.then(() => released.remove());
});

scan(document);
// Until a new frame has loaded, only looking again finds its fields.
const looking = setInterval(() => scan(document), 250);
undo.push(() => clearInterval(looking));
undo.push(clearBadge);
globalThis.perihelionRecording = () => {
  for (const step of undo.splice(0).reverse()) step();
  globalThis.perihelionRecording = undefined;
};
return "ok";
