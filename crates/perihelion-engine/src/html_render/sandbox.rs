//! What a published page is shown inside: its theme and size reporting, the
//! addresses the web view itself must block, and what the page may say back.

use serde_json::{Value, json};

use super::markup::{Part, parts};

/// T3 Code's base sheet for visual replies.
const BASE_CSS: &str = "html{box-sizing:border-box;padding:8px;background:var(--background);\
    color:var(--foreground);font-family:var(--font-sans);font-size:14px;line-height:1.5;\
    -webkit-font-smoothing:antialiased;-webkit-text-size-adjust:100%;scrollbar-width:none}\
    html::-webkit-scrollbar{display:none}body{margin:0}\
    code,kbd,pre,samp{font-family:var(--font-mono)}\
    :where(:focus-visible){outline:2px solid var(--ring)}\
    :focus-visible{outline-width:2px!important;outline-offset:-2px!important}";

/// Tells the app the page's height, its links and Escape. Nothing it sends can
/// do more than ask.
const BOOTSTRAP: &str = r#"(() => {
  const send = (message) => { try { window.ipc.postMessage(JSON.stringify(message)); } catch (_) {} };
  let last = 0;
  const measure = () => {
    const root = document.documentElement;
    const box = root.getBoundingClientRect().height;
    const height = Math.ceil(root.scrollHeight > root.clientHeight ? Math.max(root.scrollHeight, box) : box);
    if (height !== last) { last = height; send({ kind: "size", height }); }
  };
  window.addEventListener("load", () => {
    const ready = () => setTimeout(() => {
      measure();
      send({ kind: "ready", height: last });
      if (window.ResizeObserver) new ResizeObserver(measure).observe(document.documentElement);
    }, 300);
    if (document.fonts) document.fonts.ready.then(ready, ready); else ready();
  });
  window.addEventListener("click", (event) => {
    // Without the app, as in the browser copy, links are the browser's.
    if (!event.isTrusted || !window.ipc) return;
    const link = event.composedPath().find((node) => node.matches?.("a[href]"));
    if (!link) return;
    let url;
    try { url = new URL(link.getAttribute("href"), document.baseURI); } catch (_) { return; }
    if (url.protocol === "about:") return;
    event.preventDefault();
    if (url.protocol === "http:" || url.protocol === "https:") send({ kind: "link", url: url.href });
  }, true);
  window.addEventListener("keydown", (event) => {
    if (event.isTrusted && !event.isComposing && !event.defaultPrevented && event.key === "Escape") {
      send({ kind: "escape" });
    }
  });
})();"#;

/// For a preview: what the page logs, and what it fails to load.
const CONSOLE: &str = r#"(() => {
  const send = (level, parts) => {
    const text = parts.map((part) => {
      if (part instanceof Error) return part.stack ? `${part}\n${part.stack}` : `${part}`;
      if (typeof part === "object") { try { return JSON.stringify(part); } catch (_) {} }
      return String(part);
    }).join(" ");
    try {
      window.ipc.postMessage(JSON.stringify({ kind: "console", level, text: text.slice(0, 500) }));
    } catch (_) {}
  };
  const levels = { log: "log", debug: "log", info: "info", warn: "warning", error: "error" };
  for (const [name, level] of Object.entries(levels)) {
    console[name] = (...parts) => send(level, parts);
  }
  window.addEventListener("error", (event) => {
    const at = event.target;
    if (at && at !== window) send("error", [`Failed to load ${at.currentSrc || at.src || at.href}`]);
    else send("error", [event.message]);
  }, true);
  window.addEventListener("unhandledrejection", (event) => send("error", [event.reason]));
})();"#;

/// The page as the web view loads it: `root_css` sets the theme's variables.
pub fn visual_document(page: &str, root_css: &str) -> String {
    document(page, root_css, "")
}

/// [`visual_document`] that also tells what the page logs.
pub fn preview_document(page: &str, root_css: &str) -> String {
    document(page, root_css, CONSOLE)
}

fn document(page: &str, root_css: &str, first: &str) -> String {
    let (mut head, mut html, mut viewport) = (None, None, false);
    for part in parts(page) {
        if let Part::Tag {
            name, attrs, end, ..
        } = part
        {
            match name.as_str() {
                "head" => head = head.or(Some(end)),
                "html" => html = html.or(Some(end)),
                "meta" => {
                    viewport |= attrs.iter().any(|(key, value)| {
                        key == "name" && page[value.clone()].eq_ignore_ascii_case("viewport")
                    });
                }
                _ => {}
            }
        }
    }
    let viewport = if viewport {
        ""
    } else {
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
    };
    let markup = format!(
        "<meta charset=\"utf-8\">{viewport}<style>{root_css}{BASE_CSS}</style>\
         <script>{first}{BOOTSTRAP}</script>"
    );
    // Before the page's own styles, so they win. A doctype stays first.
    let doctype = page
        .trim_start()
        .get(..9)
        .is_some_and(|start| start.eq_ignore_ascii_case("<!doctype"));
    let at = head
        .or(html)
        .or_else(|| doctype.then(|| page.find('>').map(|end| end + 1)).flatten());
    match at {
        Some(at) => format!("{}{markup}{}", &page[..at], &page[at..]),
        None => format!("<!doctype html>{markup}{page}"),
    }
}

/// A file for the user's own browser: the page inside a sandboxed frame, so
/// it has no origin and reads nothing of theirs.
pub fn browser_document(title: &str, document: &str) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
    };
    format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{}</title>\
         <style>html,body{{margin:0;height:100%}}iframe{{display:block;border:0;width:100%;height:100%}}</style>\
         <iframe sandbox=\"allow-scripts allow-forms\" srcdoc=\"{}\"></iframe>",
        escape(title),
        escape(document)
    )
}

/// WebKit content rules for the web view of a page. With the proxy, block
/// what WebKit would not send through it: address literals and local names.
/// Without one, block the network altogether.
pub fn content_rules(proxied: bool) -> String {
    let blocked: &[&str] = if proxied {
        &[
            "^[a-z]+://[^/]*@",
            "^[a-z]+://\\[",
            "^[a-z]+://[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+[:/]",
            "^[a-z]+://[^./:]+[:/]",
            "^[a-z]+://[^/:]*\\.[:/]",
            "^[a-z]+://[^/:]*\\.localhost[:/]",
            "^[a-z]+://[^/:]*\\.local[:/]",
            "^file:",
        ]
    } else {
        &["^[a-z]+://", "^file:"]
    };
    let rules: Vec<Value> = blocked
        .iter()
        .map(|filter| json!({"trigger": {"url-filter": filter}, "action": {"type": "block"}}))
        .collect();
    Value::Array(rules).to_string()
}

/// What a shown page told the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEvent {
    /// Loaded and settled, this tall.
    Ready(u32),
    Size(u32),
    /// The user clicked a web link; ask before opening it.
    Link(String),
    Escape,
    /// A line of a previewed page's console.
    Console {
        level: &'static str,
        text: String,
    },
    /// A message of the MCP app in the page's frame, still as sent: it can be
    /// large, so it is read off the UI thread.
    App(String),
}

/// Room for a `ui/download-file` of an app at its limit.
const MAX_APP_MESSAGE: usize = 36 * 1024 * 1024;

/// Reads a message of the page. It is the page's word only, so it is held to
/// sizes and addresses that make sense.
pub fn page_event(message: &str) -> Option<PageEvent> {
    if message.starts_with("{\"kind\":\"app\"") {
        return (message.len() <= MAX_APP_MESSAGE).then(|| PageEvent::App(message.to_owned()));
    }
    // 500 characters of console text, however they are escaped, fit.
    if message.len() > 4096 {
        return None;
    }
    let message: Value = serde_json::from_str(message).ok()?;
    let height = || {
        let height = message["height"].as_f64()?;
        (height.is_finite() && height >= 0.).then(|| height.min(20_000.).ceil() as u32)
    };
    match message["kind"].as_str()? {
        "ready" => height().map(PageEvent::Ready),
        "size" => height().map(PageEvent::Size),
        "escape" => Some(PageEvent::Escape),
        "console" => {
            let level = ["log", "info", "warning", "error"]
                .into_iter()
                .find(|level| message["level"] == *level)?;
            let text = message["text"].as_str()?.chars().take(500).collect();
            Some(PageEvent::Console { level, text })
        }
        "link" => {
            let url = message["url"].as_str()?;
            let web = url.starts_with("https://") || url.starts_with("http://");
            let plain = url.len() <= 2048 && !url.chars().any(|c| c.is_control() || c == ' ');
            (web && plain).then(|| PageEvent::Link(url.to_owned()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bootstrap_goes_where_the_page_keeps_its_head() {
        let at = |page: &str| {
            let done = visual_document(page, ":root{}");
            (done.find("<meta charset").unwrap(), done)
        };
        let (place, done) = at("<!doctype html><html><head><style>a{}</style></head></html>");
        assert_eq!(place, done.find("<head>").unwrap() + 6);
        assert!(place < done.find("<style>a{}").unwrap());
        // A head in a comment is not one.
        let (place, done) = at("<!-- <head> --><p>x</p>");
        assert!(place < done.find("<!-- <head>").unwrap());
        assert!(at("<p>x</p>").1.starts_with("<!doctype html><meta"));
        assert!(
            !at("<meta name=viewport content=x>")
                .1
                .contains("device-width")
        );
    }

    #[test]
    fn the_browser_copy_keeps_the_page_in_a_sandboxed_frame() {
        let done = browser_document("A <b>", "<p title=\"q\">&amp;</p>");
        assert!(done.contains("<title>A &lt;b></title>"));
        assert!(done.contains("sandbox=\"allow-scripts allow-forms\""));
        assert!(done.contains("srcdoc=\"&lt;p title=&quot;q&quot;>&amp;amp;&lt;/p>\""));
    }

    #[test]
    fn page_messages_are_held_to_sense() {
        let event = |text: &str| page_event(text);
        assert_eq!(
            event(r#"{"kind":"size","height":10.2}"#),
            Some(PageEvent::Size(11))
        );
        assert_eq!(
            event(r#"{"kind":"ready","height":1e9}"#),
            Some(PageEvent::Ready(20_000))
        );
        assert_eq!(event(r#"{"kind":"size","height":-1}"#), None);
        assert_eq!(event(r#"{"kind":"link","url":"file:///etc/passwd"}"#), None);
        assert_eq!(event(r#"{"kind":"link","url":"javascript:1"}"#), None);
        assert_eq!(
            event(r#"{"kind":"link","url":"https://example.com/"}"#),
            Some(PageEvent::Link("https://example.com/".into()))
        );
        assert_eq!(event(r#"{"kind":"invoke","cmd":"x"}"#), None);
        assert_eq!(
            event(r#"{"kind":"console","level":"error","text":"boom"}"#),
            Some(PageEvent::Console {
                level: "error",
                text: "boom".into()
            })
        );
        assert_eq!(
            event(r#"{"kind":"console","level":"x","text":"boom"}"#),
            None
        );
        assert!(!visual_document("<p>", "").contains("unhandledrejection"));
        assert!(preview_document("<p>", "").contains("unhandledrejection"));
        for rules in [content_rules(true), content_rules(false)] {
            assert!(serde_json::from_str::<Value>(&rules).unwrap().is_array());
        }
    }
}
