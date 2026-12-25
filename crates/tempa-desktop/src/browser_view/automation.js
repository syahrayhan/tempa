// Runs in Tempa's isolated world of the page: the page's scripts can neither
// see the refs nor replace what is called here. A function body with `op` and
// `input` (JSON) as arguments, returning JSON.
const request = JSON.parse(input);
const MAX_ELEMENTS = 1500;

// Passwords and readable cookies, so the app can hide them in every answer.
const secrets = () => {
  const found = [];
  for (const field of everything().filter(isSecret)) {
    if (field.value) found.push(field.value);
  }
  for (const pair of document.cookie.split(";")) {
    const at = pair.indexOf("=");
    const value = pair.slice(at + 1).trim();
    if (value) found.push(value);
  }
  return found;
};

// Every element, through open shadow roots and frames of the same origin.
function everything(root = document, out = []) {
  for (const element of root.querySelectorAll("*")) {
    out.push(element);
    if (element.shadowRoot) everything(element.shadowRoot, out);
    if (element.tagName === "IFRAME") {
      try {
        if (element.contentDocument) everything(element.contentDocument, out);
      } catch (_) {}
    }
  }
  return out;
}

// A field that was a password stays one when the page reveals it.
function isSecret(element) {
  if (element.tagName !== "INPUT") return false;
  globalThis.tempaSecrets ||= new WeakSet();
  const secret =
    element.type === "password" || /password/i.test(element.autocomplete || "");
  if (secret) tempaSecrets.add(element);
  return secret || tempaSecrets.has(element);
}

const clean = (text) => String(text || "").replace(/\s+/g, " ").trim();
const short = (text, max = 120) => {
  const value = clean(text);
  return value.length > max ? value.slice(0, max) + "…" : value;
};

function visible(element) {
  const style = element.ownerDocument.defaultView.getComputedStyle(element);
  if (style.visibility === "hidden" || style.display === "none") return false;
  const box = element.getBoundingClientRect();
  return box.width > 0 && box.height > 0;
}

function role(element) {
  const given = element.getAttribute("role");
  if (given) return given.split(" ")[0];
  const tag = element.tagName;
  if (tag === "A") return element.hasAttribute("href") ? "link" : "";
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
  if (element.isContentEditable && !element.parentElement?.isContentEditable) return "textbox";
  if (element.hasAttribute("onclick") || element.tabIndex >= 0) return "generic";
  return "";
}

const CONTAINERS = ["navigation", "main", "form", "dialog", "table", "list", "listitem", "generic"];

function name(element, kind) {
  const doc = element.ownerDocument;
  const labelled = element.getAttribute("aria-labelledby");
  if (labelled) {
    const text = labelled.split(" ").map((id) => doc.getElementById(id)?.textContent).join(" ");
    if (clean(text)) return short(text);
  }
  const direct = element.getAttribute("aria-label") || element.getAttribute("alt");
  if (direct) return short(direct);
  if (element.labels?.length) return short(element.labels[0].textContent);
  if (element.tagName === "INPUT" && ["button", "submit", "reset"].includes(element.type)) {
    return short(element.value);
  }
  if (element.placeholder) return short(element.placeholder);
  if (element.title) return short(element.title);
  if (CONTAINERS.includes(kind) && kind !== "listitem" && kind !== "generic") return "";
  if (["textbox", "combobox", "listbox"].includes(kind)) return "";
  return short(element.textContent);
}

function describe(element, kind) {
  const parts = [`${kind} "${name(element, kind)}"`];
  if (isSecret(element)) {
    parts.push(element.value ? "value=[hidden]" : 'value=""');
  } else if (["INPUT", "TEXTAREA"].includes(element.tagName) && !["button", "submit", "reset", "file"].includes(element.type)) {
    if (element.type === "checkbox" || element.type === "radio") {
      if (element.checked) parts.push("checked");
    } else {
      parts.push(`value="${short(element.value)}"`);
    }
  } else if (element.tagName === "SELECT") {
    parts.push(`value="${short([...element.selectedOptions].map((o) => o.label).join(", "))}"`);
  }
  if (element.disabled) parts.push("disabled");
  const expanded = element.getAttribute("aria-expanded");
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
    for (let up = element.parentElement; up && depth < 8; up = up.parentElement) {
      if (role(up)) depth += 1;
    }
    lines.push(`${"  ".repeat(depth)}- ${describe(element, kind)} [ref=${ref}]`);
  }
  // Refs of an earlier snapshot die with this one.
  globalThis.tempaRefs = refs;
  if (skipped) lines.push(`[cut: ${skipped} more elements]`);
  return {
    url: location.href,
    title: document.title,
    width: innerWidth,
    height: innerHeight,
    scrollY: Math.round(scrollY),
    text: (document.body?.innerText || "").slice(0, 200000),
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
      found = document.querySelector(selector) || everything().find((e) => e.matches(selector));
    } catch (_) {
      throw new Error("selector takes CSS; use locator for aria-ref=, role= or text= targets.");
    }
    return found || null;
  }
  if (!locator) return undefined;
  const ref = locator.match(/^aria-ref=(.+)$/);
  if (ref) {
    const element = globalThis.tempaRefs?.get(ref[1]);
    if (!element?.isConnected) {
      throw new Error("This element ref is stale. Navigation and new snapshots replace refs; take a fresh snapshot and use its refs.");
    }
    return element;
  }
  const byRole = locator.match(/^role=([a-z]+)(?:\[name=(["'])(.*)\2[^\]]*\])?$/i);
  const byText = locator.match(/^text=(.*)$/s);
  if (byRole) {
    const wanted = byRole[3]?.toLowerCase();
    return everything().find((e) => {
      const kind = role(e);
      return kind === byRole[1] && visible(e) && (wanted === undefined || name(e, kind).toLowerCase().includes(wanted));
    }) || null;
  }
  if (byText) {
    const wanted = clean(byText[1].replace(/^(["'])(.*)\1$/, "$2")).toLowerCase();
    const holds = (e) => visible(e) && clean(e.innerText ?? e.textContent).toLowerCase().includes(wanted);
    // The smallest element that holds the text.
    return everything().filter(holds).find((e) => ![...e.children].some(holds)) || null;
  }
  throw new Error("locator is aria-ref=<ref>, role=<role>[name=\"…\"] or text=<text>; put CSS in selector.");
}

function at(element) {
  const box = element.getBoundingClientRect();
  return { clientX: box.x + box.width / 2, clientY: box.y + box.height / 2 };
}

function mouse(element, type, point, button, detail, buttons = 0) {
  const view = element.ownerDocument.defaultView;
  const Kind = type.startsWith("pointer") ? view.PointerEvent : view.MouseEvent;
  return element.dispatchEvent(new Kind(type, { bubbles: true, cancelable: true, composed: true, view, button, buttons, detail, ...point }));
}

function editable(element) {
  if (!element) return false;
  if (element.isContentEditable) return true;
  if (element.tagName === "TEXTAREA") return !element.readOnly && !element.disabled;
  return element.tagName === "INPUT" && !element.readOnly && !element.disabled &&
    !["button", "submit", "reset", "checkbox", "radio", "file", "image", "range", "color", "hidden"].includes(element.type);
}

function focused() {
  let element = document.activeElement;
  while (element) {
    const inner = element.shadowRoot?.activeElement || (element.tagName === "IFRAME" ? element.contentDocument?.activeElement : null);
    if (!inner) break;
    element = inner;
  }
  return element;
}

function write(element, text, replace) {
  element.focus();
  if (element.isContentEditable) {
    const doc = element.ownerDocument;
    if (replace) doc.execCommand("selectAll");
    doc.execCommand(text ? "insertText" : "delete", false, text);
    return;
  }
  const view = element.ownerDocument.defaultView;
  const prototype = element.tagName === "TEXTAREA" ? view.HTMLTextAreaElement.prototype : view.HTMLInputElement.prototype;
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
  const target = focused() || document.body;
  const view = target.ownerDocument.defaultView;
  const flags = {
    altKey: modifiers.includes("Alt"), ctrlKey: modifiers.includes("Control"),
    metaKey: modifiers.includes("Meta"), shiftKey: modifiers.includes("Shift"),
  };
  const options = { key, code: key === " " ? "Space" : key.length === 1 ? `Key${key.toUpperCase()}` : key, bubbles: true, cancelable: true, composed: true, ...flags };
  const go = target.dispatchEvent(new view.KeyboardEvent("keydown", options));
  const plain = !flags.altKey && !flags.ctrlKey && !flags.metaKey;
  if (go && plain) {
    if (key === "Enter") {
      if (target.tagName === "TEXTAREA" || target.isContentEditable) {
        write(target, "\n", false);
      } else if (["A", "BUTTON", "SUMMARY"].includes(target.tagName)) {
        target.click();
      } else if (target.form) {
        target.form.requestSubmit();
      }
    } else if (key === " " && ["BUTTON", "SUMMARY"].includes(target.tagName) || key === " " && ["checkbox", "radio"].includes(target.type)) {
      target.click();
    } else if (key === "Tab") {
      const order = everything().filter((e) => e.tabIndex >= 0 && !e.disabled && visible(e));
      const next = order.indexOf(target) + (flags.shiftKey ? -1 : 1);
      order[(next + order.length) % order.length]?.focus();
    } else if ((key === "Backspace" || key === "Delete") && editable(target)) {
      if (target.isContentEditable) {
        target.ownerDocument.execCommand(key === "Backspace" ? "delete" : "forwardDelete");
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
    target.select?.();
  }
  target.dispatchEvent(new view.KeyboardEvent("keyup", options));
}

function scroll(element) {
  const dx = request.deltaX || 0;
  const dy = request.deltaY || 0;
  if (element) element.scrollBy({ left: dx, top: dy, behavior: "instant" });
  else window.scrollBy({ left: dx, top: dy, behavior: "instant" });
}

function select(element) {
  if (element.tagName !== "SELECT") throw new Error("select takes a native <select>; click a custom dropdown open instead.");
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
  let element = find();
  let point;
  if (request.x !== undefined) {
    point = { clientX: request.x, clientY: request.y };
    element = document.elementFromPoint(request.x, request.y);
    while (element?.shadowRoot) {
      const inner = element.shadowRoot.elementFromPoint(request.x, request.y);
      if (!inner || inner === element) break;
      element = inner;
    }
    if (!element) throw new Error("There is nothing at that point of the viewport.");
  }
  if (element === null) return later("No element matches the target.");
  if (element) {
    if (action !== "scroll") element.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "instant" });
    point ||= at(element);
  }
  const chooser = element?.closest?.("label")?.control || element;
  if (action === "click" && chooser?.tagName === "INPUT" && chooser.type === "file") {
    throw new Error("Agents may not open the file picker; ask the user to choose the file.");
  }
  if (action === "click") {
    if (element.disabled) return later("The element is disabled.");
    const button = { left: 0, middle: 1, right: 2 }[request.button || "left"];
    const count = request.clickCount || 1;
    for (let detail = 1; detail <= count; detail += 1) {
      mouse(element, "pointerdown", point, button, detail, 1);
      if (mouse(element, "mousedown", point, button, detail, 1)) element.focus?.();
      mouse(element, "pointerup", point, button, detail);
      mouse(element, "mouseup", point, button, detail);
      if (button === 2) mouse(element, "contextmenu", point, button, detail);
      else if (button === 1) mouse(element, "auxclick", point, button, detail);
      // click() runs the element's own action: follow the link, submit, check.
      else if (element.click) element.click();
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
  if (text && !(document.body?.innerText || "").includes(text)) return later("The text is not on the page yet.");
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

try {
  const operations = {
    snapshot,
    act,
    check,
    secrets: () => ({}),
    viewport: () => ({ width: innerWidth, height: innerHeight, title: document.title.slice(0, 500) }),
  };
  const result = operations[op]();
  return JSON.stringify({ ...result, secrets: secrets() });
} catch (error) {
  return JSON.stringify({ error: String(error?.message || error), secrets: [] });
}
