//! Comments on lines as chips: the ones that wait in the composer, where they can be removed,
//! and the ones a sent message carried, which open to show the lines.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::text::TextView;

use crate::review_comment::ReviewComment;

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

/// The comments that went out with message `item`.
pub(super) fn sent_comments(
    item: &ItemId,
    comments: Vec<ReviewComment>,
    cx: &App,
) -> Option<AnyElement> {
    if comments.is_empty() {
        return None;
    }
    let chips = comments.into_iter().enumerate().map(|(ix, comment)| {
        let id = SharedString::from(format!("sent-comment-{item}-{ix}"));
        let label = comment.chip_label();
        let comment = std::rc::Rc::new(comment);
        Popover::new(id.clone())
            .p_0()
            .trigger(
                Button::new(id.clone())
                    .outline()
                    .xsmall()
                    .max_w_full()
                    .icon(IconName::MessageSquare)
                    .accessibility_label(format!("Show comment on {label}"))
                    .tooltip(
                        words_of(&comment.text)
                            .chars()
                            .take(200)
                            .collect::<String>(),
                    )
                    .child(div().min_w_0().truncate().child(label)),
            )
            .content(move |_, _, cx| sent_comment_card(&id, &comment, cx))
    });
    let muted = cx.theme().muted_foreground;
    Some(
        h_flex()
            .mt_1()
            .gap_1()
            .flex_wrap()
            .text_color(muted)
            .children(chips)
            .into_any_element(),
    )
}

fn sent_comment_card(id: &SharedString, comment: &ReviewComment, cx: &App) -> AnyElement {
    let place = match &comment.repository {
        Some(name) => format!("{name}/{}", comment.path),
        None => comment.path.clone(),
    };
    v_flex()
        .id(SharedString::from(format!("{id}-card")))
        .test_support()
        .w(px(480.))
        .max_h(px(360.))
        .overflow_y_scroll()
        .p_3()
        .gap_2()
        .child(
            v_flex()
                .gap_1()
                .child(div().text_xs().font_medium().child(place))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{} · {}",
                            comment.section_title, comment.range_label
                        )),
                ),
        )
        .child(div().text_sm().child(comment.text.clone()))
        .child(
            div().text_xs().child(
                TextView::markdown(
                    SharedString::from(format!("{id}-lines")),
                    crate::math::shown(&comment.fenced_quote(), cx).into_owned(),
                )
                .selectable(true),
            ),
        )
        .into_any_element()
}

impl Workspace {
    /// A rename takes the unsent comments on the files of `chats` along: the composer's,
    /// the open box's and the parked drafts'.
    pub(super) fn rename_comments(
        &mut self,
        chats: &HashSet<ThreadId>,
        root: &std::path::Path,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| chats.contains(&open.thread.id))
        {
            self.review_comments.update(cx, |list, cx| {
                for comment in list {
                    follow_rename(comment, root, from, to);
                }
                cx.notify();
            });
            self.file_box.update(cx, |comment_box, cx| {
                if let Some(anchor) = &mut comment_box.anchor {
                    follow_rename(anchor, root, from, to);
                    cx.notify();
                }
            });
            self.schedule_composer_draft_save(cx);
        }
        let parked = self.drafts.iter_mut().chain(
            self.spare_drafts
                .iter_mut()
                .flat_map(|(id, drafts)| drafts.iter_mut().map(move |draft| (id, draft))),
        );
        for (_, draft) in parked.filter(|(id, _)| chats.contains(*id)) {
            for comment in draft.comments.iter_mut().chain(&mut draft.boxes) {
                follow_rename(comment, root, from, to);
            }
        }
        for (id, draft) in &self.drafts {
            if chats.contains(id) {
                self.persist_composer_draft(id, draft);
            }
        }
    }
}

/// A comment on a file follows it to the new name; one on a diff keeps the path it read.
fn follow_rename(comment: &mut ReviewComment, root: &std::path::Path, from: &str, to: &str) {
    if comment.side.is_some() {
        return;
    }
    let mut path = std::path::PathBuf::from(&comment.path);
    file_tabs::moved(&mut path, root, from, to);
    comment.path = path
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    comment.section_id = format!("file:{}", comment.path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn a_sent_message_shows_its_comments_as_chips(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (view, window, ids, _dirs) = shortcuts::tests::window_with_chats(cx, &["One"]);
        let comment = ReviewComment::on_file("src/a.rs", "one\ntwo", 2, 2, "Rename").unwrap();
        let item = Item {
            id: ItemId::generate(),
            thread_id: ids[0].clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::UserMessage,
            text: crate::review_comment::with_comments("Look".into(), &[comment]),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        let chip = SharedString::from(format!("sent-comment-{}-0", item.id));
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                let engine = view.engine.clone();
                engine.store().insert_item(&item).unwrap();
                view.reload_open_thread();
                cx.notify();
            });
            w.render_frame(app);
            w.click(chip.clone(), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            assert!(
                w.try_find(SharedString::from(format!("{chip}-card")))
                    .is_some()
            );
        })
        .unwrap();
    }
}
