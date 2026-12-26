//! The sound devices dictation and read aloud use. Only the app installs the
//! real ones, so tests and examples never open a microphone.

use std::sync::Arc;

use gpui_kit::{App, Global};
use perihelion_engine::{Engine, SpeechReply, SpeechRequest, VoiceHost};

#[cfg(target_os = "macos")]
mod native;

#[cfg(test)]
pub(crate) mod fake;

/// Sound being played or read out. Dropping it stops it.
pub trait Sound {
    /// Where the word being read is, in UTF-16 units of the text (zeros for a
    /// recording); `None` once it finished.
    fn word(&self) -> Option<(usize, usize)>;
    /// Holds the voice at its place, or lets it go on.
    fn set_paused(&self, _paused: bool) {}
    /// Where a recording is, and how long it is, in seconds.
    fn seconds(&self) -> f64 {
        0.
    }
    fn duration(&self) -> f64 {
        0.
    }
    /// Plays a recording from `seconds` on.
    fn seek(&self, _seconds: f64) {}
    /// How fast a recording plays; 1 is normal.
    fn set_rate(&self, _rate: f32) {}
}

pub trait VoiceDevices: VoiceHost {
    /// Whether this platform can record and speak at all.
    fn supported(&self) -> bool {
        true
    }
    /// Plays a WAV or MP3 file held in memory.
    fn play(&self, wav: &[u8]) -> Result<Box<dyn Sound>, String>;
    /// Reads `text` with the system voice. `speed` is 1 for normal.
    fn speak(&self, text: &str, speed: f32, language: &str) -> Result<Box<dyn Sound>, String>;
    /// Sends a request to a cloud voice. Blocks, so not on the UI thread.
    fn send_speech(&self, engine: &Engine, request: &SpeechRequest) -> Result<SpeechReply, String> {
        request.send(&engine.speech_dir())
    }
}

pub(crate) const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

struct Installed(Arc<dyn VoiceDevices>);

impl Global for Installed {}

/// Uses `devices` for voice from here on.
pub fn install(devices: Arc<dyn VoiceDevices>, cx: &mut App) {
    cx.set_global(Installed(devices));
}

/// Uses this computer's microphone and voices.
pub fn install_system(cx: &mut App) {
    #[cfg(target_os = "macos")]
    install(Arc::new(native::System), cx);
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}

/// Removes what earlier runs recorded and no draft kept. Only the app calls
/// this: the folder is the one of this computer's real recordings.
pub fn sweep_recordings(engine: Engine, cx: &mut App) {
    cx.background_executor()
        .spawn(async move { engine.sweep_recordings(&crate::attachment_preview::pasted_root()) })
        .detach();
}

pub(crate) fn devices(cx: &App) -> Arc<dyn VoiceDevices> {
    cx.try_global::<Installed>().map_or_else(
        || Arc::new(Unsupported) as _,
        |installed| installed.0.clone(),
    )
}

const NOT_SUPPORTED: &str = "Recording and speech are not supported here.";

struct Unsupported;

impl VoiceHost for Unsupported {
    fn microphone_access(&self) -> perihelion_engine::Access {
        perihelion_engine::Access::Unavailable(NOT_SUPPORTED.into())
    }
    fn speech_access(&self) -> perihelion_engine::Access {
        perihelion_engine::Access::Unavailable(NOT_SUPPORTED.into())
    }
    fn microphones(&self) -> Vec<perihelion_engine::Microphone> {
        Vec::new()
    }
    fn open(&self, _: Option<&str>) -> Result<Box<dyn perihelion_engine::Capture>, String> {
        Err(NOT_SUPPORTED.into())
    }
    fn recognize(
        &self,
        _: &[i16],
        _: &str,
        _: &[String],
    ) -> Result<(String, Option<String>), String> {
        Err(NOT_SUPPORTED.into())
    }
}

impl VoiceDevices for Unsupported {
    fn supported(&self) -> bool {
        false
    }
    fn play(&self, _: &[u8]) -> Result<Box<dyn Sound>, String> {
        Err(NOT_SUPPORTED.into())
    }
    fn speak(&self, _: &str, _: f32, _: &str) -> Result<Box<dyn Sound>, String> {
        Err(NOT_SUPPORTED.into())
    }
}
