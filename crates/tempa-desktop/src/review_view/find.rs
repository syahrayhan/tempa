//! Find in diff: `mod+f` inside the review searches every loaded file, unfolding the ones
//! that match; Enter and Shift+Enter walk the matches, Escape closes the bar.

use std::ops::Range;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::diff::{DiffLinePosition, DiffSpanHighlight};
use gpui_kit::{KeyBinding, actions};

use super::*;

actions!(tempa_review, [FindInDiff]);

// shortcut: highlights stop here; raise it if anyone searches a diff for something that common.
const MAX_MATCHES: usize = 2_000;

/// Binds `mod+f` in the review and frees the find box's own keys.
pub(super) fn init(cx: &mut App) {
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    cx.bind_keys(
        ["TempaReview", "TempaReview > Input"]
            .map(|context| KeyBinding::new(shortcut, FindInDiff, Some(context))),
    );
    cx.bind_keys(
        ["enter", "shift-enter", "escape"]
            .map(|key| KeyBinding::new(key, gpui_kit::NoAction, Some("TempaDiffFind > Input"))),
    );
}

pub(super) struct Find {
    input: Entity<InputState>,
    matches: Vec<(DiffLinePosition, Range<usize>)>,
    active: usize,
    _subscription: Subscription,
}

/// Where `query` occurs in `line`, ignoring ASCII case, as byte ranges.
fn occurrences<'a>(line: &'a str, query: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    // ASCII folding keeps every byte offset; non-ASCII letters match their own case only.
    let haystack = line.to_ascii_lowercase();
    let needle = query.to_ascii_lowercase();
    let mut from = 0;
    std::iter::from_fn(move || {
        if needle.is_empty() {
            return None;
        }
        let start = from + haystack.get(from..)?.find(&needle)?;
        from = start + needle.len();
        Some(start..from)
    })
}

impl ReviewView {
    pub(super) fn open_find(
        &mut self,
        _: &FindInDiff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The file editor has its own find.
        if self.edit_open {
            cx.propagate();
            return;
        }
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in diff"));
            let subscription =
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.search(cx);
                        this.reveal_match(cx);
                    }
                });
            self.find = Some(Find {
                input,
                matches: Vec::new(),
                active: 0,
                _subscription: subscription,
            });
        }
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| input.focus(window, cx));
            window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.files_focus.focus(window, cx);
        cx.notify();
    }

    /// Searches the loaded diffs again and unfolds the files that match.
    pub(super) fn search(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &self.find else {
            return;
        };
        let query = find.input.read(cx).value().to_string();
        let matches: Vec<(DiffLinePosition, Range<usize>)> = self
            .diff
            .read(cx)
            .files()
            .iter()
            .flat_map(|file| file.source_lines())
            .flat_map(|(position, text)| {
                occurrences(text, &query)
                    .map(|range| (position.clone(), range))
                    .collect::<Vec<_>>()
            })
            .take(MAX_MATCHES)
            .collect();
        let mut files: Vec<SharedString> = matches.iter().map(|m| m.0.path().clone()).collect();
        files.dedup();
        for path in &files {
            self.note_fold(path, false);
        }
        self.diff
            .update(cx, |state, cx| state.set_files_collapsed(files, false, cx));
        if let Some(find) = &mut self.find {
            find.active = find.active.min(matches.len().saturating_sub(1));
            find.matches = matches;
        }
        cx.notify();
    }

    fn reveal_match(&mut self, cx: &mut Context<Self>) {
        let Some((position, _)) = self
            .find
            .as_ref()
            .and_then(|find| find.matches.get(find.active))
            .cloned()
        else {
            return;
        };
        self.note_fold(position.path(), false);
        self.diff
            .update(cx, |state, cx| state.scroll_to_line(position, cx));
    }

    fn step_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let total = find.matches.len();
        if total == 0 {
            return;
        }
        find.active = (find.active + if forward { 1 } else { total - 1 }) % total;
        self.reveal_match(cx);
        cx.notify();
    }

    /// The matches as the diff viewer paints them, the current one stronger.
    pub(super) fn find_highlights(&self, cx: &App) -> Vec<DiffSpanHighlight> {
        let palette = theme::palette(cx);
        let Some(find) = &self.find else {
            return Vec::new();
        };
        find.matches
            .iter()
            .enumerate()
            .map(|(ix, (position, range))| {
                DiffSpanHighlight::new(position.clone(), range.clone()).with_background(
                    if ix == find.active {
                        palette.warning.opacity(0.65)
                    } else {
                        palette.warning.opacity(0.28)
                    },
                )
            })
            .collect()
    }

    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let total = find.matches.len();
        let count = if total == 0 {
            "0/0".to_string()
        } else {
            format!("{}/{total}", find.active + 1)
        };
        let step = |id: &'static str, label: &'static str, icon, forward: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .disabled(total == 0)
                .on_click(cx.listener(move |this, _, _, cx| this.step_match(forward, cx)))
        };
        let previous = step(
            "review-find-previous",
            "Previous match",
            IconName::ChevronUp,
            false,
        );
        let next = step(
            "review-find-next",
            "Next match",
            IconName::ChevronDown,
            true,
        );
        Some(
            h_flex()
                .id("review-find")
                .key_context("TempaDiffFind")
                .flex_none()
                .justify_end()
                .items_center()
                .gap_1p5()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "enter" => this.step_match(!event.keystroke.modifiers.shift, cx),
                        "escape" => this.close_find(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .w(px(280.))
                        .child(Input::new(&find.input).aria_label("Find in diff").px_3()),
                )
                .child(
                    div()
                        .id("review-find-count")
                        .min_w(px(40.))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(count),
                )
                .child(previous)
                .child(next)
                .child(
                    Button::new("review-find-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label("Close find")
                        .tooltip("Close find")
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                )
                .test_support()
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_occurrence_ignoring_case() {
        let found: Vec<_> = occurrences("Ab ab aB é ab", "ab").collect();
        assert_eq!(found, [0..2, 3..5, 6..8, 12..14]);
        assert_eq!(occurrences("aaaa", "aa").count(), 2);
        assert_eq!(occurrences("text", "").count(), 0);
    }
}
