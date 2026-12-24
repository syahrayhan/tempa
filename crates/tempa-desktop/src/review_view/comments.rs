//! Comments on diff lines: a box under the selected lines to type one, and the saved ones
//! under theirs.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::diff::{DiffAnnotation, DiffLinePosition, DiffLineRange};

use super::*;
use crate::review_comment::{PendingComments, ReviewComment};

const NEW_COMMENT: &str = "review-comment-new";

impl ReviewView {
    /// Shares the owner's list of unsent comments.
    pub(crate) fn set_pending_comments(
        &mut self,
        comments: PendingComments,
        cx: &mut Context<Self>,
    ) {
        self.comments_observer = cx.observe(&comments, |_, _, cx| cx.notify());
        self.comments = comments;
        cx.notify();
    }

    /// Opens the comment box under `range`.
    pub(super) fn start_comment(
        &mut self,
        range: DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commenting = Some(range);
        self.comment_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn submit_comment(&mut self, cx: &mut Context<Self>) {
        let Some(range) = &self.commenting else {
            return;
        };
        let text = self.comment_input.read(cx).value().to_string();
        let path = range.path().as_ref();
        let Some(file) = tempa_git::parse_patch(&self.patch)
            .into_iter()
            .find(|file| file.path == path)
        else {
            return;
        };
        let (section_id, section_title) = self.section();
        let Some(comment) =
            ReviewComment::on_diff(section_id, section_title, &file.hunks, range, &text)
        else {
            return;
        };
        self.commenting = None;
        self.comments.update(cx, |list, cx| {
            list.push(comment);
            cx.notify();
        });
        cx.notify();
    }

    fn delete_comment(&mut self, id: u64, cx: &mut Context<Self>) {
        self.comments.update(cx, |list, cx| {
            list.retain(|comment| comment.id != id);
            cx.notify();
        });
    }

    /// Which diff a comment was made on: its id and its name.
    fn section(&self) -> (String, String) {
        let id = match &self.scope {
            DiffScope::WorkingTree => "uncommitted".to_string(),
            DiffScope::Branch(_) => "branch".to_string(),
            DiffScope::Checkpoint(id) => format!("checkpoint:{id}"),
            DiffScope::Commit { id, .. } => format!("commit:{id}"),
        };
        let title = match &self.scope {
            DiffScope::WorkingTree => "Uncommitted".to_string(),
            scope => scope_label(scope),
        };
        (id, title)
    }

    /// `diff` with the comments of this scope under their lines.
    pub(super) fn with_comment_boxes(&self, diff: Diff, cx: &mut Context<Self>) -> Diff {
        let section = self.section().0;
        let saved: Rc<Vec<ReviewComment>> = Rc::new(
            self.comments
                .read(cx)
                .iter()
                .filter(|comment| comment.section_id == section)
                .cloned()
                .collect(),
        );
        let mut annotations: Vec<DiffAnnotation> = saved
            .iter()
            .filter_map(|comment| {
                Some(DiffAnnotation::line(
                    comment_id(comment.id),
                    DiffLinePosition::new(comment.path.clone(), comment.side?, comment.last_line),
                ))
            })
            .collect();
        if let Some(range) = &self.commenting {
            annotations.push(DiffAnnotation::line(
                NEW_COMMENT,
                DiffLinePosition::new(range.path().clone(), range.end_side(), range.end()),
            ));
        }
        let owner = cx.entity().downgrade();
        let input = self.comment_input.clone();
        let add = owner.clone();
        diff.annotations(annotations)
            .on_add_annotation(move |range, window, cx| {
                let range = range.clone();
                let _ = add.update(cx, |this, cx| this.start_comment(range, window, cx));
            })
            .render_annotation(move |annotation, _, cx| {
                match saved
                    .iter()
                    .find(|comment| annotation.id() == &comment_id(comment.id))
                {
                    Some(comment) => saved_box(comment, owner.clone(), cx),
                    None => new_box(&input, owner.clone(), cx),
                }
            })
    }
}

fn comment_id(id: u64) -> gpui_kit::ElementId {
    ("review-comment", id as usize).into()
}

fn comment_card(cx: &App) -> gpui_kit::Div {
    h_flex()
        .w_full()
        .gap_2()
        .m_2()
        .px_3()
        .py_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted)
        .text_sm()
}

fn saved_box(comment: &ReviewComment, owner: WeakEntity<ReviewView>, cx: &App) -> AnyElement {
    let id = comment.id;
    comment_card(cx)
        .items_start()
        .child(div().flex_1().min_w_0().child(comment.text.clone()))
        .child(
            Button::new(("review-comment-delete", id as usize))
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label("Delete comment")
                .tooltip("Delete comment")
                .on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.delete_comment(id, cx));
                }),
        )
        .into_any_element()
}

fn new_box(input: &Entity<InputState>, owner: WeakEntity<ReviewView>, cx: &App) -> AnyElement {
    let cancel = owner.clone();
    comment_card(cx)
        .id("review-comment-box")
        .test_support()
        .items_center()
        .child(div().flex_1().min_w_0().child(Input::new(input)))
        .child(
            Button::new("review-comment-cancel")
                .ghost()
                .small()
                .label("Cancel")
                .on_click(move |_, _, cx| {
                    let _ = cancel.update(cx, |this, cx| {
                        this.commenting = None;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("review-comment-add")
                .primary()
                .small()
                .label("Comment")
                .on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.submit_comment(cx));
                }),
        )
        .into_any_element()
}
