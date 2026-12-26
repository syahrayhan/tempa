//! The recording's page script, run by WebKit in a web view of no window. Like `cookie_store`, a
//! program of its own: WebKit answers over the main thread's run loop.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_foundation::{NSDate, NSError, NSRect, NSRunLoop, NSString, NSURL};
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration};

    const SCRIPT: &str = include_str!("../src/browser_view/record.js");
    const PAGE: &str = r#"<body>
        <input id="text"><input id="pass" type="password">
        <div id="box" tabindex="0"></div><div id="host"></div>
        <iframe id="frame" srcdoc="<p>first</p>"></iframe>
        <script>
          const root = document.getElementById("host").attachShadow({ mode: "closed" });
          root.innerHTML = '<input type="password">';
          window.hidden_field = root.firstChild;
        </script>"#;

    fn run_loop_for(time: Duration) {
        autoreleasepool(|_| {
            NSRunLoop::currentRunLoop()
                .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(time.as_secs_f64()));
        });
    }

    fn js(page: &WKWebView, code: &str) -> String {
        let (done, answer) = channel();
        let done = block2::RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            // SAFETY: WebKit passes nil or valid objects.
            let (value, error) = unsafe { (value.as_ref(), error.as_ref()) };
            let text = value
                .and_then(|value| value.downcast_ref::<NSString>())
                .map(ToString::to_string);
            let failed = error.map(|error| format!("{error:?}"));
            let _ = done.send((text, failed));
        });
        // SAFETY: on the main thread; WebKit copies the block.
        unsafe {
            page.evaluateJavaScript_completionHandler(&NSString::from_str(code), Some(&done));
        }
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok((value, failed)) = answer.try_recv() {
                assert_eq!(failed, None, "{code}");
                return value.unwrap_or_default();
            }
            assert!(Instant::now() < end, "WebKit did not answer");
            run_loop_for(Duration::from_millis(10));
        }
    }

    /// What the key badge shows after `a` is pressed with `focus` focused.
    fn key_drawn(page: &WKWebView, focus: &str) -> String {
        js(
            page,
            &format!(
                r#"(() => {{
                    perihelionBadge()?.remove();
                    const field = {focus};
                    field.focus();
                    field.dispatchEvent(new KeyboardEvent("keydown",
                        {{ key: "a", bubbles: true, composed: true }}));
                    return perihelionBadge()?.textContent ?? "";
                }})()"#
            ),
        )
    }

    let mtm = MainThreadMarker::new().expect("main thread");
    // SAFETY: WebKit objects made and used on the main thread.
    let page: Retained<WKWebView> = unsafe {
        let mut frame = NSRect::default();
        frame.size.width = 600.;
        frame.size.height = 400.;
        let page = WKWebView::initWithFrame_configuration(
            WKWebView::alloc(mtm),
            frame,
            &WKWebViewConfiguration::new(mtm),
        );
        page.loadHTMLString_baseURL(
            &NSString::from_str(PAGE),
            NSURL::URLWithString(&NSString::from_str("https://example.invalid/")).as_deref(),
        );
        page
    };
    run_loop_for(Duration::from_secs(1));
    js(
        &page,
        &format!(
            r##"(() => {{ const op = "start", keys = "1", mouse = "0", color = "#3366cc";
{SCRIPT}
            }})()"##
        ),
    );
    js(
        &page,
        r#"window.perihelionBadge = () => [...document.querySelectorAll("div[popover]")]
            .find((div) => div.textContent); """#,
    );

    assert_eq!(key_drawn(&page, r#"document.getElementById("text")"#), "A");
    assert_eq!(key_drawn(&page, r#"document.getElementById("pass")"#), "");
    assert_eq!(key_drawn(&page, "window.hidden_field"), "", "closed root");
    assert_eq!(key_drawn(&page, r#"document.getElementById("box")"#), "");

    // The frame goes to another document of its own, which the parent's tree does not show.
    js(
        &page,
        r#"const next = new Blob(['<input type="password" value="made-up">'],
            { type: "text/html" });
        document.getElementById("frame").contentWindow.location.href = URL.createObjectURL(next);
        """#,
    );
    run_loop_for(Duration::from_secs(1));
    assert_eq!(
        js(
            &page,
            r#"document.getElementById("frame").contentDocument.querySelector("input")
                ?.style.webkitTextFillColor ?? "no field""#,
        ),
        "transparent"
    );
    println!("record_script: keys and a navigated frame are covered");
}
