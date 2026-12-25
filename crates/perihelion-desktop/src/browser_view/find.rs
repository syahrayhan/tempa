//! Find on page: the bar under the toolbar. It sits outside the page, since
//! the native view draws over anything GPUI puts on top of it.

use gpui_kit::component::input::{self as edit, Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, Styled as _, Subscription, Window, div,
};
use gpui_kit::{assets::IconName, component::button::ButtonVariants as _};

use super::{BrowserView, PageMessage, native_js};
use crate::motion::Button;

const SCRIPT: &str = include_str!("find.js");

pub(super) struct Find {
    pub(super) input: Entity<InputState>,
    active: usize,
    matches: usize,
    /// A query has a result to show, so "0/0" means nothing matched.
    searched: bool,
    request: u64,
    _changed: Subscription,
}

/// "<active> <matches>" as the script reports it.
fn counts(text: &str) -> Option<(usize, usize)> {
    let (active, matches) = text.split_once(' ')?;
    let (active, matches) = (active.parse().ok()?, matches.parse().ok()?);
    (active <= matches).then_some((active, matches))
}

impl BrowserView {
    /// Opens the bar, or selects its query again when it is already open.
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The page holds the keyboard when the shortcut was pressed in it.
        if let Some(page) = &self.page {
            let _ = page.read(cx).raw().focus_parent();
        }
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in page"));
            let changed =
                cx.subscribe_in(
                    &input,
                    window,
                    |this, _, event: &InputEvent, _, cx| match event {
                        InputEvent::Change => this.find_in_page("start", cx),
                        InputEvent::PressEnter { shift, .. } => {
                            this.find_in_page(if *shift { "previous" } else { "next" }, cx)
                        }
                        _ => {}
                    },
                );
            self.find = Some(Find {
                input,
                active: 0,
                matches: 0,
                searched: false,
                request: 0,
                _changed: changed,
            });
        }
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| input.focus(window, cx));
            window.dispatch_action(Box::new(edit::SelectAll), cx);
        }
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            return;
        }
        self.run_find("", "stop", 0, cx);
        self.find = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Searches for the bar's query: "start" again, or "next"/"previous" match.
    pub(super) fn find_in_page(&mut self, operation: &str, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let query = find.input.read(cx).value().to_string();
        find.request += 1;
        let request = find.request;
        if query.is_empty() {
            (find.active, find.matches, find.searched) = (0, 0, false);
            // Request 0 never matches, so no "0/0" shows for an empty query.
            self.run_find("", "stop", 0, cx);
        } else {
            self.run_find(&query, operation, request, cx);
        }
        cx.notify();
    }

    fn run_find(&self, query: &str, operation: &str, request: u64, cx: &mut Context<Self>) {
        let Some(page) = &self.page else { return };
        let messages = self.messages.clone();
        native_js::call(
            page.read(cx).raw(),
            SCRIPT,
            &[("query", query), ("operation", operation)],
            move |result| {
                let _ = messages.try_send(PageMessage::Found { request, result });
            },
        );
    }

    pub(super) fn found(&mut self, request: u64, result: Option<String>) {
        let Some(find) = &mut self.find else { return };
        if find.request != request {
            return;
        }
        if let Some((active, matches)) = result.as_deref().and_then(counts) {
            find.active = active;
            find.matches = matches;
            find.searched = true;
        }
    }

    pub(super) fn render_find(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let count = if find.searched {
            format!("{}/{}", find.active, find.matches)
        } else {
            String::new()
        };
        let none = find.matches == 0;
        Some(
            h_flex()
                .gap_2()
                .px_3()
                .py_1()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .on_action(cx.listener(|this, _: &edit::Escape, window, cx| {
                    this.close_find(window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&find.input).aria_label("Find in page").px_3()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(count),
                )
                .child(
                    Button::new("browser-find-previous")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronUp)
                        .accessibility_label("Previous match")
                        .disabled(none)
                        .on_click(cx.listener(|this, _, _, cx| this.find_in_page("previous", cx))),
                )
                .child(
                    Button::new("browser-find-next")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronDown)
                        .accessibility_label("Next match")
                        .disabled(none)
                        .on_click(cx.listener(|this, _, _, cx| this.find_in_page("next", cx))),
                )
                .child(
                    Button::new("browser-find-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Close find")
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowserView, counts};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, px, size};

    #[gpui_kit::test]
    fn zoom_keys_step_from_the_setting_and_reset_to_full_size(cx: &mut TestAppContext) {
        cx.update(|app| {
            gpui_kit::init(app);
            crate::keybindings::install(&Default::default(), app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(400.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            let settings = perihelion_engine::AppSettings {
                browser_zoom: 125,
                browser_appearance: perihelion_engine::BrowserAppearance::Dark,
                ..Default::default()
            };
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(
                view.read(app).appearance,
                perihelion_engine::BrowserAppearance::Dark
            );
            view.read(app).focus_handle.clone().focus(window, app);
            window.render_frame(app);
            assert!(window.try_find("browser-zoom-reset").is_some());
            window.press("cmd-=", app);
            assert_eq!(view.read(app).zoom, 150);
            window.press("cmd--", app);
            window.press("cmd--", app);
            assert_eq!(view.read(app).zoom, 110);
            // Applying unchanged settings keeps the pane's own zoom.
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).zoom, 110);
            window.press("cmd-0", app);
            assert_eq!(view.read(app).zoom, 100);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_shortcut_opens_the_bar_and_escape_closes_it(cx: &mut TestAppContext) {
        cx.update(|app| {
            gpui_kit::init(app);
            crate::keybindings::install(&Default::default(), app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(400.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.read(app).focus_handle.clone().focus(window, app);
            window.render_frame(app);
            window.press("cmd-f", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(view.read(app).find.is_some());
            assert!(window.try_find("browser-find-close").is_some());
            window.press("escape", app);
            window.render_frame(app);
            assert!(view.read(app).find.is_none());
            assert!(window.try_find("browser-find-close").is_none());
        })
        .unwrap();
    }

    #[test]
    fn only_a_sensible_count_is_shown() {
        assert_eq!(counts("2 7"), Some((2, 7)));
        assert_eq!(counts("0 0"), Some((0, 0)));
        assert_eq!(counts("8 7"), None);
        assert_eq!(counts("<b> 1"), None);
    }
}
