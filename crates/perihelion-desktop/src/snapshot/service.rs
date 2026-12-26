//! One shortcut and one capture at a time for the whole app. With SnapShots
//! off nothing here runs: no thread, no hot key, no look at the screen.

use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, AppContext as _, AsyncApp, BorrowAppContext as _, Global, Task};
use perihelion_engine::snapshots::{COOLDOWN, CaptureError, SnapShotSource};
use perihelion_engine::{SnapShotSettings, SnapSound};

use super::{Listening, Permission, Taken, app_text, discard, feedback, listen, system, take};
use crate::voice::Sound;
use crate::workspace::{Incoming, receive};

/// A picture and what is known of it, on its way to a draft.
pub struct Captured {
    pub(crate) taken: Taken,
    pub(crate) source: SnapShotSource,
}

/// Hands a capture to the app's window.
type Deliver = Rc<dyn Fn(Incoming, &mut App)>;

#[derive(Default)]
struct Service {
    deliver: Option<Deliver>,
    settings: SnapShotSettings,
    listening: Option<(Listening, Task<()>)>,
    /// Why the shortcut is not at work.
    problem: Option<String>,
    /// A shortcut is being recorded in Settings.
    suppressed: bool,
    busy: bool,
    last: Option<Instant>,
    /// The capture sound, stopped when dropped.
    sound: Option<Box<dyn Sound>>,
}

impl Global for Service {}

fn service(cx: &mut App) -> &mut Service {
    cx.default_global::<Service>()
}

/// How `install_system` says where captures go.
pub(super) fn deliver_with(deliver: impl Fn(Incoming, &mut App) + 'static, cx: &mut App) {
    service(cx).deliver = Some(Rc::new(deliver));
}

/// Takes the shortcut settings live.
pub(crate) fn sync(settings: &SnapShotSettings, cx: &mut App) {
    let known = service(cx);
    let same = known.settings.enabled == settings.enabled
        && known.settings.shortcut == settings.shortcut
        && known.listening.is_some();
    known.settings = settings.clone();
    if !same {
        restart(cx);
    }
}

/// Registers the shortcut anew, as after a permission was given.
pub(crate) fn restart(cx: &mut App) {
    let service = service(cx);
    // The old one goes first: the new one may be the same chord.
    service.listening = None;
    service.problem = None;
    let settings = service.settings.clone();
    let suppressed = service.suppressed;
    let system = system(cx);
    if !settings.enabled || suppressed || !system.supported() {
        return;
    }
    if !system.allowed(Permission::ScreenRecording) {
        self::service(cx).problem = Some(CaptureError::NotAllowed.to_string());
        return;
    }
    let (fire, fired) = async_channel::bounded(1);
    match listen(&system, &settings.shortcut, fire) {
        Ok(listening) => {
            let task = cx.spawn(async move |cx: &mut AsyncApp| {
                while fired.recv().await.is_ok() {
                    cx.update(trigger);
                }
            });
            self::service(cx).listening = Some((listening, task));
        }
        Err(problem) => self::service(cx).problem = Some(problem),
    }
}

/// Whether the shortcut is at work, and why not.
pub(crate) fn state(cx: &App) -> (bool, Option<String>) {
    cx.try_global::<Service>().map_or((false, None), |service| {
        (service.listening.is_some(), service.problem.clone())
    })
}

/// Lets the shortcut go while one is being recorded, then takes it back.
pub(crate) fn suppress(on: bool, cx: &mut App) {
    service(cx).suppressed = on;
    restart(cx);
}

pub(crate) fn play(sound: SnapSound, cx: &mut App) {
    let playing = crate::voice::devices(cx).play(&super::sound::wav(sound));
    service(cx).sound = playing.ok();
}

/// The shortcut was pressed.
fn trigger(cx: &mut App) {
    let known = service(cx);
    let cooling = known.last.is_some_and(|last| last.elapsed() < COOLDOWN);
    if known.busy || cooling || !known.settings.enabled {
        return;
    }
    known.busy = true;
    let system = system(cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let taking = system.clone();
        let taken = cx.background_spawn(async move { take(&*taking) }).await;
        let done = match taken {
            Ok(taken) => {
                // The picture is there: say so before its text is read.
                let include = cx.update(|cx| {
                    let settings = service(cx).settings.clone();
                    if settings.play_sound {
                        play(settings.sound, cx);
                    }
                    feedback::show(&taken, &settings, &system, cx);
                    settings.include_app_text
                });
                let captured_at = perihelion_core::now_ms();
                let (taken, app_icon, accessibility) = cx
                    .background_spawn(async move {
                        let icon = system.app_icon(taken.pid);
                        let icon = icon.and_then(|picture| super::icon::data_url(&picture));
                        let text = app_text(&*system, &taken, include);
                        (taken, icon, text)
                    })
                    .await;
                let source = SnapShotSource {
                    app_name: taken.app.clone(),
                    window_title: taken.title.clone(),
                    captured_at,
                    app_identifier: taken.bundle_id.clone(),
                    app_icon,
                    accessibility,
                };
                Ok(Box::new(Captured { taken, source }))
            }
            Err(error) => Err(error.to_string()),
        };
        cx.update(|cx| {
            cx.update_global::<Service, _>(|service, _| {
                service.busy = false;
                service.last = Some(Instant::now());
            });
            // Turned off while it was being taken: nothing is kept.
            if !service(cx).settings.enabled {
                if let Ok(captured) = done {
                    discard(&captured.taken.path);
                }
                return;
            }
            let deliver = service(cx).deliver.clone();
            let what = Incoming::SnapShot(done);
            match deliver {
                Some(deliver) => deliver(what, cx),
                None => {
                    receive(what, cx);
                }
            }
        });
    })
    .detach();
}
