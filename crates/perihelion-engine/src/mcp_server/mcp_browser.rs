//! The browser tools: what the agent asks goes to the running app over the
//! bridge, which drives the tabs of this chat's agent and nothing else.

use std::path::PathBuf;
use std::time::Duration;

use perihelion_core::ThreadId;
use serde_json::{Value, json};

use crate::agent_browser::parse_browser_request;
use crate::bridge::{SOCKET_ENV, TOKEN_ENV, TOOLS_ENV};
use crate::engine::Engine;
use crate::secret_requests::{REQUEST_SECRET_TOOL, SecretAsk};

/// Added to the server's instructions for a session with browser tools.
pub(super) const INSTRUCTIONS: &str = " The preview_* tools drive tabs of Perihelion's browser that \
    the user can watch and take over. Use them only when the current request asks for browser \
    work or names a page or tab, not unasked to check your own edit. Call preview_status first, \
    then preview_open if you have no tab. Prefer aria-ref locators from preview_snapshot over \
    coordinates. When a tool says a human controls the tab, wait for the user to release it. \
    Close a tab you opened before you reply, unless the user asked for it or uses it.";

const NOT_GIVEN: &str = "Agent browser access is off for this agent session, so the browser \
    tools can't be used. The user can turn on \"Agent browser access\" in Perihelion's Settings, \
    under Browser; it applies when the agent session next starts.";

/// How much longer than the tool's own limit the answer may take.
const MARGIN: Duration = Duration::from_secs(10);

/// Where the app listens, the token of this session and what it opens, from the
/// environment.
pub(super) struct Link {
    pub(super) socket: PathBuf,
    pub(super) token: String,
    pub(super) browser: bool,
    pub(super) devices: bool,
}

impl Link {
    pub(super) fn from_env() -> Option<Self> {
        let token = std::env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty())?;
        let tools = std::env::var(TOOLS_ENV).unwrap_or_default();
        let has = |name: &str| tools.split(',').any(|tool| tool == name);
        Some(Self {
            socket: std::env::var_os(SOCKET_ENV)?.into(),
            token,
            browser: has("browser"),
            devices: has("devices"),
        })
    }

    #[cfg(test)]
    pub(super) fn without_browser() -> Self {
        Self {
            socket: "/nowhere".into(),
            token: "t".into(),
            browser: false,
            devices: false,
        }
    }

    /// Opens a secret card in the app and waits for what the user did with it.
    pub(super) fn request_secret(
        &self,
        chat: &ThreadId,
        args: &Value,
    ) -> Result<Vec<Value>, String> {
        // Refused here too, so a bad request never reaches the app.
        let ask = SecretAsk::parse(args)?;
        crate::bridge::call(
            &self.socket,
            &self.token,
            chat,
            REQUEST_SECRET_TOOL,
            args,
            ask.wait + MARGIN,
        )
    }
}

pub(super) fn is_browser_tool(name: &str) -> bool {
    name.starts_with("preview_")
}

pub(super) fn call(
    engine: &Engine,
    caller: Option<&ThreadId>,
    link: Option<&Link>,
    name: &str,
    args: &Value,
) -> Result<Vec<Value>, String> {
    if !cfg!(any(target_os = "macos", test)) {
        return Err("Perihelion's browser tools are not supported on this system yet.".into());
    }
    let (Some(chat), Some(link)) = (caller, link.filter(|link| link.browser)) else {
        return Err(NOT_GIVEN.into());
    };
    let request = parse_browser_request(name, args)?;
    if let Some(refusal) = engine.browser_refusal(chat, &request.command) {
        return Err(refusal);
    }
    crate::bridge::call(
        &link.socket,
        &link.token,
        chat,
        name,
        args,
        request.timeout + MARGIN,
    )
}

/// One tool: every one takes `tabId` beside its own properties.
fn tool(
    name: &str,
    read_only: bool,
    description: &str,
    mut properties: Value,
    required: &[&str],
) -> Value {
    properties["tabId"] = json!({"type": "string", "description": "A tab of this chat, from preview_open or preview_status. Default: the current one."});
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
        "annotations": {"readOnlyHint": read_only, "openWorldHint": true}
    })
}

pub(super) fn tools() -> Vec<Value> {
    let url = json!({"type": "string", "maxLength": 2048, "description": "Absolute http(s) URL, or a bare host (https; http for loopback)."});
    let target = json!({"type": "object", "description": "A dev server on this machine, instead of url.", "properties": {
        "kind": {"type": "string", "enum": ["environment-port"]},
        "port": {"type": "integer", "minimum": 1, "maximum": 65535},
        "protocol": {"type": "string", "enum": ["http", "https"]},
        "path": {"type": "string"}
    }, "required": ["kind", "port"]});
    let timeout =
        json!({"type": "integer", "minimum": 1, "maximum": 60000, "description": "Default 15000."});
    let locator = json!({"type": "string", "description": "aria-ref=<ref> from the latest snapshot, role=button[name=\"Save\"], or text=Save."});
    let selector = json!({"type": "string", "description": "A CSS selector."});
    vec![
        tool(
            "preview_status",
            true,
            "The state of your browser tab: URL, title, loading, viewport, who controls it, and this chat's tabs. No tab (tabId null): use preview_open.",
            json!({}),
            &[],
        ),
        tool(
            "preview_open",
            false,
            "Open a browser tab of this chat and show it. Reuses your current tab unless reuseExistingTab is false. open=false keeps it in the background.",
            json!({"url": url, "target": target, "open": {"type": "boolean"}, "reuseExistingTab": {"type": "boolean"}}),
            &[],
        ),
        tool(
            "preview_navigate",
            false,
            "Navigate the chosen tab. Exactly one of url and target.",
            json!({"url": url, "target": target, "readiness": {"type": "string", "enum": ["load", "domContentLoaded", "none"], "description": "none returns at once."}, "timeoutMs": timeout}),
            &[],
        ),
        tool(
            "preview_snapshot",
            true,
            "Page state, visible text, elements with refs for aria-ref locators, console errors, and a screenshot when includeImage is true. save=true also writes the PNG and returns its path. Refs die on navigation and on a new snapshot.",
            json!({"includeImage": {"type": "boolean"}, "save": {"type": "boolean"}}),
            &[],
        ),
        tool(
            "preview_act",
            false,
            "Act in the page. click: button, clickCount 1 to 3. type: literal text into the target or the focused field, clear=true replaces it. hover: shows menus. select: values of one native <select>, by value or label. press: one key such as Enter, with modifiers. scroll: the page, or one container with a locator; positive deltaY scrolls down. x and y are CSS pixels and go together. Events are made by script, so event.isTrusted is false.",
            json!({
                "action": {"type": "string", "enum": ["click", "type", "press", "select", "hover", "scroll"]},
                "locator": locator, "selector": selector,
                "x": {"type": "number"}, "y": {"type": "number"},
                "button": {"type": "string", "enum": ["left", "right", "middle"]},
                "clickCount": {"type": "integer", "minimum": 1, "maximum": 3},
                "text": {"type": "string"}, "clear": {"type": "boolean"},
                "values": {"type": "array", "items": {"type": "string"}, "maxItems": 100},
                "key": {"type": "string"},
                "modifiers": {"type": "array", "items": {"type": "string", "enum": ["Alt", "Control", "Meta", "Shift"]}},
                "deltaX": {"type": "number"}, "deltaY": {"type": "number"},
                "timeoutMs": timeout
            }),
            &["action"],
        ),
        tool(
            "preview_evaluate",
            false,
            "Run JavaScript in the page and return the value, up to 64 KB. It can change the page. Cookie and password values are hidden from the answer. Page tools write only on user request.",
            json!({"expression": {"type": "string", "maxLength": 64000}, "awaitPromise": {"type": "boolean", "description": "Default true."}}),
            &["expression"],
        ),
        tool(
            "preview_wait_for",
            true,
            "Wait until every given condition holds: locator or selector matches, the page text contains text, the URL contains urlIncludes.",
            json!({"locator": locator, "selector": selector, "text": {"type": "string"}, "urlIncludes": {"type": "string"}, "timeoutMs": timeout}),
            &[],
        ),
        tool(
            "preview_resize",
            false,
            "Resize the chosen tab: fill, freeform with width and height, or a device preset with orientation. Changes CSS size only, not the user agent.",
            json!({"mode": {"type": "string", "enum": ["fill", "freeform", "preset"]}, "preset": {"type": "string"}, "width": {"type": "integer"}, "height": {"type": "integer"}, "orientation": {"type": "string", "enum": ["portrait", "landscape"]}, "timeoutMs": timeout}),
            &["mode"],
        ),
        tool(
            "preview_set_appearance",
            false,
            "Set prefers-color-scheme for the chosen tab: dark, light, or system to clear it.",
            json!({"colorScheme": {"type": "string", "enum": ["system", "light", "dark"]}}),
            &["colorScheme"],
        ),
        tool(
            "preview_close",
            false,
            "Close a browser tab of this chat.",
            json!({}),
            &[],
        ),
    ]
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::Isolation;

    #[test]
    fn a_session_with_a_token_reaches_the_app_and_one_without_is_told_why() {
        let data = tempfile::Builder::new()
            .prefix("tb")
            .tempdir_in("/tmp")
            .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let off = call(&engine, Some(&chat), None, "preview_status", &json!({}));
        assert!(off.unwrap_err().contains("Agent browser access"));

        let bridge = crate::Bridge::listen(data.path()).unwrap();
        let calls = bridge.calls();
        let session = bridge.session(&chat);
        let link = Link {
            socket: session.socket.clone(),
            token: session.token.clone(),
            browser: true,
            devices: false,
        };
        let app = std::thread::spawn(move || {
            let call = calls.recv_blocking().unwrap();
            let said = format!("{} of {}", call.tool, call.chat);
            call.answer(Ok(vec![json!({"type": "text", "text": said})]));
        });
        let ok = call(
            &engine,
            Some(&chat),
            Some(&link),
            "preview_status",
            &json!({}),
        );
        assert_eq!(ok.unwrap()[0]["text"], format!("preview_status of {chat}"));
        app.join().unwrap();
        // A bad request never leaves the server.
        let bad = call(&engine, Some(&chat), Some(&link), "preview_act", &json!({}));
        assert!(bad.unwrap_err().contains("unknown action"));

        engine
            .store()
            .set_setting(&format!("chat_interaction:{chat}"), "plan")
            .unwrap();
        let act = json!({"action": "press", "key": "Enter"});
        let planning = call(&engine, Some(&chat), Some(&link), "preview_act", &act);
        assert!(planning.unwrap_err().contains("planning"));
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            assert!(is_browser_tool(name));
            let reads = tool["annotations"]["readOnlyHint"] == true;
            assert_eq!(
                reads,
                matches!(
                    name,
                    "preview_status" | "preview_snapshot" | "preview_wait_for"
                ),
                "{name}"
            );
        }
    }
}
