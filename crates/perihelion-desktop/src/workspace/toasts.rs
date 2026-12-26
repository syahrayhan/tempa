//! What an action did, as toasts at the top right: T3 Code's
//! `components/ui/toast.tsx`, on the kit's toast lifecycle and stack.
//!
//! A caller still writes one line to `notice` (Settings and the Welcome screen
//! to theirs). Each frame the lines are heard here: a new one joins the stack in
//! front, and `None` takes back the progress that line made, and nothing else.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::DispatchPhase;
use gpui_kit::base::{
    ToastManager, ToastMotion, ToastOptions, ToastStack, ToastStackState, ToastTransitionStatus,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::{
    ElementExt as _, ThemeStyled as _, animation::cubic_bezier, spinner::Spinner, tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    Animation, AnimationExt as _, ClipboardItem, ElementId, FocusHandle, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Point, Role, Task, TestSupportExt as _, canvas,
    point,
};

use super::*;
use crate::working_copy::notice_button;

gpui_kit::actions!(toasts, [DismissToast]);

/// How long a toast stays, unless it waits for something.
const STAYS_FOR: Duration = Duration::from_secs(5);
/// How long a git step that worked stays.
const SUCCESS_STAYS_FOR: Duration = Duration::from_secs(10);
/// Slide and fade, both ways.
const MOTION: Duration = Duration::from_millis(500);
/// How long "Copied error" stands.
const COPIED_FOR: Duration = Duration::from_secs(2);
/// How far a toast is dragged before letting go dismisses it.
const SWIPE: Pixels = px(40.);
/// An error of this many characters starts clamped to four lines.
const LONG_ERROR: usize = 180;
/// The line about unreadable settings, the only trace of it, which stays.
const SETTINGS_UNREAD: &str = "Settings could not be loaded";
/// How many toasts of the stack are drawn.
const SHOWN: usize = 3;
/// How many toasts that pass by themselves wait at most.
const MOST_PASSING: usize = 20;
const WIDTH: Pixels = px(360.);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Error,
    Warning,
    Info,
    Success,
    Loading,
}

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", DismissToast, Some("Toast"))]);
}

/// Where a line comes from, and so where to clear it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Source {
    Window,
    Settings,
    SettingsStatus,
    SignIn,
    SignInStatus,
    Welcome,
    WelcomeStatus,
}

/// What a caller knows about its line beyond the words.
pub(super) struct Told {
    said: SharedString,
    kind: Kind,
    /// The title and the text under it, when they are apart.
    parts: Option<(SharedString, SharedString)>,
    stays: bool,
    thread: Option<ThreadId>,
}

struct Toast {
    kind: Kind,
    title: SharedString,
    description: Option<SharedString>,
    said: SharedString,
    source: Source,
    /// Shown only while this chat is on screen.
    thread: Option<ThreadId>,
    /// News of another chat: its "Open thread" button goes there.
    open: Option<ThreadId>,
    focus: FocusHandle,
    expanded: Cell<bool>,
    copied: Cell<Option<Instant>>,
    /// How long it still stays; `None` until dismissed.
    left: Cell<Option<Duration>>,
    /// Dropped from a burst, so it does not slide out either.
    unseen: Cell<bool>,
    /// Its time ran at the last count.
    running: Cell<bool>,
    /// When its slide in or out ends.
    moving: Cell<Option<Instant>>,
}

impl Toast {
    /// The longer of the two texts, which an error clamps and copies.
    fn body(&self) -> &SharedString {
        self.description.as_ref().unwrap_or(&self.title)
    }

    fn long(&self) -> bool {
        self.kind == Kind::Error && self.body().chars().count() >= LONG_ERROR
    }

    fn shown_in(&self, open: &[ThreadId]) -> bool {
        self.thread.as_ref().is_none_or(|own| open.contains(own))
    }
}

/// The toasts of one window.
pub(super) struct Toasts {
    manager: ToastManager<u64, Toast>,
    stack: ToastStackState,
    pub(super) focus: FocusHandle,
    next: u64,
    /// The line last heard from each source and the toast it made.
    heard: HashMap<Source, (SharedString, u64)>,
    told: Option<Told>,
    front_height: Rc<Cell<Pixels>>,
    /// Where the stack ended in the last frame.
    bottom: Rc<Cell<Pixels>>,
    /// The toast held by the pointer, where it was taken and how far it is.
    drag: Option<(u64, Point<Pixels>, Point<Pixels>)>,
    /// When the time was last counted.
    counted: Option<Instant>,
    /// The next moment a toast changes by time alone, if any does.
    timer: Option<(Instant, Task<()>)>,
    /// A toast is up where only a native view would be, which then hides.
    pub(super) over_page: bool,
}

impl Toasts {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            manager: ToastManager::new(motion()),
            stack: ToastStackState::default(),
            focus: cx.focus_handle(),
            next: 0,
            heard: HashMap::new(),
            told: None,
            front_height: Rc::default(),
            bottom: Rc::default(),
            drag: None,
            counted: None,
            timer: None,
            over_page: false,
        }
    }

    #[cfg(test)]
    fn waits_on_time(&self) -> bool {
        self.timer.is_some()
    }

    fn dismiss(&mut self, id: u64, now: Instant) {
        if self.manager.dismiss(&id, now)
            && let Some(toast) = self.manager.get(&id)
        {
            toast.moving.set(Some(now + MOTION));
        }
    }

    /// The toasts on screen beside `open`, oldest first.
    fn shown(&self, open: &[ThreadId]) -> Vec<(u64, &Toast, ToastTransitionStatus)> {
        let mut newer = 0;
        let mut shown: Vec<_> = self
            .manager
            .iter()
            .rev()
            .filter(|(_, toast, _)| toast.shown_in(open) && !toast.unseen.get())
            .filter(|(_, _, status)| {
                if *status == ToastTransitionStatus::Ending {
                    return true;
                }
                newer += 1;
                newer <= SHOWN
            })
            .map(|(id, toast, status)| (*id, toast, status))
            .collect();
        shown.reverse();
        shown
    }

    /// The newest toast still up beside `open`.
    fn front(&self, open: &[ThreadId]) -> Option<(u64, &Toast)> {
        self.shown(open)
            .into_iter()
            .rev()
            .find(|(_, _, status)| *status != ToastTransitionStatus::Ending)
            .map(|(id, toast, _)| (id, toast))
    }

    pub(super) fn any(&self, open: &[ThreadId]) -> bool {
        self.front(open).is_some()
    }

    /// Where F6 puts the keyboard: the newest toast.
    pub(super) fn front_focus(&self, open: &[ThreadId]) -> Option<FocusHandle> {
        self.front(open).map(|(_, toast)| toast.focus.clone())
    }

    /// Takes in what `source` says now. A new line makes a toast and returns
    /// true; `None` takes back the progress the line before made.
    fn hear(
        &mut self,
        source: Source,
        line: Option<&SharedString>,
        progress: bool,
        cx: &mut App,
    ) -> bool {
        let told = (source == Source::Window)
            .then(|| self.told.take())
            .flatten()
            .filter(|told| Some(&told.said) == line);
        // The same words about another chat are another line.
        let other_chat = self.heard.get(&source).is_some_and(|(_, id)| {
            let chat = self.manager.get(id).map(|toast| &toast.thread);
            told.as_ref().is_some_and(|told| chat != Some(&told.thread))
        });
        if self.heard.get(&source).map(|(said, _)| said) == line && !other_chat {
            return false;
        }
        let now = cx.background_executor().now();
        let before = self.heard.remove(&source);
        let Some(said) = line.cloned() else {
            // What came of something stays: an action clearing its own
            // progress must not take another's error with it.
            if let Some((_, id)) = before
                && self.manager.get(&id).map(|t| t.kind) == Some(Kind::Loading)
            {
                self.dismiss(id, now);
            }
            return false;
        };
        // Progress is replaced by what comes of it, and a line that grew is
        // the same line.
        if let Some((old, id)) = &before {
            let started = self.manager.get(id).map(|t| t.kind) == Some(Kind::Loading);
            if started || !other_chat && said.contains(old.as_ref()) {
                self.dismiss(*id, now);
            }
        }
        // Said again while it is up, it comes to the front instead.
        let chat = told.as_ref().and_then(|told| told.thread.as_ref());
        let repeated: Vec<u64> = self
            .manager
            .iter()
            .filter(|(_, t, _)| t.source == source && t.said == said && t.thread.as_ref() == chat)
            .map(|(id, ..)| *id)
            .collect();
        for id in repeated {
            self.dismiss(id, now);
        }

        let (kind, parts, stays, thread) = match told {
            Some(told) => (told.kind, told.parts, told.stays, told.thread),
            None => {
                // Settings and the Welcome screen have a line of their own for
                // what went wrong.
                let kind = match (source, kind_of(&said)) {
                    (Source::Settings | Source::SignIn | Source::Welcome, Kind::Info) => {
                        Kind::Error
                    }
                    (_, kind) => kind,
                };
                let kind = if progress { Kind::Loading } else { kind };
                (kind, None, false, None)
            }
        };
        let (title, description) = match parts.or_else(|| parts_of(kind, &said)) {
            Some((title, description)) => (title, Some(description)),
            None => (said.clone(), None),
        };
        // Progress and a toast with something to press wait; an error that is
        // the only trace of what it is about is told to.
        let waits = stays
            || said.starts_with(SETTINGS_UNREAD)
            || kind == Kind::Loading
            || notice_button(&said, cx).is_some();
        self.next += 1;
        let toast = Toast {
            kind,
            title,
            description,
            said: said.clone(),
            source,
            thread,
            open: None,
            focus: cx.focus_handle().tab_stop(true),
            expanded: Cell::new(false),
            copied: Cell::new(None),
            left: Cell::new(None),
            unseen: Cell::new(false),
            running: Cell::new(false),
            moving: Cell::new(Some(now + MOTION)),
        };
        let time = match kind {
            Kind::Success => SUCCESS_STAYS_FOR,
            _ => STAYS_FOR,
        };
        // The time is counted here: the kit can only pause every toast at once.
        toast.left.set((!waits).then_some(time));
        self.heard.insert(source, (said, self.next));
        self.add(toast, now);
        true
    }

    /// Puts `toast` in front of the stack.
    fn add(&mut self, toast: Toast, now: Instant) {
        self.manager
            .push(self.next, toast, ToastOptions::default(), now);

        // A burst must not take minutes to pass: the oldest of those that
        // go by themselves are dropped, and never one that stays.
        let passing: Vec<u64> = self
            .manager
            .iter()
            .filter(|(_, toast, status)| {
                *status != ToastTransitionStatus::Ending && toast.left.get().is_some()
            })
            .map(|(id, ..)| *id)
            .collect();
        for id in &passing[..passing.len().saturating_sub(MOST_PASSING)] {
            if let Some(toast) = self.manager.get(id) {
                toast.unseen.set(true);
            }
            self.dismiss(*id, now);
        }
    }

    /// News of another chat, in place of what was last told about it.
    fn alert(&mut self, kind: Kind, title: &str, detail: String, open: ThreadId, cx: &mut App) {
        let now = cx.background_executor().now();
        let older: Vec<u64> = self
            .manager
            .iter()
            .filter(|(_, toast, _)| toast.open.as_ref() == Some(&open))
            .map(|(id, ..)| *id)
            .collect();
        for id in older {
            self.dismiss(id, now);
        }
        self.next += 1;
        let time = match kind {
            Kind::Success => SUCCESS_STAYS_FOR,
            _ => STAYS_FOR,
        };
        let toast = Toast {
            kind,
            title: title.to_owned().into(),
            said: detail.clone().into(),
            description: Some(detail.into()),
            source: Source::Window,
            thread: None,
            open: Some(open),
            focus: cx.focus_handle().tab_stop(true),
            expanded: Cell::new(false),
            copied: Cell::new(None),
            left: Cell::new(Some(time)),
            unseen: Cell::new(false),
            running: Cell::new(false),
            moving: Cell::new(Some(now + MOTION)),
        };
        self.add(toast, now);
    }
}

/// T3's measures: 12 px behind and between, a tenth narrower each step back.
fn motion() -> ToastMotion {
    ToastMotion {
        duration: MOTION,
        exit_duration: MOTION,
        collapsed_peek: px(12.),
        expanded_gap: px(12.),
        collapsed_scale_step: 0.1,
        collapsed_visible: SHOWN,
    }
}

/// T3's margin around the stack.
fn toast_inset(window: &Window) -> Pixels {
    if window.viewport_size().width >= px(640.) {
        px(32.)
    } else {
        px(16.)
    }
}

/// The kind of a line no caller said more about.
fn kind_of(said: &str) -> Kind {
    const FAILED: [&str; 5] = [
        "Couldn't ",
        "Couldn’t ",
        "Could not ",
        "Failed ",
        SETTINGS_UNREAD,
    ];
    if FAILED.iter().any(|start| said.starts_with(start)) {
        Kind::Error
    } else if said.starts_with("Not sent") {
        Kind::Warning
    } else {
        Kind::Info
    }
}

/// "Couldn't link it: the reason" as a title and its text.
fn parts_of(kind: Kind, said: &str) -> Option<(SharedString, SharedString)> {
    let (title, rest) = said.split_once(": ").filter(|_| kind == Kind::Error)?;
    Some((title.to_owned().into(), rest.to_owned().into()))
}

impl Workspace {
    /// An in-app notification about another chat.
    pub(super) fn alert_thread(
        &mut self,
        thread: &ThreadId,
        kind: NoticeKind,
        title: &str,
        detail: String,
        cx: &mut Context<Self>,
    ) {
        let kind = match kind {
            NoticeKind::Completed => Kind::Success,
            NoticeKind::Failed => Kind::Error,
            NoticeKind::Approval | NoticeKind::Input | NoticeKind::Other => Kind::Warning,
        };
        self.toasts.alert(kind, title, detail, thread.clone(), cx);
        cx.notify();
    }

    /// An error: what failed as the title and why under it.
    pub(super) fn fail(&mut self, context: &str, error: impl std::fmt::Display) {
        self.tell_error(context, error.to_string(), false, None);
    }

    /// [`Self::fail`] for a failed git step, which stays until dismissed.
    pub(super) fn fail_and_keep(&mut self, context: &str, error: impl std::fmt::Display) {
        self.tell_error(context, error.to_string(), true, None);
    }

    fn tell_error(&mut self, context: &str, error: String, stays: bool, thread: Option<ThreadId>) {
        let said = SharedString::from(format!("{context}: {error}"));
        self.toasts.told = Some(Told {
            said: said.clone(),
            kind: Kind::Error,
            parts: Some((context.to_owned().into(), error.into())),
            stays,
            thread,
        });
        self.notice = Some(said);
    }

    /// [`Self::fail`] for what went wrong in one chat.
    pub(super) fn fail_about(
        &mut self,
        thread: &ThreadId,
        context: &str,
        error: impl std::fmt::Display,
    ) {
        self.tell_error(context, error.to_string(), false, Some(thread.clone()));
    }

    /// A whole line that is an error, whatever it quotes from outside.
    pub(super) fn error_line(&mut self, said: impl Into<SharedString>) {
        let said = said.into();
        self.toasts.told = Some(Told {
            said: said.clone(),
            kind: Kind::Error,
            parts: None,
            stays: false,
            thread: None,
        });
        self.notice = Some(said);
    }

    /// A line saying something was started: it spins until another line
    /// replaces it or `None` takes it back, so whoever starts also ends.
    pub(super) fn progress(&mut self, said: impl Into<SharedString>) {
        let said = said.into();
        self.toasts.told = Some(Told {
            said: said.clone(),
            kind: Kind::Loading,
            parts: None,
            stays: false,
            thread: None,
        });
        self.notice = Some(said);
    }

    /// A whole line about work left half done, which stays until dismissed.
    pub(super) fn keep_line(&mut self, kind: Kind, said: impl Into<SharedString>) {
        let said = said.into();
        self.toasts.told = Some(Told {
            said: said.clone(),
            kind,
            parts: None,
            stays: true,
            thread: None,
        });
        self.notice = Some(said);
    }

    /// A line about a git step that worked.
    pub(super) fn succeed(&mut self, said: impl Into<SharedString>) {
        let said = said.into();
        self.toasts.told = Some(Told {
            said: said.clone(),
            kind: Kind::Success,
            parts: None,
            stays: false,
            thread: None,
        });
        self.notice = Some(said);
    }

    /// A line about one chat, shown only while that chat is on screen.
    pub(super) fn notice_about(&mut self, thread: &ThreadId, said: impl Into<SharedString>) {
        self.say_about(thread, said.into(), None);
    }

    /// [`Self::notice_about`] for an error whatever its words are.
    pub(super) fn error_about(&mut self, thread: &ThreadId, said: impl Into<SharedString>) {
        self.say_about(thread, said.into(), Some(Kind::Error));
    }

    fn say_about(&mut self, thread: &ThreadId, said: SharedString, kind: Option<Kind>) {
        self.toasts.told = Some(Told {
            said: said.clone(),
            kind: kind.unwrap_or_else(|| kind_of(&said)),
            parts: None,
            stays: false,
            thread: Some(thread.clone()),
        });
        self.notice = Some(said);
    }

    /// The open chat and the one in the split view. The side chat is its
    /// chat's own. Away from the chat none is, as on T3's other pages.
    pub(super) fn chats_on_screen(&self) -> Vec<ThreadId> {
        let Some(open) = self.open.as_ref().filter(|_| self.panel == Panel::Chat) else {
            return Vec::new();
        };
        std::iter::once(&open.thread)
            .chain(self.split.as_ref().map(|split| &split.thread))
            .map(|thread| thread.id.clone())
            .collect()
    }

    /// Before each frame: hears every line, and keeps count of the time.
    pub(super) fn sync_toasts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut lines = vec![(Source::Window, self.notice.clone())];
        let mut started = Vec::new();
        for (sources, view) in self.settings_panels(cx) {
            let (said, busy) = view.update(cx, |view, _| {
                (view.toast_lines().map(|l| l.clone()), view.busy.clone())
            });
            if busy.is_some() && said[1] == busy {
                started.push(sources[1]);
            }
            lines.extend(sources.into_iter().zip(said));
        }
        if let Some((view, _)) = &self.onboarding {
            let said = view.update(cx, |view, _| view.toast_lines().map(|l| l.clone()));
            lines.extend(
                [Source::Welcome, Source::WelcomeStatus]
                    .into_iter()
                    .zip(said),
            );
        }
        // What a closed Settings or Welcome screen said goes with it.
        let there = |source: &Source| lines.iter().any(|(there, _)| there == source);
        let now = cx.background_executor().now();
        let gone: Vec<u64> = self
            .toasts
            .manager
            .iter()
            .filter(|(_, toast, _)| !there(&toast.source))
            .map(|(id, ..)| *id)
            .collect();
        for id in gone {
            self.toasts.dismiss(id, now);
        }
        self.toasts.heard.retain(|source, _| there(source));
        for (source, line) in lines {
            let progress = started.contains(&source);
            self.toasts.hear(source, line.as_ref(), progress, cx);
        }
        self.count_toasts(window, cx);
        let native = self.surface().is_some_and(Surface::is_native);
        // T3's browser view is part of its page and its toasts lie over it.
        // Ours is above everything, so only a toast that leaves by itself may
        // take its place for that long.
        let passing =
            self.toasts
                .shown(&self.chats_on_screen())
                .iter()
                .any(|(_, toast, status)| {
                    *status != ToastTransitionStatus::Ending && toast.left.get().is_some()
                });
        // A visual in full screen is such a view over the whole window.
        let under = self.visuals.full.is_some() || native && self.chat_covered(window);
        // In a window that is not the active one the time stands still, so
        // the view would stay away.
        self.toasts.over_page = under && passing && window.is_window_active();
        self.show_full_visual(!self.toasts.over_page, cx);
    }

    /// Settings and the sign-in panel of the Welcome screen.
    fn settings_panels(&self, cx: &App) -> Vec<([Source; 2], Entity<SettingsView>)> {
        let settings = self.settings_view.as_ref().map(|(view, _)| view.clone());
        let sign_in = self
            .onboarding
            .as_ref()
            .and_then(|(view, _)| view.read(cx).sign_in());
        [
            (settings, [Source::Settings, Source::SettingsStatus]),
            (sign_in, [Source::SignIn, Source::SignInStatus]),
        ]
        .into_iter()
        .filter_map(|(view, sources)| Some((sources, view?)))
        .collect()
    }

    /// Counts the time that ran since the last count, and waits for the next
    /// toast to change. Before each frame, so whatever stops or starts the time
    /// is seen.
    fn count_toasts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let ran = self
            .toasts
            .counted
            .replace(now)
            .map_or_else(Default::default, |counted| {
                now.saturating_duration_since(counted)
            });
        let on_screen = self.chats_on_screen();
        let listed = |chat: &ThreadId| {
            let mut threads = self.projects.iter().flat_map(|entry| &entry.threads);
            on_screen.contains(chat) || threads.any(|thread| thread.id == *chat)
        };
        // Out of time, or about a chat that was deleted or archived.
        let mut over = Vec::new();
        for (id, toast, status) in self.toasts.manager.iter() {
            if toast.running.get() {
                toast
                    .left
                    .set(toast.left.get().map(|l| l.saturating_sub(ran)));
            }
            // Opening the chat a notification is about reads it.
            let gone = toast.left.get() == Some(Duration::ZERO)
                || toast.thread.as_ref().is_some_and(|chat| !listed(chat))
                || toast
                    .open
                    .as_ref()
                    .is_some_and(|chat| on_screen.contains(chat) || !listed(chat));
            if gone && status != ToastTransitionStatus::Ending {
                over.push(*id);
            }
        }
        let mut changed = !over.is_empty();
        for id in over {
            self.dismiss_toast(id, cx);
        }
        changed |= self.toasts.manager.advance(now, false).changed;

        let shown: Vec<u64> = self
            .toasts
            .shown(&on_screen)
            .iter()
            .map(|(id, ..)| *id)
            .collect();
        // With nothing to draw, the kit never hears the pointer leave.
        if shown.is_empty() {
            self.toasts.stack = ToastStackState::default();
            self.toasts.drag = None;
        }
        // The time stands still while the toasts are looked at, and while they
        // can't be: behind a dialog, or in a window that is not the active one.
        let paused = self.toasts.stack.is_expanded()
            || self.toasts.drag.is_some()
            || !window.is_window_active()
            || window.has_active_dialog(cx);
        let mut next: Option<Instant> = None;
        let mut due = |at: Instant| next = Some(next.map_or(at, |next| next.min(at)));
        for (id, toast, status) in self.toasts.manager.iter() {
            let running = !paused && status == ToastTransitionStatus::Present && shown.contains(id);
            let left = toast.left.get().filter(|_| running);
            toast.running.set(left.is_some());
            if let Some(left) = left {
                due(now + left);
            }
            if let Some(at) = toast.moving.get() {
                if at > now {
                    due(at);
                } else {
                    toast.moving.set(None);
                }
            }
            if let Some(at) = toast.copied.get() {
                if at + COPIED_FOR > now {
                    due(at + COPIED_FOR);
                } else {
                    toast.copied.set(None);
                    changed = true;
                }
            }
        }
        if next != self.toasts.timer.as_ref().map(|(at, _)| *at) {
            self.toasts.timer = next.map(|at| {
                let task = cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(at - now).await;
                    let _ = this.update_in(cx, |this, window, cx| this.count_toasts(window, cx));
                });
                (at, task)
            });
        }
        if changed {
            cx.notify();
        }
    }

    /// Clears the line a gone toast came from, if it still says so, so that the
    /// same words make a toast again.
    fn forget_line(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(toast) = self.toasts.manager.get(&id) else {
            return;
        };
        let (source, said) = (toast.source, &toast.said.clone());
        if self
            .toasts
            .heard
            .get(&source)
            .is_none_or(|(_, last)| *last != id)
        {
            return;
        }
        let line = |line: &mut Option<SharedString>| {
            if line.as_ref() == Some(said) {
                *line = None;
            }
        };
        if source == Source::Window {
            line(&mut self.notice);
        }
        for (sources, view) in self.settings_panels(cx) {
            if let Some(ix) = sources.iter().position(|s| *s == source) {
                view.update(cx, |view, cx| {
                    line(view.toast_lines()[ix]);
                    cx.notify();
                });
            }
        }
        if let Some((view, _)) = &self.onboarding
            && matches!(source, Source::Welcome | Source::WelcomeStatus)
        {
            view.update(cx, |view, cx| {
                let [notice, status] = view.toast_lines();
                line(if source == Source::Welcome {
                    notice
                } else {
                    status
                });
                cx.notify();
            });
        }
        self.toasts.heard.remove(&source);
    }

    fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.forget_line(id, cx);
        let now = cx.background_executor().now();
        self.toasts.dismiss(id, now);
        cx.notify();
    }

    /// Escape on a toast, or its "x" by keyboard: it goes, and the keyboard
    /// goes back to the chat.
    fn close_toast(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_toast(id, cx);
        self.focus_content(window, cx);
    }

    fn drag_toast(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some((_, from, moved)) = &mut self.toasts.drag {
            // Only to the right and up, the ways out.
            let next = point((at.x - from.x).max(px(0.)), (at.y - from.y).min(px(0.)));
            if *moved != next {
                *moved = next;
                cx.notify();
            }
        }
    }

    fn drop_toast(&mut self, cx: &mut Context<Self>) {
        if let Some((id, _, moved)) = self.toasts.drag.take() {
            if moved.x > SWIPE || moved.y < -SWIPE {
                self.dismiss_toast(id, cx);
            }
            cx.notify();
        }
    }

    /// How far the stack stands from the window's right edge, and its width.
    /// It keeps left of a native page docked there.
    fn toast_column(&self, dock_w: Pixels, window: &Window) -> (Pixels, Pixels) {
        let viewport = window.viewport_size().width;
        let inset = toast_inset(window);
        let docked = self.surface().is_some_and(Surface::is_native);
        let beside = if docked && !self.right_panel_floats(window) {
            dock_w
        } else {
            px(0.)
        };
        (inset + beside, WIDTH.min(viewport - inset * 2.))
    }

    /// How high a floating box may reach and keep below the toasts, which its
    /// native view would cover. `right` and `width` are the box's own.
    pub(super) fn top_under_toasts(
        &self,
        dock_w: Pixels,
        right: Pixels,
        width: Pixels,
        window: &Window,
    ) -> Pixels {
        let (from, column) = self.toast_column(dock_w, window);
        let beside = right >= from + column || right + width <= from;
        if beside || self.toasts.shown(&self.chats_on_screen()).is_empty() {
            return px(0.);
        }
        self.toasts.bottom.get() + px(8.)
    }

    /// The stack at the top right, under the header.
    pub(super) fn render_toasts(
        &self,
        dock_w: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.chats_on_screen();
        let shown = self.toasts.shown(&open);
        if shown.is_empty() {
            return None;
        }
        let inset = toast_inset(window);
        let (right, width) = self.toast_column(dock_w, window);
        let expanded = self.toasts.stack.is_expanded();
        let front = self.toasts.front(&open).map(|(id, _)| id);
        let mut stack = ToastStack::new("toasts", self.toasts.stack.clone())
            .motion(motion())
            .focus_handle(self.toasts.focus.clone())
            .w(width);
        for (id, toast, status) in shown {
            let ending = status == ToastTransitionStatus::Ending;
            if ending && cx.reduce_motion() {
                continue;
            }
            let behind = !expanded && !ending && front != Some(id);
            let card = self.render_toast(id, toast, behind, front == Some(id), cx);
            let moved = self
                .toasts
                .drag
                .filter(|(held, ..)| *held == id)
                .map_or_else(Default::default, |(_, _, moved)| moved);
            let away = width + inset;
            let slid = div().relative().left(moved.x).top(moved.y).child(card);
            let slid = if cx.reduce_motion() {
                slid.into_any_element()
            } else {
                slid.with_animation(
                    ElementId::NamedInteger(
                        if ending { "toast-out" } else { "toast-in" }.into(),
                        id,
                    ),
                    Animation::new(MOTION).with_easing(cubic_bezier(0.22, 1., 0.36, 1.)),
                    move |this, t| {
                        if ending {
                            this.left(moved.x + away * t).opacity(1. - t)
                        } else {
                            this.left(moved.x + away * (1. - t))
                        }
                    },
                )
                .into_any_element()
            };
            stack = stack.item(ElementId::NamedInteger("toast-item".into(), id), slid);
        }
        // A held toast follows the pointer wherever it goes, from the press
        // on, so these listen before the next frame is drawn.
        let (moves, ups) = (cx.weak_entity(), cx.weak_entity());
        let follow = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moves.update(cx, |this, cx| this.drag_toast(event.position, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = ups.update(cx, |this, cx| this.drop_toast(cx));
                    }
                });
            },
        );
        let bottom = self.toasts.bottom.clone();
        Some(
            div()
                .absolute()
                .top(px(theme::layout::TOPBAR_H_PX) + inset)
                .right(right)
                .on_prepaint(move |bounds, _, cx| {
                    if bottom.replace(bounds.bottom()) != bounds.bottom() {
                        cx.refresh_windows();
                    }
                })
                .child(follow.absolute().size_0())
                .child(stack)
                .into_any_element(),
        )
    }

    fn render_toast(
        &self,
        id: u64,
        toast: &Toast,
        behind: bool,
        front: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let error = toast.kind == Kind::Error;
        let (icon, color) = match toast.kind {
            Kind::Error => (Some(IconName::CircleAlert), theme.danger),
            Kind::Warning => (Some(IconName::TriangleAlert), theme.warning),
            Kind::Info => (Some(IconName::Info), theme.info),
            Kind::Success => (Some(IconName::CircleCheck), theme.success),
            Kind::Loading => (None, muted),
        };
        let popover = theme.popover;
        let border = theme.border;
        let foreground = theme.foreground;

        let said = toast.said.clone();
        let open_thread = toast.open.clone().map(|thread| {
            Button::new(SharedString::from(format!("toast-open-{id}")))
                .small()
                .label("Open thread")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss_toast(id, cx);
                    this.open_thread(&thread, window, cx);
                }))
                .into_any_element()
        });
        let actions: Vec<AnyElement> = notice_button(&said, cx)
            .map(IntoElement::into_any_element)
            .into_iter()
            .chain(self.stop_submodules_button(&said, cx))
            .chain(open_thread)
            .collect();
        let copy = (error && toast.open.is_none()).then(|| {
            let text = toast.body().to_string();
            let copied = toast.copied.get().is_some();
            let label = if copied { "Copied error" } else { "Copy error" };
            Button::new(SharedString::from(format!("toast-copy-{id}")))
                .ghost()
                .xsmall()
                .icon(if copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    let now = cx.background_executor().now();
                    if let Some(toast) = this.toasts.manager.get(&id) {
                        toast.copied.set(Some(now));
                    }
                    cx.notify();
                }))
        });

        let long = toast.long();
        let clamped = long && !toast.expanded.get();
        // The clamped text is the longer one, whichever it is.
        let text = |text: &SharedString, is_body: bool| {
            let text = div().min_w_0().child(text.clone());
            if is_body && clamped {
                text.line_clamp(4).text_ellipsis().into_any_element()
            } else if is_body && long {
                div()
                    .id(SharedString::from(format!("toast-text-{id}")))
                    .max_h(px(192.))
                    .overflow_y_scroll()
                    .child(text)
                    .into_any_element()
            } else {
                text.into_any_element()
            }
        };
        let title = h_flex()
            .items_start()
            .gap_2()
            .min_w_0()
            .child(
                h_flex()
                    .flex_none()
                    .w_4()
                    .h_5()
                    .justify_center()
                    .map(|slot| match icon {
                        Some(icon) => slot.child(Icon::new(icon).size_4().text_color(color)),
                        None => slot.child(Spinner::new().small()),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_medium()
                    .child(text(&toast.title, toast.description.is_none())),
            );
        let more = long.then(|| {
            let open = toast.expanded.get();
            h_flex()
                .id(SharedString::from(format!("toast-more-{id}")))
                .test_support()
                .tab_index(0)
                .role(Role::Button)
                .aria_expanded(open)
                .gap_1()
                .py_0p5()
                .text_xs()
                .font_medium()
                .text_color(muted)
                .cursor_pointer()
                .hover(move |style| style.text_color(foreground))
                .focus_visible(|style| style.underline())
                .child(
                    Icon::new(if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .size_3p5(),
                )
                .child(if open { "Show less" } else { "Show more" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(toast) = this.toasts.manager.get(&id) {
                        toast.expanded.set(!toast.expanded.get());
                        cx.notify();
                    }
                }))
        });
        let words = v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .child(title)
            .when_some(toast.description.as_ref(), |col, description| {
                col.child(
                    div()
                        .min_w_0()
                        .text_color(muted)
                        .child(text(description, true)),
                )
            })
            .children(more);
        // Buttons of its own get a row under the words.
        let stacked = !actions.is_empty();
        let trailing = stacked || copy.is_some();
        let content = div()
            .flex()
            .min_w_0()
            .pl_3p5()
            .map(|row| {
                if stacked {
                    row.flex_col().gap_2().py_2p5().pr_3p5()
                } else {
                    row.items_center()
                        .gap_1p5()
                        .py_3()
                        .map(|row| if trailing { row.pr_2() } else { row.pr_6() })
                }
            })
            .child(words)
            .when(trailing, |row| {
                row.child(
                    h_flex()
                        .flex_none()
                        .justify_end()
                        .gap_1p5()
                        .children(copy)
                        .children(actions),
                )
            })
            .when(behind, |row| row.opacity(0.));

        let close = (!behind).then(|| {
            div().absolute().top(px(-6.)).right(px(-6.)).child(
                h_flex()
                    .id(SharedString::from(format!("toast-close-{id}")))
                    .test_support()
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label("Dismiss notification")
                    .size_6()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(popover)
                    .shadow_sm()
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |style| style.text_color(foreground))
                    .focus_visible(move |style| style.border_color(foreground))
                    .tooltip(|window, cx| Tooltip::new("Dismiss").build(window, cx))
                    .child(Icon::new(IconName::X).size_3())
                    .on_click(cx.listener(
                        move |this, event: &gpui_kit::ClickEvent, window, cx| {
                            if matches!(event, gpui_kit::ClickEvent::Keyboard(_)) {
                                this.close_toast(id, window, cx);
                            } else {
                                this.dismiss_toast(id, cx);
                            }
                        },
                    )),
            )
        });

        let front_height = self.toasts.front_height.clone();
        let label = match &toast.description {
            Some(description) => format!("{}. {description}", toast.title),
            None => toast.title.to_string(),
        };
        div()
            .id(SharedString::from(format!("toast-{id}")))
            .test_support()
            .key_context("Toast")
            .track_focus(&toast.focus)
            .role(if error { Role::Alert } else { Role::Status })
            .aria_label(label)
            .relative()
            .w_full()
            .occlude()
            .popover_style(cx)
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .shadow_xl()
            .text_sm()
            .focus_visible(move |style| style.border_color(foreground))
            // Behind the front one a toast takes its height, so the same strip
            // of each shows.
            .when(behind && self.toasts.front_height.get() > px(0.), |card| {
                card.h(self.toasts.front_height.get()).overflow_hidden()
            })
            .when(front, |card| {
                card.on_prepaint(move |bounds, _, cx| {
                    if front_height.replace(bounds.size.height) != bounds.size.height {
                        cx.refresh_windows();
                    }
                })
            })
            .on_action(cx.listener(move |this, _: &DismissToast, window, cx| {
                this.close_toast(id, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.toasts.drag = Some((id, event.position, Point::default()));
                    cx.notify();
                }),
            )
            .child(content)
            .children(close)
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "toasts_tests.rs"]
mod tests;
