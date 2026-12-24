//! The browser pane's shortcuts. A page that has the keyboard reports them
//! itself, since GPUI does not see its key events.

use gpui_kit::{App, Context, Div, Global, InteractiveElement as _, KeyBinding, Stateful, actions};

use super::BrowserView;

actions!(tempa_browser, [FindInPage]);

/// Key context of the whole pane.
pub(super) const KEY_CONTEXT: &str = "TempaBrowser";

/// Tells the pane about its shortcuts when the page did not use them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const KEY_HOOK: &str = r#"(() => {
  if (window.__tempaKeys) return;
  window.__tempaKeys = true;
  window.addEventListener("keydown", (event) => {
    if (!event.isTrusted || event.defaultPrevented) return;
    if (!event.metaKey || event.ctrlKey || event.altKey) return;
    const key = { f: "find" }[event.key.toLowerCase()];
    if (!key) return;
    event.preventDefault();
    try { window.ipc.postMessage(JSON.stringify({ kind: "key", text: key })); } catch (_) {}
  });
})();"#;

/// A shortcut the page passed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageKey {
    Find,
}

/// The shortcut an IPC message carries, if it is one. A page can send these
/// itself, so they only ever change the pane's own view of it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn page_key(body: &str) -> Option<PageKey> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value.get("kind")?.as_str()? != "key" {
        return None;
    }
    match value.get("text")?.as_str()? {
        "find" => Some(PageKey::Find),
        _ => None,
    }
}

struct BindingsInstalled;

impl Global for BindingsInstalled {}

pub(super) fn install_bindings(cx: &mut App) {
    if cx.has_global::<BindingsInstalled>() {
        return;
    }
    cx.set_global(BindingsInstalled);
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", FindInPage, Some(KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", FindInPage, Some(KEY_CONTEXT)),
    ]);
}

impl BrowserView {
    pub(super) fn page_key(&mut self, key: PageKey, _: &mut Context<Self>) {
        match key {
            PageKey::Find => self.pending_find = true,
        }
    }

    pub(super) fn pane_actions(
        &self,
        pane: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        pane.on_action(cx.listener(|this, _: &FindInPage, _, cx| {
            this.pending_find = true;
            cx.notify();
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_shortcuts_are_a_fixed_set() {
        assert_eq!(
            page_key(r#"{"kind":"key","text":"find"}"#),
            Some(PageKey::Find)
        );
        assert_eq!(page_key(r#"{"kind":"key","text":"quit"}"#), None);
        assert_eq!(page_key(r#"{"kind":"console","text":"find"}"#), None);
    }
}
