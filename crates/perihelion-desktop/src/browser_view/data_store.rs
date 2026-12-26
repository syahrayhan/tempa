//! A browser profile's cookies and storage, in WebKit's own store for it. Depends on
//! nothing else in this crate.

use std::cell::Cell;
use std::collections::HashSet;
use std::ptr::NonNull;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_foundation::{
    NSArray, NSDate, NSDictionary, NSError, NSHTTPCookie, NSHTTPCookieDomain, NSHTTPCookieExpires,
    NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieSecure, NSHTTPCookieValue,
    NSOperatingSystemVersion, NSProcessInfo, NSString, NSUUID, ns_string,
};
use objc2_web_kit::{WKHTTPCookieStore, WKWebsiteDataStore};
use perihelion_engine::{DEFAULT_PROFILE, ImportedCookie, profile_store_id};
use wry::WebViewBuilderExtDarwin as _;

/// Separate stores for named profiles came with macOS 14.
fn separate_stores() -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
        majorVersion: 14,
        minorVersion: 0,
        patchVersion: 0,
    })
}

/// Makes `builder`'s page use `profile`'s data. A profile without a store of its own (Incognito,
/// or any named one before macOS 14) keeps nothing: it never falls back to another's data.
pub(crate) fn in_profile<'a>(
    builder: wry::WebViewBuilder<'a>,
    profile: &str,
) -> wry::WebViewBuilder<'a> {
    if profile == DEFAULT_PROFILE {
        return builder;
    }
    match profile_store_id(profile).filter(|_| separate_stores()) {
        Some(id) => builder.with_data_store_identifier(id),
        None => builder.with_incognito(true),
    }
}

/// The store kept on disk for `profile`, if it has one.
pub(crate) fn kept_store(
    profile: &str,
    mtm: MainThreadMarker,
) -> Option<Retained<WKWebsiteDataStore>> {
    // SAFETY: WebKit class methods, on the main thread as `mtm` shows.
    unsafe {
        if profile == DEFAULT_PROFILE {
            return Some(WKWebsiteDataStore::defaultDataStore(mtm));
        }
        let id = profile_store_id(profile).filter(|_| separate_stores())?;
        Some(WKWebsiteDataStore::dataStoreForIdentifier(
            &NSUUID::from_bytes(id),
            mtm,
        ))
    }
}

/// Deletes `profile`'s cookies, cache and storage, then calls `done`. A profile that keeps
/// nothing has nothing to delete.
pub(crate) fn clear(profile: &str, mtm: MainThreadMarker, done: impl Fn() + 'static) {
    let Some(store) = kept_store(profile, mtm) else {
        return done();
    };
    // WebKit drops what is asked of a store nobody holds, so the block holds it.
    let held = store.clone();
    let done = block2::RcBlock::new(move || {
        let _held = &held;
        done();
    });
    // SAFETY: on the main thread; WebKit copies the block and calls it once.
    unsafe {
        store.removeDataOfTypes_modifiedSince_completionHandler(
            &WKWebsiteDataStore::allWebsiteDataTypes(mtm),
            &NSDate::dateWithTimeIntervalSince1970(0.),
            &done,
        );
    }
}

/// Removes a removed profile's empty store and calls `done` with why it could not. WebKit
/// refuses while a page still uses it, so call this after its pages are gone; the data is
/// already deleted by [`clear`].
pub(crate) fn forget(
    profile: &str,
    mtm: MainThreadMarker,
    done: impl Fn(Option<String>) + 'static,
) {
    let Some(id) = profile_store_id(profile).filter(|_| separate_stores()) else {
        return done(None);
    };
    let done = block2::RcBlock::new(move |error: *mut NSError| {
        // SAFETY: WebKit passes nil or a valid error.
        let error = unsafe { error.as_ref() };
        done(error.map(|error| error.localizedDescription().to_string()));
    });
    // SAFETY: on the main thread; WebKit copies the block.
    unsafe {
        WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(
            &NSUUID::from_bytes(id),
            &done,
            mtm,
        );
    }
}

/// `cookie` as the system holds one. A domain without a leading dot stays on its host.
fn system_cookie(cookie: &ImportedCookie) -> Option<Retained<NSHTTPCookie>> {
    let text = |value: &str| Retained::into_super(NSString::from_str(value));
    let mut keys: Vec<&NSString> = Vec::new();
    let mut values: Vec<Retained<objc2::runtime::NSObject>> = Vec::new();
    let mut set = |key: &'static NSString, value| {
        keys.push(key);
        values.push(value);
    };
    // SAFETY: the keys are Foundation's constant strings.
    unsafe {
        set(NSHTTPCookieName, text(&cookie.name));
        set(NSHTTPCookieValue, text(&cookie.value));
        set(NSHTTPCookieDomain, text(&cookie.domain));
        set(NSHTTPCookiePath, text(&cookie.path));
        if cookie.secure {
            set(NSHTTPCookieSecure, text("TRUE"));
        }
        if let Some(expires) = cookie.expires {
            let date = NSDate::dateWithTimeIntervalSince1970(expires as f64);
            set(NSHTTPCookieExpires, Retained::into_super(date));
        }
    }
    // Foundation names no key for these two.
    if cookie.http_only {
        set(ns_string!("HttpOnly"), text("TRUE"));
    }
    if let Some(same_site) = cookie.same_site {
        set(ns_string!("SameSite"), text(&same_site.to_lowercase()));
    }
    let values: Vec<&AnyObject> = values.iter().map(|value| &**value as &AnyObject).collect();
    let properties = NSDictionary::from_slices(&keys, &values);
    // SAFETY: the dictionary holds the value types each key takes.
    unsafe { msg_send![objc2::class!(NSHTTPCookie), cookieWithProperties: &*properties] }
}

/// What tells one cookie from another: its name, domain and path.
pub(crate) type CookieKey = (String, String, String);

fn key(cookie: &NSHTTPCookie) -> CookieKey {
    (
        cookie.name().to_string(),
        cookie.domain().to_string(),
        cookie.path().to_string(),
    )
}

fn read_jar(jar: &WKHTTPCookieStore, done: impl Fn(HashSet<CookieKey>) + 'static) {
    let done = block2::RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
        // SAFETY: WebKit passes a valid array.
        let cookies = unsafe { cookies.as_ref() };
        done(cookies.iter().map(|cookie| key(&cookie)).collect());
    });
    // SAFETY: called on the main thread only; WebKit copies the block.
    unsafe { jar.getAllCookies(&done) };
}

/// The cookies `profile`'s store holds. False, without calling `done`, when it keeps nothing.
#[allow(dead_code, reason = "read by the store's own test")]
pub(crate) fn read_cookies(
    profile: &str,
    mtm: MainThreadMarker,
    done: impl Fn(HashSet<CookieKey>) + 'static,
) -> bool {
    let Some(store) = kept_store(profile, mtm) else {
        return false;
    };
    // SAFETY: on the main thread.
    let jar = unsafe { store.httpCookieStore() };
    read_jar(&jar, move |keys| {
        let _held = &store;
        done(keys);
    });
    true
}

/// Has WebKit write `store`'s cookies to disk and keeps the store until it has. WebKit does so by
/// itself a moment after it says they are stored, up to half a minute on a busy Mac, and loses
/// those it has not written when the store's last handle goes.
fn write_out(store: Retained<WKWebsiteDataStore>) {
    // SAFETY: on the main thread; WebKit copies the block and calls it once. The method is not in
    // WebKit's public headers, so it is asked for first.
    unsafe {
        let jar = store.httpCookieStore();
        let written = block2::RcBlock::new({
            let store = store.clone();
            move || {
                let _held = &store;
            }
        });
        let flush = sel!(_flushCookiesToDiskWithCompletionHandler:);
        if msg_send![&jar, respondsToSelector: flush] {
            let _: () = msg_send![&jar, _flushCookiesToDiskWithCompletionHandler: &*written];
        } else {
            // The run loop keeps the receiver until it has asked it.
            let _: () = msg_send![
                &store,
                performSelector: sel!(description),
                withObject: None::<&AnyObject>,
                afterDelay: 30.0f64,
            ];
        }
    }
}

/// How an import into a store went.
pub(crate) struct Written {
    /// Cookies the store was found to hold afterwards.
    pub(crate) stored: usize,
    /// Cookies the system would hold, and so was asked to store.
    pub(crate) sent: usize,
    /// Cookies the system would not make.
    pub(crate) refused: usize,
}

/// Puts `cookies` in `profile`'s store, reads them back and calls `done`. False, without calling
/// it, when the profile keeps nothing.
pub(crate) fn set_cookies(
    profile: &str,
    cookies: &[ImportedCookie],
    mtm: MainThreadMarker,
    done: impl FnOnce(Written) + 'static,
) -> bool {
    let Some(store) = kept_store(profile, mtm) else {
        return false;
    };
    // SAFETY: on the main thread.
    let jar = unsafe { store.httpCookieStore() };
    let made: Vec<_> = cookies.iter().filter_map(system_cookie).collect();
    let refused = cookies.len() - made.len();
    let keys: HashSet<CookieKey> = made.iter().map(|cookie| key(cookie)).collect();
    let written = move |held: HashSet<CookieKey>| Written {
        stored: keys.intersection(&held).count(),
        sent: keys.len(),
        refused,
    };
    let done = Rc::new(Cell::new(Some((written, done))));
    let left = Rc::new(Cell::new(made.len()));
    let check: Rc<dyn Fn()> = Rc::new({
        let (jar, done) = (jar.clone(), done.clone());
        move || {
            let done = done.clone();
            // WebKit forgets the cookies of a store released before they are stored.
            let held = store.clone();
            read_jar(&jar, move |keys| {
                write_out(held.clone());
                if let Some((written, done)) = done.take() {
                    done(written(keys));
                }
            });
        }
    });
    if made.is_empty() {
        check();
    }
    for cookie in made {
        let (left, check) = (left.clone(), check.clone());
        let stored = block2::RcBlock::new(move || {
            left.set(left.get() - 1);
            if left.get() == 0 {
                check();
            }
        });
        // SAFETY: on the main thread; WebKit copies the block and calls it there.
        unsafe { jar.setCookie_completionHandler(&cookie, Some(&stored)) };
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_imported_cookie_keeps_its_scope_and_flags() {
        let cookie = system_cookie(&ImportedCookie {
            name: "sid".into(),
            value: "a,b c".into(),
            domain: ".example.com".into(),
            path: "/app".into(),
            secure: true,
            http_only: true,
            expires: Some(4_000_000_000),
            same_site: Some("Strict"),
        })
        .unwrap();
        assert_eq!(cookie.name().to_string(), "sid");
        assert_eq!(cookie.value().to_string(), "a,b c");
        assert_eq!(cookie.domain().to_string(), ".example.com");
        assert_eq!(cookie.path().to_string(), "/app");
        assert!(cookie.isSecure() && cookie.isHTTPOnly() && !cookie.isSessionOnly());

        let host_only = system_cookie(&ImportedCookie {
            name: "n".into(),
            value: "v".into(),
            domain: "example.com".into(),
            path: "/".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(host_only.domain().to_string(), "example.com");
        assert!(host_only.isSessionOnly() && !host_only.isSecure() && !host_only.isHTTPOnly());
    }
}
