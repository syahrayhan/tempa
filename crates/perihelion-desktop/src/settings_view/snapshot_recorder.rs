//! The control that records the SnapShots shortcut: a chord as it is typed,
//! or both keys of a modifier held together. Nothing is read while it is not
//! recording.

use std::time::Duration;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, button::ButtonVariants as _, h_flex, kbd::Kbd, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AsyncApp, Context, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    Keystroke, OperatingSystem, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, WeakEntity, Window, div, px,
};
use perihelion_engine::snapshots::{Modifier, PairWatch, chord, system_conflict};
use perihelion_engine::{Engine, SnapShortcut};

use crate::keybindings;
use crate::keybindings_file;
use crate::motion::Button;
use crate::snapshot;

const PAIR_POLL: Duration = Duration::from_millis(50);
const TRY: &str = "Try a shortcut such as Ctrl+Shift+2.";

/// The user saved a shortcut.
pub(super) struct Recorded(pub(super) SnapShortcut);

pub(super) struct ShortcutRecorder {
    engine: Engine,
    focus: FocusHandle,
    recording: bool,
    pub(super) candidate: Option<SnapShortcut>,
    pub(super) status: Option<SharedString>,
    pairs: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<Recorded> for ShortcutRecorder {}

/// How a shortcut is shown.
pub(super) fn shortcut_label(shortcut: &SnapShortcut) -> String {
    match shortcut {
        SnapShortcut::Pair(modifier) => modifier.pair_label(),
        SnapShortcut::Chord(chord) => Keystroke::parse_with_os(chord, OperatingSystem::Mac)
            .map_or_else(|_| chord.clone(), |key| Kbd::format(&key)),
    }
}

/// The command of Perihelion that `chord` already runs.
fn used_by(keystroke: &Keystroke, cx: &App) -> Option<&'static str> {
    let mods = keystroke.modifiers;
    let main = if cfg!(target_os = "macos") {
        mods.platform && !mods.control
    } else {
        mods.control && !mods.platform
    };
    if !main || mods.alt {
        return None;
    }
    let shift = if mods.shift { "shift-" } else { "" };
    let wanted = format!("mod-{shift}{}", keystroke.key.to_ascii_lowercase());
    keybindings::resolve(keybindings_file::rules(cx))
        .into_iter()
        .find(|bound| bound.chord == wanted)
        .map(|bound| bound.item.label)
}

impl ShortcutRecorder {
    pub(super) fn new(engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let weak = cx.weak_entity();
        // Before GPUI acts on the keys, so recording a shortcut runs no command.
        let keys = cx.intercept_keystrokes({
            let focus = focus.clone();
            move |event, window, app| {
                if !focus.is_focused(window) || event.keystroke.key == "tab" {
                    return;
                }
                let handled = weak
                    .update(app, |this, cx| {
                        if !this.recording {
                            return false;
                        }
                        this.record(&event.keystroke, cx);
                        true
                    })
                    .unwrap_or_default();
                if handled {
                    app.stop_propagation();
                }
            }
        });
        let blur = cx.on_blur(&focus, window, |this, _, cx| this.stop(cx));
        cx.on_release(|this, cx| {
            if this.recording {
                snapshot::suppress(false, cx);
            }
        })
        .detach();
        Self {
            engine,
            focus,
            recording: false,
            candidate: None,
            status: None,
            pairs: Task::ready(()),
            _subscriptions: [keys, blur],
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = true;
        self.candidate = None;
        self.status = Some("Press your shortcut. Esc cancels.".into());
        // Our own shortcut lets go, so it can be typed again.
        snapshot::suppress(true, cx);
        window.focus(&self.focus, cx);
        self.pairs = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut watches: Option<Vec<(Modifier, PairWatch)>> = None;
            loop {
                cx.background_executor().timer(PAIR_POLL).await;
                let found = this.update(cx, |this, cx| {
                    let (flags, keys) = snapshot::system(cx).modifiers();
                    let watches = watches.get_or_insert_with(|| {
                        Modifier::ALL
                            .into_iter()
                            .map(|modifier| (modifier, PairWatch::new(modifier, keys)))
                            .collect()
                    });
                    let held = (watches.iter_mut())
                        .filter_map(|(modifier, watch)| {
                            watch.look(flags, keys).then_some(*modifier)
                        })
                        .next();
                    if let Some(modifier) = held {
                        this.found(SnapShortcut::Pair(modifier), cx);
                    }
                    held.is_some()
                });
                if found.unwrap_or(true) {
                    return;
                }
            }
        });
        cx.notify();
    }

    fn found(&mut self, shortcut: SnapShortcut, cx: &mut Context<Self>) {
        self.status = Some(match &shortcut {
            SnapShortcut::Pair(modifier) => format!(
                "{} is observed and cannot be reserved exclusively.",
                modifier.pair_label()
            )
            .into(),
            SnapShortcut::Chord(_) => "Ready to save.".into(),
        });
        self.candidate = Some(shortcut);
        self.recording = false;
        snapshot::suppress(false, cx);
        cx.notify();
    }

    /// Stops listening; a found shortcut stays to be saved.
    fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.recording {
            return;
        }
        self.recording = false;
        self.pairs = Task::ready(());
        self.status = None;
        snapshot::suppress(false, cx);
        cx.notify();
    }

    fn record(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let mods = keystroke.modifiers;
        if keystroke.key == "escape" && !mods.modified() {
            self.cancel(cx);
            return;
        }
        if ["alt", "control", "function", "platform", "shift"].contains(&keystroke.key.as_str()) {
            return;
        }
        let text: String = [
            (mods.platform, "cmd-"),
            (mods.control, "ctrl-"),
            (mods.alt, "alt-"),
            (mods.shift, "shift-"),
        ]
        .into_iter()
        .filter_map(|(held, name)| held.then_some(name))
        .chain([keystroke.key.as_str()])
        .collect();
        let problem = system_conflict(&text)
            .or_else(|| chord(&text).is_none().then(|| TRY.into()))
            .or_else(|| {
                used_by(keystroke, cx)
                    .map(|command| format!("Perihelion already uses this for \"{command}\"."))
            })
            .or_else(|| {
                // Registered and let go at once: only to learn whether it is free.
                let shortcut = SnapShortcut::Chord(text.clone());
                let (fire, _) = async_channel::bounded(1);
                snapshot::listen(&snapshot::system(cx), &shortcut, fire).err()
            });
        match problem {
            Some(problem) => self.status = Some(problem.into()),
            None => {
                self.pairs = Task::ready(());
                self.found(SnapShortcut::Chord(text), cx);
            }
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.candidate = None;
        self.status = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if let Some(shortcut) = self.candidate.take() {
            self.status = Some("Shortcut saved.".into());
            cx.emit(Recorded(shortcut));
            cx.notify();
        }
    }
}

impl Render for ShortcutRecorder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let saved = self
            .engine
            .settings()
            .unwrap_or_default()
            .snap_shot
            .shortcut;
        let shown = match (&self.candidate, self.recording) {
            (Some(candidate), _) => shortcut_label(candidate),
            (None, true) => "Press shortcut…".into(),
            (None, false) => shortcut_label(&saved),
        };
        let changed = self.candidate.as_ref().is_some_and(|c| *c != saved);
        let muted = cx.theme().muted_foreground;
        let fixed = self
            .engine
            .managed_policy()
            .is_some_and(|policy| policy.locks("snap_shot.shortcut"));
        v_flex()
            .items_end()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .track_focus(&self.focus)
                            .when(self.recording, |d| d.key_context(keybindings::KEYS_HELD))
                            .child(
                                Button::new("snapshot-shortcut")
                                    .outline()
                                    .small()
                                    .min_w(px(160.))
                                    .accessibility_label(format!("Capture shortcut: {shown}"))
                                    .label(shown)
                                    .disabled(fixed)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.start(window, cx)),
                                    ),
                            ),
                    )
                    .when(changed, |row| {
                        row.child(
                            Button::new("snapshot-shortcut-save")
                                .primary()
                                .small()
                                .label("Save")
                                .disabled(self.recording)
                                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                        )
                        .child(
                            Button::new("snapshot-shortcut-cancel")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        )
                    }),
            )
            .children(
                self.status
                    .clone()
                    .map(|status| div().text_xs().text_color(muted).child(status)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn a_key_the_file_gave_a_command_is_taken(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        std::fs::write(
            keybindings_file::path(&engine),
            r#"[{"key":"mod+shift+y","command":"diff.toggle"}]"#,
        )
        .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            keybindings_file::load(&engine, app);
            let key = |chord, app: &App| keybindings::keystroke(chord, app).unwrap();
            assert_eq!(used_by(&key("mod-shift-y", app), app), Some("Diff: Toggle"));
            // Its default went with the rule and is left to the terminal.
            assert_eq!(used_by(&key("mod-d", app), app), Some("Terminal: Split"));
        });
    }
}
