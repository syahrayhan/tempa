//! Comments on diff lines: a box under the selected lines to type one, and the saved ones
//! under theirs.

use std::rc::Rc;

use gpui_kit::component::diff::{DiffAnnotation, DiffLinePosition, DiffLineRange};

use super::*;
use crate::review_comment::{CommentBox, PendingComments, ReviewComment, new_box, saved_box};

const NEW_COMMENT: &str = "review-comment-new";

impl ReviewView {
    /// Shares the owner's list of unsent comments and the box one is typed in.
    pub(crate) fn set_pending_comments(
        &mut self,
        comments: PendingComments,
        comment_box: Entity<CommentBox>,
        cx: &mut Context<Self>,
    ) {
        self.comments_observer = cx.observe(&comments, |_, _, cx| cx.notify());
        self.box_observer = cx.observe(&comment_box, |_, _, cx| cx.notify());
        self.comments = comments;
        self.comment_input = comment_box.read(cx).input.clone();
        self.comment_box = comment_box;
        self.box_checked.set(None);
        cx.notify();
    }

    /// Opens the comment box under `range`, quoting the lines as they are now.
    pub(crate) fn start_comment(
        &mut self,
        range: DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repository = self.repository_name();
        let (section_id, section_title) = self.section();
        let anchor = perihelion_git::parse_patch(&self.patch)
            .into_iter()
            .find(|file| file.path == range.path().as_ref())
            .and_then(|file| {
                ReviewComment::diff_anchor(section_id, section_title, &file.hunks, &range)
            });
        let Some(mut anchor) = anchor else {
            self.action_error =
                Some("Couldn't comment on those lines. Refresh and try again.".into());
            cx.notify();
            return;
        };
        anchor.repository = repository;
        self.box_checked.set(None);
        self.comment_box
            .update(cx, |comment_box, cx| comment_box.open(anchor, window, cx));
        cx.notify();
    }

    pub(super) fn submit_comment(&mut self, cx: &mut Context<Self>) {
        self.comment_box
            .update(cx, |comment_box, cx| comment_box.submit(cx));
        cx.notify();
    }

    /// The open box, when it was opened on a diff.
    fn open_box<'a>(&self, cx: &'a App) -> Option<&'a ReviewComment> {
        let anchor = self.comment_box.read(cx).anchor.as_ref()?;
        anchor.side.is_some().then_some(anchor)
    }

    /// Whether the open box's lines are on screen as they were when it opened.
    fn box_in_diff(&self, cx: &App) -> bool {
        let Some(anchor) = self.open_box(cx) else {
            return false;
        };
        if anchor.section_id != self.section().0 || self.editing_path(&anchor.path) {
            return false;
        }
        if let Some((id, found)) = self.box_checked.get()
            && id == anchor.id
        {
            return found;
        }
        // A hidden test file is not on screen either.
        let hidden = self.hide_tests && is_test_path(&anchor.path);
        let found = !hidden
            && perihelion_git::parse_patch(&self.patch)
                .into_iter()
                .any(|file| file.path == anchor.path && anchor.matches_diff(&file.hunks));
        self.box_checked.set(Some((anchor.id, found)));
        found
    }

    /// The box whose lines changed or are in another diff, so its text stays in sight.
    pub(super) fn render_detached_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let anchor = self.open_box(cx)?;
        if self.box_in_diff(cx) {
            return None;
        }
        let note = format!(
            "The lines you were commenting on are not shown as they were ({} {}). \
             Your comment is kept.",
            anchor.path, anchor.range_label
        );
        Some(
            v_flex()
                .id("review-comment-detached")
                .test_support()
                .flex_none()
                .px_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
                .child(self.new_box(cx))
                .into_any_element(),
        )
    }

    fn new_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let (cancel, add) = (cx.entity().downgrade(), cx.entity().downgrade());
        new_box(
            &self.comment_input,
            move |_, _, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    this.comment_box
                        .update(cx, |comment_box, cx| comment_box.cancel(cx));
                });
            },
            move |_, _, cx| {
                let _ = add.update(cx, |this, cx| this.submit_comment(cx));
            },
            cx,
        )
    }

    fn delete_comment(&mut self, id: u64, cx: &mut Context<Self>) {
        self.comments.update(cx, |list, cx| {
            list.retain(|comment| comment.id != id);
            cx.notify();
        });
    }

    /// The reviewed repository's name, in a project with more than one.
    fn repository_name(&self) -> Option<String> {
        if self.repositories.len() < 2 {
            return None;
        }
        self.repositories
            .iter()
            .find(|(_, path)| *path == self.worktree)
            .map(|(name, _)| name.to_string())
    }

    /// Which diff a comment was made on: its id and its name.
    fn section(&self) -> (String, String) {
        let id = match (&self.shown.scope, self.shown.turn) {
            (DiffScope::Commit { id, .. }, _) => format!("commit:{id}"),
            (_, Some(turn)) => format!("turn:{turn}"),
            (DiffScope::Uncommitted, _) => "uncommitted".to_string(),
            _ => "branch".to_string(),
        };
        let title = self.shown.scope.label();
        match self.repository_name() {
            Some(name) => (format!("{name}:{id}"), format!("{title} ({name})")),
            None => (id, title),
        }
    }

    /// `diff` with the comments of this scope under their lines.
    pub(super) fn with_comment_boxes(&self, diff: Diff, cx: &mut Context<Self>) -> Diff {
        // A comment belongs to one repository, so it is made there.
        if self.all_repositories {
            return diff;
        }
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
        if self.box_in_diff(cx)
            && let Some(anchor) = self.open_box(cx)
            && let Some(side) = anchor.side
        {
            annotations.push(DiffAnnotation::line(
                NEW_COMMENT,
                DiffLinePosition::new(anchor.path.clone(), side, anchor.last_line),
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
                                    this.comment_box
                                        .update(cx, |comment_box, cx| comment_box.cancel(cx));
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
