//! The comments waiting in the composer, as chips that can be removed before sending.

use gpui_kit::base::TestSupportExt as _;

use super::*;

impl Workspace {
    pub(super) fn render_comment_chips(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let comments = self.review_comments.read(cx);
        if comments.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .id("composer-comments")
                .test_support()
                .flex_wrap()
                .gap_1()
                .px_2()
                .pt_2()
                .children(comments.iter().map(|comment| {
                    let id = comment.id;
                    h_flex()
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(theme::palette(cx).inset)
                        .text_xs()
                        .child(comment.chip_label())
                        .child(
                            Button::new(("composer-comment-delete", id as usize))
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label(format!(
                                    "Delete comment on {}",
                                    comment.chip_label()
                                ))
                                .tooltip(comment.text.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.review_comments.update(cx, |list, cx| {
                                        list.retain(|comment| comment.id != id);
                                        cx.notify();
                                    });
                                })),
                        )
                }))
                .into_any_element(),
        )
    }
}
