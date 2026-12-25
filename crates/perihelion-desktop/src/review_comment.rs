//! A comment on selected lines of a diff or a file. It waits as a chip in the composer and
//! travels to the agent as a `<review_comment>` block.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::diff::{DiffLineRange, DiffSide};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Styled as _, Subscription, Window, div,
};
use perihelion_git::{DiffLineKind, Hunk};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::motion::Button;

/// The comments of the open chat's unsent message, shared by the composer, the review pane and
/// the file viewer.
pub(crate) type PendingComments = Entity<Vec<ReviewComment>>;

/// What every comment placeholder says.
pub(crate) const PLACEHOLDER: &str = "Add a comment\u{2026}";

/// The box a comment is being typed in. It belongs to the chat, not to the view that
/// shows it, so switching views or chats never loses or moves the text.
pub(crate) struct CommentBox {
    /// The lines the box was opened on, as they read then; `None` while it is closed.
    pub anchor: Option<ReviewComment>,
    pub input: Entity<InputState>,
    comments: PendingComments,
    _subscription: Subscription,
}

impl CommentBox {
    pub(crate) fn new(
        comments: PendingComments,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(PLACEHOLDER));
        cx.new(|cx| Self {
            anchor: None,
            _subscription: cx.subscribe(&input, |this: &mut Self, _, event: &InputEvent, cx| {
                match event {
                    InputEvent::PressEnter { .. } => this.submit(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }
            }),
            input,
            comments,
        })
    }

    /// Opens the box on `anchor`. Text already typed in an open box moves with it.
    pub(crate) fn open(
        &mut self,
        anchor: ReviewComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reopened = self.anchor.is_none();
        self.anchor = Some(anchor);
        self.input.update(cx, |state, cx| {
            if reopened {
                state.set_value("", window, cx);
            }
            state.focus(window, cx);
        });
        cx.notify();
    }

    /// Adds the comment, quoting the lines as they read when the box opened.
    pub(crate) fn submit(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let Some(comment) = self
            .anchor
            .clone()
            .and_then(|anchor| anchor.with_text(&text))
        else {
            return;
        };
        self.anchor = None;
        self.comments.update(cx, |list, cx| {
            list.push(comment);
            cx.notify();
        });
        cx.notify();
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.anchor = None;
        cx.notify();
    }

    /// The open box with what is typed in it, to keep with the chat's draft.
    pub(crate) fn draft(&self, cx: &App) -> Option<ReviewComment> {
        let mut draft = self.anchor.clone()?;
        draft.text = self.input.read(cx).value().to_string();
        (!draft.text.is_empty()).then_some(draft)
    }

    /// Shows another chat's box, or none.
    pub(crate) fn set_draft(
        &mut self,
        draft: Option<ReviewComment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = draft.as_ref().map(|d| d.text.clone()).unwrap_or_default();
        self.input
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.anchor = draft;
        cx.notify();
    }
}

/// `DiffSide` has no serde support: `true` is the new side.
fn save_side<S: Serializer>(side: &Option<DiffSide>, serializer: S) -> Result<S::Ok, S::Error> {
    side.map(|side| side == DiffSide::Modified)
        .serialize(serializer)
}

fn load_side<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<DiffSide>, D::Error> {
    Ok(Option::<bool>::deserialize(deserializer)?.map(|modified| {
        if modified {
            DiffSide::Modified
        } else {
            DiffSide::Original
        }
    }))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReviewComment {
    /// Unique within this run, so a restored comment gets a new one.
    #[serde(skip, default = "next_id")]
    pub id: u64,
    /// Where the lines were read, for example `commit:<sha>` or `file:<path>`.
    pub section_id: String,
    pub section_title: String,
    /// The repository's name in a project that has more than one.
    pub repository: Option<String>,
    /// Repository-relative path.
    pub path: String,
    /// The side and number of the last selected line, under which the comment shows. A comment
    /// on a file has no side.
    #[serde(serialize_with = "save_side", deserialize_with = "load_side")]
    pub side: Option<DiffSide>,
    pub last_line: usize,
    /// Zero-based, within the file's diff rows or the file's lines.
    pub start_index: usize,
    pub end_index: usize,
    pub range_label: String,
    pub fence_language: String,
    pub quote: String,
    pub text: String,
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl ReviewComment {
    /// A comment on lines `first..=last` (one-based) of a file's text.
    #[cfg(test)]
    pub(crate) fn on_file(
        path: &str,
        content: &str,
        first: usize,
        last: usize,
        text: &str,
    ) -> Option<Self> {
        Self::file_anchor(path, content, first, last).with_text(text)
    }

    /// The comment on those lines before anything is typed.
    pub(crate) fn file_anchor(path: &str, content: &str, first: usize, last: usize) -> Self {
        let lines: Vec<&str> = content.split('\n').collect();
        let first = first.clamp(1, lines.len());
        let last = last.clamp(first, lines.len());
        let name = Path::new(path)
            .file_name()
            .map_or(path.into(), |name| name.to_string_lossy());
        let fence_language = match name.rsplit_once('.') {
            Some(("", dotfile)) => dotfile.to_string(),
            Some((_, extension)) if !extension.is_empty() => extension.to_string(),
            _ => "text".to_string(),
        };
        Self {
            id: next_id(),
            section_id: format!("file:{path}"),
            section_title: "File comment".to_string(),
            repository: None,
            path: path.to_string(),
            side: None,
            last_line: last,
            start_index: first - 1,
            end_index: last - 1,
            range_label: if first == last {
                format!("L{first}")
            } else {
                format!("L{first} to L{last}")
            },
            fence_language,
            quote: file_quote(&lines[first - 1..last]),
            text: String::new(),
        }
    }

    /// The finished comment, or `None` when nothing was typed.
    pub(crate) fn with_text(mut self, text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        self.text = text.to_string();
        Some(self)
    }

    /// Whether `content` still has the quoted lines where the comment was made.
    pub(crate) fn matches_file(&self, content: &str) -> bool {
        let lines: Vec<&str> = content.split('\n').collect();
        lines
            .get(self.start_index..=self.end_index)
            .is_some_and(|lines| file_quote(lines) == self.quote)
    }

    /// [`Self::matches_file`] for a comment on a diff.
    pub(crate) fn matches_diff(&self, hunks: &[Hunk]) -> bool {
        diff_rows(hunks)
            .get(self.start_index..=self.end_index)
            .is_some_and(|rows| excerpt(rows) == self.quote)
    }

    /// A comment on the diff lines of `range`, quoting them from the file's `hunks`. `None`
    /// when the range is not in the diff or the text is blank.
    #[cfg(test)]
    pub(crate) fn on_diff(
        section_id: String,
        section_title: String,
        hunks: &[Hunk],
        range: &DiffLineRange,
        text: &str,
    ) -> Option<Self> {
        Self::diff_anchor(section_id, section_title, hunks, range)?.with_text(text)
    }

    /// The comment on those rows before anything is typed.
    pub(crate) fn diff_anchor(
        section_id: String,
        section_title: String,
        hunks: &[Hunk],
        range: &DiffLineRange,
    ) -> Option<Self> {
        let rows = diff_rows(hunks);
        let find = |side: DiffSide, line: usize| {
            rows.iter().position(|row| match side {
                DiffSide::Original => row.old == Some(line),
                DiffSide::Modified => row.new == Some(line),
            })
        };
        let from = find(range.side(), range.start())?;
        let to = find(range.end_side(), range.end())?;
        let (start_index, end_index) = (from.min(to), from.max(to));
        let selected = &rows[start_index..=end_index];
        let (side, last_line) = if from <= to {
            (range.end_side(), range.end())
        } else {
            (range.side(), range.start())
        };
        Some(Self {
            id: next_id(),
            section_id,
            section_title,
            repository: None,
            path: range.path().to_string(),
            side: Some(side),
            last_line,
            start_index,
            end_index,
            range_label: range_label(selected),
            fence_language: "diff".to_string(),
            quote: excerpt(selected),
            text: String::new(),
        })
    }

    /// The composer chip: the file name and the lines.
    pub(crate) fn chip_label(&self) -> String {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        format!("{name} {}", self.range_label)
    }

    /// The quoted lines as a fenced block, longer than any fence inside it.
    pub(crate) fn fenced_quote(&self) -> String {
        let longest = self
            .quote
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or(0);
        let fence = "`".repeat(3.max(longest + 1));
        format!("{fence}{}\n{}\n{fence}", self.fence_language, self.quote)
    }

    fn block(&self) -> String {
        let repository = self
            .repository
            .as_ref()
            .map(|name| format!(" repository=\"{}\"", attribute(name)))
            .unwrap_or_default();
        format!(
            "<review_comment sectionId=\"{}\" sectionTitle=\"{}\"{repository} filePath=\"{}\" \
             startIndex=\"{}\" endIndex=\"{}\" rangeLabel=\"{}\">\n{}\n{}\n</review_comment>",
            attribute(&self.section_id),
            attribute(&self.section_title),
            attribute(&self.path),
            self.start_index,
            self.end_index,
            attribute(&self.range_label),
            self.text,
            self.fenced_quote(),
        )
    }

    /// Reads what [`Self::block`] wrote, and nothing else. The side of a diff comment is not in
    /// it, so the diff does not show the comment again.
    fn from_block(block: &str) -> Option<Self> {
        let inner = block
            .strip_prefix("<review_comment ")?
            .strip_suffix("\n</review_comment>")?;
        let (head, body) = inner.split_once(">\n")?;
        let value = |name: &str| {
            let (_, value) = head.split_once(&format!("{name}=\""))?;
            Some(plain(value.split_once('"')?.0))
        };
        let fence = &body[body.trim_end_matches('`').len()..];
        let excerpt = body.strip_suffix(fence)?.strip_suffix('\n')?;
        let (text, quoted) = excerpt.rsplit_once(&format!("\n{fence}"))?;
        let (fence_language, quote) = quoted.split_once('\n')?;
        let end_index = value("endIndex")?.parse().ok()?;
        let comment = Self {
            id: next_id(),
            section_id: value("sectionId")?,
            section_title: value("sectionTitle")?,
            repository: value("repository"),
            path: value("filePath")?,
            side: None,
            last_line: end_index + 1,
            start_index: value("startIndex")?.parse().ok()?,
            end_index,
            range_label: value("rangeLabel")?,
            fence_language: fence_language.to_string(),
            quote: quote.to_string(),
            text: text.to_string(),
        };
        (comment.block() == block).then_some(comment)
    }
}

const OPENING: &str = "<review_comment ";
const CLOSING: &str = "</review_comment>";

fn file_quote(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| line.trim_end_matches('\r'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `prompt` followed by one block per comment, so they all go in one message.
pub(crate) fn with_comments(prompt: String, comments: &[ReviewComment]) -> String {
    if comments.is_empty() {
        return prompt;
    }
    let blocks = comments
        .iter()
        .map(ReviewComment::block)
        .collect::<Vec<_>>()
        .join("\n\n");
    // Only its end: a message of nothing but references starts with their divider.
    match prompt.trim_end() {
        "" => blocks,
        prompt => format!("{prompt}\n\n{blocks}"),
    }
}

/// Takes a sent message apart again: what was typed, and the comments [`with_comments`] put
/// behind it. A message that also holds such lines inside a comment stays text: where its
/// comments end would be a guess.
pub(crate) fn split_comments(message: &str) -> (&str, Vec<ReviewComment>) {
    // shortcut: this runs on every frame, so a longer message stays text. Keep the comments
    // with the message when that gets in the way.
    const LONGEST: usize = 256 * 1024;
    let text = (message, Vec::new());
    if message.len() > LONGEST || !message.ends_with(CLOSING) {
        return text;
    }
    // Every line that starts (true) or ends (false) a block, wherever it stands.
    let mut next = 0;
    let lines: Vec<(usize, bool)> = message
        .split_inclusive('\n')
        .filter_map(|line| {
            let at = next;
            next += line.len();
            let line = line.trim_end_matches(['\r', '\n']);
            let starts = line.starts_with(OPENING)
                && line.ends_with("\">")
                && line.contains(" rangeLabel=\"");
            (starts || line == CLOSING).then_some((at, starts))
        })
        .collect();
    let mut rest = lines.as_slice();
    let mut prompt = message;
    let mut comments = Vec::new();
    while let [before @ .., (from, true), (to, false)] = rest
        && to + CLOSING.len() == prompt.len()
    {
        let apart = *from == 0 || prompt[..*from].ends_with("\n\n");
        let Some(comment) = ReviewComment::from_block(&prompt[*from..]).filter(|_| apart) else {
            return text;
        };
        comments.push(comment);
        prompt = prompt[..*from].trim_end();
        rest = before;
    }
    // What is left was typed, whole blocks at most.
    if !rest
        .chunks(2)
        .all(|two| matches!(two, [(_, true), (_, false)]))
    {
        return text;
    }
    comments.reverse();
    (prompt, comments)
}

/// Undoes [`attribute`].
fn plain(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

struct Row<'a> {
    hunk: usize,
    kind: DiffLineKind,
    old: Option<usize>,
    new: Option<usize>,
    /// The number this row has, or the next one, on each side.
    old_at: usize,
    new_at: usize,
    text: &'a str,
}

fn diff_rows(hunks: &[Hunk]) -> Vec<Row<'_>> {
    let mut rows = Vec::new();
    for (index, hunk) in hunks.iter().enumerate() {
        // An empty side names the line before the change.
        let mut old_at = hunk.old_start as usize + usize::from(hunk.old_lines == 0);
        let mut new_at = hunk.new_start as usize + usize::from(hunk.new_lines == 0);
        for line in &hunk.lines {
            let in_old = line.kind != DiffLineKind::Add;
            let in_new = line.kind != DiffLineKind::Remove;
            rows.push(Row {
                hunk: index,
                kind: line.kind,
                old: in_old.then_some(old_at),
                new: in_new.then_some(new_at),
                old_at,
                new_at,
                text: &line.text,
            });
            old_at += usize::from(in_old);
            new_at += usize::from(in_new);
        }
    }
    rows
}

fn marker(kind: DiffLineKind) -> &'static str {
    match kind {
        DiffLineKind::Add => "+",
        DiffLineKind::Remove => "-",
        DiffLineKind::Context => " ",
    }
}

/// The selected rows as a unified diff, with a header per hunk so line numbers survive.
fn excerpt(rows: &[Row]) -> String {
    let mut out = Vec::new();
    for run in rows.chunk_by(|a, b| a.hunk == b.hunk) {
        let range = |at: usize, count: usize| {
            format!(
                "{},{count}",
                if count == 0 { at.saturating_sub(1) } else { at }
            )
        };
        out.push(format!(
            "@@ -{} +{} @@",
            range(
                run[0].old_at,
                run.iter().filter(|r| r.old.is_some()).count()
            ),
            range(
                run[0].new_at,
                run.iter().filter(|r| r.new.is_some()).count()
            ),
        ));
        out.extend(
            run.iter()
                .map(|row| format!("{}{}", marker(row.kind), row.text)),
        );
    }
    out.join("\n")
}

fn range_label(rows: &[Row]) -> String {
    let number = |row: &Row| row.new.or(row.old);
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return "line".to_string();
    };
    match (number(first), number(last)) {
        (Some(a), Some(b)) if a <= b => {
            let sign = if rows.iter().all(|row| row.kind == first.kind) {
                marker(first.kind).trim()
            } else {
                ""
            };
            if a == b {
                format!("{sign}{a}")
            } else {
                format!("{sign}{a} to {sign}{b}")
            }
        }
        _ if rows.len() == 1 => "line".to_string(),
        _ => format!("{} lines", rows.len()),
    }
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

pub(crate) fn saved_box(
    comment: &ReviewComment,
    delete: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let id = comment.id;
    comment_card(cx)
        .items_start()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(format!("{}: {}", comment.range_label, comment.text)),
        )
        .child(
            Button::new(("review-comment-delete", id as usize))
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label("Delete comment")
                .tooltip("Delete comment")
                .on_click(delete),
        )
        .into_any_element()
}

/// The box a comment is typed in.
pub(crate) fn new_box(
    input: &Entity<InputState>,
    cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    add: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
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
                .on_click(cancel),
        )
        .child(
            Button::new("review-comment-add")
                .primary()
                .small()
                .label("Comment")
                .on_click(add),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunks() -> Vec<Hunk> {
        perihelion_git::parse_patch(
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
             @@ -1,3 +1,4 @@\n one\n-two\n+2\n+```\n three\n",
        )
        .remove(0)
        .hunks
    }

    #[test]
    fn a_diff_comment_quotes_the_selected_rows() {
        let range = DiffLineRange::new("src/a.rs", DiffSide::Original, 2, 3)
            .with_end_side(DiffSide::Modified);
        let comment = ReviewComment::on_diff(
            "uncommitted".into(),
            "Uncommitted".into(),
            &hunks(),
            &range,
            "  why \"2\"?  ",
        )
        .unwrap();
        assert_eq!(comment.range_label, "2 to 3");
        assert_eq!(comment.chip_label(), "a.rs 2 to 3");
        assert_eq!(
            with_comments("Look".into(), &[comment]),
            "Look\n\n<review_comment sectionId=\"uncommitted\" sectionTitle=\"Uncommitted\" \
             filePath=\"src/a.rs\" startIndex=\"1\" endIndex=\"3\" rangeLabel=\"2 to 3\">\n\
             why \"2\"?\n````diff\n@@ -2,1 +2,2 @@\n-two\n+2\n+```\n````\n</review_comment>"
        );
    }

    #[test]
    fn a_sent_message_gives_its_comments_back() {
        let tricky = ReviewComment::on_file(
            "src/a & \"b\".md",
            "```\n\n<review_comment sectionId=\"x\">\n````\nend",
            1,
            5,
            "One\n\n```\nfence\n```\n\n<review_comment sectionId=\"mine\">",
        )
        .unwrap();
        let mut other = ReviewComment::on_file("b.rs", "one\ntwo", 2, 2, "Rename").unwrap();
        other.repository = Some("web".into());
        let sent = with_comments("Look\n\nhere".into(), &[tricky.clone(), other.clone()]);
        let (prompt, comments) = split_comments(&sent);
        assert_eq!(prompt, "Look\n\nhere");
        assert_eq!(comments.len(), 2);
        for (back, was) in comments.iter().zip([tricky, other]) {
            let same = ReviewComment { id: back.id, ..was };
            assert_eq!(*back, same);
        }
        assert_eq!(
            split_comments(&with_comments(String::new(), &comments)).0,
            ""
        );

        // Words behind a pasted block: only the comment that was added is one.
        let pasted = with_comments("Look".into(), &comments[1..]);
        let sent = with_comments(format!("{pasted}\n\nThis one"), &comments[1..]);
        let (prompt, back) = split_comments(&sent);
        assert_eq!((prompt, back.len()), (&*format!("{pasted}\n\nThis one"), 1));

        // Lines of blocks inside a comment or a cut-off block: it stays text.
        let opening = pasted.lines().nth(2).unwrap();
        assert!(opening.starts_with(OPENING));
        let on = |path: &str, quote: &str, text: &str| {
            ReviewComment::on_file(path, quote, 1, 1, text).unwrap()
        };
        let (closes, opens) = (on("a.md", CLOSING, "a"), on("z.md", opening, "z"));
        let (says, plain) = (on("t.md", "q", &format!("t\n{opening}\nt")), &comments[1]);
        let whole = on("b.md", "quote", &pasted);
        let cut = format!("Look\n\n{opening}\nInner");
        for (prompt, list) in [
            ("Look", vec![&closes, plain]),
            ("Look", vec![plain, &closes]),
            ("Look", vec![&opens, plain]),
            ("Look", vec![&closes, &opens]),
            ("Look", vec![&opens, &closes]),
            ("Look", vec![&closes, plain, &opens]),
            ("Look", vec![&closes, &says]),
            ("Look", vec![&says, &closes]),
            ("Look", vec![&whole]),
            (cut.as_str(), vec![plain]),
            (cut.as_str(), vec![&closes]),
        ] {
            let list: Vec<_> = list.into_iter().cloned().collect();
            let sent = with_comments(prompt.into(), &list);
            assert_eq!(split_comments(&sent), (sent.as_str(), Vec::new()), "{sent}");
        }

        // Not what Perihelion writes: it stays text.
        let one = with_comments("Look".into(), &comments[1..]);
        for text in [
            "plain",
            "</review_comment>",
            "a <review_comment sectionId=\"x\">\nb\n</review_comment>",
            &one.replace("endIndex=\"1\"", "endIndex=\"one\""),
        ] {
            assert_eq!(split_comments(text), (text, Vec::new()));
        }
    }

    #[test]
    fn added_lines_are_marked_and_a_backwards_selection_is_put_in_order() {
        let range = DiffLineRange::new("src/a.rs", DiffSide::Modified, 3, 2);
        let comment =
            ReviewComment::on_diff("s".into(), "S".into(), &hunks(), &range, "x").unwrap();
        assert_eq!(comment.range_label, "+2 to +3");
        assert_eq!(
            (comment.side, comment.last_line),
            (Some(DiffSide::Modified), 3)
        );
        let outside = DiffLineRange::new("src/a.rs", DiffSide::Modified, 99, 99);
        assert!(ReviewComment::on_diff("s".into(), "S".into(), &hunks(), &outside, "x").is_none());
    }

    #[test]
    fn a_file_comment_quotes_its_lines() {
        let comment = ReviewComment::on_file("dir/.env", "a\r\nb\r\nc", 2, 9, "hi").unwrap();
        assert_eq!(comment.range_label, "L2 to L3");
        assert_eq!(comment.fence_language, "env");
        assert_eq!(comment.quote, "b\nc");
        assert_eq!(with_comments(String::new(), &[comment]).lines().count(), 7);
        assert!(ReviewComment::on_file("a.rs", "a", 1, 1, "  ").is_none());
    }
}
