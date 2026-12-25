// Runs in Perihelion's isolated world of the page: the page's scripts can neither
// see the refs nor replace what is called here. A function body with `op` and
// `input` (JSON) as arguments, returning JSON.
const request = JSON.parse(input);
const MAX_ELEMENTS = 1500;

// A page shadows any property of a document or a form with a name or id
// (`<form name="cookie">`, `<input name="tagName">`), and any element may be a
// form. So every document and element is read through its prototypes' own.
function dom(node, name) {
  for (let proto = Object.getPrototypeOf(node); proto; proto = Object.getPrototypeOf(proto)) {
    const found = Object.getOwnPropertyDescriptor(proto, name);
    if (!found) continue;
    if (found.get) return found.get.call(node);
    return typeof found.value === "function" ? found.value.bind(node) : found.value;
  }
}

// What one call leaves for the next, past any element of the same id.
const kept = (name, view = globalThis) => Object.getOwnPropertyDescriptor(view, name)?.value;
const keep = (name, value, view = globalThis) =>
  Object.defineProperty(view, name, { value, configurable: true });

// Passwords and readable cookies, so the app can hide them in every answer.
// A cookie counts when it can be a session's: "true" or "dark" is a setting,
// and hiding it would tear holes in the page's text.
const isToken = (value) => value.length >= 20 || (value.length >= 8 && /\d/.test(value));
// More would keep the app busy hiding them.
const MAX_SECRETS = 500;
const TOO_MANY = "This page has too many filled-in secret fields, so Perihelion returns nothing from it.";
const secrets = () => {
  // What each field last held, also once it is empty or gone: a page can reveal
  // a password after it cleared the field. Not a word, as for cookies.
  if (!kept("perihelionValues")) keep("perihelionValues", new Map());
  const values = kept("perihelionValues");
  const found = [];
  for (const field of everything().filter(isSecret)) {
    const chosen = dom(field, "tagName") === "SELECT" ? [...field.selectedOptions].map((o) => o.label) : [];
    for (const value of [field.value, ...chosen]) if (value) found.push(value);
    if (!chosen.length && isToken(field.value)) values.set(field, field.value);
  }
  for (const value of values.values()) found.push(value);
  for (const pair of dom(document, "cookie").split(";")) {
    const at = pair.indexOf("=");
    const value = pair.slice(at + 1).trim();
    if (isToken(value)) found.push(value);
  }
  const all = [...new Set(found)];
  if (all.length > MAX_SECRETS) throw new Error(TOO_MANY);
  return all;
};

// Whether a picture of the page would show what `secrets` hides. A password
// field draws dots, and a list of months or years says little.
function showsSecret() {
  const values = [...(kept("perihelionValues")?.values() || [])];
  const body = dom(document, "body");
  const text = values.length && body ? dom(body, "innerText") : "";
  return values.some((value) => text.includes(value)) || everything().some((e) =>
    ["INPUT", "TEXTAREA"].includes(dom(e, "tagName")) && e.type !== "password" && e.value &&
    (isSecret(e) || values.includes(e.value)) && visible(e));
}

// Every element, through open shadow roots and frames of the same origin.
function everything(root = document, out = []) {
  for (const element of dom(root, "querySelectorAll")("*")) {
    out.push(element);
    const shadow = dom(element, "shadowRoot");
    if (shadow) everything(shadow, out);
    if (dom(element, "tagName") === "IFRAME") {
      try {
        if (element.contentDocument) everything(element.contentDocument, out);
      } catch (_) {}
    }
  }
  return out;
}

// Passwords, card fields and one-time codes. A field that was one stays one
// when the page reveals it.
function isSecret(element) {
  if (!["INPUT", "TEXTAREA", "SELECT"].includes(dom(element, "tagName"))) return false;
  // The input watch adds to it too, in each frame's own window.
  const view = viewOf(element);
  if (!kept("perihelionSecrets", view)) keep("perihelionSecrets", new WeakSet(), view);
  const known = kept("perihelionSecrets", view);
  // The attribute, not the property, which is empty for a list it dislikes.
  const tokens = (element.getAttribute("autocomplete") || "").toLowerCase().split(/\s+/);
  const secret =
    element.type === "password" ||
    // Not "new-password": pages put it on plain fields to keep autofill away.
    tokens.some((token) => /^current-password$|^cc-(number|csc|exp)|^one-time-code$/.test(token));
  if (secret) known.add(element);
  return secret || known.has(element);
}

// Replaces secrets in `text`, before anything cuts it and could leave a part of
// one. Throws when they cannot be read, so nothing goes out unchecked.
let hidden;
function hide(text) {
  // Looks once, so what takes a secret's place is not looked at again.
  hidden ||= new RegExp(secrets()
    .flatMap((secret) => [secret, clean(secret)])
    .filter((secret) => secret.length >= 3)
    .sort((a, b) => b.length - a.length)
    .map((secret) => secret.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&"))
    .join("|") || "(?!)", "g");
  return String(text ?? "").replace(hidden, "[hidden]");
}

const clean = (text) => String(text || "").replace(/\s+/g, " ").trim();
const short = (text, max = 120) => {
  const value = hide(clean(hide(text)));
  return value.length > max ? value.slice(0, max) + "…" : value;
};

const viewOf = (element) => dom(dom(element, "ownerDocument"), "defaultView");
const attribute = (element, name) => dom(element, "getAttribute")(name);

function visible(element) {
  const style = viewOf(element).getComputedStyle(element);
  if (style.visibility === "hidden" || style.display === "none") return false;
  const box = dom(element, "getBoundingClientRect")();
  return box.width > 0 && box.height > 0;
}

function role(element) {
  const given = attribute(element, "role");
  if (given) return given.split(" ")[0];
  const tag = dom(element, "tagName");
  if (tag === "A") return dom(element, "hasAttribute")("href") ? "link" : "";
  if (tag === "BUTTON" || tag === "SUMMARY") return "button";
  if (tag === "SELECT") return element.multiple ? "listbox" : "combobox";
  if (tag === "OPTION") return "option";
  if (tag === "TEXTAREA") return "textbox";
  if (tag === "IMG") return "img";
  if (/^H[1-6]$/.test(tag)) return "heading";
  if (tag === "INPUT") {
    const type = element.type;
    if (["button", "submit", "reset", "image", "file"].includes(type)) return "button";
    if (type === "checkbox" || type === "radio") return type;
    if (type === "range") return "slider";
    if (type === "number") return "spinbutton";
    return type === "hidden" ? "" : "textbox";
  }
  const landmarks = { NAV: "navigation", MAIN: "main", FORM: "form", DIALOG: "dialog", TABLE: "table", UL: "list", OL: "list", LI: "listitem" };
  if (landmarks[tag]) return landmarks[tag];
  const parent = dom(element, "parentElement");
  if (dom(element, "isContentEditable") && !(parent && dom(parent, "isContentEditable"))) return "textbox";
  if (dom(element, "hasAttribute")("onclick") || dom(element, "tabIndex") >= 0) return "generic";
  return "";
}

const CONTAINERS = ["navigation", "main", "form", "dialog", "table", "list", "listitem", "generic"];

// Unmasked, for comparing; an answer takes it through `short`.
function name(element, kind) {
  const doc = dom(element, "ownerDocument");
  const content = (node) => (node ? dom(node, "textContent") : "");
  const labelled = attribute(element, "aria-labelledby");
  if (labelled) {
    const text = labelled.split(" ").map((id) => content(dom(doc, "getElementById")(id))).join(" ");
    if (clean(text)) return clean(text);
  }
  const direct = attribute(element, "aria-label") || attribute(element, "alt");
  if (direct) return clean(direct);
  const labels = dom(element, "labels");
  if (labels?.length) return clean(content(labels[0]));
  if (dom(element, "tagName") === "INPUT" && ["button", "submit", "reset"].includes(element.type)) {
    return clean(element.value);
  }
  const hint = dom(element, "placeholder") || dom(element, "title");
  if (hint) return clean(hint);
  if (CONTAINERS.includes(kind) && kind !== "listitem" && kind !== "generic") return "";
  if (["textbox", "combobox", "listbox"].includes(kind)) return "";
  return clean(content(element));
}

function describe(element, kind) {
  const parts = [`${kind} "${short(name(element, kind))}"`];
  const tag = dom(element, "tagName");
  if (isSecret(element)) {
    parts.push(element.value ? "value=[hidden]" : 'value=""');
  } else if (["INPUT", "TEXTAREA"].includes(tag) && !["button", "submit", "reset", "file"].includes(element.type)) {
    if (element.type === "checkbox" || element.type === "radio") {
      if (element.checked) parts.push("checked");
    } else {
      parts.push(`value="${short(element.value)}"`);
    }
  } else if (tag === "SELECT") {
    parts.push(`value="${short([...element.selectedOptions].map((o) => o.label).join(", "))}"`);
  }
  if (dom(element, "disabled")) parts.push("disabled");
  const expanded = attribute(element, "aria-expanded");
  if (expanded) parts.push(`expanded=${expanded}`);
  return parts.join(" ");
}

function snapshot() {
  const refs = new Map();
  const lines = [];
  let skipped = 0;
  for (const element of everything()) {
    const kind = role(element);
    if (!kind || !visible(element)) continue;
    if (refs.size >= MAX_ELEMENTS) {
      skipped += 1;
      continue;
    }
    const ref = `e${refs.size + 1}`;
    refs.set(ref, element);
    let depth = 0;
    for (let up = dom(element, "parentElement"); up && depth < 8; up = dom(up, "parentElement")) {
      if (role(up)) depth += 1;
    }
    lines.push(`${"  ".repeat(depth)}- ${describe(element, kind)} [ref=${ref}]`);
  }
  // Refs of an earlier snapshot die with this one.
  keep("perihelionRefs", refs);
  if (skipped) lines.push(`[cut: ${skipped} more elements]`);
  const body = dom(document, "body");
  return {
    url: location.href,
    title: hide(dom(document, "title")),
    width: innerWidth,
    height: innerHeight,
    scrollY: Math.round(scrollY),
    text: hide(body ? dom(body, "innerText") : "").slice(0, 200000),
    elements: lines.join("\n"),
  };
}

// A problem that waiting may cure, such as an element that isn't there yet.
const later = (message) => ({ retry: true, error: message });

function find() {
  const { locator, selector } = request;
  if (selector) {
    let found;
    try {
      found = dom(document, "querySelector")(selector) || everything().find((e) => dom(e, "matches")(selector));
    } catch (_) {
      throw new Error("selector takes CSS; use locator for aria-ref=, role= or text= targets.");
    }
    return found || null;
  }
  if (!locator) return undefined;
  const ref = locator.match(/^aria-ref=(.+)$/);
  if (ref) {
    const element = kept("perihelionRefs")?.get(ref[1]);
    if (!element || !dom(element, "isConnected")) {
      throw new Error("This element ref is stale. Navigation and new snapshots replace refs; take a fresh snapshot and use its refs.");
    }
    return element;
  }
  const byRole = locator.match(/^role=([a-z]+)(?:\[name=(["'])(.*)\2[^\]]*\])?$/i);
  const byText = locator.match(/^text=(.*)$/s);
  if (byRole) {
    // A long name is cut with "…" in a snapshot.
    const wanted = byRole[3]?.toLowerCase().replace(/…$/, "");
    return everything().find((e) => {
      const kind = role(e);
      return kind === byRole[1] && visible(e) && (wanted === undefined || name(e, kind).toLowerCase().includes(wanted));
    }) || null;
  }
  if (byText) {
    const wanted = clean(byText[1].replace(/^(["'])(.*)\1$/, "$2")).toLowerCase();
    const holds = (e) => visible(e) && clean(dom(e, "innerText") ?? dom(e, "textContent")).toLowerCase().includes(wanted);
    // The smallest element that holds the text.
    return everything().filter(holds).find((e) => ![...dom(e, "children")].some(holds)) || null;
  }
  throw new Error("locator is aria-ref=<ref>, role=<role>[name=\"…\"] or text=<text>; put CSS in selector.");
}

function at(element) {
  const box = dom(element, "getBoundingClientRect")();
  return { clientX: box.x + box.width / 2, clientY: box.y + box.height / 2 };
}

function mouse(element, type, point, button, detail, buttons = 0) {
  const view = viewOf(element);
  const Kind = type.startsWith("pointer") ? view.PointerEvent : view.MouseEvent;
  return dom(element, "dispatchEvent")(new Kind(type, { bubbles: true, cancelable: true, composed: true, view, button, buttons, detail, ...point }));
}

function editable(element) {
  if (!element) return false;
  if (dom(element, "isContentEditable")) return true;
  const tag = dom(element, "tagName");
  if (tag === "TEXTAREA") return !element.readOnly && !element.disabled;
  return tag === "INPUT" && !element.readOnly && !element.disabled &&
    !["button", "submit", "reset", "checkbox", "radio", "file", "image", "range", "color", "hidden"].includes(element.type);
}

function focused() {
  let element = dom(document, "activeElement");
  while (element) {
    const frame = dom(element, "tagName") === "IFRAME" ? element.contentDocument : null;
    const inner = dom(element, "shadowRoot")?.activeElement || (frame ? dom(frame, "activeElement") : null);
    if (!inner) break;
    element = inner;
  }
  return element;
}

function write(element, text, replace) {
  dom(element, "focus")();
  if (dom(element, "isContentEditable")) {
    const run = dom(dom(element, "ownerDocument"), "execCommand");
    if (replace) run("selectAll");
    run(text ? "insertText" : "delete", false, text);
    return;
  }
  const view = viewOf(element);
  const prototype = dom(element, "tagName") === "TEXTAREA" ? view.HTMLTextAreaElement.prototype : view.HTMLInputElement.prototype;
  const set = Object.getOwnPropertyDescriptor(prototype, "value").set;
  let next = text;
  if (!replace) {
    // Number and date fields have no caret, so text goes to their end.
    const start = element.selectionStart ?? element.value.length;
    const end = element.selectionEnd ?? element.value.length;
    next = element.value.slice(0, start) + text + element.value.slice(end);
    set.call(element, next);
    try { element.setSelectionRange(start + text.length, start + text.length); } catch (_) {}
  } else {
    set.call(element, next);
  }
  element.dispatchEvent(new view.InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
  element.dispatchEvent(new view.Event("change", { bubbles: true }));
}

// What a key does by itself in a browser, which a made event does not do.
function press(key, modifiers) {
  const target = focused() || dom(document, "body");
  const view = viewOf(target);
  const tag = dom(target, "tagName");
  const send = dom(target, "dispatchEvent");
  const flags = {
    altKey: modifiers.includes("Alt"), ctrlKey: modifiers.includes("Control"),
    metaKey: modifiers.includes("Meta"), shiftKey: modifiers.includes("Shift"),
  };
  const options = { key, code: key === " " ? "Space" : key.length === 1 ? `Key${key.toUpperCase()}` : key, bubbles: true, cancelable: true, composed: true, ...flags };
  const go = send(new view.KeyboardEvent("keydown", options));
  const plain = !flags.altKey && !flags.ctrlKey && !flags.metaKey;
  if (go && plain) {
    if (key === "Enter") {
      if (tag === "TEXTAREA" || dom(target, "isContentEditable")) {
        write(target, "\n", false);
      } else if (["A", "BUTTON", "SUMMARY"].includes(tag)) {
        dom(target, "click")();
      } else {
        const form = dom(target, "form");
        if (form) dom(form, "requestSubmit")();
      }
    } else if (key === " " && (["BUTTON", "SUMMARY"].includes(tag) || tag === "INPUT" && ["checkbox", "radio"].includes(target.type))) {
      dom(target, "click")();
    } else if (key === "Tab") {
      const order = everything().filter((e) => dom(e, "tabIndex") >= 0 && !dom(e, "disabled") && visible(e));
      const next = order.indexOf(target) + (flags.shiftKey ? -1 : 1);
      const to = order[(next + order.length) % order.length];
      if (to) dom(to, "focus")();
    } else if ((key === "Backspace" || key === "Delete") && editable(target)) {
      if (dom(target, "isContentEditable")) {
        dom(dom(target, "ownerDocument"), "execCommand")(key === "Backspace" ? "delete" : "forwardDelete");
      } else {
        const start = target.selectionStart ?? target.value.length;
        const end = target.selectionEnd ?? start;
        const from = start === end && key === "Backspace" ? Math.max(0, start - 1) : start;
        const to = start === end && key === "Delete" ? start + 1 : end;
        try { target.setSelectionRange(from, to); } catch (_) {}
        write(target, "", false);
      }
    } else if (key.length === 1 && editable(target)) {
      write(target, key, false);
    }
  } else if (go && key.toLowerCase() === "a" && (flags.metaKey || flags.ctrlKey)) {
    dom(target, "select")?.();
  }
  send(new view.KeyboardEvent("keyup", options));
}

function scroll(element) {
  const dx = request.deltaX || 0;
  const dy = request.deltaY || 0;
  if (element) dom(element, "scrollBy")({ left: dx, top: dy, behavior: "instant" });
  else window.scrollBy({ left: dx, top: dy, behavior: "instant" });
}

function select(element) {
  if (dom(element, "tagName") !== "SELECT") throw new Error("select takes a native <select>; click a custom dropdown open instead.");
  if (element.disabled) return later("The select is disabled.");
  const options = [...element.options];
  const chosen = request.values.map((value) => {
    const option = options.find((o) => o.value === value) || options.find((o) => o.label === value);
    if (!option) throw new Error(`No option with that value or label: ${short(value, 60)}`);
    return option;
  });
  if (!element.multiple && chosen.length > 1) throw new Error("This select takes one value.");
  for (const option of options) option.selected = chosen.includes(option);
  if (!element.multiple && !chosen.length) element.selectedIndex = -1;
  element.dispatchEvent(new Event("input", { bubbles: true }));
  element.dispatchEvent(new Event("change", { bubbles: true }));
  return { selected: [...element.selectedOptions].map((o) => o.value) };
}

function act() {
  const { action } = request;
  // Remembers the secret fields before the action can reveal one.
  try { secrets(); } catch (_) {}
  let element = find();
  let point;
  if (request.x !== undefined) {
    point = { clientX: request.x, clientY: request.y };
    element = dom(document, "elementFromPoint")(request.x, request.y);
    while (element && dom(element, "shadowRoot")) {
      const inner = dom(element, "shadowRoot").elementFromPoint(request.x, request.y);
      if (!inner || inner === element) break;
      element = inner;
    }
    if (!element) throw new Error("There is nothing at that point of the viewport.");
  }
  if (element === null) return later("No element matches the target.");
  if (element) {
    if (action !== "scroll") dom(element, "scrollIntoView")({ block: "nearest", inline: "nearest", behavior: "instant" });
    point ||= at(element);
  }
  const chooser = (element && dom(element, "closest")?.("label")?.control) || element;
  if (action === "click" && chooser && dom(chooser, "tagName") === "INPUT" && chooser.type === "file") {
    throw new Error("Agents may not open the file picker; ask the user to choose the file.");
  }
  if (action === "click") {
    if (dom(element, "disabled")) return later("The element is disabled.");
    const button = { left: 0, middle: 1, right: 2 }[request.button || "left"];
    const count = request.clickCount || 1;
    for (let detail = 1; detail <= count; detail += 1) {
      mouse(element, "pointerdown", point, button, detail, 1);
      if (mouse(element, "mousedown", point, button, detail, 1)) dom(element, "focus")?.();
      mouse(element, "pointerup", point, button, detail);
      mouse(element, "mouseup", point, button, detail);
      if (button === 2) mouse(element, "contextmenu", point, button, detail);
      else if (button === 1) mouse(element, "auxclick", point, button, detail);
      // click() runs the element's own action: follow the link, submit, check.
      else if (dom(element, "click")) dom(element, "click")();
      else mouse(element, "click", point, button, detail);
      if (detail === 2) mouse(element, "dblclick", point, button, detail);
    }
  } else if (action === "hover") {
    for (const type of ["pointerover", "pointerenter", "mouseover", "mouseenter", "pointermove", "mousemove"]) {
      mouse(element, type, point, 0, 0);
    }
  } else if (action === "type") {
    const target = element || focused();
    if (!editable(target)) throw new Error(element ? "type requires an editable target." : "type requires an editable focused element; click a field first.");
    write(target, request.text, !!request.clear);
  } else if (action === "press") {
    press(request.key, request.modifiers || []);
  } else if (action === "scroll") {
    scroll(element);
  } else if (action === "select") {
    return select(element);
  }
  return {};
}

function check() {
  const { locator, selector, text, urlIncludes } = request;
  if (urlIncludes && !location.href.includes(urlIncludes)) return later("The URL does not match yet.");
  const body = dom(document, "body");
  if (text && !(body ? dom(body, "innerText") : "").includes(text)) return later("The text is not on the page yet.");
  if (locator || selector) {
    let element = null;
    try {
      element = find();
    } catch (error) {
      if (!String(error.message).includes("stale")) throw error;
    }
    if (!element || !visible(element)) return later("No visible element matches yet.");
  }
  return {};
}

const operations = {
  snapshot,
  act,
  check,
  secrets: () => ({}),
  viewport: () => {
    let title = null;
    try { title = hide(dom(document, "title")).slice(0, 500); } catch (_) {}
    return { width: innerWidth, height: innerHeight, title };
  },
};
let result;
try {
  result = operations[op]();
} catch (error) {
  result = { error: String(error?.message || error) };
}
// Apart from the operation, so what it did is still reported when this fails.
// `null` tells the app to send nothing of the page on.
let found = null;
let shown = true;
let unread;
try {
  found = secrets();
  shown = showsSecret();
} catch (error) {
  if (error?.message === TOO_MANY) unread = TOO_MANY;
}
return JSON.stringify({ ...result, secrets: found, showsSecret: shown, unread });
