//! The rich text composer: lists, quotes and code blocks carry on and nest as
//! they do in T3 Code, and Markdown is styled where it is written. The marks
//! stay, so the agent gets exactly what is typed.

use super::*;
use gpui_kit::component::input::{Enter, IndentInline, OutdentInline, TextDecoration};
use gpui_kit::{FontStyle, FontWeight, HighlightStyle, StrikethroughStyle};
use perihelion_engine::{ComposerEdit, ComposerStyle};

/// shortcut: a longer message is left unstyled, as each change reads all of it;
/// style the edited lines alone if that ever matters.
const STYLED_BYTES: usize = 20_000;

/// The text last styled, and the colour its marks were given.
#[derive(Default)]
pub(super) struct RichText {
    styled: Option<(SharedString, gpui_kit::Hsla)>,
}

impl Workspace {
    /// Draws the Markdown of the message in the composer.
    pub(super) fn sync_composer_styles(&mut self, cx: &mut Context<Self>) {
        let muted = cx.theme().muted_foreground;
        let text = self.composer.read(cx).value();
        let text = match self.settings.rich_text_composer && text.len() <= STYLED_BYTES {
            true => text,
            false => SharedString::default(),
        };
        let key = Some((text.clone(), muted));
        if self.rich_text.styled == key {
            return;
        }
        self.rich_text.styled = key;
        let palette = theme::palette(cx);
        let decorations = perihelion_engine::composer_styles(&text)
            .into_iter()
            .map(|(range, style)| {
                let mut look = HighlightStyle::default();
                match style {
                    ComposerStyle::Mark => look.color = Some(muted),
                    ComposerStyle::Heading | ComposerStyle::Strong => {
                        look.font_weight = Some(FontWeight::BOLD)
                    }
                    ComposerStyle::Quote => {
                        look.color = Some(palette.text_secondary);
                        look.font_style = Some(FontStyle::Italic);
                    }
                    ComposerStyle::Code => look.background_color = Some(palette.inset),
                    ComposerStyle::Emphasis => look.font_style = Some(FontStyle::Italic),
                    ComposerStyle::Strike => {
                        look.strikethrough = Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        })
                    }
                }
                TextDecoration::new(range, look)
            })
            .collect();
        self.composer
            .update(cx, |state, cx| state.set_decorations(decorations, cx));
    }

    /// Whether the composer's keys may edit its Markdown.
    fn edits_markdown(&self, window: &Window, cx: &App) -> bool {
        let composer = self.composer.read(cx);
        self.settings.rich_text_composer
            && composer.focus_handle(cx).is_focused(window)
            && !composer.is_composing()
    }

    fn apply_composer_edit(
        &mut self,
        edit: ComposerEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer.update(cx, |state, cx| {
            state.set_selected_range(edit.range, cx);
            state.replace(edit.text, window, cx);
            state.set_selected_range(edit.selection, cx);
        });
        cx.stop_propagation();
    }

    /// An Enter that would break the line, or one inside a code block.
    fn rich_enter(&mut self, enter: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if enter.secondary || !self.edits_markdown(window, cx) {
            return;
        }
        let composer = self.composer.read(cx);
        let (text, selection) = (composer.value(), composer.selected_range());
        let sends = self.settings.send_shortcut == SendShortcut::Enter && !enter.shift;
        if sends && !perihelion_engine::enter_stays_in_code(&text, selection.start) {
            return;
        }
        if let Some(edit) = perihelion_engine::composer_new_line(&text, selection) {
            self.apply_composer_edit(edit, window, cx);
        }
    }

    fn rich_indent(&mut self, out: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.edits_markdown(window, cx) {
            return;
        }
        let composer = self.composer.read(cx);
        let (text, selection) = (composer.value(), composer.selected_range());
        if let Some(edit) = perihelion_engine::indent_composer(&text, selection, out) {
            self.apply_composer_edit(edit, window, cx);
        }
    }

    /// Gives lists, quotes and code blocks Enter and Tab. Inside the
    /// suggestions, which have those keys first.
    pub(super) fn with_rich_text(
        &self,
        composer: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        div()
            .w_full()
            .capture_action(
                cx.listener(|this, enter: &Enter, window, cx| this.rich_enter(enter, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &IndentInline, window, cx| {
                    this.rich_indent(false, window, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.rich_indent(true, window, cx)
                }),
            )
            .child(composer)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn lists_and_code_blocks_keep_their_keys(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.composer.update(cx, |input, cx| input.focus(w, cx));
            });
            w.render_frame(app);
            let write = |text: &str, w: &mut Window, app: &mut App| {
                owner.update(app, |view, cx| {
                    view.composer.update(cx, |input, cx| {
                        input.set_value(text.to_owned(), w, cx);
                        input.set_selected_range(text.len()..text.len(), cx);
                    });
                });
                w.render_frame(app);
            };
            let press = |key: &str, w: &mut Window, app: &mut App| {
                w.press(key, app);
                w.render_frame(app);
                owner.read(app).composer.read(app).value().to_string()
            };
            write("- one", w, app);
            assert_eq!(press("shift-enter", w, app), "- one\n- ");
            assert_eq!(press("tab", w, app), "- one\n  - ");
            assert_eq!(press("shift-tab", w, app), "- one\n- ");
            assert_eq!(press("shift-enter", w, app), "- one\n");
            // Enter stays in a code block; it does not send.
            write("```", w, app);
            assert_eq!(press("enter", w, app), "```\n");
            // Turned off, Shift+Enter is a plain line break.
            owner.update(app, |view, _| view.settings.rich_text_composer = false);
            write("- one", w, app);
            assert_eq!(press("shift-enter", w, app), "- one\n");
        })
        .unwrap();
    }
}
