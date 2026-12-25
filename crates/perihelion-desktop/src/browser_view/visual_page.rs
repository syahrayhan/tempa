//! The web view of a published page (a visual reply): no origin, no lasting
//! storage, no way into Perihelion, and only the public network. Built for one page
//! and dropped with it.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::rc::Rc;

use async_channel::{Receiver, Sender};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization as _, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
};
use objc2_foundation::{NSArray, NSError, NSObjectNSKeyValueCoding as _, NSString, ns_string};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore, WKWebView};
use wry::{WebViewBuilderExtDarwin as _, WebViewExtMacOS as _};

use super::Picture;
use super::agent_native::{self, PanelGuard};
use perihelion_engine::{PageEvent, content_rules, page_event, public_proxy_port};

/// What a visual's web view reports.
#[derive(Debug)]
pub(crate) enum VisualMessage {
    Page(PageEvent),
    /// WebKit ended the page's process, as for one that uses too much memory.
    Crashed,
}

/// Runs before the page, in every frame: WebRTC reaches the network without
/// the proxy or the content rules.
const NO_RAW_SOCKETS: &str = "delete window.RTCPeerConnection; \
    delete window.webkitRTCPeerConnection; delete window.RTCDataChannel; \
    delete window.WebTransport;";

/// The builder of a visual's web view; [`harden`] it before loading anything.
pub(crate) fn builder(messages: Sender<VisualMessage>) -> wry::WebViewBuilder<'static> {
    let (posted, windows, crashed) = (messages.clone(), messages.clone(), messages);
    wry::WebViewBuilder::new()
        .with_incognito(true)
        .with_focused(false)
        .with_initialization_script_for_main_only(NO_RAW_SOCKETS, false)
        .with_ipc_handler(move |request| {
            if let Some(event) = page_event(request.body()) {
                let _ = posted.try_send(VisualMessage::Page(event));
            }
        })
        .with_navigation_handler(|url| is_own_address(&url))
        .with_new_window_req_handler(move |url, _| {
            let message = serde_json::json!({"kind": "link", "url": url}).to_string();
            if let Some(event) = page_event(&message) {
                let _ = windows.try_send(VisualMessage::Page(event));
            }
            wry::NewWindowResponse::Deny
        })
        .with_permission_handler(|_| wry::PermissionResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_on_web_content_process_terminate_handler(move || {
            let _ = crashed.try_send(VisualMessage::Crashed);
        })
}

/// Only what the page itself holds: nothing else is ever loaded in it.
fn is_own_address(url: &str) -> bool {
    ["about:", "data:", "blob:"]
        .iter()
        .any(|own| url.starts_with(own))
}

/// The web view and whether its page was ended.
struct Live {
    view: Retained<WKWebView>,
    ended: Cell<bool>,
}

impl Live {
    /// Ends the page's process. Releasing the web view is not enough: WebKit
    /// leaves a page stuck in script running until Perihelion quits.
    fn end(&self) {
        if self.ended.replace(true) {
            return;
        }
        let view = &*self.view;
        // SAFETY: WebKit calls without arguments, on the main thread (the web
        // view is not `Send`), each only if this version has it.
        unsafe {
            let kills: bool =
                msg_send![view, respondsToSelector: sel!(_killWebContentProcessAndResetState)];
            let closes: bool = msg_send![view, respondsToSelector: sel!(_close)];
            if kills {
                let _: () = msg_send![view, _killWebContentProcessAndResetState];
            } else if closes {
                let _: () = msg_send![view, _close];
            }
        }
    }
}

/// Holds what has to live as long as the web view. Dropping it ends the page.
pub(crate) struct Hardened {
    live: Rc<Live>,
    _panels: Retained<PanelGuard>,
}

impl Drop for Hardened {
    fn drop(&mut self) {
        self.live.end();
    }
}

/// Closes what the builder cannot: file panels, WebRTC and the network. Loads
/// `document` into the web view `holder` keeps once the content rules are in
/// place; `Err` means the page must not be loaded here at all.
pub(crate) fn harden<H: 'static>(
    holder: H,
    raw: fn(&H) -> &wry::WebView,
    dark: bool,
    document: String,
) -> Result<Hardened, &'static str> {
    const UNSAFE: &str = "This macOS version can't show the visual safely.";
    let mtm = MainThreadMarker::new().ok_or(UNSAFE)?;
    let page = raw(&holder);
    let webview = page.webview();
    // So that `prefers-color-scheme` follows Perihelion, not the system.
    // SAFETY: AppKit's own appearance names, on the main thread.
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    webview.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    let ignored = async_channel::bounded(1).0;
    let panels = agent_native::guard(page, Rc::new(Cell::new(false)), ignored).ok_or(UNSAFE)?;
    // SAFETY: WebKit calls on the main thread, where this runs.
    let proxied = unsafe {
        let configuration = webview.configuration();
        let preferences = configuration.preferences();
        let can: bool =
            msg_send![&*preferences, respondsToSelector: sel!(_setPeerConnectionEnabled:)];
        if can {
            let _: () = msg_send![&*preferences, _setPeerConnectionEnabled: false];
        } else {
            return Err(UNSAFE);
        }
        let store = configuration.websiteDataStore();
        let takes: bool = msg_send![&*store, respondsToSelector: sel!(setProxyConfigurations:)];
        match takes.then(public_proxy_port).flatten().and_then(proxy_to) {
            Some(proxy) => {
                let proxies = NSArray::from_retained_slice(&[proxy]);
                store.setValue_forKey(Some(&proxies), ns_string!("proxyConfigurations"));
                true
            }
            None => false,
        }
    };
    let live = Rc::new(Live {
        view: webview.clone().into_super(),
        ended: Cell::new(false),
    });
    let ended = live.clone();
    with_rules(mtm, proxied, move |list| {
        // Closed before the rules compiled: loading would start a new process.
        if ended.ended.get() {
            return;
        }
        let page = raw(&holder);
        // SAFETY: on the main thread, as every content rule callback is.
        unsafe { page.manager().addContentRuleList(&list) };
        if let Err(error) = page.load_html(&document) {
            log::warn!("loading a visual: {error}");
        }
    });
    Ok(Hardened {
        live,
        _panels: panels,
    })
}

/// Runs `then` with the compiled rules. A list that does not compile is never
/// replaced by none: the page then stays empty and times out.
fn with_rules(
    mtm: MainThreadMarker,
    proxied: bool,
    then: impl FnOnce(Retained<WKContentRuleList>) + 'static,
) {
    let identifier = if proxied {
        "perihelion-visual"
    } else {
        "perihelion-visual-offline"
    };
    // SAFETY: called on the main thread, which `mtm` proves.
    let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(mtm) }) else {
        return log::warn!("no content rule store");
    };
    let then = RefCell::new(Some(then));
    let done = RcBlock::new(move |list: *mut WKContentRuleList, error: *mut NSError| {
        // SAFETY: WebKit owns the list until the block returns.
        let list = unsafe { Retained::retain(list) };
        match (list.filter(|_| error.is_null()), then.borrow_mut().take()) {
            (Some(list), Some(then)) => then(list),
            _ => log::warn!("the visual content rules did not compile"),
        }
    });
    // SAFETY: the store copies the strings and keeps the block.
    unsafe {
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&NSString::from_str(identifier)),
            Some(&NSString::from_str(&content_rules(proxied))),
            Some(&done),
        );
    }
}

/// A SOCKS5 proxy setting for `port` on this machine. The functions came with
/// macOS 14, so they are looked up, not linked: Perihelion still starts on older.
fn proxy_to(port: u16) -> Option<Retained<NSObject>> {
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    let find = |name: &CStr| {
        // SAFETY: RTLD_DEFAULT (-2) and a terminated name.
        let symbol = unsafe { dlsym(-2_isize as *mut c_void, name.as_ptr()) };
        (!symbol.is_null()).then_some(symbol)
    };
    type Endpoint = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut AnyObject;
    type Socks = unsafe extern "C" fn(*mut AnyObject) -> *mut NSObject;
    // SAFETY: the signatures of Network.framework's C functions, which return
    // owned objects.
    unsafe {
        let endpoint: Endpoint =
            std::mem::transmute::<*mut c_void, Endpoint>(find(c"nw_endpoint_create_host")?);
        let socks: Socks =
            std::mem::transmute::<*mut c_void, Socks>(find(c"nw_proxy_config_create_socksv5")?);
        let port = std::ffi::CString::new(port.to_string()).ok()?;
        let endpoint = Retained::from_raw(endpoint(c"127.0.0.1".as_ptr(), port.as_ptr()))?;
        Retained::from_raw(socks(Retained::as_ptr(&endpoint).cast_mut()))
    }
}

/// The visible part of the page, `width` points wide.
pub(crate) fn snapshot(page: &wry::WebView, width: f64) -> Receiver<Option<Picture>> {
    let (reply, answer) = async_channel::bounded(1);
    super::automation::picture(page, width, reply);
    answer
}

/// Answers once the page's process has run a line of script, so a page stuck
/// in a loop never does.
pub(crate) fn ping(page: &wry::WebView) -> Receiver<()> {
    let (reply, answer) = async_channel::bounded(1);
    let _ = page.evaluate_script_with_callback("1", move |_| {
        let _ = reply.try_send(());
    });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_navigates_nowhere_but_within_itself() {
        for own in ["about:blank", "about:srcdoc", "data:text/html,x", "blob:x"] {
            assert!(is_own_address(own), "{own}");
        }
        for other in [
            "https://example.com/",
            "http://127.0.0.1/",
            "file:///etc/hosts",
            "javascript:1",
            "perihelion://x",
        ] {
            assert!(!is_own_address(other), "{other}");
        }
    }

    /// Without it the page has no network at all, on a macOS that should.
    #[test]
    fn this_macos_takes_a_socks_proxy() {
        assert!(proxy_to(1).is_some());
    }
}
