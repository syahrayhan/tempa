//! Comments on lines of a workspace file: click a line number in the preview, or select lines
//! in the editor and press Comment.

use super::*;
use crate::review_comment::{PendingComments, ReviewComment, new_box, saved_box};

impl FileExplorerView {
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

    /// Opens the comment box for lines `first..=last` of `rel`.
    pub(super) fn start_comment(
        &mut self,
        rel: &str,
        first: usize,
        last: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commenting = Some((rel.to_string(), first.min(last), first.max(last)));
        self.comment_input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
        cx.notify();
    }

    /// A click on a line number; with Shift it stretches the open selection to that line.
    pub(super) fn click_line(
        &mut self,
        rel: &str,
        line: usize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (first, last) = match &self.commenting {
            Some((path, first, last)) if extend && path == rel => {
                (line.min(*first), line.max(*last))
            }
            _ => (line, line),
        };
        self.start_comment(rel, first, last, window, cx);
    }

    /// Comments on the lines the editor has selected, or the cursor line.
    pub(super) fn comment_on_selection(
        &mut self,
        rel: &str,
        editor: &Entity<WorkingCopy>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = editor.read(cx).input.read(cx);
        let range = input.selected_range();
        let text = input.text();
        let first = text.offset_to_position(range.start).line as usize + 1;
        let end = text.offset_to_position(range.end);
        // A selection that stops at the start of a line does not include that line.
        let last = end.line as usize + usize::from(end.character > 0 || range.is_empty());
        self.start_comment(rel, first, last.max(first), window, cx);
    }

    pub(super) fn submit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((rel, first, last)) = &self.commenting else {
            return;
        };
        let content = match (self.editors.get(&self.key(rel)), &self.preview) {
            (Some((editor, _)), _) => editor.read(cx).input.read(cx).text().to_string(),
            (None, Some(Preview::Text { lines, .. })) => lines.join("\n"),
            _ => return,
        };
        let text = self.comment_input.read(cx).value().to_string();
        let Some(comment) = ReviewComment::on_file(rel, &content, *first, *last, &text) else {
            return;
        };
        self.commenting = None;
        self.comment_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.comments.update(cx, |list, cx| {
            list.push(comment);
            cx.notify();
        });
        cx.notify();
    }

    /// The saved comments on `rel` that end on `line`, or all of them when `line` is `None`,
    /// then the open box if it belongs there.
    pub(super) fn comment_boxes(
        &self,
        rel: &str,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let section = format!("file:{rel}");
        let saved: Vec<ReviewComment> = self
            .comments
            .read(cx)
            .iter()
            .filter(|comment| {
                comment.section_id == section && line.is_none_or(|line| comment.last_line == line)
            })
            .cloned()
            .collect();
        let mut boxes: Vec<AnyElement> = saved
            .iter()
            .map(|comment| {
                let id = comment.id;
                saved_box(
                    comment,
                    cx.listener(move |this, _, _, cx| {
                        this.comments.update(cx, |list, cx| {
                            list.retain(|comment| comment.id != id);
                            cx.notify();
                        });
                    }),
                    cx,
                )
            })
            .collect();
        let open = self
            .commenting
            .as_ref()
            .is_some_and(|(path, _, last)| path == rel && line.is_none_or(|line| *last == line));
        if open {
            boxes.push(new_box(
                &self.comment_input,
                cx.listener(|this, _, _, cx| {
                    this.commenting = None;
                    cx.notify();
                }),
                cx.listener(|this, _, window, cx| this.submit_comment(window, cx)),
                cx,
            ));
        }
        boxes
    }
}
