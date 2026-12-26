//! Cookies really stored by WebKit. It answers over the main thread's run loop, which the test
//! runner's threads do not have, so this runs as a program of its own.

#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../src/browser_view/data_store.rs"]
mod data_store;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use objc2::MainThreadMarker;
    use objc2::rc::autoreleasepool;
    use objc2_foundation::{NSDate, NSRunLoop};
    use perihelion_engine::ImportedCookie;

    fn run_loop_for(time: Duration) {
        autoreleasepool(|_| {
            NSRunLoop::currentRunLoop()
                .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(time.as_secs_f64()));
        });
    }

    fn wait<T>(answer: &Receiver<T>) -> T {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(answer) = answer.try_recv() {
                return answer;
            }
            assert!(Instant::now() < end, "WebKit did not answer");
            run_loop_for(Duration::from_millis(10));
        }
    }

    let mtm = MainThreadMarker::new().expect("main thread");
    // A profile of this run's own, made of made-up cookies only.
    let profile = format!(
        "test-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    );
    if autoreleasepool(|_| data_store::kept_store(&profile, mtm)).is_none() {
        println!("cookie_store: skipped, separate stores need macOS 14");
        return;
    }
    let cookies: Vec<ImportedCookie> = (0..50)
        .map(|number| ImportedCookie {
            name: format!("made-up-{number}"),
            value: "v".into(),
            domain: "example.invalid".into(),
            path: "/".into(),
            expires: Some(4_000_000_000),
            ..Default::default()
        })
        .collect();

    let (done, written) = channel();
    let sent = autoreleasepool(|_| {
        data_store::set_cookies(&profile, &cookies, mtm, move |written| {
            let _ = done.send(written);
        })
    });
    assert!(sent);
    let written = wait(&written);
    assert_eq!(
        (written.stored, written.sent, written.refused),
        (50, 50, 0),
        "stored, sent, refused"
    );
    // A new handle finds them at once after `hold` in the store's module has let the store go.
    // Without `hold` that takes 2 to 14 seconds, or never happens.
    run_loop_for(Duration::from_secs(6));
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        run_loop_for(Duration::from_millis(500));
        let (done, held) = channel();
        let asked = autoreleasepool(|_| {
            data_store::read_cookies(&profile, mtm, move |keys| {
                let _ = done.send(keys);
            })
        });
        assert!(asked);
        let held = wait(&held).len();
        if held == 50 {
            break;
        }
        assert!(Instant::now() < end, "a second handle sees {held} of 50");
    }

    let (done, cleared) = channel();
    autoreleasepool(|_| {
        data_store::clear(&profile, mtm, move || {
            let _ = done.send(());
        })
    });
    wait(&cleared);
    // WebKit lets the store go a moment after its last handle does.
    let mut failure = None;
    for _ in 0..20 {
        run_loop_for(Duration::from_millis(500));
        let (done, forgotten) = channel();
        autoreleasepool(|_| {
            data_store::forget(&profile, mtm, move |error| {
                let _ = done.send(error);
            })
        });
        failure = wait(&forgotten);
        if failure.is_none() {
            break;
        }
    }
    assert_eq!(failure, None, "the test's store is still there");
    println!("cookie_store: 50 of 50 written, read back and removed");
}
