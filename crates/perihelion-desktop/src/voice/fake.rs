//! A microphone and speech recogniser that are only memory.

use std::sync::{Arc, Mutex};

use perihelion_engine::{
    Access, Capture, Engine, Microphone, SpeechReply, SpeechRequest, VoiceHost,
};

use super::{Sound, VoiceDevices};

#[derive(Default)]
pub(crate) struct State {
    pub open: usize,
    pub opened: Vec<Option<String>>,
    pub recognized: usize,
    pub spoken: Vec<String>,
    pub speaking: usize,
    pub paused: bool,
    pub deny_microphone: bool,
    /// The microphone delivers nothing.
    pub silent: bool,
    /// The device goes away after its next samples.
    pub unplug: bool,
    pub stops_early: bool,
    /// The last recognition ran under a cancel that was already set.
    pub cancelled: bool,
    /// Recordings played, where the one playing is, how fast, and whether it finished.
    pub played: Vec<Vec<u8>>,
    pub seconds: f64,
    pub rate: f32,
    pub ended: bool,
    /// What a cloud voice was asked for, as URL and body, and how it answers.
    pub sent: Vec<(String, String)>,
    pub status: u16,
}

#[derive(Clone, Default)]
pub(crate) struct Fake(pub Arc<Mutex<State>>);

struct Tone(Fake);

impl Capture for Tone {
    fn read(&mut self, into: &mut Vec<i16>) -> Result<(), String> {
        let state = self.0.0.lock().unwrap();
        if !state.silent {
            into.extend([3000; 1600]);
        }
        if state.unplug {
            return Err("The microphone stopped.".to_owned());
        }
        Ok(())
    }
}

impl Drop for Tone {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().open -= 1;
    }
}

struct Reading(Fake);

impl Sound for Reading {
    fn word(&self) -> Option<(usize, usize)> {
        (!self.0.0.lock().unwrap().ended).then_some((0, 1))
    }
    fn seconds(&self) -> f64 {
        self.0.0.lock().unwrap().seconds
    }
    fn duration(&self) -> f64 {
        10.
    }
    fn seek(&self, seconds: f64) {
        self.0.0.lock().unwrap().seconds = seconds;
    }
    fn set_rate(&self, rate: f32) {
        self.0.0.lock().unwrap().rate = rate;
    }
    fn set_paused(&self, paused: bool) {
        self.0.0.lock().unwrap().paused = paused;
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().speaking -= 1;
    }
}

impl VoiceHost for Fake {
    fn microphone_access(&self) -> Access {
        if self.0.lock().unwrap().deny_microphone {
            Access::Denied
        } else {
            Access::Granted
        }
    }
    fn speech_access(&self) -> Access {
        Access::Granted
    }
    fn microphones(&self) -> Vec<Microphone> {
        ["Built-in", "USB"]
            .map(|name| Microphone {
                id: name.to_lowercase(),
                label: name.to_owned(),
            })
            .into()
    }
    fn open(&self, microphone: Option<&str>) -> Result<Box<dyn Capture>, String> {
        let mut state = self.0.lock().unwrap();
        state.open += 1;
        state.opened.push(microphone.map(str::to_owned));
        Ok(Box::new(Tone(self.clone())))
    }
    fn recognize(
        &self,
        _: &[i16],
        _: &str,
        _: &[String],
    ) -> Result<(String, Option<String>), String> {
        let mut state = self.0.lock().unwrap();
        state.recognized += 1;
        // Refused before it starts, as a discarded request would be.
        state.cancelled = perihelion_git::run_with_input(
            &mut std::process::Command::new("true"),
            None,
            std::time::Duration::from_secs(5),
            0,
        )
        .is_err_and(|e| e.kind() == std::io::ErrorKind::Interrupted);
        let early = state.stops_early.then(|| "lost the recogniser".to_owned());
        Ok(("ship the fix".to_owned(), early))
    }
}

impl VoiceDevices for Fake {
    fn play(&self, audio: &[u8]) -> Result<Box<dyn Sound>, String> {
        let mut state = self.0.lock().unwrap();
        state.speaking += 1;
        state.played.push(audio.to_vec());
        (state.seconds, state.ended) = (0., false);
        Ok(Box::new(Reading(self.clone())))
    }
    /// Answers every request with a second of PCM, ElevenLabs' with each character a tenth
    /// of a second long, or with `status`.
    fn send_speech(&self, _: &Engine, request: &SpeechRequest) -> Result<SpeechReply, String> {
        let mut state = self.0.lock().unwrap();
        let body = request.body.clone().unwrap_or_default();
        state.sent.push((request.url.clone(), body.clone()));
        let timed = request.url.contains("/text-to-speech/");
        let answer = if timed {
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            let characters: Vec<String> = (body["text"].as_str().unwrap().chars())
                .map(String::from)
                .collect();
            let at = |ix: usize| ix as f64 / 10.;
            serde_json::json!({
                "audio_base64": perihelion_engine::base64_encode(b"mp3"),
                "alignment": {
                    "character_start_times_seconds":
                        (0..characters.len()).map(at).collect::<Vec<_>>(),
                    "character_end_times_seconds":
                        (1..=characters.len()).map(at).collect::<Vec<_>>(),
                    "characters": characters,
                },
            })
            .to_string()
            .into_bytes()
        } else {
            vec![0; 48_000]
        };
        Ok(SpeechReply {
            status: match state.status {
                0 => 200,
                status => status,
            },
            content_type: "audio/pcm".to_owned(),
            body: answer,
        })
    }
    fn speak(&self, text: &str, _: f32, _: &str) -> Result<Box<dyn Sound>, String> {
        let mut state = self.0.lock().unwrap();
        state.spoken.push(text.to_owned());
        state.speaking += 1;
        Ok(Box::new(Reading(self.clone())))
    }
}
