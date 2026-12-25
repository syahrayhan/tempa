//! Runs Perihelion's own scripts in the page's isolated client world, so page
//! scripts can neither see their state nor replace what they call.

use block2::RcBlock;
use objc2::{MainThreadMarker, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSError, NSString};
use objc2_web_kit::WKContentWorld;
use wry::WebViewExtMacOS as _;

/// Longest string a script may hand back.
const MAX_RESULT: usize = 4_096;

/// Runs `script`, a function body, in the main document. `args` become its
/// named arguments and `result` receives the string it returns, or `None` when
/// it failed. Returns false when the script could not be started.
pub(super) fn call(
    page: &wry::WebView,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    call_in(page, false, MAX_RESULT, script, args, result)
}

/// [`call`] with a longest result, and in the page's own world when
/// `page_world`, where its scripts' variables are.
pub(super) fn call_in(
    page: &wry::WebView,
    page_world: bool,
    max: usize,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let completion = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        // WebKit owns these callback arguments until the block returns.
        let text = (!value.is_null() && error.is_null())
            .then(|| unsafe { &*value })
            .and_then(AnyObject::downcast_ref::<NSString>)
            .filter(|text| text.length() <= max)
            .map(NSString::to_string);
        result(text);
    });
    let keys: Vec<_> = args
        .iter()
        .map(|(key, _)| NSString::from_str(key))
        .collect();
    let values: Vec<_> = args
        .iter()
        .map(|(_, value)| NSString::from_str(value))
        .collect();
    let arguments = NSDictionary::<NSString, AnyObject>::from_slices(
        &keys
            .iter()
            .map(|key| -> &NSString { key })
            .collect::<Vec<_>>(),
        &values
            .iter()
            .map(|value| -> &AnyObject { value })
            .collect::<Vec<_>>(),
    );
    // The arguments are NSString values, never source text, and a nil frame
    // runs in the main document only.
    unsafe {
        let world = if page_world {
            WKContentWorld::pageWorld(mtm)
        } else {
            WKContentWorld::defaultClientWorld(mtm)
        };
        page.webview()
            .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(script),
                Some(&arguments),
                None,
                &world,
                Some(&completion),
            );
    }
    true
}
