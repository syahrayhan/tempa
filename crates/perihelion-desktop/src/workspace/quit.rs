//! "Quit shortcut": quit at once, hold the keys, or press twice, as T3 Code does it.
//! The menu's Quit is immediate. Whatever would be lost still asks first.

use std::time::Instant;

use gpui_kit::{Div, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, Stateful, Task, relative};

use super::*;

/// How long the keys are held before Perihelion quits.
const HOLD: Duration = Duration::from_millis(1200);
/// Two presses this close together quit, in Hold and Double press.
const DOUBLE_PRESS: Duration = Duration::from_millis(500);
/// How long without a key repeat before a finished hold quits, so the
/// repeats do not reach the app that comes to the front next.
const RELEASE_GRACE: Duration = Duration::from_millis(600);

#[derive(Default)]
pub(super) struct QuitKeys {
    /// The last press that was not a key repeat.
    pressed: Option<Instant>,
    /// What the hint on screen says.
    hint: Option<QuitShortcut>,
    /// The keys of a Hold are still down.
    held: bool,
    /// Held long enough: when the last repeat came.
    complete: Option<Instant>,
    /// Hides the hint, or quits once a finished hold is quiet.
    timer: Option<Task<()>>,
}

impl Workspace {
    /// "Quit Perihelion" from the menu bar, or its key when the menu took it.
    pub(super) fn quit_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match key_press() {
            Some(repeat) => self.quit_key_down(repeat, window, cx),
            None => self.quit_when_safe(window, cx),
        }
    }

    fn quit_key_down(&mut self, repeat: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if repeat {
            // A repeat past the hold proves the keys are still down.
            let quit = &self.quit_keys;
            let long = quit.pressed.is_some_and(|at| now - at >= HOLD);
            if quit.complete.is_some() || (quit.held && long) {
                let gap = quit.complete.map_or(Duration::ZERO, |last| now - last);
                let quiet = RELEASE_GRACE.max(gap * 2);
                let timer = self.after(quiet, window, cx, |this, window, cx| {
                    this.quit_keys = QuitKeys::default();
                    this.quit_when_safe(window, cx);
                });
                self.quit_keys.complete = Some(now);
                self.quit_keys.timer = Some(timer);
            }
            return;
        }
        let mode = self.settings.quit_shortcut;
        let twice = self
            .quit_keys
            .pressed
            .is_some_and(|at| now - at <= DOUBLE_PRESS);
        if mode == QuitShortcut::Direct || twice {
            self.quit_keys = QuitKeys::default();
            cx.notify();
            self.quit_when_safe(window, cx);
            return;
        }
        // A hold whose keys never repeat only hides its hint.
        let (held, shown) = match mode {
            QuitShortcut::Hold => (true, HOLD + RELEASE_GRACE),
            _ => (false, DOUBLE_PRESS),
        };
        let hide = self.after(shown, window, cx, |this, _, cx| {
            this.quit_keys.hint = None;
            this.quit_keys.held = false;
            cx.notify();
        });
        self.quit_keys = QuitKeys {
            pressed: Some(now),
            hint: Some(mode),
            held,
            complete: None,
            timer: Some(hide),
        };
        cx.notify();
    }

    fn after(
        &self,
        wait: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, act);
        })
    }

    /// The keys were let go: a hold that had not finished is off.
    fn quit_keys_released(&mut self, cx: &mut Context<Self>) {
        if self.quit_keys.held && self.quit_keys.complete.is_none() {
            self.quit_keys.held = false;
            self.quit_keys.hint = None;
            self.quit_keys.timer = None;
            cx.notify();
        }
    }

    /// Reads the quit keys before anything that has the focus does.
    pub(super) fn quit_key_events(
        &self,
        el: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        el.capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if is_quit_key(&event.keystroke, cx) {
                cx.stop_propagation();
                this.quit_key_down(event.is_held, window, cx);
            } else if !event.is_held {
                // Another key in between is not a double press.
                this.quit_keys.pressed = None;
            }
        }))
        .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
            if event.keystroke.key == "q" {
                this.quit_keys_released(cx);
            }
        }))
        .on_modifiers_changed(cx.listener(
            |this, event: &ModifiersChangedEvent, _, cx| {
                if !event.modifiers.secondary(cx) {
                    this.quit_keys_released(cx);
                }
            },
        ))
    }

    pub(super) fn render_quit_hint(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let text = hint_text(self.quit_keys.hint?);
        Some(
            h_flex()
                .absolute()
                .top(relative(0.22))
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    div()
                        .id("quit-hint")
                        .aria_label(text)
                        .px_8()
                        .py_4()
                        .rounded_full()
                        .shadow_xl()
                        .bg(cx.theme().foreground)
                        .text_color(cx.theme().background)
                        .text_2xl()
                        .font_bold()
                        .child(text),
                ),
        )
    }
}

fn is_quit_key(key: &gpui_kit::Keystroke, cx: &App) -> bool {
    let mods = key.modifiers;
    key.key == "q" && mods.secondary(cx) && mods.number_of_modifiers() == 1
}

fn hint_text(mode: QuitShortcut) -> &'static str {
    match (mode, cfg!(target_os = "macos")) {
        (QuitShortcut::Hold, true) => "Hold ⌘Q or press twice to quit",
        (QuitShortcut::Hold, false) => "Hold Ctrl+Q or press twice to quit",
        (_, true) => "Press ⌘Q again to quit",
        (_, false) => "Press Ctrl+Q again to quit",
    }
}

/// Whether the quit key, rather than a click on the menu, is what asked: `Some(repeat)`.
#[cfg(target_os = "macos")]
fn key_press() -> Option<bool> {
    use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSEventType};

    let mtm = objc2::MainThreadMarker::new()?;
    let event = NSApplication::sharedApplication(mtm).currentEvent()?;
    // Picking the item with the keyboard is a key event too, but not ⌘Q. A layout without
    // Latin letters gives its own letter for Q.
    (event.r#type() == NSEventType::KeyDown
        && event
            .modifierFlags()
            .contains(NSEventModifierFlags::Command)
        && event
            .charactersIgnoringModifiers()
            .map(|keys| keys.to_string())
            .is_some_and(|keys| keys == "q" || !keys.is_ascii()))
    .then(|| event.isARepeat())
}

/// There is no menu bar to ask elsewhere: its key is read by the window.
#[cfg(not(target_os = "macos"))]
fn key_press() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Keystroke, TestAppContext};

    #[gpui_kit::test]
    fn a_tap_shows_the_hint_and_two_quick_presses_or_a_hold_quit(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        cx.update(crate::workspace::init);
        let mut ws = None;
        let frame = cx.open_window(gpui_kit::size(px(1200.), px(800.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            ws = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, cx)
        });
        let ws = ws.unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let key = |text| -> Keystroke { Keystroke::parse(text).unwrap() };
            assert!(is_quit_key(&key(crate::keybindings::quit_key()), app));
            assert!(!is_quit_key(&key("q"), app));
            assert!(!is_quit_key(&key("cmd-shift-q"), app));
        });
        assert!(hint_text(QuitShortcut::Hold).contains("or press twice"));
        assert!(hint_text(QuitShortcut::DoublePress).contains("again"));
        let press = |repeat: bool, cx: &mut TestAppContext| {
            cx.update_window(frame.into(), |_, window, app| {
                ws.update(app, |this, cx| this.quit_key_down(repeat, window, cx));
            })
            .unwrap();
        };
        let state = |cx: &mut TestAppContext| {
            cx.read(|app| {
                let quit = &ws.read(app).quit_keys;
                (quit.hint, quit.held, quit.complete.is_some())
            })
        };
        let wait = |ms: u64, cx: &mut TestAppContext| {
            cx.executor().advance_clock(Duration::from_millis(ms));
            cx.run_until_parked();
        };

        // A new install holds. Letting go takes the hint away.
        press(false, cx);
        assert_eq!(state(cx), (Some(QuitShortcut::Hold), true, false));
        cx.update_window(frame.into(), |_, _, app| {
            ws.update(app, |this, cx| this.quit_keys_released(cx));
        })
        .unwrap();
        assert_eq!(state(cx), (None, false, false));

        // A repeat before the hold is long enough does nothing.
        wait(600, cx);
        press(false, cx);
        wait(1000, cx);
        press(true, cx);
        assert_eq!(state(cx), (Some(QuitShortcut::Hold), true, false));
        wait(300, cx);
        press(true, cx);
        assert_eq!(state(cx), (Some(QuitShortcut::Hold), true, true));
        // Quiet keys quit, which also forgets the hold.
        wait(700, cx);
        assert_eq!(state(cx), (None, false, false));

        // Double press: the hint lasts as long as the second press counts.
        cx.update(|app| {
            ws.update(app, |this, _| {
                this.settings.quit_shortcut = QuitShortcut::DoublePress;
            });
        });
        press(false, cx);
        assert_eq!(state(cx), (Some(QuitShortcut::DoublePress), false, false));
        wait(600, cx);
        assert_eq!(state(cx), (None, false, false));
        press(false, cx);
        wait(200, cx);
        press(false, cx);
        assert_eq!(state(cx), (None, false, false));
    }
}
