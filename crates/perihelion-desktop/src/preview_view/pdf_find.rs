//! "Find in PDF" as T3 Code's: it steps from matching page to matching page and
//! marks the matches on the page. The search text lives in this view alone.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState, SelectAll};
use gpui_kit::{Entity, KeyDownEvent, Subscription, Task};
use perihelion_core::find_ranges;

use super::*;
use crate::find_bar::find_bar;

/// As T3 Code waits for the typing to rest.
const TYPING: Duration = Duration::from_millis(250);

pub(super) struct PdfFind {
    input: Entity<InputState>,
    query: String,
    /// The text of each page, once read.
    pages: Option<Arc<Vec<String>>>,
    /// The pages that hold the text, from 1.
    matches: Vec<usize>,
    at: usize,
    searching: bool,
    error: Option<String>,
    _search: Task<()>,
    _typed: Subscription,
}

/// The pages of `pages` that hold `query`, from 1.
fn matching(pages: &[String], query: &str) -> Vec<usize> {
    pages
        .iter()
        .enumerate()
        .filter(|(_, text)| !find_ranges(text, query).is_empty())
        .map(|(ix, _)| ix + 1)
        .collect()
}

/// The matches on a page as pairs of a start and a length in UTF-16 units, as
/// macOS counts its text.
fn marks(text: &str, query: &str) -> Vec<usize> {
    let (mut units, mut at) = (0, 0);
    let mut pairs = Vec::new();
    for range in find_ranges(text, query) {
        units += text[at..range.start].encode_utf16().count();
        let length = text[range.clone()].encode_utf16().count();
        pairs.extend([units, length]);
        units += length;
        at = range.end;
    }
    pairs
}

impl PreviewView {
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.content, Content::Pdf { .. }) {
            return;
        }
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in PDF"));
            let typed = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value();
                    this.find_typed(&text, cx);
                }
            });
            self.find = Some(PdfFind {
                input,
                query: String::new(),
                pages: None,
                matches: Vec::new(),
                at: 0,
                searching: false,
                error: None,
                _search: Task::ready(()),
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
        if let Some(focus) = &self.focus {
            window.focus(focus, cx);
        }
        self.redraw_pdf(cx);
        cx.notify();
    }

    /// Draws the page on show again, as its marks changed.
    fn redraw_pdf(&mut self, cx: &mut Context<Self>) {
        if let Content::Pdf { index, .. } = self.content {
            self.pdf_show(index, cx);
        }
    }

    fn find_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let Content::Pdf {
            bytes, password, ..
        } = &self.content
        else {
            return;
        };
        let (bytes, password) = (bytes.clone(), password.clone());
        let Some(find) = &mut self.find else { return };
        find.query = text.to_owned();
        find.matches.clear();
        find.at = 0;
        find.error = None;
        find.searching = !find.query.trim().is_empty();
        if !find.searching {
            find._search = Task::ready(());
            self.redraw_pdf(cx);
            cx.notify();
            return;
        }
        let (query, pages) = (find.query.clone(), find.pages.clone());
        find._search = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING).await;
            let found = cx
                .background_spawn(async move {
                    let pages = match pages {
                        Some(pages) => pages,
                        None => Arc::new(native::text(&bytes, &password)?),
                    };
                    let matches = matching(&pages, &query);
                    Ok::<_, String>((pages, matches))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(find) = &mut this.find else { return };
                find.searching = false;
                match found {
                    Ok((pages, matches)) => {
                        find.pages = Some(pages);
                        let first = matches.first().copied();
                        find.matches = matches;
                        match first {
                            Some(page) => this.pdf_show(page, cx),
                            None => this.redraw_pdf(cx),
                        }
                    }
                    Err(error) => find.error = Some(error),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let n = find.matches.len();
        if n == 0 {
            return;
        }
        find.at = (find.at + if forward { 1 } else { n - 1 }) % n;
        let page = find.matches[find.at];
        self.pdf_show(page, cx);
    }

    /// What to mark on page `page`.
    pub(super) fn pdf_marks(&self, page: usize) -> Vec<usize> {
        self.find
            .as_ref()
            .and_then(|find| {
                let text = find.pages.as_ref()?.get(page.checked_sub(1)?)?;
                Some(marks(text, &find.query))
            })
            .unwrap_or_default()
    }

    /// The viewer with its bar; it takes the focus so that the key finds in it.
    pub(super) fn find_pane(&mut self, viewer: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        div()
            .id("preview-pdf-pane")
            .key_context("PerihelionPdf")
            .track_focus(&focus)
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_action(cx.listener(|this, _: &FindInPage, window, cx| this.open_find(window, cx)))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let Some(find) = &this.find else { return };
                let mods = event.keystroke.modifiers;
                if find.input.read(cx).is_composing()
                    || mods.control
                    || mods.platform
                    || mods.alt
                    || mods.function
                {
                    return;
                }
                let typing = find.input.focus_handle(cx).is_focused(window);
                match event.keystroke.key.as_str() {
                    // On a button it presses that button.
                    "enter" if typing => this.step_find(!mods.shift, cx),
                    "escape" => this.close_find(window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(viewer)
            .children(self.render_find(cx))
            .into_any_element()
    }

    fn render_find(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let n = find.matches.len();
        let typed = !find.query.trim().is_empty();
        let count = if let Some(error) = &find.error {
            error.clone()
        } else if !typed {
            String::new()
        } else if find.searching {
            "Searching…".to_owned()
        } else {
            format!("{}/{n}", if n == 0 { 0 } else { find.at + 1 })
        };
        let none = typed && !find.searching && n == 0;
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
                "pdf-find-prev",
                IconName::ChevronUp,
                "Previous matching page",
                false,
            ),
            step(
                "pdf-find-next",
                IconName::ChevronDown,
                "Next matching page",
                true,
            ),
            Button::new("pdf-find-close")
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .accessibility_label("Close find")
                .tooltip("Close find")
                .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
        ];
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .key_context("PerihelionPdfFind")
                .child(find_bar(
                    "Find in PDF",
                    &find.input,
                    (count.into(), none),
                    buttons,
                    px(8.),
                    cx,
                ))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn find_steps_through_the_pages_that_hold_the_text(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, size};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.pdf");
        std::fs::write(&file, native::text_pdf(&["needle", "hay", "the NEEDLE"])).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            app.bind_keys([gpui_kit::KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                },
                FindInPage,
                Some("PerihelionPdf"),
            )]);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(500.)), |window, app| {
            let view =
                app.new(|cx| PreviewView::new(dir.path().into(), Some(file.clone()), window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            window.click("preview-pdf-rendered", app);
            window.press("secondary-f", app);
            window.render_frame(app);
            window.input("needle", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(TYPING);
        cx.run_until_parked();
        let shown = |view: &PreviewView| {
            let Content::Pdf { index, .. } = view.content else {
                panic!("no page");
            };
            let find = view.find.as_ref().unwrap();
            (index, find.matches.clone(), find.at)
        };
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert_eq!(shown(view.read(app)), (1, vec![1, 3], 0));
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert_eq!(shown(view.read(app)), (3, vec![1, 3], 1));
            window.press("escape", app);
            window.render_frame(app);
            assert!(view.read(app).find.is_none());
        })
        .unwrap();
    }

    #[test]
    fn marks_count_as_macos_counts_the_text() {
        assert_eq!(marks("😀 İst ist", "ist"), [3, 3, 7, 3]);
        let pages = ["none".to_owned(), "a Needle".to_owned()];
        assert_eq!(matching(&pages, "needle"), [2]);
    }
}
