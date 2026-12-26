//! SnapShots: every call to the system stands behind [`System`]. Only the app
//! installs the real one, so tests and examples never touch this computer's
//! screen, keys or permissions.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_channel::Sender;

use crate::workspace::Incoming;
use gpui_kit::{App, Global};
use perihelion_core::ItemId;
use perihelion_engine::snapshots::{
    Accessibility, Bounds, CaptureError, Chord, FrontApp, MAX_HEIGHT, MAX_WIDTH, PairWatch,
    SnapShortcut, captured_window, chord, front_window, sweep_captures,
};

#[cfg(test)]
pub(crate) mod fake;
mod feedback;
pub(crate) mod icon;
#[cfg(target_os = "macos")]
mod mac;
mod service;
mod sound;

pub use service::Captured;
pub(crate) fn is_overlay(window: gpui_kit::AnyWindowHandle) -> bool {
    window.downcast::<feedback::Overlay>().is_some()
}
pub(crate) use service::{play, restart, state, suppress, sync};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    /// Its page in System Settings.
    pub(crate) fn settings_url(self) -> &'static str {
        match self {
            Self::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            Self::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
        }
    }
}

pub trait System: Send + Sync {
    fn supported(&self) -> bool;
    fn front_app(&self) -> Option<FrontApp>;
    /// The picture of the icon of the app `pid`, in any size and format.
    fn app_icon(&self, pid: i32) -> Option<Vec<u8>>;
    /// The display `bounds` are on: its number and where it is.
    fn screen_of(&self, bounds: &Bounds) -> Option<(u32, Bounds)>;
    /// Lets clicks pass through `window`, the one that shows the flash.
    fn pass_clicks(&self, window: &mut gpui_kit::Window);
    /// Pixels per point on the screen that shows `bounds`.
    fn scale_factor(&self, bounds: &Bounds) -> f64;
    /// The PNG of the window `id`.
    fn screenshot(&self, window: u32) -> Result<Vec<u8>, CaptureError>;
    /// What the window of `taken` tells screen readers, if it does in time.
    fn window_text(&self, taken: &Taken) -> Option<Accessibility>;
    /// The modifier keys held, as flags, and how many keys were pressed
    /// since the login. Never which keys.
    fn modifiers(&self) -> (u64, u32);
    /// Registers `chord` with the system until the result is dropped. Call on
    /// the UI thread.
    fn register(&self, chord: Chord, fire: Sender<()>) -> Option<Box<dyn Any>>;
    /// Looks only: never prompts.
    fn allowed(&self, permission: Permission) -> bool;
    /// Has macOS ask for it. Only the setup's buttons call this.
    fn ask(&self, permission: Permission);
}

struct Unsupported;

impl System for Unsupported {
    fn supported(&self) -> bool {
        false
    }
    fn front_app(&self) -> Option<FrontApp> {
        None
    }
    fn app_icon(&self, _: i32) -> Option<Vec<u8>> {
        None
    }
    fn screen_of(&self, _: &Bounds) -> Option<(u32, Bounds)> {
        None
    }
    fn pass_clicks(&self, _: &mut gpui_kit::Window) {}
    fn scale_factor(&self, _: &Bounds) -> f64 {
        1.
    }
    fn screenshot(&self, _: u32) -> Result<Vec<u8>, CaptureError> {
        Err(CaptureError::Failed)
    }
    fn window_text(&self, _: &Taken) -> Option<Accessibility> {
        None
    }
    fn modifiers(&self) -> (u64, u32) {
        (0, 0)
    }
    fn register(&self, _: Chord, _: Sender<()>) -> Option<Box<dyn Any>> {
        None
    }
    fn allowed(&self, _: Permission) -> bool {
        false
    }
    fn ask(&self, _: Permission) {}
}

struct Installed(Arc<dyn System>);

impl Global for Installed {}

/// Uses `system` for SnapShots from here on.
pub fn install(system: Arc<dyn System>, cx: &mut App) {
    cx.set_global(Installed(system));
}

/// Uses this computer's screen and keys, and gives what is captured to
/// `deliver`. Only the app calls this.
pub fn install_system(deliver: impl Fn(Incoming, &mut App) + 'static, cx: &mut App) {
    service::deliver_with(deliver, cx);
    cx.background_executor()
        .spawn(async {
            sweep_captures(&std::env::temp_dir(), std::time::SystemTime::now());
        })
        .detach();
    #[cfg(target_os = "macos")]
    install(Arc::new(mac::Mac), cx);
}

pub(crate) fn system(cx: &App) -> Arc<dyn System> {
    cx.try_global::<Installed>().map_or_else(
        || Arc::new(Unsupported) as _,
        |installed| installed.0.clone(),
    )
}

/// How often the modifier keys are looked at.
const POLL: Duration = Duration::from_millis(50);

/// The shortcut at work. Dropping it stops all of it.
pub(crate) enum Listening {
    Pair(Arc<AtomicBool>),
    Chord(#[allow(dead_code)] Box<dyn Any>),
}

impl Drop for Listening {
    fn drop(&mut self) {
        if let Self::Pair(stop) = self {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

/// Sends to `fire` on each press of `shortcut`, whatever app is in front.
pub(crate) fn listen(
    system: &Arc<dyn System>,
    shortcut: &SnapShortcut,
    fire: Sender<()>,
) -> Result<Listening, String> {
    let taken = || shortcut.taken_message();
    if !system.supported() {
        return Err(taken());
    }
    match shortcut {
        SnapShortcut::Chord(text) => {
            let chord = chord(text).ok_or_else(taken)?;
            system
                .register(chord, fire)
                .map(Listening::Chord)
                .ok_or_else(taken)
        }
        SnapShortcut::Pair(modifier) => {
            let stop = Arc::new(AtomicBool::new(false));
            let (system, stopped, modifier) = (system.clone(), stop.clone(), *modifier);
            let mut watch = PairWatch::new(modifier, system.modifiers().1);
            std::thread::Builder::new()
                .name("snapshot-shortcut".into())
                .spawn(move || {
                    while !stopped.load(Ordering::SeqCst) && !fire.is_closed() {
                        let (flags, keys) = system.modifiers();
                        if watch.look(flags, keys) {
                            let _ = fire.try_send(());
                        }
                        std::thread::sleep(POLL);
                    }
                })
                .map_err(|_| taken())?;
            Ok(Listening::Pair(stop))
        }
    }
}

/// A picture taken, in the folder pastes go to.
#[derive(Clone, Debug)]
pub struct Taken {
    pub(crate) path: PathBuf,
    pub(crate) app: String,
    pub(crate) title: String,
    pub(crate) bundle_id: Option<String>,
    pub(crate) pid: i32,
    /// Where the window is on the screen, in points.
    pub(crate) bounds: Bounds,
    /// The picture's size in pixels.
    pub(crate) size: (u32, u32),
}

/// What the app says about the picture, asked for only when the user wants it
/// and lets Perihelion read it. Without it the picture goes alone.
pub(crate) fn app_text(system: &dyn System, taken: &Taken, include: bool) -> Option<Accessibility> {
    // Asked about ourselves, macOS answers on the asking thread: our own views
    // would be read while the UI thread draws them.
    let own = u32::try_from(taken.pid) == Ok(std::process::id());
    (include && !own && system.allowed(Permission::Accessibility))
        .then(|| system.window_text(taken))
        .flatten()
}

/// `text`, trimmed, without NULs, of at most `max` characters.
fn bounded(text: &str, max: usize) -> String {
    let text = text.replace('\0', "");
    let text: String = text.trim().chars().take(max).collect();
    text.trim_end().to_owned()
}

/// Takes the window in front. Blocks: call off the UI thread.
pub(crate) fn take(system: &dyn System) -> Result<Taken, CaptureError> {
    if !system.allowed(Permission::ScreenRecording) {
        return Err(CaptureError::NotAllowed);
    }
    let app = system.front_app().ok_or(CaptureError::NoWindow)?;
    let front = front_window(&app.windows).ok_or(CaptureError::NoWindow)?;
    let png = system.screenshot(app.windows[front].id)?;
    let picture = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .map_err(|_| CaptureError::Failed)?;
    let size = (picture.width(), picture.height());
    let window = captured_window(&app.windows, front, size, |b| system.scale_factor(b));
    // At most one pixel per point, and no larger than T3 Code's limits.
    let scale = (1. / system.scale_factor(&window.bounds).max(1.))
        .min(f64::from(MAX_WIDTH) / f64::from(size.0))
        .min(f64::from(MAX_HEIGHT) / f64::from(size.1))
        .min(1.);
    let side = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    let (bytes, size) = if scale < 1. {
        let size = (side(size.0), side(size.1));
        let mut bytes = std::io::Cursor::new(Vec::new());
        picture
            .resize_exact(size.0, size.1, image::imageops::FilterType::Lanczos3)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .map_err(|_| CaptureError::Failed)?;
        (bytes.into_inner(), size)
    } else {
        (png, size)
    };
    let path = store(&bytes).map_err(|_| CaptureError::Failed)?;
    let name = bounded(&app.name, 255);
    let name = if name.is_empty() {
        "Window".to_owned()
    } else {
        name
    };
    let title = bounded(&window.title, 1000);
    Ok(Taken {
        path,
        title: if title.is_empty() {
            name.clone()
        } else {
            title
        },
        app: name,
        bundle_id: app.bundle_id.map(|id| bounded(&id, 255)),
        pid: app.pid,
        bounds: window.bounds,
        size,
    })
}

/// Removes a picture nobody keeps, and the folder made for it.
pub(crate) fn discard(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        // Only when empty.
        let _ = std::fs::remove_dir(dir);
    }
}

/// Writes `bytes` as `name` in a folder of its own that only this user can read.
pub(crate) fn store_private(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let (path, mut file) = private_file(name)?;
    file.write_all(bytes)?;
    Ok(path)
}

/// A new empty file called `name`, in a folder only the user can read.
pub(crate) fn private_file(name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    let dir = crate::attachment_preview::pasted_root().join(ItemId::generate().to_string());
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        builder.mode(0o700);
        options.mode(0o600);
    }
    builder.create(&dir)?;
    let path = dir.join(name);
    let file = options.open(&path)?;
    Ok((path, file))
}

fn store(png: &[u8]) -> std::io::Result<PathBuf> {
    store_private(&format!("window-{}.png", perihelion_core::now_ms()), png)
}

#[cfg(test)]
mod tests {
    use super::fake::{Fake, window};
    use super::*;

    #[test]
    fn a_window_is_taken_scaled_to_points_and_kept_private() {
        let fake = Fake::new(vec![window(7, "  Notes\0 ", 800., 600.)], (1600, 1200));
        fake.lock().scale = 2.;
        let taken = take(&*fake).unwrap();
        assert_eq!(fake.lock().captured, [7]);
        assert_eq!(
            (taken.app.as_str(), taken.title.as_str()),
            ("Editor", "Notes")
        );
        assert_eq!(taken.size, (800, 600));
        assert_eq!(image::image_dimensions(&taken.path).unwrap(), (800, 600));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode();
            assert_eq!(mode(&taken.path) & 0o777, 0o600);
            assert_eq!(mode(taken.path.parent().unwrap()) & 0o777, 0o700);
        }
    }

    #[test]
    fn a_discarded_picture_takes_its_empty_folder_along() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("capture");
        std::fs::create_dir(&folder).unwrap();
        let picture = folder.join("window.png");
        std::fs::write(&picture, b"png").unwrap();
        discard(&picture);
        assert!(!folder.exists() && temp.path().exists());
    }

    #[test]
    fn app_text_is_read_only_when_wanted_and_allowed() {
        let fake = Fake::new(vec![window(1, "Notes", 10., 10.)], (10, 10));
        let taken = take(&*fake).unwrap();
        assert_eq!(app_text(&*fake, &taken, false), None);
        fake.lock().accessibility = false;
        assert_eq!(app_text(&*fake, &taken, true), None);
        assert_eq!(fake.lock().text_reads, 0);
        fake.lock().accessibility = true;
        assert!(app_text(&*fake, &taken, true).is_some());
        // Never of ourselves: that would read our views off the UI thread.
        let ours = Taken {
            pid: std::process::id() as i32,
            ..taken
        };
        assert_eq!(app_text(&*fake, &ours, true), None);
        assert_eq!(fake.lock().text_reads, 1);
    }

    #[test]
    fn a_pair_is_listened_for_until_dropped() {
        let fake = Fake::new(Vec::new(), (1, 1));
        let system: Arc<dyn System> = fake.clone();
        let (fire, fired) = async_channel::unbounded();
        let shortcut = SnapShortcut::default();
        let listening = listen(&system, &shortcut, fire).unwrap();
        let wait = || std::thread::sleep(POLL * 4);
        wait();
        assert!(fired.try_recv().is_err());
        fake.lock().flags = 0x6;
        wait();
        assert!(fired.try_recv().is_ok());
        assert!(fired.try_recv().is_err(), "held, not pressed again");
        drop(listening);
        wait();
        let looks = fake.lock().looks;
        wait();
        assert_eq!(fake.lock().looks, looks, "the thread is gone");
    }

    #[test]
    fn a_chord_another_app_holds_is_told() {
        let fake = Fake::new(Vec::new(), (1, 1));
        let system: Arc<dyn System> = fake.clone();
        let chord = SnapShortcut::Chord("ctrl-shift-2".into());
        let (fire, _fired) = async_channel::unbounded();
        let listening = listen(&system, &chord, fire.clone()).unwrap();
        assert_eq!(fake.lock().registered.len(), 1);
        drop(listening);
        assert_eq!(fake.lock().released, 1);
        fake.lock().taken = true;
        assert_eq!(
            listen(&system, &chord, fire).err().unwrap(),
            "This shortcut is already used by the system or another app."
        );
    }

    #[test]
    fn a_huge_window_stays_within_the_limits_and_no_window_is_an_error() {
        let fake = Fake::new(vec![window(1, "", 4000., 1000.)], (4000, 1000));
        let taken = take(&*fake).unwrap();
        assert_eq!(taken.size, (2560, 640));
        assert_eq!(taken.title, "Editor");
        let none = Fake::new(Vec::new(), (1, 1));
        assert_eq!(take(&*none).unwrap_err(), CaptureError::NoWindow);
        assert!(none.lock().captured.is_empty());
        let refused = Fake::new(vec![window(1, "Notes", 10., 10.)], (10, 10));
        refused.lock().screen_recording = false;
        assert_eq!(take(&*refused).unwrap_err(), CaptureError::NotAllowed);
        assert!(refused.lock().captured.is_empty() && refused.lock().asked.is_empty());
    }
}
