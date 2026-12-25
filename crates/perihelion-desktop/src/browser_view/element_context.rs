//! Explicit, structural-only picking in Perihelion's own loopback preview.
#![cfg(any(target_os = "macos", test))]

use url::{Host, Url};

#[cfg(target_os = "macos")]
mod picker;
#[cfg(target_os = "macos")]
pub(super) use picker::ElementPick;

const MAX_RESULT_BYTES: usize = 640;
const MAX_DEPTH: usize = 16;
const MAX_POSITION: u64 = 1_024;
const TAGS: &str = "a article aside audio b blockquote br button canvas caption circle code dd details dialog div dl dt em figcaption figure footer form g h1 h2 h3 h4 h5 h6 header hr html i img label legend li main mark menu nav ol p path picture pre section small span strong summary svg table tbody td template th thead time tr ul video body";

/// A real HTTP(S) loopback origin, not a private-network host, user-supplied
/// alias, protocol with an inherited origin, or host that merely starts 127.
pub(crate) fn origin(address: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let local = match url.host()? {
        Host::Domain(host) => host == "localhost",
        Host::Ipv4(addr) => addr.is_loopback(),
        Host::Ipv6(addr) => addr.is_loopback(),
    };
    local.then(|| url.origin().ascii_serialization())
}

fn describe(json: &str) -> Option<String> {
    if json.len() > MAX_RESULT_BYTES {
        return None;
    }
    let parts = serde_json::from_str::<Vec<(String, u64)>>(json).ok()?;
    if parts.is_empty() || parts.len() > MAX_DEPTH {
        return None;
    }
    let mut selector = String::new();
    let anchored = parts.first().is_some_and(|(tag, _)| tag == "html");
    for (tag, index) in parts {
        if (tag != "*" && !TAGS.split_ascii_whitespace().any(|known| known == tag))
            || !(1..=MAX_POSITION).contains(&index)
        {
            return None;
        }
        if !selector.is_empty() {
            selector.push_str(" > ");
        }
        let tag = if tag == "html" && selector.is_empty() {
            ":root"
        } else {
            &tag
        };
        selector.push_str(&format!("{tag}:nth-child({index})"));
    }
    let kind = if anchored {
        "CSS selector"
    } else {
        "CSS selector suffix (ancestors omitted)"
    };
    Some(format!("Local preview element. {kind}: `{selector}`"))
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use block2::RcBlock;
    use objc2::{MainThreadMarker, runtime::AnyObject};
    use objc2_foundation::{NSDictionary, NSError, NSString};
    use objc2_web_kit::WKContentWorld;
    use wry::WebViewExtMacOS as _;

    const SCRIPT: &str = include_str!("pick_element.js");

    fn run(
        page: &wry::WebView,
        origin: &str,
        request: u64,
        cancel: bool,
        result: impl Fn(Option<String>) + 'static,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let actual_origin = page.url().ok().and_then(|address| super::origin(&address));
        if actual_origin.as_deref() != Some(origin) {
            return false;
        }
        let completion = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            // WebKit owns these callback arguments until the block returns.
            let text = (!value.is_null() && error.is_null())
                .then(|| unsafe { &*value })
                .and_then(AnyObject::downcast_ref::<NSString>)
                .filter(|s| s.length() <= MAX_RESULT_BYTES)
                .and_then(|text| describe(&text.to_string()));
            result(text);
        });
        let values = [
            NSString::from_str(origin),
            NSString::from_str(&request.to_string()),
            NSString::from_str(if cancel { "cancel" } else { "pick" }),
            NSString::from_str(TAGS),
            NSString::from_str(&MAX_DEPTH.to_string()),
            NSString::from_str(&MAX_POSITION.to_string()),
        ];
        let keys = [
            "origin",
            "request",
            "operation",
            "tags",
            "maxDepth",
            "maxPosition",
        ]
        .map(NSString::from_str);
        let arguments = NSDictionary::<NSString, AnyObject>::from_slices(
            &keys.each_ref().map(|key| -> &NSString { key }),
            &values.each_ref().map(|value| -> &AnyObject { value }),
        );

        // The app requires macOS 13+. The arguments are supported NSString
        // values and nil frame runs in the main document only. The client
        // world keeps JS globals separate from page scripts and from the
        // browser's untrusted console IPC.
        unsafe {
            let world = WKContentWorld::defaultClientWorld(mtm);
            page.webview()
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(SCRIPT),
                    Some(&arguments),
                    None,
                    &world,
                    Some(&completion),
                );
        }
        true
    }

    pub(in crate::browser_view) fn current_page(page: &wry::WebView) -> Option<Url> {
        MainThreadMarker::new()?;
        // WKWebView is a main-thread object. Do not read an old URL while
        // the browser reports a new navigation as provisional.
        if unsafe { page.webview().isLoading() } {
            return None;
        }
        Url::parse(&page.url().ok()?).ok()
    }

    pub(in crate::browser_view) fn pick(
        page: &wry::WebView,
        origin: &str,
        request: u64,
        result: impl Fn(Option<String>) + 'static,
    ) -> bool {
        run(page, origin, request, false, result)
    }

    pub(in crate::browser_view) fn cancel(page: &wry::WebView, origin: &str, request: u64) {
        run(page, origin, request, true, |_| {});
    }
}

#[cfg(target_os = "macos")]
use macos::{cancel, current_page, pick};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_http_origins_are_eligible() {
        for (input, expected) in [
            (
                "http://LOCALHOST:4000/a?token=secret",
                "http://localhost:4000",
            ),
            ("http://127.0.0.2/a", "http://127.0.0.2"),
            ("https://[::1]/a", "https://[::1]"),
        ] {
            assert_eq!(origin(input).as_deref(), Some(expected));
        }
        for input in [
            "http://127.0.0.1.evil.test",
            "http://localhost@evil.test",
            "http://user:token@localhost",
            "http://192.168.0.2",
            "https://example.test",
            "file:///etc/passwd",
            "blob:http://localhost/test",
        ] {
            assert!(origin(input).is_none(), "{input}");
        }
    }

    #[test]
    fn only_bounded_structural_fields_are_released() {
        assert_eq!(
            describe(r#"[["html",1],["body",2],["*",1],["button",4]]"#).unwrap(),
            "Local preview element. CSS selector: `:root:nth-child(1) > body:nth-child(2) > *:nth-child(1) > button:nth-child(4)`",
        );
        assert!(
            describe(r#"[["div",1]]"#)
                .unwrap()
                .contains("selector suffix")
        );
        for invalid in [
            r#"[["input",1]]"#,
            r#"[["button>[value=SECRET]",2]]"#,
            r#"[["button",1,"private style"]]"#,
            r#"[["button",1025]]"#,
            r#"[["button",0]]"#,
            r#"{"text":"secret","url":"https://example.test"}"#,
            "[]",
        ] {
            assert!(describe(invalid).is_none(), "{invalid}");
        }
        let too_deep = serde_json::to_string(&vec![("div", 1); MAX_DEPTH + 1]).unwrap();
        assert!(describe(&too_deep).is_none());
        assert!(describe(&" ".repeat(MAX_RESULT_BYTES + 1)).is_none());
    }
}
