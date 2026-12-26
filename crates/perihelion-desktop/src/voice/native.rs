//! The macOS frameworks behind [`VoiceDevices`]; see `mac.m`.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_double, c_float, c_int, c_long, c_void};
use std::ptr::{self, NonNull};

use perihelion_engine::{Access, Capture, Microphone, VoiceHost};

use super::{Sound, VoiceDevices};

unsafe extern "C" {
    fn perihelion_voice_free(ptr: *mut c_void);
    fn perihelion_microphone_access() -> c_int;
    fn perihelion_speech_access() -> c_int;
    fn perihelion_microphones() -> *mut c_char;
    fn perihelion_capture_start(uid: *const c_char, error: *mut *mut c_char) -> *mut c_void;
    fn perihelion_capture_read(capture: *mut c_void, into: *mut i16, max: usize) -> c_long;
    fn perihelion_capture_stop(capture: *mut c_void);
    fn perihelion_recognize(
        samples: *const i16,
        count: usize,
        language: *const c_char,
        terms: *const c_char,
        error: *mut *mut c_char,
    ) -> *mut c_char;
    fn perihelion_play_start(bytes: *const u8, length: usize) -> *mut c_void;
    fn perihelion_play_playing(player: *mut c_void) -> c_int;
    fn perihelion_play_pause(player: *mut c_void, paused: c_int);
    fn perihelion_play_seconds(player: *mut c_void) -> c_double;
    fn perihelion_play_duration(player: *mut c_void) -> c_double;
    fn perihelion_play_seek(player: *mut c_void, seconds: c_double);
    fn perihelion_play_rate(player: *mut c_void, rate: c_float);
    fn perihelion_play_stop(player: *mut c_void);
    fn perihelion_speak_start(
        text: *const c_char,
        speed: c_float,
        language: *const c_char,
    ) -> *mut c_void;
    fn perihelion_speak_word(speaker: *mut c_void, start: *mut usize, length: *mut usize) -> c_int;
    fn perihelion_speak_pause(speaker: *mut c_void, paused: c_int);
    fn perihelion_speak_stop(speaker: *mut c_void);
}

/// A string `mac.m` allocated, freed here.
fn take(text: *mut c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: a nul-terminated string from strdup, freed once.
    unsafe {
        let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
        perihelion_voice_free(text.cast());
        owned
    }
}

fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

fn access(answer: c_int, what: &str) -> Access {
    match answer {
        0 => Access::Granted,
        1 => Access::Denied,
        _ => Access::Unavailable(format!(
            "{what} needs the packaged Perihelion app, which tells macOS why it asks."
        )),
    }
}

pub(super) struct System;

struct Recording(NonNull<c_void>);

// SAFETY: the handle is an owned Objective-C object; reading it takes its lock,
// and only this value stops it.
unsafe impl Send for Recording {}

impl Capture for Recording {
    fn read(&mut self, into: &mut Vec<i16>) -> Result<(), String> {
        let mut chunk = [0i16; 4096];
        loop {
            // SAFETY: the live handle and a buffer of the length given.
            let count = unsafe {
                perihelion_capture_read(self.0.as_ptr(), chunk.as_mut_ptr(), chunk.len())
            };
            match usize::try_from(count) {
                Ok(0) => return Ok(()),
                Ok(count) => into.extend_from_slice(&chunk[..count.min(chunk.len())]),
                Err(_) => return Err("The microphone stopped.".to_owned()),
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // SAFETY: the handle from start, released once.
        unsafe { perihelion_capture_stop(self.0.as_ptr()) }
    }
}

impl VoiceHost for System {
    fn microphone_access(&self) -> Access {
        // SAFETY: no arguments.
        access(unsafe { perihelion_microphone_access() }, "The microphone")
    }

    fn speech_access(&self) -> Access {
        // SAFETY: no arguments.
        access(unsafe { perihelion_speech_access() }, "Apple Speech")
    }

    fn microphones(&self) -> Vec<Microphone> {
        // SAFETY: no arguments; the string is freed by `take`.
        take(unsafe { perihelion_microphones() })
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(id, label)| Microphone {
                id: id.to_owned(),
                label: label.to_owned(),
            })
            .collect()
    }

    fn open(&self, microphone: Option<&str>) -> Result<Box<dyn Capture>, String> {
        let uid = microphone.map(c_string);
        let mut error = ptr::null_mut();
        // SAFETY: a nul-terminated id or null, and a slot for the error.
        let handle = unsafe {
            perihelion_capture_start(uid.as_ref().map_or(ptr::null(), |u| u.as_ptr()), &mut error)
        };
        match NonNull::new(handle) {
            Some(handle) => Ok(Box::new(Recording(handle))),
            None => Err(take(error)),
        }
    }

    fn recognize(
        &self,
        samples: &[i16],
        language: &str,
        terms: &[String],
    ) -> Result<(String, Option<String>), String> {
        if samples.is_empty() {
            return Ok((String::new(), None));
        }
        let (language, terms) = (c_string(language), c_string(&terms.join("\n")));
        let mut error = ptr::null_mut();
        // SAFETY: the slice with its length, two strings and a slot for the error.
        let text = unsafe {
            perihelion_recognize(
                samples.as_ptr(),
                samples.len(),
                language.as_ptr(),
                terms.as_ptr(),
                &mut error,
            )
        };
        if text.is_null() {
            Err(take(error))
        } else {
            let early = (!error.is_null()).then(|| take(error));
            Ok((take(text), early))
        }
    }
}

/// Whether a player takes a pause or a resume. One that finished takes neither: it would
/// count as held, and resuming it would play the piece again.
fn takes(pause: bool, held: bool, playing: bool) -> bool {
    if pause { playing } else { held }
}

struct Player {
    handle: NonNull<c_void>,
    paused: Cell<bool>,
}

impl Sound for Player {
    fn word(&self) -> Option<(usize, usize)> {
        // SAFETY: the live handle.
        let playing = unsafe { perihelion_play_playing(self.handle.as_ptr()) } != 0;
        (playing || self.paused.get()).then_some((0, 0))
    }

    fn set_paused(&self, paused: bool) {
        // SAFETY: the live handle.
        let playing = unsafe { perihelion_play_playing(self.handle.as_ptr()) } != 0;
        if !takes(paused, self.paused.get(), playing) {
            return;
        }
        self.paused.set(paused);
        // SAFETY: the live handle.
        unsafe { perihelion_play_pause(self.handle.as_ptr(), c_int::from(paused)) }
    }

    fn seconds(&self) -> f64 {
        // SAFETY: the live handle.
        unsafe { perihelion_play_seconds(self.handle.as_ptr()) }
    }

    fn duration(&self) -> f64 {
        // SAFETY: the live handle.
        unsafe { perihelion_play_duration(self.handle.as_ptr()) }
    }

    fn seek(&self, seconds: f64) {
        // SAFETY: the live handle.
        unsafe { perihelion_play_seek(self.handle.as_ptr(), seconds) }
    }

    fn set_rate(&self, rate: f32) {
        // SAFETY: the live handle.
        unsafe { perihelion_play_rate(self.handle.as_ptr(), rate) }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: the handle from start, released once.
        unsafe { perihelion_play_stop(self.handle.as_ptr()) }
    }
}

struct Speaker(NonNull<c_void>);

impl Sound for Speaker {
    fn word(&self) -> Option<(usize, usize)> {
        let (mut start, mut length) = (0, 0);
        // SAFETY: the live handle and two slots.
        let speaking = unsafe { perihelion_speak_word(self.0.as_ptr(), &mut start, &mut length) };
        (speaking != 0).then_some((start, length))
    }

    fn set_paused(&self, paused: bool) {
        // SAFETY: the live handle.
        unsafe { perihelion_speak_pause(self.0.as_ptr(), c_int::from(paused)) }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        // SAFETY: the handle from start, released once.
        unsafe { perihelion_speak_stop(self.0.as_ptr()) }
    }
}

impl VoiceDevices for System {
    fn play(&self, wav: &[u8]) -> Result<Box<dyn Sound>, String> {
        // SAFETY: the slice with its length.
        NonNull::new(unsafe { perihelion_play_start(wav.as_ptr(), wav.len()) })
            .map(|handle| {
                let paused = Cell::new(false);
                Box::new(Player { handle, paused }) as _
            })
            .ok_or_else(|| "Couldn't play that audio.".to_owned())
    }

    fn speak(&self, text: &str, speed: f32, language: &str) -> Result<Box<dyn Sound>, String> {
        let (text, language) = (c_string(text), c_string(language));
        // SAFETY: two nul-terminated strings.
        NonNull::new(unsafe { perihelion_speak_start(text.as_ptr(), speed, language.as_ptr()) })
            .map(|speaker| Box::new(Speaker(speaker)) as _)
            .ok_or_else(|| "The system voice could not read this response.".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::takes;

    #[test]
    fn a_finished_player_is_not_held_or_played_again() {
        assert!(takes(true, false, true));
        assert!(takes(false, true, false));
        assert!(!takes(true, false, false), "nothing to pause");
        assert!(!takes(false, false, false), "nothing to resume");
    }
}
