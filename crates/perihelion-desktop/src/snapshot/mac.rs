//! macOS: the app in front, its windows and the permissions.
//! Never run by tests: they use `fake`.

use std::ffi::c_void;
use std::path::Path;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{Message, msg_send};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use perihelion_engine::snapshots::{
    Bounds, CaptureError, FrontApp, SCREENCAPTURE, Window, screenshot,
};

use super::{Permission, System};

#[repr(C)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *mut NSArray<AnyObject>;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGGetDisplaysWithRect(rect: Rect, max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeRelease(mode: *const c_void);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: &'static NSString;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> bool;
}

/// Only windows on screen, without the desktop's.
const ON_SCREEN: u32 = 1 | 16;

type Dictionary = NSDictionary<AnyObject, AnyObject>;

fn value(dictionary: &Dictionary, key: &str) -> Option<Retained<AnyObject>> {
    let key = NSString::from_str(key);
    dictionary.objectForKey(&key)
}

fn number(dictionary: &Dictionary, key: &str) -> Option<f64> {
    let number = value(dictionary, key)?.downcast::<NSNumber>().ok()?;
    Some(number.as_f64())
}

fn text(dictionary: &Dictionary, key: &str) -> Option<String> {
    let text = value(dictionary, key)?.downcast::<NSString>().ok()?;
    Some(text.to_string())
}

fn bounds(dictionary: &Dictionary) -> Option<Bounds> {
    let bounds = value(dictionary, "kCGWindowBounds")?
        .downcast::<NSDictionary>()
        .ok()?;
    Some(Bounds {
        x: number(&bounds, "X")?,
        y: number(&bounds, "Y")?,
        width: number(&bounds, "Width")?,
        height: number(&bounds, "Height")?,
    })
}

/// The ordinary windows of the process `pid`, front to back.
fn windows(pid: i32) -> Vec<Window> {
    // SAFETY: the list is returned retained, per the Core Foundation copy rule.
    let Some(list) = (unsafe { Retained::from_raw(CGWindowListCopyWindowInfo(ON_SCREEN, 0)) })
    else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| entry.retain().downcast::<NSDictionary>().ok())
        .filter(|window| {
            number(window, "kCGWindowOwnerPID") == Some(f64::from(pid))
                && number(window, "kCGWindowLayer") == Some(0.)
        })
        .filter_map(|window| {
            Some(Window {
                id: number(&window, "kCGWindowNumber")? as u32,
                title: text(&window, "kCGWindowName").unwrap_or_default(),
                bounds: bounds(&window)?,
                alpha: number(&window, "kCGWindowAlpha").unwrap_or(1.),
            })
        })
        .collect()
}

pub(super) struct Mac;

impl System for Mac {
    fn supported(&self) -> bool {
        true
    }

    fn front_app(&self) -> Option<FrontApp> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        // SAFETY: `processIdentifier` of NSRunningApplication returns a pid_t.
        let pid: i32 = unsafe { msg_send![&*app, processIdentifier] };
        Some(FrontApp {
            name: app
                .localizedName()
                .map_or_else(String::new, |name| name.to_string()),
            pid,
            bundle_id: app.bundleIdentifier().map(|id| id.to_string()),
            windows: windows(pid),
        })
    }

    fn scale_factor(&self, bounds: &Bounds) -> f64 {
        let rect = Rect {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
        };
        let (mut display, mut count) = (0, 0);
        // SAFETY: one display id and one count, as asked for.
        unsafe {
            if CGGetDisplaysWithRect(rect, 1, &mut display, &mut count) != 0 || count == 0 {
                return 1.;
            }
            let mode = CGDisplayCopyDisplayMode(display);
            if mode.is_null() {
                return 1.;
            }
            let points = CGDisplayModeGetWidth(mode);
            let pixels = CGDisplayModeGetPixelWidth(mode);
            CGDisplayModeRelease(mode);
            if points == 0 {
                1.
            } else {
                pixels as f64 / points as f64
            }
        }
    }

    fn screenshot(&self, window: u32) -> Result<Vec<u8>, CaptureError> {
        screenshot(Path::new(SCREENCAPTURE), window)
    }

    fn allowed(&self, permission: Permission) -> bool {
        // SAFETY: both only look.
        match permission {
            Permission::ScreenRecording => unsafe { CGPreflightScreenCaptureAccess() },
            Permission::Accessibility => unsafe { AXIsProcessTrusted() },
        }
    }

    fn ask(&self, permission: Permission) {
        match permission {
            // SAFETY: no arguments.
            Permission::ScreenRecording => unsafe {
                CGRequestScreenCaptureAccess();
            },
            Permission::Accessibility => {
                // SAFETY: the key is a constant CFString, bridged to NSString.
                let options = unsafe {
                    NSDictionary::<NSString, NSNumber>::from_slices(
                        &[kAXTrustedCheckOptionPrompt],
                        &[&*NSNumber::new_bool(true)],
                    )
                };
                let options: *const NSDictionary<NSString, NSNumber> = &*options;
                // SAFETY: a CFDictionary of the documented option.
                unsafe { AXIsProcessTrustedWithOptions(options.cast()) };
            }
        }
    }
}
