// Find on page. Arguments: query, operation ("start" | "next" | "previous" | "stop").
// Returns "<active> <matches>", active counted from 1 and 0 when there is none.
const state = (window.__perihelionFind ||= { index: 0 });
// Matches are never put in the DOM selection, which the page hears about
// through selectionchange.
const highlights = window.CSS?.highlights;
highlights?.delete("perihelion-find");
highlights?.delete("perihelion-find-active");
if (operation === "stop" || !query || !document.body) {
  state.index = 0;
  return "0 0";
}

// The rendered text, with a separator a match cannot cross between blocks.
const skip = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "TEXTAREA", "SELECT"]);
const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
const probe = document.createRange();
const nodes = [];
let text = "";
let block = null;
for (let node; (node = walker.nextNode()); ) {
  const element = node.parentElement;
  if (!element || skip.has(element.tagName)) continue;
  probe.selectNodeContents(node);
  if (!probe.getClientRects().length || getComputedStyle(element).visibility !== "visible") continue;
  let container = element;
  while (container.parentElement && getComputedStyle(container).display.startsWith("inline")) {
    container = container.parentElement;
  }
  if (block && container !== block) text += "\u0000";
  block = container;
  nodes.push({ node, start: text.length });
  text += node.data;
}

const pattern = new RegExp(
  query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/\s+/g, "\\s+"),
  "giu",
);
const ranges = [];
let at = 0;
const position = (offset) => {
  while (at + 1 < nodes.length && nodes[at + 1].start <= offset) at += 1;
  return [nodes[at].node, offset - nodes[at].start];
};
for (const match of text.matchAll(pattern)) {
  const range = document.createRange();
  range.setStart(...position(match.index));
  const [node, last] = position(match.index + match[0].length - 1);
  range.setEnd(node, last + 1);
  ranges.push(range);
  if (ranges.length === 1000) break;
}

if (!ranges.length) {
  state.index = 0;
  return "0 0";
}
const step = { next: 1, previous: -1 }[operation];
state.index = step ? (state.index + step + ranges.length) % ranges.length : 0;
const active = ranges[state.index];
active.startContainer.parentElement?.scrollIntoView({ block: "center", inline: "nearest" });
// Marks the matches where the engine supports it; elsewhere it only scrolls.
if (highlights && window.Highlight) {
  try {
    if (!state.sheet) {
      state.sheet = new CSSStyleSheet();
      state.sheet.replaceSync(
        "::highlight(perihelion-find){background:#ffd54a;color:#000}" +
          "::highlight(perihelion-find-active){background:#ff9632;color:#000}",
      );
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, state.sheet];
    }
    highlights.set("perihelion-find", new Highlight(...ranges));
    const current = new Highlight(active);
    current.priority = 1;
    highlights.set("perihelion-find-active", current);
  } catch (_) {}
}
return `${state.index + 1} ${ranges.length}`;
