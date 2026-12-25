//! What an agent's tab needs from WebKit that wry does not offer: no file panel
//! while the agent drives, and word of the user's own input that no page can send.

use std::cell::Cell;
use std::rc::Rc;

use async_channel::Sender;
use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_foundation::{NSArray, NSString, NSURL};
use objc2_web_kit::{
    WKContentWorld, WKFrameInfo, WKOpenPanelParameters, WKScriptMessage, WKScriptMessageHandler,
    WKUIDelegate, WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
};
use wry::WebViewExtMacOS as _;

use super::PageMessage;

const HANDLER: &str = "perihelionInput";
/// Events a script makes are not trusted, so the agent's actions do not count.
/// Also remembers password fields in `perihelionSecrets` and what they held in
/// `perihelionValues` as `automation.js` does, since a page can reveal one before
/// that script first looks. Both run in the
/// client world, out of the reach of the page's scripts.
const WATCH: &str = r#"(() => {
  let last = 0;
  const tell = (event) => {
    if (!event.isTrusted || Date.now() - last < 200) return;
    last = Date.now();
    window.webkit.messageHandlers.perihelionInput.postMessage("");
  };
  for (const type of ["pointerdown", "keydown", "wheel"]) {
    window.addEventListener(type, tell, { capture: true, passive: true });
  }
  const known = new WeakSet();
  const values = new Map();
  Object.defineProperty(globalThis, "perihelionSecrets", { value: known, configurable: true });
  Object.defineProperty(globalThis, "perihelionValues", { value: values, configurable: true });
  const note = (event) => {
    const field = event.composedPath()[0];
    // Once a password field, always one: "Show password" turns it into text.
    if (!(field instanceof HTMLInputElement) || (field.type !== "password" && !known.has(field))) return;
    known.add(field);
    const { value } = field;
    if (value.length >= 20 || (value.length >= 8 && /\d/.test(value))) values.set(field, value);
  };
  for (const type of ["focusin", "input"]) {
    window.addEventListener(type, note, { capture: true, passive: true });
  }
})();"#;

pub(super) struct PanelIvars {
    /// wry's delegate, which still answers everything else.
    wry: Retained<ProtocolObject<dyn WKUIDelegate>>,
    /// The user took control, so file panels open as in their own tabs.
    taken: Rc<Cell<bool>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PanelIvars]
    pub(super) struct PanelGuard;

    unsafe impl NSObjectProtocol for PanelGuard {}

    impl PanelGuard {
        #[unsafe(method(respondsToSelector:))]
        fn responds(&self, selector: Sel) -> bool {
            Self::class().responds_to(selector) || self.ivars().wry.respondsToSelector(selector)
        }

        #[unsafe(method(forwardingTargetForSelector:))]
        fn forward_to(&self, _selector: Sel) -> *const AnyObject {
            let wry: &AnyObject = self.ivars().wry.as_ref();
            wry
        }
    }

    unsafe impl WKUIDelegate for PanelGuard {
        // wry runs the panel modally on the main thread, which stops the app.
        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn open_panel(
            &self,
            webview: &WKWebView,
            parameters: &WKOpenPanelParameters,
            frame: &WKFrameInfo,
            handler: &Block<dyn Fn(*const NSArray<NSURL>)>,
        ) {
            if !self.ivars().taken.get() {
                handler.call((std::ptr::null(),));
                return;
            }
            // SAFETY: the same selector and arguments WebKit gave this method.
            unsafe {
                let _: () = msg_send![
                    &*self.ivars().wry,
                    webView: webview,
                    runOpenPanelWithParameters: parameters,
                    initiatedByFrame: frame,
                    completionHandler: handler
                ];
            }
        }
    }
);

pub(super) struct InputIvars {
    messages: Sender<PageMessage>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = InputIvars]
    struct InputWatch;

    unsafe impl NSObjectProtocol for InputWatch {}

    unsafe impl WKScriptMessageHandler for InputWatch {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn received(&self, _: &WKUserContentController, _: &WKScriptMessage) {
            let _ = self.ivars().messages.try_send(PageMessage::Human);
        }
    }
);

/// Puts both on `page`, before it loads anything. The returned guard has to
/// live as long as the page, which holds it weakly.
pub(super) fn guard(
    page: &wry::WebView,
    taken: Rc<Cell<bool>>,
    messages: Sender<PageMessage>,
) -> Option<Retained<PanelGuard>> {
    let mtm = MainThreadMarker::new()?;
    let webview = page.webview();
    // SAFETY: WebKit calls on the main thread, where this runs.
    unsafe {
        let world = WKContentWorld::defaultClientWorld(mtm);
        let watch = mtm.alloc::<InputWatch>().set_ivars(InputIvars { messages });
        let watch: Retained<InputWatch> = msg_send![super(watch), init];
        let content = page.manager();
        content.addScriptMessageHandler_contentWorld_name(
            ProtocolObject::from_ref(&*watch),
            &world,
            &NSString::from_str(HANDLER),
        );
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
            mtm.alloc::<WKUserScript>(),
            &NSString::from_str(WATCH),
            WKUserScriptInjectionTime::AtDocumentStart,
            false,
            &world,
        );
        content.addUserScript(&script);

        let wry = webview.UIDelegate()?;
        let guard = mtm
            .alloc::<PanelGuard>()
            .set_ivars(PanelIvars { wry, taken });
        let guard: Retained<PanelGuard> = msg_send![super(guard), init];
        webview.setUIDelegate(Some(ProtocolObject::from_ref(&*guard)));
        Some(guard)
    }
}
