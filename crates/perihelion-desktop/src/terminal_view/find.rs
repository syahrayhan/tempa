//! "Find in terminal" as T3 Code's: a bar over the terminal that searches its
//! scrollback and screen. The search text lives in this view alone.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputEvent, InputState, SelectAll};
use gpui_kit::component::{Disableable as _, Sizable as _};
use perihelion_core::find_ranges;

use super::*;
use crate::find_bar::find_bar;
use crate::motion::Button;

/// Key context of the bar, which stands beside the terminal's own.
const BAR_CONTEXT: &str = "PerihelionTerminalFind";

/// How far the bar stands from the terminal's corner.
const INSET: f32 = 8.;

actions!(perihelion_terminal, [FindInTerminal]);

pub(super) fn bindings() -> Vec<KeyBinding> {
    // As in T3 Code; elsewhere Ctrl+F belongs to the shell.
    let chord = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-shift-f"
    };
    let mut bindings = vec![
        KeyBinding::new(chord, FindInTerminal, Some(KEY_CONTEXT)),
        KeyBinding::new(chord, FindInTerminal, Some(BAR_CONTEXT)),
    ];
    // The bar handles these itself.
    let input = format!("{BAR_CONTEXT} > Input");
    bindings.extend(
        ["enter", "shift-enter", "escape"]
            .map(|key| KeyBinding::new(key, NoAction, Some(input.as_str()))),
    );
    bindings
}

pub(super) struct Find {
    input: Entity<InputState>,
    query: String,
    /// `(line, nth)`: the `nth` match on retained row `line`, the oldest first.
    matches: Vec<(usize, usize)>,
    active: usize,
    _typed: Subscription,
}

/// The place among `matches` that stepping from `from` goes to. `from` may be
/// gone, as output moved or dropped it.
fn stepped(matches: &[(usize, usize)], from: Option<(usize, usize)>, forward: bool) -> usize {
    let n = matches.len();
    if n == 0 {
        return 0;
    }
    let at = from.and_then(|from| matches.iter().position(|&found| found >= from));
    let after = at.unwrap_or(n);
    let exact = at.is_some_and(|at| Some(matches[at]) == from);
    let next = if !forward {
        after + n - 1
    } else if exact {
        after + 1
    } else {
        after
    };
    next % n
}

impl TerminalView {
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in terminal"));
            let typed = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value();
                    this.find_typed(&text, cx);
                }
            });
            self.find = Some(Find {
                input,
                query: String::new(),
                matches: Vec::new(),
                active: 0,
                _typed: typed,
            });
        }
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| input.focus(window, cx));
            window.dispatch_action(Box::new(SelectAll), cx);
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Searches scrollback and screen, which hold a few thousand lines at most.
    fn search(&self, query: &str) -> Vec<(usize, usize)> {
        self.terminal.as_ref().map_or_else(Vec::new, |terminal| {
            terminal.matches(|row| find_ranges(row, query).len())
        })
    }

    pub(super) fn find_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let matches = self.search(text);
        let Some(find) = &mut self.find else { return };
        find.query = text.to_owned();
        // The newest match first, nearest the prompt.
        find.active = matches.len().saturating_sub(1);
        find.matches = matches;
        self.reveal_match(cx);
        cx.notify();
    }

    fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = &self.find else { return };
        if find.query.is_empty() {
            return;
        }
        // Output since the last step can add or move matches.
        let matches = self.search(&find.query);
        let from = find.matches.get(find.active).copied();
        let Some(find) = &mut self.find else { return };
        find.active = stepped(&matches, from, forward);
        find.matches = matches;
        self.reveal_match(cx);
        cx.notify();
    }

    /// Scrolls the selected match to the middle, unless it is in view.
    fn reveal_match(&mut self, cx: &mut Context<Self>) {
        let Some(&(line, _)) = self
            .find
            .as_ref()
            .and_then(|find| find.matches.get(find.active))
        else {
            return;
        };
        // Output may have grown the history since the screen was copied.
        self.refresh();
        let history = self.screen.total_scrollback;
        let rows = self.screen.rows.len();
        let top = history - self.scroll_offset;
        if (top..top + rows).contains(&line) {
            return;
        }
        let offset = (history + rows / 2).saturating_sub(line).min(history);
        self.scroll_by(offset as isize - self.scroll_offset as isize, cx);
    }

    /// The backgrounds of the matches on screen row `row`, as byte ranges of its
    /// text.
    pub(super) fn found_in(
        &self,
        row: usize,
        text: &str,
        palette: &Palette,
    ) -> Vec<(std::ops::Range<usize>, Option<Hsla>, Hsla)> {
        let Some(find) = self.find.as_ref().filter(|find| !find.query.is_empty()) else {
            return Vec::new();
        };
        let line = self.screen.total_scrollback - self.scroll_offset + row;
        let active = find.matches.get(find.active);
        find_ranges(text, &find.query)
            .into_iter()
            .enumerate()
            .map(|(nth, range)| {
                if active == Some(&(line, nth)) {
                    (
                        range,
                        Some(palette.find_match_active_text),
                        palette.find_match_active,
                    )
                } else {
                    (range, None, palette.find_match)
                }
            })
            .collect()
    }

    pub(super) fn render_find(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let n = find.matches.len();
        let none = !find.query.is_empty() && n == 0;
        let count = if find.query.is_empty() {
            String::new()
        } else if n == 0 {
            "0/0".to_owned()
        } else {
            format!("{}/{n}", find.active + 1)
        };
        let step = |id: &'static str, icon, label: &'static str, forward: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .disabled(n == 0)
                .on_click(cx.listener(move |this, _, _, cx| this.step_find(forward, cx)))
        };
        let buttons = [
            step(
                "terminal-find-prev",
                IconName::ChevronUp,
                "Previous match",
                false,
            ),
            step(
                "terminal-find-next",
                IconName::ChevronDown,
                "Next match",
                true,
            ),
            Button::new("terminal-find-close")
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .accessibility_label("Close find")
                .tooltip("Close find")
                .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
        ];
        let input = find.input.clone();
        Some(
            div()
                .id("terminal-find")
                .test_support()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .cursor(CursorStyle::Arrow)
                .key_context(BAR_CONTEXT)
                .on_action(
                    cx.listener(|this, _: &FindInTerminal, window, cx| this.open_find(window, cx)),
                )
                .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    let mods = event.keystroke.modifiers;
                    if input.read(cx).is_composing()
                        || mods.control
                        || mods.platform
                        || mods.alt
                        || mods.function
                    {
                        return;
                    }
                    let typing = input.focus_handle(cx).is_focused(window);
                    match event.keystroke.key.as_str() {
                        // On a button it presses that button.
                        "enter" if typing => this.step_find(!mods.shift, cx),
                        "escape" => this.close_find(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(find_bar(
                    "Find in terminal",
                    &find.input,
                    (count.into(), none),
                    buttons,
                    px(INSET),
                    cx,
                ))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::stepped;

    #[cfg(unix)]
    #[gpui_kit::test]
    fn find_marks_scrollback_steps_and_keeps_its_keys_from_the_program(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, px, size};
        use std::time::Duration;

        use super::super::TerminalView;

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(300.)), |window, app| {
            let view = app.new(|cx| {
                TerminalView::with_command(
                    dir.path().into(),
                    "/bin/sh",
                    &[
                        "-c",
                        "stty raw -echo; printf 'needle old\\r\\n'; seq 1 100 | sed 's/$/\\r/'; \
                         printf 'NEEDLE needle\\r\\nready '; exec cat -v",
                    ],
                    window,
                    cx,
                )
            });
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let wait = |cx: &mut gpui_kit::TestAppContext, text: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !cx.read(|app| view.read(app).recent_text(200).contains(text)) {
                assert!(std::time::Instant::now() < deadline, "no {text}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(cx, "ready");
        let chord = if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-shift-f"
        };
        cx.update_window(frame.into(), |_, window, app| {
            view.read(app).focus_handle().focus(window, app);
            window.render_frame(app);
            window.press(chord, app);
            window.render_frame(app);
            window.input("needle", app);
        })
        .unwrap();
        // InputEvent::Change is delivered after the borrowed window update.
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            let at = |app: &gpui_kit::App| {
                let view = view.read(app);
                let find = view.find.as_ref().unwrap();
                (find.active, find.matches.len(), view.scroll_offset > 0)
            };
            // The newest first.
            assert_eq!(at(app), (2, 3, false));
            window.press("enter", app);
            window.render_frame(app);
            assert_eq!(at(app), (0, 3, true));
            window.press("shift-enter", app);
            window.render_frame(app);
            assert_eq!(at(app), (2, 3, false));
            // The same key again stays in the bar.
            window.press(chord, app);
            window.press("escape", app);
            window.render_frame(app);
            assert!(view.read(app).find.is_none());
            assert!(view.read(app).focus_handle().is_focused(window));
            window.input("x", app);
        })
        .unwrap();
        // The program got the last key only.
        wait(cx, "ready x");
    }

    #[test]
    fn stepping_wraps_and_survives_a_match_that_is_gone() {
        let found = [(1, 0), (1, 1), (4, 0)];
        assert_eq!(stepped(&found, Some((1, 0)), true), 1);
        assert_eq!(stepped(&found, Some((4, 0)), true), 0);
        assert_eq!(stepped(&found, Some((1, 0)), false), 2);
        assert_eq!(stepped(&found, Some((2, 0)), true), 2);
        assert_eq!(stepped(&found, Some((2, 0)), false), 1);
        assert_eq!(stepped(&found, Some((9, 0)), true), 0);
        assert_eq!(stepped(&[], Some((1, 0)), false), 0);
    }
}
