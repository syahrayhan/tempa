//! Where the window was and how far it is zoomed, kept over a restart. Neither is a preference:
//! Settings neither shows nor restores them.

use serde::{Deserialize, Serialize};

use crate::{Engine, Result};

const WINDOW_KEY: &str = "desktop_window";
const ZOOM_KEY: &str = "desktop_zoom";

/// The zoom steps Chromium allows, which T3 Code walks: each is half a level, `1.2^0.5`.
const ZOOM_STEPS: std::ops::RangeInclusive<i8> = -15..=17;

/// A window snapped to a screen edge can be reported a pixel past it.
const EDGE_TOLERANCE: f32 = 1.;

/// The window as it was last seen, in points relative to its screen's top left corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    /// The screen's own id, which survives a restart.
    pub display: String,
    pub x: f32,
    pub y: f32,
    /// The size and place it has when neither maximized nor full screen.
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

impl SavedWindow {
    /// Whether all of it is on a screen of `screen` width and height, and it is no smaller than
    /// `smallest`.
    pub fn fits(&self, screen: (f32, f32), smallest: (f32, f32)) -> bool {
        self.width >= smallest.0
            && self.height >= smallest.1
            && self.x >= -EDGE_TOLERANCE
            && self.y >= -EDGE_TOLERANCE
            && self.x + self.width <= screen.0 + EDGE_TOLERANCE
            && self.y + self.height <= screen.1 + EDGE_TOLERANCE
    }
}

/// `steps` within the limits, as a factor.
pub fn zoom_factor(steps: i8) -> f32 {
    let steps = steps.clamp(*ZOOM_STEPS.start(), *ZOOM_STEPS.end());
    1.2f32.powf(f32::from(steps) / 2.)
}

impl Engine {
    /// The saved window; `None` when there is none or it can't be read.
    pub fn saved_window(&self) -> Option<SavedWindow> {
        let json = self.inner.store.get_setting(WINDOW_KEY).ok()??;
        serde_json::from_str(&json).ok()
    }

    pub fn save_window(&self, window: &SavedWindow) -> Result<()> {
        // Only numbers and two strings: it always serializes.
        let json = serde_json::to_string(window).unwrap_or_default();
        Ok(self.inner.store.set_setting(WINDOW_KEY, &json)?)
    }

    /// The zoom, in steps from 100%.
    pub fn zoom_steps(&self) -> i8 {
        let saved = self.inner.store.get_setting(ZOOM_KEY).ok().flatten();
        saved
            .and_then(|steps| steps.parse().ok())
            .unwrap_or(0)
            .clamp(*ZOOM_STEPS.start(), *ZOOM_STEPS.end())
    }

    /// Saves the zoom and returns it within the limits.
    pub fn set_zoom_steps(&self, steps: i8) -> Result<i8> {
        let steps = steps.clamp(*ZOOM_STEPS.start(), *ZOOM_STEPS.end());
        self.inner.store.set_setting(ZOOM_KEY, &steps.to_string())?;
        Ok(steps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(x: f32, y: f32, width: f32, height: f32) -> SavedWindow {
        SavedWindow {
            display: "screen".into(),
            x,
            y,
            width,
            height,
            maximized: false,
            fullscreen: false,
        }
    }

    #[test]
    fn a_saved_window_must_lie_on_its_screen() {
        let screen = (1440., 900.);
        let smallest = (820., 520.);
        assert!(window(0., 0., 1440., 900.).fits(screen, smallest));
        assert!(window(-1., -1., 1442., 902.).fits(screen, smallest));
        for off in [
            window(-2., 0., 1000., 700.),
            window(0., -2., 1000., 700.),
            window(500., 0., 1000., 700.),
            window(0., 300., 1000., 700.),
            window(0., 0., 819., 700.),
            window(0., 0., 1000., 519.),
            window(f32::NAN, 0., 1000., 700.),
        ] {
            assert!(!off.fits(screen, smallest), "{off:?}");
        }
    }

    #[test]
    fn zoom_and_window_are_read_back_and_damage_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        assert_eq!(engine.saved_window(), None);
        let saved = window(10., 20., 900., 600.);
        engine.save_window(&saved).unwrap();
        assert_eq!(engine.saved_window(), Some(saved));
        engine
            .inner
            .store
            .set_setting(WINDOW_KEY, "{\"x\":1}")
            .unwrap();
        assert_eq!(engine.saved_window(), None);

        assert_eq!(engine.zoom_steps(), 0);
        assert_eq!(engine.set_zoom_steps(99).unwrap(), 17);
        assert_eq!(engine.zoom_steps(), 17);
        engine.inner.store.set_setting(ZOOM_KEY, "wide").unwrap();
        assert_eq!(engine.zoom_steps(), 0);
        assert_eq!(zoom_factor(0), 1.);
        assert!(zoom_factor(-100) >= 0.25 && zoom_factor(100) <= 5.);
        assert!((zoom_factor(2) - 1.2).abs() < 1e-6);
    }
}
