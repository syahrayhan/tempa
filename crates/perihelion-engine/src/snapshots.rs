//! SnapShots: a picture of the window in front, with what it says, for the
//! draft. The order of things, the limits and the words are T3 Code's (MIT,
//! `apps/desktop/src/snapShot`).

mod capture;
mod shortcut;
mod source;
mod text;

use serde::{Deserialize, Serialize};

pub use capture::{
    Bounds, CaptureError, MAX_HEIGHT, MAX_WIDTH, SCREENCAPTURE, Window, captured_window,
    front_window, most_of, screenshot, sweep_captures,
};
pub use shortcut::{COOLDOWN, Chord, PairWatch, chord, system_conflict};
pub use source::{SnapShotSource, with_captures};
pub use text::{
    Accessibility, Element, ElementState, Node, PixelRect, READ_TIMEOUT, TEXT_MAX_CHARS, WALK_TIME,
    find_window, read, read_apart,
};

/// The app in front and its windows, front to back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrontApp {
    pub name: String,
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub windows: Vec<Window>,
}

/// A pair of the two keys of one modifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Shift,
    Meta,
    Control,
    Alt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapShortcut {
    /// Both keys of a modifier together.
    Pair(Modifier),
    /// A chord as GPUI writes it, such as `ctrl-shift-2`.
    Chord(String),
}

impl Default for SnapShortcut {
    fn default() -> Self {
        Self::Pair(Modifier::Shift)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapSound {
    #[default]
    SoftPop,
    CameraShutter,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SnapShotSettings {
    pub enabled: bool,
    pub include_app_text: bool,
    pub shortcut: SnapShortcut,
    pub play_sound: bool,
    pub sound: SnapSound,
    pub flash: bool,
    pub animations: bool,
}

impl Default for SnapShotSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            include_app_text: true,
            shortcut: SnapShortcut::default(),
            play_sound: true,
            sound: SnapSound::default(),
            flash: true,
            animations: true,
        }
    }
}
