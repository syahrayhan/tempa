//! Comments on diff lines: a box under the selected lines to type one, and the saved ones
//! under theirs.

use std::rc::Rc;

use gpui_kit::component::diff::{DiffAnnotation, DiffLinePosition, DiffLineRange};

use super::*;
use crate::review_comment::{PendingComments, ReviewComment, new_box, saved_box};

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
                    Some(comment) => {
                        let id = comment.id;
                        let owner = owner.clone();
                        saved_box(
                            comment,
                            move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| this.delete_comment(id, cx));
                            },
                            cx,
                        )
                    }
                    None => {
                        let (cancel, add) = (owner.clone(), owner.clone());
                        new_box(
                            &input,
                            move |_, _, cx| {
                                let _ = cancel.update(cx, |this, cx| {
                                    this.commenting = None;
                                    cx.notify();
                                });
                            },
                            move |_, _, cx| {
                                let _ = add.update(cx, |this, cx| this.submit_comment(cx));
                            },
                            cx,
                        )
                    }
                }
            })
    }
}

fn comment_id(id: u64) -> gpui_kit::ElementId {
    ("review-comment", id as usize).into()
}
