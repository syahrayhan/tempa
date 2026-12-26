//! A screen that is not this computer's.

use std::sync::{Arc, Mutex, MutexGuard};

use perihelion_engine::snapshots::{Accessibility, Bounds, CaptureError, FrontApp, Window};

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
}

pub(crate) struct Fake(Mutex<State>);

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
        Arc::new(Self(Mutex::new(State {
            windows,
            picture,
            scale: 1.,
            captured: Vec::new(),
            screen_recording: true,
            accessibility: true,
            asked: Vec::new(),
            text: Some("Hello from the editor".into()),
            text_reads: 0,
        })))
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
