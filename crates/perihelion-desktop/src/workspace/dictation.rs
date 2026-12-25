//! Dictation into the composer, as in T3 Code: the microphone runs from the
//! user's press to their stop, and the words land at the cursor. Nothing is
//! sent unless they press Send.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::spinner::Spinner;
use perihelion_engine::{
    Access, Capture, Destination, DraftAround, MAX_RECORDING_SAMPLES, SAMPLE_RATE, VoiceHost,
    pick_microphone, spaced, wav,
};

use super::*;
use crate::voice::{self, MICROPHONE_SETTINGS};

const POLL: Duration = Duration::from_millis(100);
/// By the clock too: a device that delivers nothing never fills the samples.
const LIMIT: Duration = Duration::from_secs((MAX_RECORDING_SAMPLES / SAMPLE_RATE as usize) as u64);
const SPEECH_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";

#[derive(Default)]
pub(super) struct Dictation {
    /// At most one per chat. The one of the chat on screen has the controls;
    /// the others finish their text for the chat they belong to.
    sessions: Vec<Session>,
    /// Counts sessions. Never reset, so no answer can reach another session.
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
    /// How the user asked to send it, to do once the words are in, and the
    /// draft they saw then.
    send: Option<(SendAs, Box<drafts::ComposerDraft>)>,
    /// The words are only the start of what was said, so nothing sends them.
    partial: bool,
    /// The recording is attached as it is, not transcribed.
    raw: bool,
    /// The chat was left: back in it the cursor was reset, so the words go to
    /// the end of the draft.
    left: bool,
    /// Send was pressed before the user went elsewhere: not sent by itself.
    held: bool,
    /// Set when the session goes: the permission wait opens no microphone,
    /// and a transcription or clean-up still running is stopped.
    stop: Arc<AtomicBool>,
    _escape: Subscription,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The kind of send that waits for the words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendAs {
    /// Enter or the Send button.
    Submit,
    /// The send chord.
    Chord,
    /// The Steer button.
    Steer,
}

enum Phase {
    Starting,
    Recording {
        capture: Box<dyn Capture>,
        samples: Vec<i16>,
        since: Instant,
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

/// What a session ends with.
enum Heard {
    Words(String),
    Recording(Written),
}

/// A recording file, removed unless a draft takes it.
struct Written(Option<PathBuf>);

impl Drop for Written {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            perihelion_engine::remove_recording(&crate::attachment_preview::pasted_root(), path);
        }
    }
}

/// Writes a recording where pasted files are kept, so it can be attached.
fn write_recording(samples: &[i16]) -> std::io::Result<Written> {
    let dir = crate::attachment_preview::pasted_root().join(ItemId::generate().to_string());
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("recording.wav");
    let written = Written(Some(path.clone()));
    std::fs::write(path, wav(samples))?;
    Ok(written)
}

/// Asks for what `destination` needs and starts recording. Blocks. Nothing is
/// transcribed without one.
fn open(
    host: &dyn VoiceHost,
    destination: Option<Destination>,
    priority: &[perihelion_engine::Microphone],
    stop: &AtomicBool,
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
    // Discarded while macOS was asking: the microphone stays shut.
    if stop.load(Ordering::Relaxed) {
        return Opened::Failed("Discarded.".to_owned());
    }
    match host.open(pick_microphone(priority, &connected)) {
        Ok(capture) => Opened::Recording(capture),
        Err(error) => Opened::Failed(error),
    }
}

impl Workspace {
    fn session(&mut self, id: u64) -> Option<&mut Session> {
        self.dictation.sessions.iter_mut().find(|s| s.id == id)
    }

    fn take_session(&mut self, id: u64) -> Option<Session> {
        let at = self.dictation.sessions.iter().position(|s| s.id == id)?;
        Some(self.dictation.sessions.remove(at))
    }

    fn composer_holds(&self, thread: &ThreadId) -> bool {
        self.open.as_ref().is_some_and(|o| &o.thread.id == thread)
    }

    /// The session of the chat on screen.
    fn dictating(&self) -> Option<&Session> {
        self.dictation
            .sessions
            .iter()
            .find(|s| self.composer_holds(&s.thread))
    }

    /// Whether Send would end a recording.
    pub(super) fn recording(&self) -> bool {
        self.dictating()
            .is_some_and(|s| matches!(s.phase, Phase::Recording { .. }))
    }

    /// The microphone button and `mod+shift+d`: starts, or stops and writes.
    pub(super) fn toggle_dictation(
        &mut self,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.dictating() {
            // A held key repeats; only a press after it came up counts.
            // shortcut: macOS reports no key-up while Cmd stays down, so a
            // second tap without lifting Cmd is ignored.
            if by_key && session.pressed.is_some() {
                return;
            }
            let id = session.id;
            match session.phase {
                Phase::Starting => self.cancel_dictation(cx),
                Phase::Recording { .. } => self.finish_dictation(id, cx),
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
                let _ = workspace.update(app, |this, cx| {
                    if this.panel == Panel::Chat && this.dictating().is_some_and(|s| s.id == id) {
                        cx.stop_propagation();
                        this.cancel_dictation(cx);
                    }
                });
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        self.dictation.sessions.push(Session {
            id,
            thread,
            project,
            phase: Phase::Starting,
            pressed: by_key.then(Instant::now),
            send: None,
            partial: false,
            raw: destination.is_none(),
            left: false,
            held: false,
            stop,
            _escape: escape,
        });
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        let host = voice::devices(cx);
        let priority = self.settings.voice.microphones.clone();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(
                    async move { open(host.as_ref(), destination, &priority, &stopped) },
                )
                .await;
            let started = this.update(cx, |this, cx| this.dictation_opened(id, opened, cx));
            if !matches!(started, Ok(true)) {
                return;
            }
            loop {
                cx.background_executor().timer(POLL).await;
                let more = this.update(cx, |this, cx| this.poll_dictation(id, cx));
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
        let since = cx.background_executor().now();
        let shown = self.panel == Panel::Chat && self.dictating().is_some_and(|s| s.id == id);
        let Some(session) = self.session(id) else {
            return false;
        };
        cx.notify();
        match opened {
            // Answered after the user went to Settings: not kept.
            Opened::Recording(_) if !shown => {}
            Opened::Recording(capture) => {
                session.phase = Phase::Recording {
                    capture,
                    samples: Vec::new(),
                    since,
                };
                return true;
            }
            Opened::Denied(address, message) => self.dictation.denied = Some((address, message)),
            Opened::Failed(error) => self.fail("Couldn't record", error),
        }
        self.take_session(id);
        false
    }

    /// Takes what was heard; `false` once there is nothing left to poll.
    fn poll_dictation(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let shown = self.panel == Panel::Chat && self.dictating().is_some_and(|s| s.id == id);
        let Some(session) = self.session(id) else {
            return false;
        };
        let Phase::Recording {
            capture,
            samples,
            since,
        } = &mut session.phase
        else {
            return false;
        };
        let failed = capture.read(samples).err();
        let full = samples.len() >= MAX_RECORDING_SAMPLES || now - *since >= LIMIT;
        cx.notify();
        // Leaving the chat releases the microphone; what was said is kept.
        if let Some(error) = &failed {
            self.fail("Recording stopped", error.clone());
        }
        if failed.is_some() || full || !shown {
            self.finish_dictation(id, cx);
            return false;
        }
        true
    }

    /// The chat on screen is going: its microphone is released at once, and
    /// what was said still reaches its draft.
    pub(super) fn leave_dictation(&mut self, cx: &mut Context<Self>) {
        self.dictation.denied = None;
        let Some((id, starting)) = self
            .dictating()
            .map(|s| (s.id, matches!(s.phase, Phase::Starting)))
        else {
            return;
        };
        if starting {
            // Nothing was said yet.
            self.take_session(id);
            return;
        }
        if let Some(session) = self.session(id) {
            session.left = true;
            session.held = session.send.is_some();
        }
        self.finish_dictation(id, cx);
    }

    /// Stops the microphone and turns what it heard into text.
    fn finish_dictation(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else {
            return;
        };
        let Phase::Recording {
            capture, samples, ..
        } = &mut session.phase
        else {
            return;
        };
        let _ = capture.read(samples);
        let mut samples = std::mem::take(samples);
        samples.truncate(MAX_RECORDING_SAMPLES);
        // Dropping the capture here releases the microphone.
        session.phase = Phase::Transcribing;
        let (project, raw) = (session.project.clone(), session.raw);
        let stop = session.stop.clone();
        cx.notify();
        if samples.is_empty() {
            self.take_session(id);
            self.notice = Some("No speech heard.".into());
            return;
        }
        if raw {
            return self.attach_recording(id, samples, cx);
        }
        let engine = self.engine.clone();
        let host = voice::devices(cx);
        cx.spawn(async move |this, cx| {
            let heard = cx
                .background_spawn(async move {
                    perihelion_git::cancellable(stop, || {
                        engine.transcribe(host.as_ref(), &samples, Some(&project.0))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.session(id).is_none() {
                    return;
                }
                cx.notify();
                match heard {
                    Ok((text, early)) => {
                        if let Some(why) = &early {
                            this.fail("Speech recognition stopped early", why.clone());
                            if let Some(session) = this.session(id) {
                                session.partial = true;
                            }
                        }
                        if !text.is_empty() {
                            return this.clean_up_dictation(id, text, cx);
                        }
                        this.take_session(id);
                        if early.is_none() {
                            this.notice = Some("No speech heard.".into());
                        }
                    }
                    Err(error) => {
                        this.take_session(id);
                        this.fail("Couldn't transcribe the recording", error);
                    }
                }
            });
        })
        .detach();
    }

    fn attach_recording(&mut self, id: u64, samples: Vec<i16>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_spawn(async move { write_recording(&samples) })
                .await;
            // Discarded meanwhile, or the workspace is gone: `written` removes
            // its file as it drops.
            let _ = this.update(cx, |this, cx| {
                if this.session(id).is_none() {
                    return;
                }
                match written {
                    Ok(written) => this.deliver_dictation(id, Heard::Recording(written), cx),
                    Err(error) => {
                        this.take_session(id);
                        this.fail("Couldn't attach the recording", error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ends the session and puts what it heard into the draft of its chat.
    fn deliver_dictation(&mut self, id: u64, heard: Heard, cx: &mut Context<Self>) {
        let (window, owner) = (self.window_handle, cx.entity());
        // Writing into the composer takes the window.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                owner.update(cx, |this, cx| {
                    // Taken only now, so a draft that moved meanwhile is followed.
                    if let Some(session) = this.take_session(id) {
                        this.place_dictation(session, heard, window, cx);
                    }
                })
            });
        });
        cx.notify();
    }

    fn place_dictation(
        &mut self,
        session: Session,
        heard: Heard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread = &session.thread;
        cx.notify();
        let Ok(Some(chat)) = self.engine.store().get_thread(thread) else {
            let what = match &heard {
                Heard::Words(text) => format!("“{}…”", text.chars().take(80).collect::<String>()),
                Heard::Recording(_) => "A recording".to_owned(),
            };
            self.notice = Some(format!("{what} was for a chat that is gone.").into());
            return;
        };
        let on_screen = self.composer_holds(thread);
        let changed = on_screen
            && session
                .send
                .as_ref()
                .is_some_and(|(_, draft)| **draft != self.draft_to_send(cx));
        match heard {
            // The draft was reloaded since, so its cursor means nothing.
            Heard::Words(text) if on_screen && session.left => {
                let mut draft = self.composer.read(cx).value().to_string();
                draft.push_str(&spaced(&draft, &text, ""));
                self.write_draft_text(draft, window, cx);
            }
            Heard::Words(text) if on_screen => {
                let around = self.draft_around(thread, cx);
                let text = spaced(&around.before, &text, &around.after);
                self.composer
                    .update(cx, |input, cx| input.replace(text, window, cx));
            }
            Heard::Words(text) => {
                let draft = self.parked_draft(thread);
                let text = spaced(&draft.text, &text, "");
                draft.text.push_str(&text);
                let draft = draft.clone();
                self.persist_composer_draft(thread, &draft);
            }
            Heard::Recording(mut written) => {
                let (Some(path), Some(workdir)) = (written.0.clone(), self.draft_workdir(thread))
                else {
                    self.notice = Some("Couldn't attach the recording.".into());
                    return;
                };
                if !on_screen {
                    self.parked_draft(thread);
                }
                let label = attachment_label(&path, &workdir);
                self.attach_to_draft(thread, &[path], &workdir, true, cx);
                // Refused ones say why and go.
                if self.holds_file(thread, &label) {
                    written.0 = None;
                }
            }
        }
        let Some((how, _)) = session.send else {
            return;
        };
        if !on_screen || session.held || self.panel != Panel::Chat {
            self.notice = Some(format!("Not sent: your message waits in “{}”.", chat.title).into());
        } else if changed {
            self.notice = Some("Not sent: the message changed meanwhile. Check it first.".into());
        } else if session.partial {
            self.notice =
                Some("Not sent: speech recognition stopped early. Check the words first.".into());
        } else if how != SendAs::Steer && self.turn_running() && !self.settings.queue_follow_ups {
            self.notice = Some("Not sent: the agent is at work.".into());
        } else {
            match how {
                SendAs::Chord => self.send_chord(window, cx),
                // A turn that ended meanwhile leaves nothing to stop.
                SendAs::Steer if self.turn_running() => self.steer(window, cx),
                SendAs::Submit | SendAs::Steer => self.submit(window, cx),
            }
        }
    }

    /// The draft of `from` moved to `to`: what is still being heard goes too.
    pub(super) fn move_dictation(&mut self, from: &ThreadId, to: &ThreadId) {
        let Ok(Some(chat)) = self.engine.store().get_thread(to) else {
            return;
        };
        for session in &mut self.dictation.sessions {
            if session.thread == *from {
                session.thread = to.clone();
                session.project = chat.project_id.clone();
            }
        }
    }

    fn holds_file(&self, thread: &ThreadId, file: &str) -> bool {
        let files = if self.composer_holds(thread) {
            Some(&self.attached_files)
        } else {
            self.drafts.get(thread).map(|draft| &draft.files)
        };
        files.is_some_and(|files| files.iter().any(|f| f == file))
    }

    /// Whether any draft, on screen, parked or queued, still names `path`.
    fn names_recording(&self, path: &Path) -> bool {
        let named = |thread: Option<&ThreadId>, files: &[String]| {
            let workdir = thread.and_then(|id| self.draft_workdir(id));
            files.iter().any(|file| {
                let full = workdir
                    .as_ref()
                    .map_or_else(|| file.into(), |dir| dir.join(file));
                full == path
            })
        };
        let open = self.open.as_ref().map(|o| &o.thread.id);
        named(open, &self.attached_files)
            || self.drafts.iter().any(|(id, d)| named(Some(id), &d.files))
            || self
                .spare_drafts
                .iter()
                .any(|(id, ds)| ds.iter().any(|d| named(Some(id), &d.files)))
            || self.queue.drafts().any(|(id, d)| named(Some(id), &d.files))
    }

    /// Removes the recordings among `files`, of the draft of `thread`, that no
    /// draft names any more.
    pub(super) fn drop_recordings(&self, thread: &ThreadId, files: &[String]) {
        let Some(workdir) = self.draft_workdir(thread) else {
            return;
        };
        for file in files {
            let path = workdir.join(file);
            if !self.names_recording(&path) {
                perihelion_engine::remove_recording(
                    &crate::attachment_preview::pasted_root(),
                    &path,
                );
            }
        }
    }

    /// Where the words will land, which clean-up reads.
    fn draft_around(&self, thread: &ThreadId, cx: &App) -> DraftAround {
        if !self.composer_holds(thread) {
            let before = self.drafts.get(thread).map(|draft| draft.text.clone());
            return DraftAround {
                before: before.unwrap_or_default(),
                selected: String::new(),
                after: String::new(),
            };
        }
        let composer = self.composer.read(cx);
        let value = composer.value();
        let range = composer.selected_range();
        DraftAround {
            before: value.get(..range.start).unwrap_or_default().to_owned(),
            selected: value.get(range.clone()).unwrap_or_default().to_owned(),
            after: value.get(range.end..).unwrap_or_default().to_owned(),
        }
    }

    fn clean_up_dictation(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        if !self.settings.voice.cleanup {
            return self.deliver_dictation(id, Heard::Words(text), cx);
        }
        let Some(thread) = self.session(id).map(|s| s.thread.clone()) else {
            return;
        };
        let draft = self.draft_around(&thread, cx);
        let Some(session) = self.session(id) else {
            return;
        };
        session.phase = Phase::Cleaning(text.clone());
        let (project, stop) = (session.project.clone(), session.stop.clone());
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let (cleaned, text) = cx
                .background_spawn(async move {
                    let cleaned = perihelion_git::cancellable(stop, || {
                        engine.clean_up_transcript(Some(&thread), Some(&project.0), &text, &draft)
                    });
                    (cleaned, text)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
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
                this.deliver_dictation(id, Heard::Words(text), cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn skip_cleanup(&mut self, cx: &mut Context<Self>) {
        if let Some(Session {
            id,
            phase: Phase::Cleaning(text),
            ..
        }) = self.dictating()
        {
            let (id, text) = (*id, text.clone());
            self.deliver_dictation(id, Heard::Words(text), cx);
        }
    }

    fn draft_to_send(&self, cx: &App) -> drafts::ComposerDraft {
        let mut draft = self.current_draft(cx);
        // A comment still being typed stays in its box.
        draft.boxes.clear();
        draft
    }

    /// Whether words are still coming for the chat.
    pub(super) fn dictates_in(&self, thread: &ThreadId) -> bool {
        self.dictation.sessions.iter().any(|s| s.thread == *thread)
    }

    /// The draft of `thread` was discarded: what is still being said goes too.
    pub(super) fn discard_dictation(&mut self, thread: &ThreadId) {
        self.dictation.sessions.retain(|s| s.thread != *thread);
    }

    /// Discards the recording or the pending text of the chat on screen, and
    /// releases the microphone.
    pub(super) fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.dictating().map(|s| s.id) {
            self.take_session(id);
            cx.notify();
        }
    }

    /// The app is quitting. `true` when a request has to be stopped first.
    // shortcut: gpui waits at most 100 ms on quit; a `curl` that takes longer
    // to die leaves its audio file for the sweep at the next start.
    pub(super) fn end_all_dictation(&mut self) -> bool {
        let busy = self
            .dictation
            .sessions
            .iter()
            .any(|s| matches!(s.phase, Phase::Transcribing | Phase::Cleaning(_)));
        self.dictation.sessions.clear();
        busy
    }

    /// A send while dictating waits for the words: ends the recording, or
    /// marks what is being worked on. `true` when the caller must not send.
    pub(super) fn dictation_takes_send(&mut self, how: SendAs, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.dictating().map(|s| s.id) else {
            return false;
        };
        let draft = Box::new(self.draft_to_send(cx));
        let Some(session) = self.session(id) else {
            return false;
        };
        if matches!(session.phase, Phase::Starting) {
            return false;
        }
        session.send = Some((how, draft));
        // The user is here and asks.
        session.held = false;
        self.finish_dictation(id, cx);
        true
    }

    /// Whether a prompt of Perihelion's own has to wait: sent now it would go out
    /// with what is being dictated, which is for the user's message. Says so.
    pub(super) fn dictation_refuses_prompt(&mut self, cx: &mut Context<Self>) -> bool {
        let busy = self
            .dictating()
            .is_some_and(|session| !matches!(session.phase, Phase::Starting));
        if busy {
            self.notice = Some("Finish or discard the dictation first.".into());
            cx.notify();
        }
        busy
    }

    /// Whether the draft is only waiting for the words to go out.
    pub(super) fn dictation_sends(&self) -> bool {
        self.dictating()
            .is_some_and(|session| session.send.is_some() && !session.held)
    }

    /// The shortcut's keys came up.
    pub(super) fn dictation_key_released(&mut self, cx: &mut Context<Self>) {
        let mode = self.settings.voice.shortcut;
        let Some(id) = self.dictating().map(|s| s.id) else {
            return;
        };
        let Some(session) = self.session(id) else {
            return;
        };
        let Some(pressed) = session.pressed.take() else {
            return;
        };
        if mode.release_stops(pressed.elapsed()) {
            match session.phase {
                Phase::Starting => self.cancel_dictation(cx),
                _ => self.finish_dictation(id, cx),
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
        let row = match self.dictating().map(|s| &s.phase) {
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(id) = this.dictating().map(|s| s.id) {
                                    this.finish_dictation(id, cx);
                                }
                            })),
                    )
            }
            Some(Phase::Transcribing) => row
                .child(Spinner::new())
                .child(note(if self.dictating().is_some_and(|s| s.raw) {
                    "Attaching…".to_owned()
                } else {
                    "Transcribing…".to_owned()
                }))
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
                        .on_click(cx.listener(|this, _, _, cx| this.skip_cleanup(cx))),
                ),
        };
        Some(row.into_any_element())
    }
}

#[cfg(test)]
#[path = "dictation_tests.rs"]
mod tests;
