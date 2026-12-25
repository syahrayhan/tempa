//! How the palette looks and answers the keys, after T3 Code's
//! `ui/command.tsx` and `CommandPaletteResults.tsx`.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Backspace, Input},
    kbd::Kbd,
    list::ListItem,
    live_region::LiveRegion,
    v_flex,
};
use gpui_kit::{
    Action, AnyElement, App, Context, Focusable as _, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyContext, KeyDownEvent, KeyUpEvent, Keystroke,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_core::ThreadStatus;

use super::catalog::{Glyph, Row, Run};
use super::files::Toggle;
use super::{CommandPaletteView, PALETTE_CONTEXT, PaletteEvent, SearchMode};
use crate::theme;
use crate::workspace::{KEY_CONTEXT, project_tile};

/// What pins the highlighted project, shown beside its pin button.
const PIN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-p"
} else {
    "ctrl-shift-p"
};

/// "⌘⇧N" or "Ctrl+Shift+N" as one key each.
fn split_keys(keys: &str) -> Vec<String> {
    if keys.contains('+') {
        return keys.split('+').map(str::to_string).collect();
    }
    let modifiers = keys.chars().take_while(|c| "⌃⌥⇧⌘".contains(*c));
    let mut caps: Vec<String> = modifiers.map(String::from).collect();
    let rest: String = keys.chars().skip(caps.len()).collect();
    caps.extend((!rest.is_empty()).then_some(rest));
    caps
}

fn shortcut_keys(action: &dyn Action, window: &Window) -> Option<Vec<String>> {
    let context = KeyContext::parse(KEY_CONTEXT).ok()?;
    let binding = window.highest_precedence_binding_for_action_in_context(action, context)?;
    let key = binding.keystrokes().first()?;
    Some(split_keys(&Kbd::format(&Keystroke {
        modifiers: *key.modifiers(),
        key: key.key().into(),
        key_char: None,
    })))
}

fn cap(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    h_flex()
        .flex_none()
        .h_5()
        .min_w_5()
        .px_1()
        .justify_center()
        .rounded(px(4.))
        .bg(cx.theme().foreground.opacity(0.08))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}

fn hint(keys: &[&str], label: &'static str, cx: &App) -> AnyElement {
    h_flex()
        .gap_1()
        .children(keys.iter().map(|key| cap(key.to_string(), cx)))
        .child(label)
        .into_any_element()
}

/// The footer's word for what Enter does to a row.
fn action_word(run: &Run) -> &'static str {
    match run {
        Run::Open(_) | Run::Search(_) | Run::Link(_) => "Open",
        Run::Emit(event) => match event {
            PaletteEvent::OpenThread(_)
            | PaletteEvent::OpenThreadAt { .. }
            | PaletteEvent::OpenProject(_)
            | PaletteEvent::OpenSetting(_) => "Open",
            PaletteEvent::OpenFile { .. } => "Open file",
            PaletteEvent::SetTheme(_)
            | PaletteEvent::SetAppearance(_)
            | PaletteEvent::NewChatIn(_)
            | PaletteEvent::MoveTo(..) => "Select",
            _ => "Run",
        },
    }
}

fn glyph(glyph: &Glyph, selected: bool, cx: &App) -> AnyElement {
    let palette = theme::palette(cx);
    let slot = h_flex().flex_none().size_4().justify_center();
    let color = if selected {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground
    };
    let icon = |name: IconName| Icon::new(name).size_4().text_color(color);
    let dot = |color| div().size_2().rounded_full().bg(color);
    match glyph {
        Glyph::Icon(name) => slot.child(icon(*name)),
        Glyph::Project(name, chosen) => slot.child(project_tile(name, chosen.as_ref(), 16., cx)),
        Glyph::Status(ThreadStatus::Running) => slot.child(dot(palette.info)),
        Glyph::Status(ThreadStatus::NeedsApproval) => slot.child(dot(palette.warning)),
        Glyph::Status(ThreadStatus::Failed) => slot.child(dot(palette.removed)),
        Glyph::Status(_) => slot.child(icon(IconName::MessageSquare)),
    }
    .into_any_element()
}

impl CommandPaletteView {
    fn render_row(
        &self,
        index: usize,
        row: &Row,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index == self.selected;
        let revision = self.search_revision;
        let muted = cx.theme().muted_foreground;
        let mark = HighlightStyle {
            color: Some(theme::palette(cx).accent),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let marks: Vec<_> = row
            .marks
            .iter()
            .map(|range| (range.clone(), mark))
            .collect();
        let title_marks: Vec<_> = row
            .title_marks
            .iter()
            .map(|range| (range.clone(), mark))
            .collect();
        let detail = row.detail.clone().map(|detail| {
            div()
                .truncate()
                .text_xs()
                .text_color(muted)
                .child(StyledText::new(detail).with_highlights(marks))
        });
        let shortcut = row.action.and_then(|action| shortcut_keys(action, window));
        let pin = row.pin.clone().map(|(_, pinned)| {
            let name = if pinned {
                format!("Unpin {}", row.title)
            } else {
                format!("Pin {}", row.title)
            };
            h_flex()
                .flex_none()
                .gap_1()
                .when(selected, |pin| {
                    let keys = Keystroke::parse(PIN_KEYS)
                        .map(|key| split_keys(&Kbd::format(&key)))
                        .unwrap_or_default();
                    pin.children(keys.into_iter().map(|key| cap(key, cx)))
                })
                .child(
                    Button::new(("palette-pin", index))
                        .ghost()
                        .xsmall()
                        .icon(if pinned {
                            IconName::PinOff
                        } else {
                            IconName::Pin
                        })
                        .accessibility_label(name.clone())
                        .tooltip(name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_pin(index, cx);
                        })),
                )
        });
        let submenu = matches!(row.run, Run::Open(_));
        let label = row.label();
        let title = StyledText::new(row.title.clone()).with_highlights(title_marks);
        let number = row.line;
        let glyph = number.is_none().then(|| glyph(&row.glyph, selected, cx));
        let time = row.time.clone();
        let clicked = row.clone();

        let item = ListItem::new(("palette-row", index))
            .px_2()
            .py_1p5()
            .rounded(cx.theme().radius_lg)
            .selected(selected)
            .role(Role::ListBoxOption)
            .aria_selected(selected)
            .accessibility_label(label)
            .on_mouse_enter(cx.listener(move |this, _, _, cx| {
                if this.selected != index && !this.stale() {
                    this.selected = index;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.search_revision == revision {
                    this.activate(clicked.clone(), window, cx);
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .min_h_5()
                    .gap_2()
                    .children(glyph)
                    .when_some(number, |line, number| {
                        line.child(
                            h_flex()
                                .flex_none()
                                .w_10()
                                .justify_end()
                                .text_xs()
                                .text_color(muted)
                                .child(number.to_string()),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .when(number.is_some(), |title| {
                                        title.font_family(cx.theme().mono_font_family.clone())
                                    })
                                    .child(title),
                            )
                            .children(detail),
                    )
                    .children(pin)
                    .when_some(time, |line, time| {
                        line.child(div().flex_none().text_xs().text_color(muted).child(time))
                    })
                    .when_some(shortcut, |line, keys| {
                        line.child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .children(keys.into_iter().map(|key| cap(key, cx))),
                        )
                    })
                    .when(submenu, |line| {
                        line.child(Icon::new(IconName::ChevronRight).size_4().text_color(muted))
                    }),
            );
        // Named after what it opens: a press on a row that changes before the
        // release is not a click on the new one.
        div()
            .id(SharedString::from(format!("{index}-{:?}", row.run)))
            .child(item)
            .into_any_element()
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.query.read(cx).is_composing() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let typing = self.query.read(cx).focus_handle(cx).is_focused(window);
        if event.keystroke.key == "tab"
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.function
        {
            // Only a content search has more than the field to tab to: its options.
            if self.search_mode() == Some(SearchMode::Contents) {
                if modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                if !self.field.contains_focused(window, cx) {
                    self.query.update(cx, |query, cx| query.focus(window, cx));
                }
            }
            cx.stop_propagation();
            return;
        }
        // A button that was tabbed to takes its own Enter.
        if !typing && event.keystroke.key == "enter" {
            return;
        }
        if Keystroke::parse(PIN_KEYS)
            .is_ok_and(|pin| pin.key == event.keystroke.key && pin.modifiers == modifiers)
            && self.row(self.selected).is_some_and(|row| row.pin.is_some())
        {
            self.toggle_pin(self.selected, cx);
            cx.stop_propagation();
            return;
        }
        if modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" => self.move_selection(false, cx),
            "down" => self.move_selection(true, cx),
            "enter" => {
                // Activate on key-up so holding Enter can't repeat the
                // command or send the draft in the newly focused composer.
                if !event.is_held {
                    // Rows that wait to be replaced can't be what Enter is for.
                    self.enter_armed = self
                        .row(self.selected)
                        .filter(|_| !self.stale())
                        .map(|_| self.selected);
                }
            }
            // Out of a file search, Escape goes back to the first page.
            "escape" if self.search.is_some() => {
                if !event.is_held {
                    self.back(window, cx);
                }
            }
            "escape" => self.finish(PaletteEvent::Close, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "enter" {
            return;
        }
        let armed = self.enter_armed.take();
        if event.keystroke.modifiers.modified() || self.query.read(cx).is_composing() {
            return;
        }
        if let Some(row) = armed.and_then(|index| self.row(index)).cloned() {
            self.activate(row, window, cx);
            cx.stop_propagation();
        }
    }
}

impl Render for CommandPaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.row_count();
        let searching = self.search.is_some();
        let status = match &self.search {
            Some(search) => search.status.clone(),
            None => self
                .search_state
                .message(count > 0, self.actions_only(cx))
                .into(),
        };
        let toggles = (self.search_mode() == Some(SearchMode::Contents)).then(|| {
            let search = self.search.as_ref();
            h_flex().gap_1().children(Toggle::ALL.map(|toggle| {
                let name = toggle.name();
                Button::new(name)
                    .ghost()
                    .xsmall()
                    .label(toggle.label())
                    .selected(search.is_some_and(|search| search.is_on(toggle)))
                    .accessibility_label(name)
                    .tooltip(name)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.toggle(toggle, window, cx)),
                    )
            }))
        });
        let muted = cx.theme().muted_foreground;
        let mut announcement = String::new();
        let mut children: Vec<AnyElement> = Vec::new();
        let mut index = 0;
        for (at, group) in self.groups.iter().enumerate() {
            children.push(
                div()
                    .flex_none()
                    .px_2()
                    .pt(if at == 0 { px(6.) } else { px(12.) })
                    .pb_1p5()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted)
                    .truncate()
                    .child(group.heading.clone())
                    .into_any_element(),
            );
            for row in &group.rows {
                if index == self.selected {
                    announcement = format!(
                        "{}, {} of {count}, {}",
                        row.label(),
                        index + 1,
                        group.heading
                    );
                }
                children.push(self.render_row(index, row, window, cx));
                index += 1;
            }
        }
        let footer_word = self
            .row(self.selected)
            .filter(|_| !self.stale())
            .map(|row| action_word(&row.run));
        let prefix = if self.list.is_some() || searching {
            Button::new("palette-back")
                .ghost()
                .xsmall()
                .icon(IconName::ArrowLeft)
                .accessibility_label("Back")
                .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
                .into_any_element()
        } else {
            Icon::new(IconName::Search)
                .size_4()
                .text_color(muted)
                .into_any_element()
        };

        // A file search counts its results above them, as T3 Code does.
        let counting = searching && count > 0;
        let status_line = LiveRegion::new("palette-status", status.clone()).map(|region| {
            if status.is_empty() {
                region.absolute().size_0().overflow_hidden()
            } else if counting {
                region.flex_none().px_4().pb_1().text_xs().text_color(muted)
            } else {
                region
                    .flex_none()
                    .px_4()
                    .py_4()
                    .text_center()
                    .text_sm()
                    .text_color(muted)
            }
        });
        let (status_above, status_below) = if counting {
            (Some(status_line), None)
        } else {
            (None, Some(status_line))
        };

        v_flex()
            .id("command-palette")
            .relative()
            .w_full()
            .max_h_full()
            .min_h_0()
            .role(Role::Dialog)
            .aria_label("Command palette")
            .aria_description(
                "Type to search. Use Up and Down to select, Enter to open, or Escape to close.",
            )
            .key_context(PALETTE_CONTEXT)
            // Backspace in an empty field goes back from a list.
            .capture_action(cx.listener(|this, _: &Backspace, window, cx| {
                if (this.list.is_some() || this.search.is_some())
                    && this.query.read(cx).value().is_empty()
                {
                    cx.stop_propagation();
                    this.back(window, cx);
                }
            }))
            .capture_key_down(cx.listener(Self::key_down))
            .capture_key_up(cx.listener(Self::key_up))
            .child(
                h_flex()
                    .track_focus(&self.field)
                    .flex_none()
                    .px_2()
                    .py_1p5()
                    .child(
                        Input::new(&self.query)
                            .id("palette-search")
                            .accessibility_id("palette-search")
                            .aria_label(match self.search_mode() {
                                Some(SearchMode::Files) => "Search files",
                                Some(SearchMode::Contents) => "Search project contents",
                                None => "Search commands, projects, chats, and messages",
                            })
                            .appearance(false)
                            .prefix(prefix)
                            .when_some(toggles, |input, toggles| input.suffix(toggles)),
                    ),
            )
            .children(status_above)
            .child(
                v_flex()
                    .id("palette-results")
                    .role(Role::ListBox)
                    .aria_label("Search results")
                    .min_h_0()
                    .flex_shrink_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_2()
                    .pb_2()
                    .children(children),
            )
            // Keep actual focus on the editor while announcing the highlighted
            // sibling row to assistive technology.
            .child(
                LiveRegion::new("palette-selection", announcement)
                    .absolute()
                    .size_0()
                    .overflow_hidden(),
            )
            .children(status_below)
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1p5()
                    .px_4()
                    .py_2p5()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    // Inside the card's rounded border.
                    .rounded_b(cx.theme().radius_lg * 2. - px(1.))
                    .bg(cx.theme().foreground.opacity(0.025))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted)
                    .child(hint(&["↑", "↓"], "Navigate", cx))
                    .children(footer_word.map(|word| hint(&["Enter"], word, cx)))
                    .when(self.list.is_some(), |footer| {
                        footer.child(hint(&["Backspace"], "Back", cx))
                    })
                    .child(hint(&["Esc"], if searching { "Back" } else { "Close" }, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::split_keys;

    #[test]
    fn each_key_of_a_shortcut_gets_its_own_cap() {
        assert_eq!(split_keys("⌘⇧N"), ["⌘", "⇧", "N"]);
        assert_eq!(split_keys("F6"), ["F6"]);
        assert_eq!(split_keys("Ctrl+Shift+N"), ["Ctrl", "Shift", "N"]);
    }
}
