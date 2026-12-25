//! Comments on lines of a workspace file: click a line number in the preview, or select lines
//! in the editor and press Comment.

use super::*;
use crate::review_comment::{CommentBox, PendingComments, ReviewComment, new_box, saved_box};
use gpui_kit::App;

impl FileExplorerView {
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
        cx.notify();
    }

    /// The text of `rel` as shown: the editor's, or else the preview's.
    pub(super) fn shown_content(&self, rel: &str, cx: &App) -> Option<String> {
        if let Some((editor, _)) = self.editors.get(&self.key(rel)) {
            return Some(editor.read(cx).input.read(cx).text().to_string());
        }
        if let Some(lines) = self.whole_lines(rel) {
            let lines: Vec<&str> = lines.iter().map(SharedString::as_ref).collect();
            return Some(lines.join("\n"));
        }
        match &self.preview {
            Some(Preview::Text { lines, .. }) if self.selected.as_deref() == Some(rel) => {
                Some(lines.join("\n"))
            }
            _ => None,
        }
    }

    /// Opens the comment box for lines `first..=last` of `rel`, quoting them as they are now.
    pub(super) fn start_comment(
        &mut self,
        rel: &str,
        first: usize,
        last: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = self.shown_content(rel, cx) else {
            return;
        };
        let anchor = ReviewComment::file_anchor(rel, &content, first.min(last), first.max(last));
        self.comment_box
            .update(cx, |comment_box, cx| comment_box.open(anchor, window, cx));
        cx.notify();
    }

    /// The open box, when it was opened on a file.
    pub(super) fn open_box<'a>(&self, cx: &'a App) -> Option<&'a ReviewComment> {
        let anchor = self.comment_box.read(cx).anchor.as_ref()?;
        anchor.side.is_none().then_some(anchor)
    }

    /// Whether the open box's file is on screen with its lines as they were.
    fn box_in_view(&self, cx: &App) -> bool {
        self.open_box(cx).is_some_and(|anchor| {
            self.selected.as_ref() == Some(&anchor.path)
                && self
                    .shown_content(&anchor.path, cx)
                    .is_some_and(|content| anchor.matches_file(&content))
        })
    }

    /// The box whose file or lines are not shown, so its text stays in sight.
    pub(super) fn render_detached_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let anchor = self.open_box(cx)?;
        if self.box_in_view(cx) {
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
        new_box(
            &self.comment_input,
            cx.listener(|this, _, _, cx| {
                this.comment_box
                    .update(cx, |comment_box, cx| comment_box.cancel(cx));
            }),
            cx.listener(|this, _, window, cx| this.submit_comment(window, cx)),
            cx,
        )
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
        let (first, last) = match self.open_box(cx) {
            Some(anchor) if extend && anchor.path == rel => (
                line.min(anchor.start_index + 1),
                line.max(anchor.end_index + 1),
            ),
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

    pub(super) fn submit_comment(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.comment_box
            .update(cx, |comment_box, cx| comment_box.submit(cx));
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
        // The cheap check first: this runs once per previewed line.
        let open = self.open_box(cx).is_some_and(|anchor| {
            anchor.path == rel && line.is_none_or(|line| anchor.last_line == line)
        }) && self.box_in_view(cx);
        if open {
            boxes.push(self.new_box(cx));
        }
        boxes
    }
}
