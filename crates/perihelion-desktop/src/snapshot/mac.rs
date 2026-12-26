//! macOS: the app in front, its windows and the permissions.
//! Never run by tests: they use `fake`.

use std::any::Any;
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};

use async_channel::Sender;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread as _, Message, class, msg_send};
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage,
    NSRunningApplication, NSWorkspace,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString};
use perihelion_engine::snapshots::{
    Accessibility, Bounds, CaptureError, Chord, Element, ElementState, FrontApp, READ_TIMEOUT,
    SCREENCAPTURE, WALK_TIME, Window, find_window, most_of, read, read_apart, screenshot,
};

use super::{Permission, System, Taken};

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
    fn CGDisplayBounds(display: u32) -> Rect;
}

/// The display most of `bounds` is on.
fn display_of(bounds: &Bounds) -> Option<u32> {
    let rect = Rect {
        x: bounds.x,
        y: bounds.y,
        width: bounds.width,
        height: bounds.height,
    };
    let (mut displays, mut count) = ([0; 16], 0);
    // SAFETY: room for as many ids as asked for, and their count.
    if unsafe { CGGetDisplaysWithRect(rect, 16, displays.as_mut_ptr(), &mut count) } != 0 {
        return None;
    }
    let displays = &displays[..(count as usize).min(displays.len())];
    let places: Vec<Bounds> = (displays.iter())
        .map(|&display| display_bounds(display))
        .collect();
    most_of(bounds, &places).map(|at| displays[at])
}

fn display_bounds(display: u32) -> Bounds {
    // SAFETY: reads the place of a display.
    let at = unsafe { CGDisplayBounds(display) };
    Bounds {
        x: at.x,
        y: at.y,
        width: at.width,
        height: at.height,
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: &'static NSString;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> bool;
    fn AXUIElementCreateSystemWide() -> *mut AnyObject;
    fn AXUIElementCreateApplication(pid: i32) -> *mut AnyObject;
    fn AXUIElementSetMessagingTimeout(element: *const AnyObject, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: *const AnyObject,
        attribute: *const NSString,
        value: *mut *mut AnyObject,
    ) -> i32;
    fn AXUIElementCopyActionNames(element: *const AnyObject, names: *mut *mut AnyObject) -> i32;
    fn AXValueGetValue(value: *const AnyObject, kind: u32, out: *mut c_void) -> bool;
}

/// What one call to an app may take.
const MESSAGE_TIMEOUT: f32 = 0.5;
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;
/// The errors that say an element has no such attribute.
const NO_ATTRIBUTE: [i32; 2] = [-25205, -25212];

struct AxElement(Retained<AnyObject>);

impl AxElement {
    fn copy(&self, attribute: &str) -> Result<Retained<AnyObject>, i32> {
        let attribute = NSString::from_str(attribute);
        let mut value = std::ptr::null_mut();
        // SAFETY: an AXUIElement, a CFString and a place for the result.
        let error = unsafe { AXUIElementCopyAttributeValue(&*self.0, &*attribute, &mut value) };
        // SAFETY: returned retained, per the copy rule.
        match unsafe { Retained::from_raw(value) } {
            Some(value) if error == 0 => Ok(value),
            _ => Err(error),
        }
    }

    fn string(&self, attribute: &str) -> Option<String> {
        let value = self.copy(attribute).ok()?.downcast::<NSString>().ok()?;
        Some(value.to_string())
    }

    fn flag(&self, attribute: &str) -> Option<bool> {
        let value = self.copy(attribute).ok()?.downcast::<NSNumber>().ok()?;
        Some(value.as_bool())
    }

    fn elements(&self, attribute: &str) -> Vec<AxElement> {
        let Some(list) = self
            .copy(attribute)
            .ok()
            .and_then(|value| value.downcast::<NSArray>().ok())
        else {
            return Vec::new();
        };
        list.iter().map(|item| AxElement(item.retain())).collect()
    }

    fn pair(&self, attribute: &str, kind: u32) -> Option<(f64, f64)> {
        let value = self.copy(attribute).ok()?;
        let mut out = [0f64; 2];
        // SAFETY: AXPosition and AXSize hold two doubles of the kind asked for.
        unsafe { AXValueGetValue(&*value, kind, out.as_mut_ptr().cast()) }
            .then_some((out[0], out[1]))
    }
}

/// `AXStaticText` as `static_text`.
fn role_name(role: &str) -> String {
    let mut name = String::new();
    for c in role.strip_prefix("AX").unwrap_or(role).chars() {
        if c.is_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.extend(c.to_lowercase());
    }
    name
}

impl Element for AxElement {
    fn role(&self) -> String {
        role_name(&self.string("AXRole").unwrap_or_default())
    }

    fn secret(&self) -> bool {
        let secure = |value: Result<Retained<AnyObject>, i32>| match value {
            Ok(value) => value
                .downcast::<NSString>()
                .is_ok_and(|name| name.to_string() == "AXSecureTextField"),
            // An app that does not answer may be hiding a password.
            Err(error) => error != 0 && !NO_ATTRIBUTE.contains(&error),
        };
        secure(self.copy("AXRole")) || secure(self.copy("AXSubrole"))
    }

    fn name(&self) -> Option<String> {
        self.string("AXTitle").filter(|title| !title.is_empty())
    }

    fn value(&self) -> Option<String> {
        let value = self.copy("AXValue").ok()?;
        match value.downcast::<NSString>() {
            Ok(text) => Some(text.to_string()),
            Err(value) => Some(value.downcast::<NSNumber>().ok()?.stringValue().to_string()),
        }
    }

    fn description(&self) -> Option<String> {
        self.string("AXDescription")
    }

    fn bounds(&self) -> Option<Bounds> {
        let (x, y) = self.pair("AXPosition", AX_POINT)?;
        let (width, height) = self.pair("AXSize", AX_SIZE)?;
        Some(Bounds {
            x,
            y,
            width,
            height,
        })
    }

    fn state(&self) -> ElementState {
        ElementState {
            enabled: self.flag("AXEnabled").filter(|on| !on),
            expanded: self.flag("AXExpanded"),
            focused: self.flag("AXFocused").filter(|on| *on),
            selected: self.flag("AXSelected").filter(|on| *on),
        }
    }

    fn actions(&self) -> Vec<String> {
        let mut names = std::ptr::null_mut();
        // SAFETY: an AXUIElement and a place for the array.
        let error = unsafe { AXUIElementCopyActionNames(&*self.0, &mut names) };
        // SAFETY: returned retained, per the copy rule.
        let Some(names) = (unsafe { Retained::from_raw(names) }) else {
            return Vec::new();
        };
        let Ok(names) = names.downcast::<NSArray>() else {
            return Vec::new();
        };
        if error != 0 {
            return Vec::new();
        }
        names
            .iter()
            .filter_map(|name| name.retain().downcast::<NSString>().ok())
            .map(|name| role_name(&name.to_string()))
            .collect()
    }

    fn children(&self) -> Vec<Self> {
        self.elements("AXChildren")
    }
}

fn window_text(
    pid: i32,
    title: &str,
    bundle_id: Option<&str>,
    bounds: Bounds,
    size: (u32, u32),
) -> Option<Accessibility> {
    let started = std::time::Instant::now();
    // SAFETY: both are returned retained, and the timeout takes either.
    let app = unsafe {
        let all = Retained::from_raw(AXUIElementCreateSystemWide())?;
        AXUIElementSetMessagingTimeout(&*all, MESSAGE_TIMEOUT);
        AxElement(Retained::from_raw(AXUIElementCreateApplication(pid))?)
    };
    let mut windows = app.elements("AXWindows");
    let listed: Vec<_> = windows
        .iter()
        .map(|w| (w.name().unwrap_or_default(), w.bounds()))
        .collect();
    let at = find_window(&listed, title, bounds, bundle_id)?;
    let left = WALK_TIME.saturating_sub(started.elapsed());
    read(&windows.swap_remove(at), size, left)
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGEventSourceCounterForEventType(state: i32, kind: u32) -> u32;
}

#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventKind {
    class: u32,
    kind: u32,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32,
        count: usize,
        kinds: *const EventKind,
        data: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hot_key: *mut c_void) -> i32;
}

const COMBINED_SESSION: i32 = 0;
const KEY_DOWN: u32 = 10;
/// `keyb`, and its "hot key pressed".
const HOT_KEY_PRESSED: EventKind = EventKind {
    class: 0x6b65_7962,
    kind: 5,
};
/// Fails when another app has the same chord.
const EXCLUSIVE: u32 = 1;

/// Who hears the one registered chord.
static HOT_KEY: Mutex<Option<Sender<()>>> = Mutex::new(None);

fn hears() -> std::sync::MutexGuard<'static, Option<Sender<()>>> {
    HOT_KEY.lock().unwrap_or_else(PoisonError::into_inner)
}

extern "C" fn pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    if let Some(fire) = &*hears() {
        let _ = fire.try_send(());
    }
    0
}

struct HotKey(*mut c_void);

impl Drop for HotKey {
    fn drop(&mut self) {
        // SAFETY: registered by `register`, on this thread.
        unsafe { UnregisterEventHotKey(self.0) };
        *hears() = None;
    }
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

/// `image` drawn `edge` pixels wide and high, as a PNG. Its own TIFF would be all
/// of its sizes, 70 MB and more, in samples that `image` can't read.
fn small_png(image: &NSImage, edge: u32) -> Option<Vec<u8>> {
    autoreleasepool(|_| {
        // SAFETY: no planes are given, so the object makes and owns its memory.
        let bitmap = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                edge as isize,
                edge as isize,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                0,
                0,
            )
        }?;
        let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
        // The current context belongs to this thread alone.
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&context));
        let side = f64::from(edge);
        image.drawInRect(NSRect::new(NSPoint::new(0., 0.), NSSize::new(side, side)));
        NSGraphicsContext::restoreGraphicsState_class();
        // SAFETY: no properties are given.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }?;
        Some(png.to_vec())
    })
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

    fn app_icon(&self, pid: i32) -> Option<Vec<u8>> {
        // SAFETY: the class method takes a pid_t and returns nil for an app it
        // does not know. NSRunningApplication may be asked from any thread.
        let app: Option<Retained<NSRunningApplication>> = unsafe {
            msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid]
        };
        small_png(&*app?.icon()?, super::icon::EDGE)
    }

    fn scale_factor(&self, bounds: &Bounds) -> f64 {
        let Some(display) = display_of(bounds) else {
            return 1.;
        };
        // SAFETY: the mode is checked for null and released once.
        unsafe {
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

    fn window_text(&self, taken: &Taken) -> Option<Accessibility> {
        let Taken {
            pid,
            title,
            bundle_id,
            bounds,
            size,
            ..
        } = taken.clone();
        read_apart(READ_TIMEOUT, move || {
            window_text(pid, &title, bundle_id.as_deref(), bounds, size)
        })
    }

    fn screen_of(&self, bounds: &Bounds) -> Option<(u32, Bounds)> {
        let display = display_of(bounds)?;
        Some((display, display_bounds(display)))
    }

    fn pass_clicks(&self, window: &mut gpui_kit::Window) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return;
        };
        // SAFETY: the GPUI window's AppKit view is alive and this is its UI thread.
        let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
        if let Some(window) = view.window() {
            window.setIgnoresMouseEvents(true);
        }
    }

    fn modifiers(&self) -> (u64, u32) {
        // SAFETY: both only read the session's state.
        unsafe {
            (
                CGEventSourceFlagsState(COMBINED_SESSION),
                CGEventSourceCounterForEventType(COMBINED_SESSION, KEY_DOWN),
            )
        }
    }

    fn register(&self, chord: Chord, fire: Sender<()>) -> Option<Box<dyn Any>> {
        static HANDLER: OnceLock<bool> = OnceLock::new();
        let id = HotKeyId {
            signature: u32::from_be_bytes(*b"Peri"),
            id: 1,
        };
        let mut hot_key = std::ptr::null_mut();
        // SAFETY: the application's own target and a handler that lives as long.
        unsafe {
            let installed = *HANDLER.get_or_init(|| {
                let mut handler = std::ptr::null_mut();
                InstallEventHandler(
                    GetApplicationEventTarget(),
                    pressed,
                    1,
                    &HOT_KEY_PRESSED,
                    std::ptr::null_mut(),
                    &mut handler,
                ) == 0
            });
            let error = RegisterEventHotKey(
                chord.key,
                chord.modifiers,
                id,
                GetApplicationEventTarget(),
                EXCLUSIVE,
                &mut hot_key,
            );
            if !installed || error != 0 {
                return None;
            }
        }
        *hears() = Some(fire);
        Some(Box::new(HotKey(hot_key)))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Reading an icon needs no permission and shows nothing.
    #[test]
    fn a_real_icon_is_made_into_the_url_a_card_draws() {
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str("/"));
        let png = small_png(&icon, super::super::icon::EDGE).expect("a PNG");
        let picture = image::load_from_memory(&png).unwrap().to_rgba8();
        let edge = super::super::icon::EDGE;
        assert_eq!(picture.dimensions(), (edge, edge));
        assert!(picture.pixels().any(|pixel| pixel[3] == 255), "it is empty");
        let url = super::super::icon::data_url(&png).unwrap();
        assert!(super::super::icon::image(&url).is_some());
    }
}
