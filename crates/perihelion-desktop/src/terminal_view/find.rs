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
    /// Steps asked for that wait for the search, `true` going forward.
    steps: Vec<bool>,
    /// Dropping it forgets a search for older text.
    searching: Option<Task<()>>,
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
                steps: Vec::new(),
                searching: None,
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

    pub(super) fn find_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        find.query = text.to_owned();
        find.matches.clear();
        find.active = 0;
        find.steps.clear();
        find.searching = None;
        self.search(cx);
        cx.notify();
    }

    fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        find.steps.push(forward);
        // Output since the last step can add or move matches.
        if find.searching.is_none() {
            self.search(cx);
        }
    }

    /// Searches scrollback and screen, away from the UI thread: with a full
    /// scrollback it takes tens of milliseconds.
    fn search(&mut self, cx: &mut Context<Self>) {
        let (Some(find), Some(terminal)) = (&mut self.find, self.terminal.clone()) else {
            return;
        };
        if find.query.is_empty() {
            find.steps.clear();
            return;
        }
        let query = find.query.clone();
        find.searching = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(
                    async move { terminal.matches(|row| find_ranges(row, &query).len()) },
                )
                .await;
            this.update(cx, |this, cx| this.searched(found, cx)).ok();
        }));
    }

    fn searched(&mut self, result: Matches, cx: &mut Context<Self>) {
        // In the rows searched, which output may have moved on since.
        let previous = self.active_among(
            result.pinned,
            result.rows.len().saturating_sub(self.screen.rows.len()),
        );
        let Some(find) = &mut self.find else { return };
        let matches = &result.found;
        find.searching = None;
        // The newest match first, nearest the prompt.
        let mut active = matches.len().saturating_sub(1);
        let mut from = previous
            .or_else(|| find.matches.get(find.active).copied())
            .or_else(|| matches.last().copied());
        for forward in find.steps.drain(..) {
            active = stepped(matches, from, forward);
            from = matches.get(active).copied();
        }
        if let Some(&(line, _)) = matches.get(active)
            && let Some(terminal) = &self.terminal
        {
            terminal.pin(line, &result);
        }
        find.active = active;
        find.matches = result.found;
        self.reveal_match(cx);
        cx.notify();
    }

    /// The selected match with the line it is on now, until output drops it.
    fn active_match(&self) -> Option<(usize, usize)> {
        self.active_among(self.screen.pinned_line, self.screen.total_scrollback)
    }

    fn active_among(&self, pinned: Option<usize>, history: usize) -> Option<(usize, usize)> {
        let find = self.find.as_ref()?;
        let &(line, nth) = find.matches.get(find.active)?;
        // Lines keep their numbers until the scrollback is full. A program that
        // redraws the row drops the pin, so the number serves until then.
        let stable = history < TerminalConfig::default().scrollback;
        Some((pinned.or(stable.then_some(line))?, nth))
    }

    /// Scrolls the selected match to the middle, unless it is in view.
    fn reveal_match(&mut self, cx: &mut Context<Self>) {
        // Output may have grown the history since the screen was copied.
        self.refresh();
        let Some((line, _)) = self.active_match() else {
            return;
        };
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
        let active = self.active_match();
        find_ranges(text, &find.query)
            .into_iter()
            .enumerate()
            .map(|(nth, range)| {
                if active == Some((line, nth)) {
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
        let searching = find.searching.is_some();
        let none = !find.query.is_empty() && !searching && n == 0;
        let count = if find.query.is_empty() || (searching && n == 0) {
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
    use {
        super::super::TerminalView,
        gpui_kit::base::Root,
        gpui_kit::test::TestWindowExt as _,
        gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px, size},
        std::time::Duration,
    };

    #[cfg(unix)]
    const CHORD: &str = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-shift-f"
    };

    /// A terminal that runs `script`, once it shows `ready`, with Find open on
    /// `query`.
    #[cfg(unix)]
    fn finding(
        cx: &mut TestAppContext,
        dir: &std::path::Path,
        script: &str,
        query: &str,
    ) -> (WindowHandle<Root>, Entity<TerminalView>) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(300.)), |window, app| {
            let view = app.new(|cx| {
                TerminalView::with_command(dir.into(), "/bin/sh", &["-c", script], window, cx)
            });
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        wait(cx, &view, "ready");
        cx.update_window(frame.into(), |_, window, app| {
            view.read(app).focus_handle().focus(window, app);
            window.render_frame(app);
            window.press(CHORD, app);
            window.render_frame(app);
            window.input(query, app);
        })
        .unwrap();
        // InputEvent::Change is delivered after the borrowed window update.
        cx.run_until_parked();
        (frame, view)
    }

    #[cfg(unix)]
    fn wait(cx: &mut TestAppContext, view: &Entity<TerminalView>, text: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !cx.read(|app| view.read(app).recent_text(200).contains(text)) {
            assert!(std::time::Instant::now() < deadline, "no {text}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn press(cx: &mut TestAppContext, frame: WindowHandle<Root>, key: &str) {
        cx.update_window(frame.into(), |_, window, app| window.press(key, app))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| window.render_frame(app))
            .unwrap();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn find_marks_scrollback_steps_and_keeps_its_keys_from_the_program(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let script = "stty raw -echo; printf 'needle old\\r\\n'; seq 1 100 | sed 's/$/\\r/'; \
                      printf 'NEEDLE needle\\r\\nready '; exec cat -v";
        let (frame, view) = finding(cx, dir.path(), script, "needle");
        let at = |cx: &mut TestAppContext| {
            cx.read(|app| {
                let view = view.read(app);
                let find = view.find.as_ref().unwrap();
                (find.active, find.matches.len(), view.scroll_offset > 0)
            })
        };
        // The newest first.
        assert_eq!(at(cx), (2, 3, false));
        press(cx, frame, "enter");
        assert_eq!(at(cx), (0, 3, true));
        press(cx, frame, "shift-enter");
        assert_eq!(at(cx), (2, 3, false));
        // The same key again stays in the bar.
        press(cx, frame, CHORD);
        press(cx, frame, "escape");
        cx.update_window(frame.into(), |_, window, app| {
            assert!(view.read(app).find.is_none());
            assert!(view.read(app).focus_handle().is_focused(window));
            window.input("x", app);
        })
        .unwrap();
        // The program got the last key only.
        wait(cx, &view, "ready x");
    }

    /// How many matches come after the selected one, and its row while output
    /// has not moved it out of view.
    #[cfg(unix)]
    fn selected(cx: &mut TestAppContext, view: &Entity<TerminalView>) -> (usize, Option<String>) {
        cx.read(|app| {
            let view = view.read(app);
            let (line, _) = view.active_match().expect("a strong mark");
            let row = (line + view.scroll_offset).checked_sub(view.screen.total_scrollback);
            let find = view.find.as_ref().unwrap();
            let text = row.and_then(|row| Some(view.screen.rows.get(row)?.text()));
            (find.matches.len() - 1 - find.active, text)
        })
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn find_steps_through_the_rows_of_a_wrapped_line(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let script = "for i in 1 2 3 4 5 6; do printf 'hit%-90s' $i; done; echo; echo ready; \
                      exec sleep 60";
        let (frame, view) = finding(cx, dir.path(), script, "hit");
        let mut seen = vec![selected(cx, &view).0];
        for _ in 0..6 {
            press(cx, frame, "enter");
            seen.push(selected(cx, &view).0);
        }
        assert_eq!(seen, [0, 5, 4, 3, 2, 1, 0]);
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn find_steps_while_a_full_scrollback_moves(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let script = "seq 1 6000 | sed 's/^/hit /'; echo ready; \
                      while :; do echo more; sleep 0.01; done";
        let (frame, view) = finding(cx, dir.path(), script, "hit");
        for nth in 0..8 {
            let (after, row) = selected(cx, &view);
            assert_eq!(after, nth);
            if let Some(row) = row {
                assert!(
                    row.starts_with(&format!("hit {}", 6000 - nth)),
                    "{nth}: {row}"
                );
            }
            press(cx, frame, "shift-enter");
        }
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
