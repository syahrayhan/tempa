//! Dictation into the composer, as in T3 Code: the microphone runs from the
//! user's press to their stop, and the words land at the cursor. Nothing is
//! sent unless they press Send.

use std::time::{Duration, Instant};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::spinner::Spinner;
use perihelion_engine::{
    Access, Capture, Destination, DraftAround, MAX_RECORDING_SAMPLES, SAMPLE_RATE, VoiceHost,
    pick_microphone, spaced, wav,
};

use super::*;
use crate::voice;

const POLL: Duration = Duration::from_millis(100);
const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
const SPEECH_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";

#[derive(Default)]
pub(super) struct Dictation {
    session: Option<Session>,
    /// Counts sessions, so a late answer for a discarded one is dropped.
    count: u64,
    /// The permission macOS refused: its settings address and what to say.
    denied: Option<(&'static str, &'static str)>,
}

struct Session {
    id: u64,
    thread: ThreadId,
    project: ProjectId,
    phase: Phase,
    /// When the shortcut that started it went down, while it is still down.
    pressed: Option<Instant>,
    /// The user pressed Send while recording.
    send: bool,
    /// The recording is attached as it is, not transcribed.
    raw: bool,
    _escape: Subscription,
}

enum Phase {
    Starting,
    Recording {
        capture: Box<dyn Capture>,
        samples: Vec<i16>,
    },
    Transcribing,
    /// Holds the words as heard, which Skip inserts.
    Cleaning(String),
}

enum Opened {
    Recording(Box<dyn Capture>),
    Denied(&'static str, &'static str),
    Failed(String),
}

/// Writes a recording where pasted files are kept, so it can be attached.
fn write_recording(samples: &[i16]) -> std::io::Result<PathBuf> {
    let dir = crate::attachment_preview::pasted_root().join(ItemId::generate().to_string());
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("recording.wav");
    std::fs::write(&path, wav(samples))?;
    Ok(path)
}

/// Asks for what `destination` needs and starts recording. Blocks. Nothing is
/// transcribed without one.
fn open(
    host: &dyn VoiceHost,
    destination: Option<Destination>,
    priority: &[perihelion_engine::Microphone],
) -> Opened {
    match host.microphone_access() {
        Access::Granted => {}
        Access::Denied => {
            return Opened::Denied(MICROPHONE_SETTINGS, "Microphone access is off.");
        }
        Access::Unavailable(why) => return Opened::Failed(why),
    }
    if destination == Some(Destination::Mac) {
        match host.speech_access() {
            Access::Granted => {}
            Access::Denied => {
                return Opened::Denied(SPEECH_SETTINGS, "Speech recognition access is off.");
            }
            Access::Unavailable(why) => return Opened::Failed(why),
        }
    }
    let connected = if priority.is_empty() {
        Vec::new()
    } else {
        host.microphones()
    };
    match host.open(pick_microphone(priority, &connected)) {
        Ok(capture) => Opened::Recording(capture),
        Err(error) => Opened::Failed(error),
    }
}

impl Workspace {
    fn session(&mut self, id: u64) -> Option<&mut Session> {
        self.dictation.session.as_mut().filter(|s| s.id == id)
    }

    /// The microphone button and `mod+shift+d`: starts, or stops and writes.
    pub(super) fn toggle_dictation(
        &mut self,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = &self.dictation.session {
            // A held key repeats; only a press after it came up counts.
            // shortcut: macOS reports no key-up while Cmd stays down, so a
            // second tap without lifting Cmd is ignored.
            if by_key && session.pressed.is_some() {
                return;
            }
            match session.phase {
                Phase::Starting => self.cancel_dictation(cx),
                Phase::Recording { .. } => self.finish_dictation(window, cx),
                Phase::Transcribing | Phase::Cleaning(_) => {}
            }
            return;
        }
        match self.settings.voice.destination {
            _ if self.records_raw() => self.start_dictation(None, by_key, window, cx),
            None => self.open_voice_settings(window, cx),
            Some(Destination::Off) => {}
            destination => self.start_dictation(destination, by_key, window, cx),
        }
    }

    /// Whether a press records audio for the chat's running agent.
    // shortcut: only a connected agent says it takes audio, so a new chat's
    // first recording is dictated.
    fn records_raw(&self) -> bool {
        let Some(open) = &self.open else { return false };
        self.settings.voice.raw_audio
            && self
                .live
                .values()
                .any(|live| live.thread_id == open.thread.id && live.connection.supports_audio())
    }

    fn open_voice_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::Settings {
            self.open_settings(window, cx);
        }
        if let Some((view, _)) = &self.settings_view {
            view.update(cx, |view, cx| view.show_voice(window, cx));
        }
    }

    fn start_dictation(
        &mut self,
        destination: Option<Destination>,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open_thread) = self.open.as_ref().filter(|_| self.panel == Panel::Chat) else {
            return;
        };
        let (thread, project) = (
            open_thread.thread.id.clone(),
            open_thread.project.id.clone(),
        );
        // The microphone would hear it.
        self.stop_reading(cx);
        self.dictation.denied = None;
        self.dictation.count += 1;
        let id = self.dictation.count;
        let workspace = cx.entity().downgrade();
        let own = window.window_handle();
        let escape = cx.intercept_keystrokes(move |event, window, app| {
            if window.window_handle() == own && event.keystroke.key == "escape" {
                app.stop_propagation();
                let _ = workspace.update(app, |this, cx| this.cancel_dictation(cx));
            }
        });
        self.dictation.session = Some(Session {
            id,
            thread,
            project,
            phase: Phase::Starting,
            pressed: by_key.then(Instant::now),
            send: false,
            raw: destination.is_none(),
            _escape: escape,
        });
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        let host = voice::devices(cx);
        let priority = self.settings.voice.microphones.clone();
        cx.spawn_in(window, async move |this, cx| {
            let opened = cx
                .background_spawn(async move { open(host.as_ref(), destination, &priority) })
                .await;
            let started = this.update_in(cx, |this, _, cx| this.dictation_opened(id, opened, cx));
            if !matches!(started, Ok(true)) {
                return;
            }
            loop {
                cx.background_executor().timer(POLL).await;
                let more =
                    this.update_in(cx, |this, window, cx| this.poll_dictation(id, window, cx));
                if !matches!(more, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Whether recording began. A capture nobody waits for is dropped, which
    /// releases the microphone.
    fn dictation_opened(&mut self, id: u64, opened: Opened, cx: &mut Context<Self>) -> bool {
        if self.session(id).is_none() {
            return false;
        }
        cx.notify();
        match opened {
            Opened::Recording(capture) => {
                if let Some(session) = self.session(id) {
                    session.phase = Phase::Recording {
                        capture,
                        samples: Vec::new(),
                    };
                }
                return true;
            }
            Opened::Denied(address, message) => self.dictation.denied = Some((address, message)),
            Opened::Failed(error) => self.fail("Couldn't record", error),
        }
        self.dictation.session = None;
        false
    }

    /// Takes what was heard; `false` once there is nothing left to poll.
    fn poll_dictation(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let shown = self.panel == Panel::Chat;
        let open = self.open.as_ref().map(|o| o.thread.id.clone());
        let Some(session) = self.session(id) else {
            return false;
        };
        // Leaving the chat releases the microphone.
        if !shown || open.as_ref() != Some(&session.thread) {
            self.cancel_dictation(cx);
            return false;
        }
        let Phase::Recording { capture, samples } = &mut session.phase else {
            return false;
        };
        if let Err(error) = capture.read(samples) {
            self.cancel_dictation(cx);
            self.fail("Recording stopped", error);
            return false;
        }
        cx.notify();
        if samples.len() >= MAX_RECORDING_SAMPLES {
            self.finish_dictation(window, cx);
            return false;
        }
        true
    }

    /// Stops the microphone and turns what it heard into text.
    fn finish_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.dictation.session else {
            return;
        };
        let Phase::Recording { capture, samples } = &mut session.phase else {
            return;
        };
        let _ = capture.read(samples);
        let mut samples = std::mem::take(samples);
        samples.truncate(MAX_RECORDING_SAMPLES);
        // Dropping the capture here releases the microphone.
        session.phase = Phase::Transcribing;
        let (id, project, raw) = (session.id, session.project.clone(), session.raw);
        cx.notify();
        if samples.is_empty() {
            return self.end_dictation_quietly("No speech heard.", cx);
        }
        if raw {
            return self.attach_recording(id, samples, window, cx);
        }
        let engine = self.engine.clone();
        let host = voice::devices(cx);
        cx.spawn_in(window, async move |this, cx| {
            let heard = cx
                .background_spawn(async move {
                    engine.transcribe(host.as_ref(), &samples, Some(&project.0))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.session(id).is_none() {
                    return;
                }
                match heard {
                    Ok(text) if text.is_empty() => {
                        this.end_dictation_quietly("No speech heard.", cx)
                    }
                    Ok(text) => this.clean_up_dictation(id, text, window, cx),
                    Err(error) => {
                        this.cancel_dictation(cx);
                        this.fail("Couldn't transcribe the recording", error);
                    }
                }
            });
        })
        .detach();
    }

    fn attach_recording(
        &mut self,
        id: u64,
        samples: Vec<i16>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let written = cx
                .background_spawn(async move { write_recording(&samples) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(session) = this.dictation.session.take_if(|s| s.id == id) else {
                    // Discarded while it was written.
                    if let Ok(path) = written {
                        let _ = std::fs::remove_file(path);
                    }
                    return;
                };
                let open = this.open.as_ref().filter(|o| o.thread.id == session.thread);
                let Some(workdir) = open.map(|o| o.workdir.clone()) else {
                    return;
                };
                match written {
                    Ok(path) => {
                        this.attach_to_draft(&session.thread, &[path], &workdir, true, cx);
                        if session.send {
                            this.send(window, cx);
                        }
                    }
                    Err(error) => this.fail("Couldn't attach the recording", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn end_dictation_quietly(&mut self, notice: &'static str, cx: &mut Context<Self>) {
        self.dictation.session = None;
        self.notice = Some(notice.into());
        cx.notify();
    }

    fn draft_around_cursor(&self, cx: &App) -> DraftAround {
        let composer = self.composer.read(cx);
        let value = composer.value();
        let range = composer.selected_range();
        DraftAround {
            before: value.get(..range.start).unwrap_or_default().to_owned(),
            selected: value.get(range.clone()).unwrap_or_default().to_owned(),
            after: value.get(range.end..).unwrap_or_default().to_owned(),
        }
    }

    fn clean_up_dictation(
        &mut self,
        id: u64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.voice.cleanup {
            return self.insert_dictation(text, window, cx);
        }
        let draft = self.draft_around_cursor(cx);
        let Some(session) = self.session(id) else {
            return;
        };
        session.phase = Phase::Cleaning(text.clone());
        let (thread, project) = (session.thread.clone(), session.project.clone());
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (cleaned, text) = cx
                .background_spawn(async move {
                    let cleaned =
                        engine.clean_up_transcript(Some(&thread), Some(&project.0), &text, &draft);
                    (cleaned, text)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Skip or Escape already decided.
                if this.session(id).is_none() {
                    return;
                }
                let text = match cleaned {
                    Ok(cleaned) => cleaned.unwrap_or(text),
                    Err(error) => {
                        this.fail("Couldn't clean up the transcript", error);
                        text
                    }
                };
                this.insert_dictation(text, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn skip_cleanup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Session {
            phase: Phase::Cleaning(text),
            ..
        }) = &self.dictation.session
        {
            let text = text.clone();
            self.insert_dictation(text, window, cx);
        }
    }

    fn insert_dictation(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.dictation.session.take() else {
            return;
        };
        if self.open.as_ref().map(|o| &o.thread.id) != Some(&session.thread) {
            return;
        }
        let around = self.draft_around_cursor(cx);
        let text = spaced(&around.before, &text, &around.after);
        self.composer
            .update(cx, |input, cx| input.replace(text, window, cx));
        if session.send {
            self.send(window, cx);
        }
        cx.notify();
    }

    /// Discards the recording or the pending text, and releases the microphone.
    pub(super) fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        if self.dictation.session.take().is_some() {
            cx.notify();
        }
    }

    /// Send pressed while recording: finishes, then submits.
    pub(super) fn dictation_takes_send(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = &mut self.dictation.session else {
            return false;
        };
        if !matches!(session.phase, Phase::Recording { .. }) {
            return false;
        }
        session.send = true;
        self.finish_dictation(window, cx);
        true
    }

    /// The shortcut's keys came up.
    pub(super) fn dictation_key_released(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.settings.voice.shortcut;
        let Some(session) = &mut self.dictation.session else {
            return;
        };
        let Some(pressed) = session.pressed.take() else {
            return;
        };
        if mode.release_stops(pressed.elapsed()) {
            match session.phase {
                Phase::Starting => self.cancel_dictation(cx),
                _ => self.finish_dictation(window, cx),
            }
        }
    }

    /// The controls beside Send.
    pub(super) fn render_dictation(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let off = self.settings.voice.destination == Some(Destination::Off);
        if off && !self.settings.voice.raw_audio {
            return None;
        }
        let row = h_flex()
            .id("dictation")
            .test_support()
            .gap_1()
            .items_center();
        let note = |text: String| {
            div()
                .text_xs()
                .text_color(theme::palette(cx).text_secondary)
                .child(text)
        };
        let discard = || {
            Button::new("dictation-discard")
                .ghost()
                .small()
                .icon(IconName::Close)
                .accessibility_label("Discard recording")
                .tooltip("Discard (Esc)")
                .on_click(cx.listener(|this, _, _, cx| this.cancel_dictation(cx)))
        };
        let row = match self.dictation.session.as_ref().map(|s| &s.phase) {
            None => row
                .when_some(self.dictation.denied, |row, (address, message)| {
                    row.child(note(message.to_owned())).child(
                        Button::new("dictation-system-settings")
                            .outline()
                            .small()
                            .label("Open System Settings")
                            .on_click(move |_, _, cx| cx.open_url(address)),
                    )
                })
                .child(
                    Button::new("dictate")
                        .ghost()
                        .small()
                        .icon(IconName::Mic)
                        .accessibility_label("Dictate")
                        .tooltip("Dictate into the message")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_dictation(false, window, cx)
                        })),
                ),
            Some(Phase::Starting) => row.child(Spinner::new()).child(discard()),
            Some(Phase::Recording { samples, .. }) => {
                let seconds = samples.len() / SAMPLE_RATE as usize;
                row.child(div().size(px(8.)).rounded_full().bg(cx.theme().danger))
                    .child(note(format!(
                        "Recording {}:{:02}",
                        seconds / 60,
                        seconds % 60
                    )))
                    .child(discard())
                    .child(
                        Button::new("dictation-stop")
                            .danger()
                            .small()
                            .icon(IconName::Square)
                            .label("Stop")
                            .accessibility_label("Stop recording")
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.finish_dictation(window, cx)
                                }),
                            ),
                    )
            }
            Some(Phase::Transcribing) => row
                .child(Spinner::new())
                .child(note(
                    if self.dictation.session.as_ref().is_some_and(|s| s.raw) {
                        "Attaching…".to_owned()
                    } else {
                        "Transcribing…".to_owned()
                    },
                ))
                .child(discard()),
            Some(Phase::Cleaning(_)) => row
                .child(Spinner::new())
                .child(note("Cleaning up…".to_owned()))
                .child(
                    Button::new("dictation-skip")
                        .ghost()
                        .small()
                        .label("Skip")
                        .tooltip("Insert the words as heard")
                        .on_click(cx.listener(|this, _, window, cx| this.skip_cleanup(window, cx))),
                ),
        };
        Some(row.into_any_element())
    }
}

#[cfg(test)]
#[path = "dictation_tests.rs"]
mod tests;
