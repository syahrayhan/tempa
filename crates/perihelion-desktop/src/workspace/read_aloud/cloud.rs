//! Read aloud with a cloud voice, as T3 Code plays it: the reply is asked for in pieces, the
//! next one while this one plays, and they play one after another.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use perihelion_engine::{
    CloudKind, Speech, SpeechRequest, SpeechVoice, SpokenWord, estimated_words, sentence_start,
    speech_pieces, spoken_word_start, word_at,
};

use super::*;

pub(super) struct Cloud {
    kind: CloudKind,
    /// The model and voice, known once the first piece came.
    voice: Option<SpeechVoice>,
    /// The parts of the text that are asked for one by one.
    pieces: Vec<Range<usize>>,
    /// The piece that plays, or is waited for.
    at: usize,
    /// How many pieces were asked for.
    asked: usize,
    playing: Option<Playing>,
    /// A piece that came before its turn.
    next: Option<Result<(SpeechVoice, Speech), String>>,
    /// Stops the requests under way, once the reading is over.
    stop: Arc<AtomicBool>,
}

struct Playing {
    sound: Box<dyn Sound>,
    /// In bytes of its piece.
    words: Vec<SpokenWord>,
    /// The service gave their times; else they are estimates, too rough to seek to.
    exact: bool,
    /// The speed it was spoken at.
    speed: u16,
}

impl Drop for Cloud {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Cloud {
    /// The pieces to ask for to read `text` from `from` on. They start at its sentence, so
    /// the voice reads the word in context.
    pub(super) fn new(kind: CloudKind, text: &str, from: usize) -> Self {
        let lead = sentence_start(text, from);
        let pieces = speech_pieces(&text[lead..])
            .into_iter()
            .map(|(at, piece)| lead + at..lead + at + piece.len())
            .filter(|piece| piece.end > from)
            .collect();
        Self {
            kind,
            voice: None,
            pieces,
            at: 0,
            asked: 0,
            playing: None,
            next: None,
            stop: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// Whether the piece whose turn it is has not come yet.
    pub(super) fn loading(&self) -> bool {
        self.playing.is_none() && self.next.is_none()
    }

    /// Whether a request is under way.
    pub(super) fn busy(&self) -> bool {
        self.asked
            > self.at + usize::from(self.playing.is_some()) + usize::from(self.next.is_some())
    }

    pub(super) fn set_paused(&self, paused: bool) {
        if let Some(playing) = &self.playing {
            playing.sound.set_paused(paused);
        }
    }

    pub(super) fn set_speed(&self, speed: u16) {
        if let Some(playing) = &self.playing {
            playing
                .sound
                .set_rate(f32::from(speed) / f32::from(playing.speed));
        }
    }

    /// Goes to the byte `at` of `text` within what plays, if its time is known.
    pub(super) fn seek(&self, text: &str, at: usize) -> bool {
        let (Some(playing), Some(piece)) = (&self.playing, self.pieces.get(self.at)) else {
            return false;
        };
        if !playing.exact || !piece.contains(&at) {
            return false;
        }
        // Timed words part only at spaces, so one can span sentences that no space separates;
        // its time is an earlier sentence's.
        let spoken = spoken_word_start(text, at);
        let word = (playing.words.iter())
            .find(|w| w.end > at - piece.start)
            .filter(|w| piece.start + w.start >= spoken);
        if let Some(word) = word {
            playing.sound.seek(word.from);
        }
        word.is_some()
    }
}

impl Workspace {
    /// The reading's cloud voice, while the user still wants it: a provider picked since, or
    /// none, gets no more of the reply.
    fn cloud_reading(&mut self) -> Option<(&mut Reading, u64)> {
        let wanted = self.engine.read_cloud(&self.settings.voice);
        let reading = self.read_aloud.reading.as_mut()?;
        let id = reading.id;
        match &reading.voice {
            Voice::Cloud(cloud) if Some(cloud.kind) == wanted => Some((reading, id)),
            _ => None,
        }
    }

    /// Asks for the next piece off the UI thread.
    pub(super) fn ask_for_speech(&mut self, cx: &mut Context<Self>) {
        let (engine, devices) = (self.engine.clone(), voice::devices(cx));
        let settings = self.settings.voice.clone();
        let Some((reading, id)) = self.cloud_reading() else {
            return;
        };
        let Voice::Cloud(cloud) = &mut reading.voice else {
            return;
        };
        let Some(piece) = cloud.pieces.get(cloud.asked) else {
            return;
        };
        let text = reading.text[piece.clone()].to_owned();
        let ix = cloud.asked;
        cloud.asked += 1;
        let (kind, voice, stop) = (cloud.kind, cloud.voice.clone(), cloud.stop.clone());
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_spawn(async move {
                    perihelion_git::cancellable(stop, || {
                        let send = |request: &SpeechRequest| devices.send_speech(&engine, request);
                        let voice = match voice {
                            Some(voice) => voice,
                            None => engine.speech_voice(kind, &settings, &send)?,
                        };
                        let speech = engine.speech(&voice, settings.read_speed, &text, &send)?;
                        Ok::<_, String>((voice, speech))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some((reading, now)) = this.cloud_reading() else {
                    return;
                };
                let Voice::Cloud(cloud) = &mut reading.voice else {
                    return;
                };
                // Only one piece is asked for past the one that plays.
                if now == id && (ix == cloud.at || ix == cloud.at + 1) {
                    cloud.next = Some(got);
                    this.play_next_piece(cx);
                }
            });
        })
        .detach();
    }

    /// Plays the piece whose turn it is, once it came. One that came while the reading is
    /// held starts when it is resumed.
    pub(super) fn play_next_piece(&mut self, cx: &mut Context<Self>) {
        let devices = voice::devices(cx);
        let speed = self.settings.voice.read_speed;
        let Some((reading, _)) = self.cloud_reading() else {
            return;
        };
        let Voice::Cloud(cloud) = &mut reading.voice else {
            return;
        };
        // What came is the piece after the one that plays.
        if cloud.playing.is_some() || reading.paused && matches!(cloud.next, Some(Ok(_))) {
            return cx.notify();
        }
        let Some(got) = cloud.next.take() else {
            return;
        };
        let got = got.and_then(|(voice, speech)| {
            let sound = devices.play(&speech.audio)?;
            Ok((voice, speech, sound))
        });
        let (voice, speech, sound) = match got {
            Ok(got) => got,
            Err(error) => {
                self.stop_reading(cx);
                self.notice = Some(error.into());
                return cx.notify();
            }
        };
        let piece = cloud.pieces[cloud.at].clone();
        let exact = !speech.words.is_empty();
        let words = if exact {
            speech.words
        } else {
            estimated_words(&reading.text[piece.clone()], sound.duration())
        };
        cloud.voice = Some(voice);
        cloud.playing = Some(Playing {
            sound,
            words,
            exact,
            speed: speech.speed.max(1),
        });
        cloud.set_speed(speed);
        cloud.seek(&reading.text, reading.from);
        self.ask_for_speech(cx);
        cx.notify();
    }

    /// Moves the word on, and the reading to its next piece; false once it is over.
    pub(super) fn follow_speech(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((reading, _)) = self.cloud_reading() else {
            self.stop_reading(cx);
            return false;
        };
        let Voice::Cloud(cloud) = &mut reading.voice else {
            return false;
        };
        let Some(playing) = &cloud.playing else {
            return true;
        };
        if playing.sound.word().is_some() {
            let start = cloud.pieces[cloud.at].start;
            if let Some(word) = word_at(&playing.words, playing.sound.seconds()) {
                let word = start + word.start..start + word.end;
                if word != reading.word {
                    reading.word = word;
                    cx.notify();
                }
            }
            return true;
        }
        cloud.playing = None;
        cloud.at += 1;
        if cloud.at >= cloud.pieces.len() {
            self.stop_reading(cx);
            return false;
        }
        cx.notify();
        self.play_next_piece(cx);
        self.read_aloud.reading.is_some()
    }
}
