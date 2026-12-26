//! Records the pane to a video: pictures of the page itself, never of the screen, so nothing
//! of Perihelion's own around it is in them.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, button::ButtonVariants as _,
};
use gpui_kit::{App, Context, Task};
use objc2::runtime::AnyObject;
use objc2_app_kit::NSImage;
use objc2_foundation::NSError;
use perihelion_core::ThreadId;
use perihelion_engine::AppSettings;
use wry::WebViewExtMacOS as _;

use super::video::{self, Frame, Picture};
use super::{BrowserEvent, BrowserView, Phase, native_js};
use crate::motion::Button;

const SCRIPT: &str = include_str!("record.js");
/// shortcut: a recording left running ends itself; raise it when longer flows are asked for.
const LIMIT: Duration = Duration::from_secs(10 * 60);
/// A snapshot with no answer for this long no longer holds back the next.
const STUCK: Duration = Duration::from_secs(2);
const NO_START: &str = "Couldn't start recording. Reload the page and try again.";

/// The Browser settings a recording takes over, and where it goes.
pub(super) struct Options {
    rate: u16,
    keys: bool,
    mouse: bool,
    pub(super) folder: PathBuf,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            rate: 30,
            keys: false,
            mouse: false,
            folder: PathBuf::new(),
        }
    }
}

pub(super) struct Recording {
    frames: SyncSender<Frame>,
    /// No pictures until the page is dressed again, so no secret shows meanwhile.
    dressed: Rc<Cell<bool>>,
    capture: Task<()>,
}

/// A recording still running when Perihelion quits is finished, waiting at most this long.
/// The wait is in the hook itself: GPUI gives the future it returns only a moment.
const QUIT_WAIT: Duration = Duration::from_secs(3);

pub(crate) fn finish_recordings_on_quit(cx: &mut App) {
    cx.on_app_quit(|_| {
        video::finish_all(QUIT_WAIT);
        std::future::ready(())
    })
    .detach();
}

impl BrowserView {
    pub(super) fn follow_recording_settings(&mut self, settings: &AppSettings) {
        self.record_options.rate = settings.browser_recording_frame_rate;
        self.record_options.keys = settings.browser_recording_show_keys;
        self.record_options.mouse = settings.browser_recording_show_mouse;
    }

    /// Where recordings are written.
    pub(crate) fn set_recording_folder(&mut self, folder: PathBuf) {
        self.record_options.folder = folder;
    }

    pub(super) fn record_button(&self, cx: &mut Context<Self>) -> Button {
        let recording = self.recording.is_some();
        let label = if recording {
            "Stop recording"
        } else {
            "Start recording"
        };
        let button = Button::new("browser-record")
            .xsmall()
            .icon(IconName::Video)
            .accessibility_label(label)
            .tooltip(label)
            .on_click(cx.listener(|this, _, _, cx| match this.recording {
                Some(_) => this.stop_recording(cx),
                None => this.start_recording(cx),
            }));
        match recording {
            true => button.danger().label("Stop"),
            false => button
                .ghost()
                .disabled(self.page.is_none() || self.phase != Phase::Showing),
        }
    }

    /// Runs `record.js` and answers whether it did.
    fn dress(&self, start: bool, cx: &Context<Self>, then: impl Fn(bool) + 'static) -> bool {
        let Some(page) = &self.page else { return false };
        let color = gpui_kit::Rgba::from(cx.theme().primary);
        let channel = |value: f32| (value * 255.).round() as u8;
        let color = format!(
            "#{:02x}{:02x}{:02x}",
            channel(color.r),
            channel(color.g),
            channel(color.b)
        );
        let flag = |on| if on { "1" } else { "0" };
        native_js::call(
            page.read(cx).raw(),
            SCRIPT,
            &[
                ("op", if start { "start" } else { "stop" }),
                ("keys", flag(self.record_options.keys)),
                ("mouse", flag(self.record_options.mouse)),
                ("color", &color),
            ],
            move |answer| then(answer.as_deref() == Some("ok")),
        )
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() || self.page.is_none() || self.phase != Phase::Showing {
            return;
        }
        if self.record_options.folder.as_os_str().is_empty() {
            return cx.emit(BrowserEvent::Failed(NO_START));
        }
        let path = self.record_options.folder.join(format!(
            "browser-recording-{}.mp4",
            perihelion_core::now_ms()
        ));
        let rate = self.record_options.rate.clamp(1, 60);
        let (frames, result) = video::start(path, rate);
        let dressed = Rc::new(Cell::new(false));
        let ready = dressed.clone();
        if !self.dress(true, cx, move |ok| ready.set(ok)) {
            return cx.emit(BrowserEvent::Failed(NO_START));
        }
        let capture = self.capture_frames(frames.clone(), dressed.clone(), rate, cx);
        self.recording = Some(Recording {
            frames,
            dressed,
            capture,
        });
        // The owner waits for the file, however the recording ends.
        cx.emit(BrowserEvent::RecordingStarted(result));
        cx.notify();
    }

    fn capture_frames(
        &self,
        frames: SyncSender<Frame>,
        dressed: Rc<Cell<bool>>,
        rate: u16,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let step = Duration::from_secs(1) / u32::from(rate);
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            // When the snapshot still being taken was asked for.
            let asked: Rc<Cell<Option<Instant>>> = Rc::default();
            // The writer gave up: it says why to whoever waits for the file.
            let failed: Rc<Cell<bool>> = Rc::default();
            while started.elapsed() < LIMIT {
                cx.background_executor().timer(step).await;
                // A closed or minimised window is not one the user watches.
                let seen = this.update(cx, |this, cx| {
                    this.page.as_ref().is_some_and(|page| {
                        let window = page.read(cx).raw().webview().window();
                        window.is_some_and(|window| window.isVisible())
                    })
                });
                if !matches!(seen, Ok(true)) || failed.get() {
                    break;
                }
                if !dressed.get() || asked.get().is_some_and(|at| at.elapsed() < STUCK) {
                    continue;
                }
                let (frames, asked, dressed) = (frames.clone(), asked.clone(), dressed.clone());
                let failed = failed.clone();
                let took = this.update(cx, |this, cx| {
                    let Some(page) = &this.page else { return };
                    asked.set(Some(Instant::now()));
                    let completion =
                        RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
                            asked.set(None);
                            // Dressing lost while this was taken: it may show a secret.
                            if !dressed.get() || !error.is_null() {
                                return;
                            }
                            // SAFETY: WebKit passes nil or a valid image.
                            let image = unsafe { image.cast::<AnyObject>().as_ref() };
                            if let Some(picture) = image.and_then(Picture::of) {
                                let at = started.elapsed();
                                if let Err(TrySendError::Disconnected(_)) =
                                    frames.try_send(Frame { picture, at })
                                {
                                    failed.set(true);
                                }
                            }
                        });
                    // SAFETY: on the main thread; WebKit copies the completion block.
                    unsafe {
                        page.read(cx)
                            .raw()
                            .webview()
                            .takeSnapshotWithConfiguration_completionHandler(None, &completion);
                    }
                });
                if took.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.stop_recording(cx));
        })
    }

    /// A new document has no dressing: pictures stop until it has.
    pub(super) fn recording_page_left(&mut self) {
        if let Some(recording) = &self.recording {
            recording.dressed.set(false);
        }
    }

    pub(super) fn recording_page_loaded(&mut self, cx: &mut Context<Self>) {
        if let Some(recording) = &self.recording {
            let ready = recording.dressed.clone();
            self.dress(true, cx, move |ok| ready.set(ok));
        }
    }

    /// Ends the recording; its file then reaches whoever was told it began.
    pub(crate) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        let Some(Recording {
            frames,
            capture,
            dressed,
        }) = self.recording.take()
        else {
            return;
        };
        dressed.set(false);
        // The capture task holds the other sender.
        drop(capture);
        drop(frames);
        self.dress(false, cx, |_| {});
        cx.notify();
    }

    /// The chat whose pane this is on screen for. A recording ends when that changes: the pane
    /// left the screen, or another chat took it.
    pub(crate) fn follow_screen(&mut self, chat: Option<ThreadId>, cx: &mut Context<Self>) {
        if self.on_screen_for != chat {
            self.on_screen_for = chat;
            self.stop_recording(cx);
        }
    }
}
