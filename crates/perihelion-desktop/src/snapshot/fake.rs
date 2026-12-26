//! A screen that is not this computer's.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use async_channel::Sender;

use perihelion_engine::snapshots::{Accessibility, Bounds, CaptureError, Chord, FrontApp, Window};

use super::{Permission, System, Taken};

pub(crate) struct State {
    pub(crate) windows: Vec<Window>,
    pub(crate) picture: (u32, u32),
    pub(crate) scale: f64,
    /// The windows pictures were taken of.
    pub(crate) captured: Vec<u32>,
    pub(crate) screen_recording: bool,
    pub(crate) accessibility: bool,
    pub(crate) asked: Vec<Permission>,
    pub(crate) text: Option<String>,
    /// How often the app's text was asked for.
    pub(crate) text_reads: usize,
    pub(crate) flags: u64,
    pub(crate) keys: u32,
    /// How often the modifiers were looked at.
    pub(crate) looks: usize,
    pub(crate) registered: Vec<Chord>,
    pub(crate) released: usize,
    /// Another app holds every chord.
    pub(crate) taken: bool,
    pub(crate) fire: Option<Sender<()>>,
    /// How many overlay windows let clicks through.
    pub(crate) passed: usize,
}

struct Registration(Weak<Fake>);

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(fake) = self.0.upgrade() {
            fake.lock().released += 1;
        }
    }
}

pub(crate) struct Fake(Mutex<State>, Weak<Fake>);

pub(crate) fn window(id: u32, title: &str, width: f64, height: f64) -> Window {
    Window {
        id,
        title: title.into(),
        bounds: Bounds {
            x: 10.,
            y: 20.,
            width,
            height,
        },
        alpha: 1.,
    }
}

impl Fake {
    pub(crate) fn new(windows: Vec<Window>, picture: (u32, u32)) -> Arc<Self> {
        Arc::new_cyclic(|this| {
            Self(
                Mutex::new(State {
                    windows,
                    picture,
                    scale: 1.,
                    captured: Vec::new(),
                    screen_recording: true,
                    accessibility: true,
                    asked: Vec::new(),
                    text: Some("Hello from the editor".into()),
                    text_reads: 0,
                    flags: 0,
                    keys: 0,
                    looks: 0,
                    registered: Vec::new(),
                    released: 0,
                    taken: false,
                    fire: None,
                    passed: 0,
                }),
                this.clone(),
            )
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
}

impl System for Fake {
    fn supported(&self) -> bool {
        true
    }

    fn front_app(&self) -> Option<FrontApp> {
        Some(FrontApp {
            name: "Editor".into(),
            pid: 42,
            bundle_id: Some("com.example.editor".into()),
            windows: self.lock().windows.clone(),
        })
    }

    fn app_icon(&self, _: i32) -> Option<Vec<u8>> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(128, 128)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        Some(bytes.into_inner())
    }

    fn screen_of(&self, _: &Bounds) -> Option<(u32, Bounds)> {
        Some((
            1,
            Bounds {
                x: 0.,
                y: 0.,
                width: 1440.,
                height: 900.,
            },
        ))
    }

    fn pass_clicks(&self, _: &mut gpui_kit::Window) {
        self.lock().passed += 1;
    }

    fn scale_factor(&self, _: &Bounds) -> f64 {
        self.lock().scale
    }

    fn screenshot(&self, window: u32) -> Result<Vec<u8>, CaptureError> {
        let mut state = self.lock();
        state.captured.push(window);
        let (width, height) = state.picture;
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, height)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        Ok(bytes.into_inner())
    }

    fn window_text(&self, _: &Taken) -> Option<Accessibility> {
        let mut state = self.lock();
        state.text_reads += 1;
        state.text.clone().map(|text| Accessibility::FlatText {
            text,
            truncated: false,
        })
    }

    fn modifiers(&self) -> (u64, u32) {
        let mut state = self.lock();
        state.looks += 1;
        (state.flags, state.keys)
    }

    fn register(&self, chord: Chord, fire: Sender<()>) -> Option<Box<dyn Any>> {
        let mut state = self.lock();
        if state.taken {
            return None;
        }
        state.registered.push(chord);
        state.fire = Some(fire);
        Some(Box::new(Registration(self.1.clone())))
    }

    fn allowed(&self, permission: Permission) -> bool {
        let state = self.lock();
        match permission {
            Permission::ScreenRecording => state.screen_recording,
            Permission::Accessibility => state.accessibility,
        }
    }

    fn ask(&self, permission: Permission) {
        self.lock().asked.push(permission);
    }
}
