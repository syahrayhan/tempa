//! The browser pane's shortcuts. A page that has the keyboard reports them
//! itself, since GPUI does not see its key events.

use gpui_kit::{App, Context, Div, InteractiveElement as _, Stateful, Window, actions};

use perihelion_engine::step_zoom;

use super::BrowserView;

// Their keys are in the shortcut list.
actions!(
    perihelion_browser,
    [
        FindInPage,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        ReloadPage,
        FocusAddress
    ]
);

/// Key context of the whole pane.
pub(super) const KEY_CONTEXT: &str = "PerihelionBrowser";

/// Tells the pane about its shortcuts when the page did not use them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const KEY_HOOK: &str = r#"(() => {
  if (window.__perihelionKeys) return;
  window.__perihelionKeys = true;
  window.addEventListener("keydown", (event) => {
    if (!event.isTrusted || event.defaultPrevented) return;
    if (!event.metaKey || event.ctrlKey || event.altKey) return;
    const key = {
      f: "find",
      r: "reload",
      l: "address",
      "=": "zoom-in",
      "+": "zoom-in",
      "-": "zoom-out",
      "0": "zoom-reset",
    }[event.key.toLowerCase()];
    if (!key) return;
    event.preventDefault();
    try { window.ipc.postMessage(JSON.stringify({ kind: "key", text: key })); } catch (_) {}
  });
})();"#;

/// A shortcut the page passed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageKey {
    Find,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    Reload,
    Address,
}

/// The shortcut an IPC message carries, if it is one. A page, or a frame in it,
/// can post these without any key press, and one of them moves the keyboard, so
/// the pane acts on them only through [`BrowserView::page_shortcut`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn page_key(body: &str) -> Option<PageKey> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value.get("kind")?.as_str()? != "key" {
        return None;
    }
    match value.get("text")?.as_str()? {
        "find" => Some(PageKey::Find),
        "zoom-in" => Some(PageKey::ZoomIn),
        "zoom-out" => Some(PageKey::ZoomOut),
        "zoom-reset" => Some(PageKey::ResetZoom),
        "reload" => Some(PageKey::Reload),
        "address" => Some(PageKey::Address),
        _ => None,
    }
}

impl BrowserView {
    /// A shortcut from page IPC, dropped unless the page holds the keyboard:
    /// otherwise a page could take it from the composer or a terminal.
    pub(super) fn page_shortcut(
        &mut self,
        key: PageKey,
        page_has_keyboard: bool,
        cx: &mut Context<Self>,
    ) {
        if page_has_keyboard {
            self.page_key(key, cx);
        }
    }

    /// Whether the native page, or a view inside it, is first responder.
    #[cfg(target_os = "macos")]
    pub(super) fn page_has_keyboard(&self, cx: &App) -> bool {
        use objc2_app_kit::NSView;
        use wry::WebViewExtMacOS as _;
        let Some(page) = &self.page else { return false };
        let page = page.read(cx).raw().webview();
        page.window()
            .and_then(|window| window.firstResponder())
            .is_some_and(|responder| {
                responder
                    .downcast_ref::<NSView>()
                    .is_some_and(|view| view.isDescendantOf(&page))
            })
    }

    /// Pages report no shortcuts elsewhere.
    #[cfg(not(target_os = "macos"))]
    pub(super) fn page_has_keyboard(&self, _: &App) -> bool {
        false
    }

    pub(super) fn page_key(&mut self, key: PageKey, cx: &mut Context<Self>) {
        match key {
            PageKey::Find => self.pending_find = true,
            PageKey::ZoomIn => self.set_zoom(step_zoom(self.zoom, true), cx),
            PageKey::ZoomOut => self.set_zoom(step_zoom(self.zoom, false), cx),
            PageKey::ResetZoom => self.set_zoom(100, cx),
            PageKey::Reload => self.reload(cx),
            PageKey::Address => {
                self.pending_focus_address = true;
                cx.notify();
            }
        }
    }

    /// Opens find on the page, as its shortcut does.
    pub(crate) fn request_find(&mut self, cx: &mut Context<Self>) {
        self.pending_find = true;
        cx.notify();
    }

    pub(super) fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The page holds the keyboard when the shortcut was pressed in it.
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            let _ = page.read(cx).raw().focus_parent();
        }
        self.address.update(cx, |input, cx| input.focus(window, cx));
        window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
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
        .on_action(cx.listener(|this, _: &ReloadPage, _, cx| this.reload(cx)))
        .on_action(cx.listener(|this, _: &FocusAddress, window, cx| this.focus_address(window, cx)))
        .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.page_key(PageKey::ZoomIn, cx)))
        .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.page_key(PageKey::ZoomOut, cx)))
        .on_action(cx.listener(|this, _: &ResetZoom, _, cx| this.page_key(PageKey::ResetZoom, cx)))
    }
}

#[cfg(test)]
mod tests {
    // Not a glob: it would bring in the Kit's `test` macro.
    use super::{BrowserView, PageKey, page_key};
    use crate::browser_view::PageMessage;

    #[test]
    fn page_shortcuts_are_a_fixed_set() {
        assert_eq!(
            page_key(r#"{"kind":"key","text":"find"}"#),
            Some(PageKey::Find)
        );
        assert_eq!(page_key(r#"{"kind":"key","text":"quit"}"#), None);
        assert_eq!(page_key(r#"{"kind":"console","text":"find"}"#), None);
    }

    #[gpui_kit::test]
    fn a_page_message_does_not_take_the_keyboard_from_another_input(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::component::input::InputState;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, Focusable as _, base::Root, px, size};

        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(400.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            let other = app.new(|cx| InputState::new(window, cx));
            owner = Some((view.clone(), other));
            Root::new(view, window, app)
        });
        let (view, other) = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            other.update(app, |input, cx| input.focus(window, cx));
            // No native page holds the keyboard, as when the user types elsewhere.
            view.update(app, |view, cx| {
                view.on_message(PageMessage::Shortcut(PageKey::Find), cx);
                view.on_message(PageMessage::Shortcut(PageKey::ZoomIn), cx);
                assert!(!view.pending_find);
                assert_eq!(view.zoom, 100);
            });
            window.render_frame(app);
            assert!(other.read(app).focus_handle(app).is_focused(window));
            // With the keyboard in the page, the same message is acted on.
            view.update(app, |view, cx| {
                view.page_shortcut(PageKey::Find, true, cx);
                assert!(view.pending_find);
            });
        })
        .unwrap();
    }
}
