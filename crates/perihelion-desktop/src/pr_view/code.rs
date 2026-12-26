//! The Code tab: the diff of the pull request or of one commit, with its conversations, the line
//! comments that wait for the review and the box a new one is typed in. The diff itself is the
//! kit's, as in the Diff tab.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
    button::ButtonVariants as _,
    diff::{
        Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
        DiffState,
    },
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use perihelion_engine::chat_lines_prompt;
use perihelion_git::{
    ChangeKind, DraftComment, FileChange, OmittedPatch, PrDetail, PrDiff, PrThread,
    changes_from_patch, is_test_path, line_draft, parse_patch, split_patch_sections,
    without_whitespace_changes,
};

use super::comments::Conversation;
use super::{DetailTab, Load, PrView, error_text};
use crate::motion::Button;
use crate::review_comment::{ReviewComment, with_comments};
use crate::theme;

/// A file with more changed lines than this waits behind "Load diff".
const LARGE_FILE: u32 = 5_000;
/// Below this width the layout, whitespace and wrap buttons move into "Diff options".
const WIDE_TOOLBAR: f32 = 512.;
/// How tall a row of the file tree is, and how many show before it scrolls.
const TREE_ROW: f32 = 28.;
const TREE_ROWS: usize = 7;

/// A diff ready to draw, made off the UI thread.
#[derive(Default)]
pub(super) struct Prepared {
    /// Every file, with its true counts.
    pub(super) files: Vec<FileChange>,
    /// The patch of each file by path, as the host sent it.
    pub(super) sections: HashMap<String, String>,
    /// What a viewed mark of a file is checked against.
    marks: HashMap<String, u64>,
    /// What the diff draws: no hunks for a held file, none of a hidden test file.
    shown: Vec<DiffFile>,
    error: Option<String>,
}

/// Parses `patch`. Blocking.
pub(super) fn prepare(
    patch: &str,
    hide_whitespace: bool,
    hide_tests: bool,
    loaded: &HashSet<String>,
) -> Prepared {
    let mut prepared = Prepared {
        files: changes_from_patch(patch),
        ..Prepared::default()
    };
    let mut shown = String::new();
    let quiet = hide_whitespace.then(|| without_whitespace_changes(patch));
    let quiet_sections = quiet.as_deref().map(split_patch_sections);
    for (ix, section) in split_patch_sections(patch).into_iter().enumerate() {
        let Some(file) = prepared.files.get(ix) else {
            break;
        };
        let mut hasher = DefaultHasher::new();
        section.hash(&mut hasher);
        prepared.marks.insert(file.path.clone(), hasher.finish());
        if !(hide_tests && is_test_path(&file.path)) {
            let drawn = quiet_sections
                .as_ref()
                .and_then(|quiet| quiet.get(ix))
                .unwrap_or(&section);
            if held(file, loaded) {
                // Its header only, so that nothing big is highlighted unasked.
                let end = drawn.find("\n@@").map_or(drawn.len(), |at| at + 1);
                shown.push_str(&drawn[..end]);
            } else {
                shown.push_str(drawn);
            }
        }
        prepared.sections.insert(file.path.clone(), section);
    }
    if !shown.is_empty() {
        match DiffFile::parse(&shown) {
            Ok(files) => prepared.shown = files,
            Err(error) => prepared.error = Some(format!("Invalid diff: {error}")),
        }
    }
    prepared
}

impl Prepared {
    /// Gives the files that came without their lines the counts the host has for them.
    fn count_omitted(mut self, omitted: &[OmittedPatch]) -> Self {
        for left in omitted {
            if let Some(file) = self.files.iter_mut().find(|file| file.path == left.path) {
                (file.additions, file.deletions) = (left.additions, left.deletions);
            }
        }
        self
    }
}

fn held(file: &FileChange, loaded: &HashSet<String>) -> bool {
    file.additions.saturating_add(file.deletions) > LARGE_FILE && !loaded.contains(&file.path)
}

/// Whether the host refused the diff for its size.
fn too_large(error: &str) -> bool {
    error.contains("too_large") || error.contains("exceeded the maximum")
}

/// What the diff on screen was read for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Wanted {
    number: u64,
    /// The head the reader has seen, or the picked commit.
    pub(super) sha: String,
    commit: bool,
}

#[cfg(test)]
pub(super) fn wanted(number: u64, sha: &str, commit: bool) -> Wanted {
    Wanted {
        number,
        sha: sha.to_string(),
        commit,
    }
}

/// The state of the Code tab of one pull request.
pub(super) struct Code {
    pub(super) diff: Entity<DiffState>,
    /// The commit picked in the scope menu; `None` is all commits.
    pub(super) commit: Option<String>,
    pub(super) asked: Option<Wanted>,
    pub(super) load: Load<Arc<PrDiff>>,
    pub(super) shown: Arc<Prepared>,
    hide_whitespace: bool,
    wrap: bool,
    hide_tests: bool,
    tree: bool,
    off_diff_open: bool,
    loaded: HashSet<String>,
    open: Option<String>,
    pub(super) revision: u64,
    tree_scroll: UniformListScrollHandle,
    task: Task<()>,
}

impl Code {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            diff: cx.new(|cx| DiffState::new([], cx).with_mode(DiffMode::Unified)),
            commit: None,
            asked: None,
            load: Load::Loading,
            shown: Arc::default(),
            hide_whitespace: false,
            wrap: false,
            hide_tests: false,
            tree: false,
            off_diff_open: false,
            loaded: HashSet::new(),
            open: None,
            revision: 0,
            tree_scroll: UniformListScrollHandle::new(),
            task: Task::ready(()),
        }
    }

    #[cfg(test)]
    pub(super) fn press_hide_tests(&mut self) {
        self.hide_tests = !self.hide_tests;
    }

    /// Forgets the diff, for another pull request. The layout choices stay.
    pub(super) fn reset(&mut self) {
        self.commit = None;
        self.asked = None;
        self.load = Load::Loading;
        self.shown = Arc::default();
        self.off_diff_open = false;
        self.loaded.clear();
        self.open = None;
        self.revision += 1;
    }
}

/// The box a line comment is typed in. It stays until added, cancelled or the app quits.
pub(super) struct LineBox {
    /// The commit its lines were read on.
    head: String,
    /// They were read on the diff of that one commit, not of the whole change.
    on_commit: bool,
    /// Where it goes, without its text.
    pub(super) draft: DraftComment,
    /// The same lines quoted for the agent.
    quote: ReviewComment,
    pub(super) input: Entity<TextareaState>,
    _subscription: Subscription,
}

/// A thing drawn under a line.
#[derive(Clone)]
enum Note {
    Thread(PrThread),
    Draft(DraftComment),
    Box,
}

fn side(old: bool) -> DiffSide {
    if old {
        DiffSide::Original
    } else {
        DiffSide::Modified
    }
}

fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

impl PrView {
    /// Reads the diff the Code tab should show, once.
    pub(super) fn ensure_diff(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let tab = self.reading.tab;
        if !matches!(tab, DetailTab::Code | DetailTab::Guide) {
            return;
        }
        // A guide is a tour of the whole change, whatever commit the Code tab shows.
        let commit = (tab == DetailTab::Code)
            .then(|| self.code.commit.clone())
            .flatten();
        let wanted = Wanted {
            number: detail.info.number,
            commit: commit.is_some(),
            sha: commit.unwrap_or_else(|| self.head(detail)),
        };
        if self.code.asked.as_ref() == Some(&wanted) {
            return;
        }
        let repository = detail.repository.clone();
        self.code.asked = Some(wanted.clone());
        self.code.load = Load::Loading;
        self.code.loaded.clear();
        self.code.revision += 1;
        let revision = self.code.revision;
        let dir = self.worktree.clone();
        let (hide_whitespace, hide_tests) = (self.code.hide_whitespace, self.code.hide_tests);
        self.code.task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let commit = wanted.commit.then_some(wanted.sha.as_str());
                    perihelion_git::pr_diff(&dir, &repository, wanted.number, commit)
                        .map(|diff| {
                            let prepared =
                                prepare(&diff.patch, hide_whitespace, hide_tests, &HashSet::new())
                                    .count_omitted(&diff.omitted);
                            (diff, prepared)
                        })
                        .map_err(error_text)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.code.revision == revision {
                    this.diff_landed((hide_whitespace, hide_tests), result, cx);
                }
            });
        });
    }

    /// Takes a diff that was read and prepared with these choices of "Hide whitespace" and
    /// "Hide test files".
    pub(super) fn diff_landed(
        &mut self,
        prepared_with: (bool, bool),
        result: Result<(PrDiff, Prepared), String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((diff, prepared)) => {
                self.code.load = Load::Ready(Arc::new(diff));
                self.install_diff(prepared, cx);
                // One of them was pressed while the diff was on its way.
                if prepared_with != (self.code.hide_whitespace, self.code.hide_tests) {
                    self.redraw_diff(cx);
                }
            }
            Err(error) => self.code.load = Load::Failed(error.into()),
        }
        cx.notify();
    }

    /// Puts a parsed diff on screen with one file open.
    pub(super) fn install_diff(&mut self, mut prepared: Prepared, cx: &mut Context<Self>) {
        let files = std::mem::take(&mut prepared.shown);
        let open = self
            .code
            .open
            .clone()
            .filter(|path| files.iter().any(|f| f.path().as_ref() == path))
            .or_else(|| {
                prepared
                    .files
                    .iter()
                    .find(|file| !held(file, &self.code.loaded))
                    .map(|file| file.path.clone())
            });
        self.code.diff.update(cx, |state, cx| {
            state.set_files(files, cx);
            state.set_all_files_collapsed(true, cx);
            if let Some(path) = &open {
                state.set_file_collapsed(path, false, cx);
            }
        });
        self.code.open = open;
        self.code.shown = Arc::new(prepared);
        cx.notify();
    }

    /// Parses the diff again after a choice that changes what it draws.
    fn redraw_diff(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(diff) = &self.code.load else {
            return;
        };
        let diff = diff.clone();
        self.code.revision += 1;
        let revision = self.code.revision;
        let (hide_whitespace, hide_tests) = (self.code.hide_whitespace, self.code.hide_tests);
        let loaded = self.code.loaded.clone();
        self.code.task = cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_spawn(async move {
                    prepare(&diff.patch, hide_whitespace, hide_tests, &loaded)
                        .count_omitted(&diff.omitted)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.code.revision == revision {
                    this.install_diff(prepared, cx);
                }
            });
        });
        cx.notify();
    }

    /// Shows the changes of one commit, or of all of them.
    pub(super) fn show_commit(&mut self, commit: Option<String>, cx: &mut Context<Self>) {
        self.reading.tab = DetailTab::Code;
        self.code.commit = commit;
        cx.notify();
    }

    /// Opens `path` and closes the others, now or when the diff lands.
    pub(super) fn reveal_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.code.open = Some(path.to_string());
        self.code.diff.update(cx, |state, cx| {
            state.set_all_files_collapsed(true, cx);
            state.set_file_collapsed(path, false, cx);
        });
    }

    /// Opens `path` and closes the other files, or closes it when it is open.
    fn toggle_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let open = self.code.diff.read(cx).is_file_collapsed(path);
        self.code.diff.update(cx, |state, cx| {
            if open {
                state.set_all_files_collapsed(true, cx);
            }
            state.set_file_collapsed(path, !open, cx);
        });
        self.code.open = open.then(|| path.to_string());
        cx.notify();
    }

    fn all_collapsed(&self, cx: &App) -> bool {
        let state = self.code.diff.read(cx);
        state
            .files()
            .iter()
            .all(|file| state.is_file_collapsed(file.path()))
    }

    fn is_viewed(&self, number: u64, path: &str, cx: &App) -> bool {
        self.shared.get(&number).is_some_and(|(shared, _)| {
            let mark = self.code.shown.marks.get(path);
            mark.is_some() && shared.read(cx).viewed.get(path) == mark
        })
    }

    /// Marked viewed, but its diff reads differently since.
    pub(super) fn changed_since_viewed(&self, number: u64, path: &str, cx: &App) -> bool {
        self.shared.get(&number).is_some_and(|(shared, _)| {
            let mark = self.code.shown.marks.get(path);
            let seen = shared.read(cx).viewed.get(path);
            mark.is_some() && seen.is_some() && seen != mark
        })
    }

    pub(super) fn toggle_viewed(&mut self, path: &str, cx: &mut Context<Self>) {
        let (Some(number), Some(mark)) = (self.shown_number(), self.code.shown.marks.get(path))
        else {
            return;
        };
        let mark = *mark;
        let viewed = self.is_viewed(number, path, cx);
        if let Some((shared, _)) = self.shared.get(&number) {
            shared.update(cx, |shared, cx| {
                if viewed {
                    shared.viewed.remove(path);
                } else {
                    shared.viewed.insert(path.to_string(), mark);
                }
                cx.notify();
            });
        }
        // A file marked viewed is done with.
        if !viewed {
            self.code
                .diff
                .update(cx, |state, cx| state.set_file_collapsed(path, true, cx));
        }
        cx.notify();
    }

    /// Opens the box on `range`. Text already typed moves with it.
    pub(super) fn open_line_box(
        &mut self,
        range: DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Load::Ready(detail), Load::Ready(diff)) = (&self.detail, &self.code.load) else {
            return;
        };
        let (number, head) = (detail.info.number, diff.head.clone());
        // What the diff on screen was read for, which the scope menu may be ahead of.
        let on_commit = self.code.asked.as_ref().is_some_and(|w| w.commit);
        let path = range.path().to_string();
        let file = self.code.shown.sections.get(&path).and_then(|section| {
            let hunks = parse_patch(section).into_iter().next()?.hunks;
            let line = |side: DiffSide, line: usize| {
                (side == DiffSide::Original, u32::try_from(line).unwrap_or(0))
            };
            let draft = line_draft(
                &hunks,
                line(range.side(), range.start()),
                line(range.end_side(), range.end()),
            )?;
            let quote = ReviewComment::diff_anchor(
                format!("pr:{number}"),
                format!("Pull request #{number}"),
                &hunks,
                &range,
            )?;
            Some((draft, quote))
        });
        let Some((mut draft, quote)) = file else {
            self.status = Some((
                Some(number),
                true,
                "Comments must be anchored to a line within the diff.".into(),
            ));
            cx.notify();
            return;
        };
        draft.path = path;
        draft.old_path = self
            .code
            .shown
            .files
            .iter()
            .find(|file| file.path == draft.path)
            .and_then(|file| file.old_path.clone());
        let input = match self.line_boxes.remove(&number) {
            Some(open) => open.input,
            None => cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder("Leave a comment")
            }),
        };
        input.update(cx, |state, cx| state.focus(window, cx));
        let subscription =
            cx.subscribe(&input, move |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter {
                    secondary: true, ..
                } if !super::drafts::key_held(cx) => this.submit_line_box(number, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            });
        self.line_boxes.insert(
            number,
            LineBox {
                head,
                on_commit,
                draft,
                quote,
                input,
                _subscription: subscription,
            },
        );
        cx.notify();
    }

    fn close_line_box(&mut self, number: u64, cx: &mut Context<Self>) {
        self.line_boxes.remove(&number);
        cx.notify();
    }

    /// Cmd/Ctrl+Enter: into the review where that is possible, else to the agent.
    fn submit_line_box(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.takes_line_comments(number) {
            self.add_to_review(number, cx);
        } else {
            self.add_to_agent(number, cx);
        }
    }

    /// Whether the open box can go into the review: only lines of the whole change can, whatever
    /// is shown now. The host reads a line number against the base of the pull request.
    fn takes_line_comments(&self, number: u64) -> bool {
        self.shown_number() == Some(number)
            && matches!(&self.detail, Load::Ready(detail)
                if perihelion_git::host_caps(detail.repository.host).comment)
            && self
                .line_boxes
                .get(&number)
                .is_some_and(|open| !open.on_commit)
    }

    pub(super) fn add_to_review(&mut self, number: u64, cx: &mut Context<Self>) {
        if !self.takes_line_comments(number) {
            return;
        }
        let Some(open) = self.line_boxes.get(&number) else {
            return;
        };
        let body = open.input.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        let (head, draft) = (open.head.clone(), open.draft.clone());
        let Some((shared, _)) = self.shared.get(&number) else {
            return;
        };
        let added = shared.update(cx, |shared, cx| {
            shared.add_comment(DraftComment { body, ..draft }, &head, cx)
        });
        match added {
            Ok(()) => {
                self.line_boxes.remove(&number);
                self.check_drafts(cx);
            }
            Err(error) => self.status = Some((Some(number), true, error.into())),
        }
        cx.notify();
    }

    pub(super) fn add_to_agent(&mut self, number: u64, cx: &mut Context<Self>) {
        let (Load::Ready(detail), Some(open)) = (&self.detail, self.line_boxes.get(&number)) else {
            return;
        };
        if detail.info.number != number {
            return;
        }
        let text = open.input.read(cx).value().to_string();
        let Some(comment) = open.quote.clone().with_text(&text) else {
            return;
        };
        let prompt = with_comments(chat_lines_prompt(&Self::pr_ref(detail)), &[comment]);
        self.line_boxes.remove(&number);
        self.add_to_chat(prompt, cx);
    }

    pub(super) fn line_box_card(
        &mut self,
        number: u64,
        detached: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(open) = self.line_boxes.get(&number) else {
            return div().into_any_element();
        };
        let input = open.input.clone();
        let place = open.draft.place();
        let short: String = open.head.chars().take(7).collect();
        let empty = input.read(cx).value().trim().is_empty();
        let review = self.takes_line_comments(number);
        let muted = cx.theme().muted_foreground;
        let note = if detached {
            format!("On {place} at {short}, which is not shown here. Your comment is kept.")
        } else {
            place
        };
        v_flex()
            .id("pr-line-box")
            .m_2()
            .p_2()
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .font_family(cx.theme().font_family.clone())
            .child(div().text_xs().text_color(muted).child(note))
            .child(Textarea::new(&input).aria_label("Comment on these lines"))
            .children(self.save_note(number, "line", cx))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        Button::new("pr-line-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.close_line_box(number, cx)),
                            ),
                    )
                    .child(
                        Button::new("pr-line-agent")
                            .outline()
                            .xsmall()
                            .label("Add to agent")
                            .disabled(empty)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.add_to_agent(number, cx)),
                            ),
                    )
                    .when(review, |this| {
                        this.child(
                            Button::new("pr-line-review")
                                .primary()
                                .xsmall()
                                .label("Add to review")
                                .disabled(empty)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.add_to_review(number, cx)
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    /// A line comment that waits to be sent with the review.
    pub(super) fn draft_card(
        &self,
        number: u64,
        draft: &DraftComment,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = draft.id;
        let muted = cx.theme().muted_foreground;
        let stale = matches!(&self.detail, Load::Ready(d) if self.head(d) != draft.head);
        let (state, color) = if stale {
            (
                "The code changed. Not sent".to_string(),
                theme::palette(cx).warning,
            )
        } else {
            let sent = "Sent when you submit the review";
            let state = match draft.moved_note() {
                Some(moved) => format!("{moved}. {sent}"),
                None => format!("Pending. {sent}"),
            };
            (state, muted)
        };
        let body = draft.body.clone();
        let sending = self.sending(number, cx).is_some();
        v_flex()
            .m_2()
            .p_2()
            .gap_1()
            .rounded(px(8.))
            .border_1()
            .border_dashed()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .font_family(cx.theme().font_family.clone())
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(IconName::MessageSquare).size_3())
                    .child(div().flex_1().min_w_0().text_color(color).child(state))
                    .when(stale, |this| {
                        this.child(
                            Button::new(("pr-draft-copy", id as usize))
                                .ghost()
                                .xsmall()
                                .label("Copy")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy("pr-draft-copy", body.clone(), cx)
                                })),
                        )
                    })
                    .child(
                        Button::new(("pr-draft-remove", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Trash)
                            .accessibility_label("Discard this comment")
                            .tooltip("Discard this comment")
                            .disabled(sending)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.discard_comment(number, id, cx)
                            })),
                    ),
            )
            .child(div().text_sm().child(draft.body.clone()))
            .into_any_element()
    }

    fn annotation(&mut self, number: u64, note: &Note, cx: &mut Context<Self>) -> AnyElement {
        match note {
            Note::Thread(thread) => {
                let detail = match &self.detail {
                    Load::Ready(detail) if detail.info.number == number => detail.clone(),
                    _ => return div().into_any_element(),
                };
                let card = self.render_conversation(&detail, Conversation::Thread(thread), cx);
                div()
                    .p_2()
                    .font_family(cx.theme().font_family.clone())
                    .child(card)
                    .into_any_element()
            }
            Note::Draft(draft) => self.draft_card(number, draft, cx),
            Note::Box => self.line_box_card(number, false, cx),
        }
    }

    fn render_header_of(
        owner: &WeakEntity<PrView>,
        number: u64,
        file: &DiffFile,
        cx: &mut App,
    ) -> AnyElement {
        let path = file.path().to_string();
        let Some(view) = owner.upgrade() else {
            return div().into_any_element();
        };
        let view = view.read(cx);
        let change = view.code.shown.files.iter().find(|c| c.path == path);
        let omitted = matches!(&view.code.load, Load::Ready(diff)
            if diff.omitted.iter().any(|left| left.path == path));
        let is_held = !omitted && change.is_some_and(|c| held(c, &view.code.loaded));
        let viewed = view.is_viewed(number, &path, cx);
        let changed = view.changed_since_viewed(number, &path, cx);
        let threads = match &view.activity {
            Load::Ready(activity) => activity.threads.iter().filter(|t| t.path == path).count(),
            _ => 0,
        };
        let collapsed = view.code.diff.read(cx).is_file_collapsed(&path);
        let (letter, color) = change.map_or(("M", cx.theme().muted_foreground), |c| {
            let palette = theme::palette(cx);
            match c.kind {
                ChangeKind::Added | ChangeKind::Untracked => ("A", palette.added),
                ChangeKind::Modified => ("M", palette.warning),
                ChangeKind::Deleted => ("D", palette.removed),
                ChangeKind::Renamed => ("R", palette.text_secondary),
            }
        });
        let (additions, deletions) = change.map_or((0, 0), |c| (c.additions, c.deletions));
        let note = if omitted {
            Some("GitHub left out the diff of this file.")
        } else if is_held {
            Some("Diff too large to display.")
        } else if change.is_some_and(|c| c.binary) {
            Some("No text diff for this file.")
        } else {
            None
        };
        let muted = cx.theme().muted_foreground;
        let palette = theme::palette(cx);
        let (toggle, load, mark) = (owner.clone(), owner.clone(), owner.clone());
        let (toggle_path, load_path, mark_path) = (path.clone(), path.clone(), path.clone());
        let ix = SharedString::from(format!("pr-file:{path}"));
        v_flex()
            .w_full()
            .min_w_0()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .id(ix)
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .cursor_pointer()
                            .role(gpui_kit::Role::Button)
                            .aria_label(format!("{path}, {letter}"))
                            .aria_expanded(!collapsed)
                            .on_click(move |_, _, cx| {
                                let _ = toggle
                                    .update(cx, |this, cx| this.toggle_file(&toggle_path, cx));
                            })
                            .child(div().flex_none().text_color(color).child(letter))
                            .child(div().min_w_0().truncate().child(path.clone())),
                    )
                    .when(threads > 0, |this| {
                        this.child(
                            h_flex()
                                .flex_none()
                                .gap_0p5()
                                .text_color(muted)
                                .child(Icon::new(IconName::MessageSquare).size_3())
                                .child(threads.to_string()),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_color(palette.added)
                            .child(format!("+{additions}")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(palette.removed)
                            .child(format!("-{deletions}")),
                    )
                    .when(changed, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_color(palette.warning)
                                .child("Changed"),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("pr-viewed:{path}")))
                            .ghost()
                            .xsmall()
                            .icon(if viewed {
                                IconName::CircleCheck
                            } else {
                                IconName::CircleDashed
                            })
                            .selected(viewed)
                            .accessibility_label(format!("Viewed {path}"))
                            .tooltip(if viewed {
                                "Mark as not viewed"
                            } else {
                                "Mark as viewed"
                            })
                            .on_click(move |_, _, cx| {
                                let _ =
                                    mark.update(cx, |this, cx| this.toggle_viewed(&mark_path, cx));
                                cx.stop_propagation();
                            }),
                    ),
            )
            .when_some(note, |this, note| {
                this.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(note)
                        .when(is_held, |this| {
                            this.child(
                                Button::new(SharedString::from(format!("pr-load:{load_path}")))
                                    .link()
                                    .xsmall()
                                    .label("Load diff")
                                    .on_click(move |_, _, cx| {
                                        let _ = load.update(cx, |this, cx| {
                                            this.code.loaded.insert(load_path.clone());
                                            this.code.open = Some(load_path.clone());
                                            this.redraw_diff(cx);
                                        });
                                    }),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    /// The diff with its conversations, drafts and open box, and what of them it cannot show.
    fn render_diff(
        &mut self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> (AnyElement, Vec<Note>, bool) {
        let number = detail.info.number;
        let Load::Ready(diff) = &self.code.load else {
            return (div().into_any_element(), Vec::new(), false);
        };
        let diff = diff.clone();
        let state = self.code.diff.read(cx);
        let all = self.code.commit.is_none();
        let has = |path: &str, old: bool, line: u32| {
            state.has_line(&DiffLinePosition::new(
                path.to_string(),
                side(old),
                line as usize,
            ))
        };
        // The host places threads on the newest commit.
        let current = all && diff.head == detail.info.head_sha;
        let mut anchored: Vec<(ElementId, DiffLinePosition, Note)> = Vec::new();
        let mut off = Vec::new();
        let at = |path: &str, old: bool, line: u32| {
            DiffLinePosition::new(path.to_string(), side(old), line as usize)
        };
        if let Load::Ready(activity) = &self.activity {
            for thread in activity.threads.iter().filter(|t| !t.notes.is_empty()) {
                match thread.line {
                    Some(line)
                        if current
                            && !thread.outdated
                            && has(&thread.path, thread.old_side, line) =>
                    {
                        anchored.push((
                            SharedString::from(format!("thread:{}", thread.id)).into(),
                            at(&thread.path, thread.old_side, line),
                            Note::Thread(thread.clone()),
                        ));
                    }
                    _ => off.push(Note::Thread(thread.clone())),
                }
            }
        }
        if let Some((shared, _)) = self.shared.get(&number) {
            let drafts = &shared.read(cx).drafts;
            for draft in &drafts.comments {
                // Only on the commit its line numbers are of.
                if all && draft.head == diff.head && has(&draft.path, draft.old_side, draft.line) {
                    anchored.push((
                        SharedString::from(format!("draft:{}", draft.id)).into(),
                        at(&draft.path, draft.old_side, draft.line),
                        Note::Draft(draft.clone()),
                    ));
                } else {
                    off.push(Note::Draft(draft.clone()));
                }
            }
        }
        let mut detached = false;
        if let Some(open) = self.line_boxes.get(&number) {
            let draft = &open.draft;
            // The same numbers mean other lines in the diff of another scope.
            let same_scope = self.code.asked.as_ref().map(|w| w.commit) == Some(open.on_commit);
            if same_scope && open.head == diff.head && has(&draft.path, draft.old_side, draft.line)
            {
                anchored.push((
                    "pr-line-box".into(),
                    at(&draft.path, draft.old_side, draft.line),
                    Note::Box,
                ));
            } else {
                detached = true;
            }
        }
        let annotations: Vec<DiffAnnotation> = anchored
            .iter()
            .map(|(id, position, _)| DiffAnnotation::line(id.clone(), position.clone()))
            .collect();
        let notes: Rc<Vec<(ElementId, Note)>> = Rc::new(
            anchored
                .into_iter()
                .map(|(id, _, note)| (id, note))
                .collect(),
        );
        let owner = cx.entity().downgrade();
        let (header, add) = (owner.clone(), owner.clone());
        let mut view = Diff::new(&self.code.diff)
            .line_number(true)
            .soft_wrap(self.code.wrap)
            .annotations(annotations)
            .render_header(move |file, _, cx| Self::render_header_of(&header, number, file, cx))
            .render_annotation(move |annotation, _, cx| {
                let note = notes.iter().find(|(id, _)| id == annotation.id());
                match (note, owner.upgrade()) {
                    (Some((_, note)), Some(owner)) => {
                        let note = note.clone();
                        owner.update(cx, |this, cx| this.annotation(number, &note, cx))
                    }
                    _ => div().into_any_element(),
                }
            });
        // Line comments are written on the commit that was on screen.
        let takes_lines = matches!(&self.detail, Load::Ready(detail)
            if perihelion_git::host_caps(detail.repository.host).line_comments);
        if takes_lines && diff.head == self.code.asked.as_ref().map_or("", |w| w.sha.as_str()) {
            view = view.on_add_annotation(move |range, window, cx| {
                let range = range.clone();
                let _ = add.update(cx, |this, cx| this.open_line_box(range, window, cx));
            });
        }
        (view.into_any_element(), off, detached)
    }

    /// Conversations and drafts the diff has no line for.
    fn render_off_diff(
        &mut self,
        detail: &PrDetail,
        off: Vec<Note>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if off.is_empty() {
            return None;
        }
        let number = detail.info.number;
        let open = self.code.off_diff_open;
        let title = format!("Conversations not on the current diff ({})", off.len());
        let mut cards = Vec::new();
        if open {
            for note in &off {
                if let Note::Draft(draft) = note {
                    let short: String = draft.head.chars().take(7).collect();
                    let place = format!("{}, written on {short}", draft.place());
                    cards.push(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(place)
                            .into_any_element(),
                    );
                }
                cards.push(self.annotation(number, note, cx));
            }
        }
        Some(
            v_flex()
                .flex_none()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    Button::new("pr-off-diff")
                        .ghost()
                        .xsmall()
                        .justify_start()
                        .accessibility_label(title.clone())
                        .aria_expanded(open)
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(title)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.code.off_diff_open = !this.code.off_diff_open;
                            cx.notify();
                        })),
                )
                .when(open, |this| {
                    this.child(
                        v_flex()
                            .id("pr-off-diff-list")
                            .max_h(px(240.))
                            .overflow_y_scroll()
                            .px_2()
                            .pb_2()
                            .children(cards),
                    )
                })
                .into_any_element(),
        )
    }

    /// The files that changed, to jump to one.
    fn render_tree(&self, number: u64, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.code.shown.clone();
        let hide_tests = self.code.hide_tests;
        let files: Rc<Vec<usize>> = Rc::new(
            (0..shown.files.len())
                .filter(|&ix| !(hide_tests && is_test_path(&shown.files[ix].path)))
                .collect(),
        );
        let height = px(TREE_ROW * files.len().min(TREE_ROWS) as f32);
        let owner = cx.entity().downgrade();
        let count = files.len();
        div()
            .flex_none()
            .h(height)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                uniform_list("pr-files", count, move |range, _, cx| {
                    let Some(view) = owner.upgrade() else {
                        return Vec::new();
                    };
                    range
                        .map(|row| {
                            let file = &shown.files[files[row]];
                            let path = file.path.clone();
                            let viewed = view.read(cx).is_viewed(number, &path, cx);
                            let owner = owner.clone();
                            let open = path.clone();
                            Button::new(("pr-tree-file", row))
                                .ghost()
                                .xsmall()
                                .w_full()
                                .h(px(TREE_ROW))
                                .justify_start()
                                .accessibility_label(path.clone())
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_2()
                                        .child(
                                            Icon::new(if viewed {
                                                IconName::CircleCheck
                                            } else {
                                                IconName::FileDiff
                                            })
                                            .size_3(),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().child(path))
                                        .child(crate::change_tree::diff_stat(
                                            u64::from(file.additions),
                                            u64::from(file.deletions),
                                            cx,
                                        )),
                                )
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        if this.code.diff.read(cx).is_file_collapsed(&open) {
                                            this.toggle_file(&open, cx);
                                        }
                                        this.code.diff.update(cx, |state, cx| {
                                            state.scroll_to_file(&open, cx)
                                        });
                                    });
                                })
                        })
                        .collect()
                })
                .track_scroll(&self.code.tree_scroll)
                .size_full(),
            )
            .into_any_element()
    }

    fn scope_menu(&self, detail: &PrDetail, cx: &mut Context<Self>) -> Option<AnyElement> {
        if detail.commits.is_empty() {
            return None;
        }
        let picked = self.code.commit.clone();
        let label = picked
            .as_ref()
            .map(|oid| {
                detail
                    .commits
                    .iter()
                    .find(|c| c.oid == *oid)
                    .map_or_else(|| oid.chars().take(7).collect(), |c| c.subject.clone())
            })
            .unwrap_or_else(|| "All commits".to_string());
        // Newest first.
        let commits: Vec<(String, String)> = detail
            .commits
            .iter()
            .rev()
            .map(|c| (c.oid.clone(), c.subject.clone()))
            .collect();
        let truncated = detail.commits_truncated;
        let owner = cx.entity().downgrade();
        Some(
            Button::new("pr-scope")
                .outline()
                .xsmall()
                .max_w(px(200.))
                .min_w_0()
                .accessibility_label(format!("Diff scope: {label}"))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_1()
                        .child(div().min_w_0().truncate().child(label))
                        .child(Icon::new(IconName::ChevronDown).size_3()),
                )
                .dropdown_menu(move |menu, _, _| {
                    let item = |text: String, value: Option<String>, checked: bool| {
                        let owner = owner.clone();
                        PopupMenuItem::new(text)
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                let value = value.clone();
                                let _ = owner.update(cx, |this, cx| this.show_commit(value, cx));
                            })
                    };
                    let mut menu = menu.scrollable(true).max_h(px(320.)).item(item(
                        "All commits".to_string(),
                        None,
                        picked.is_none(),
                    ));
                    for (oid, subject) in &commits {
                        let short: String = oid.chars().take(7).collect();
                        let subject: String = subject.chars().take(60).collect();
                        menu = menu.item(item(
                            format!("{subject}  {short}"),
                            Some(oid.clone()),
                            picked.as_ref() == Some(oid),
                        ));
                    }
                    if truncated {
                        menu = menu.label("Only the newest 100 commits are listed.");
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    fn set_split(&mut self, split: bool, cx: &mut Context<Self>) {
        let mode = if split {
            DiffMode::Split
        } else {
            DiffMode::Unified
        };
        self.code
            .diff
            .update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
    }

    fn set_hide_whitespace(&mut self, hide: bool, cx: &mut Context<Self>) {
        self.code.hide_whitespace = hide;
        self.redraw_diff(cx);
    }

    fn render_toolbar(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let number = detail.info.number;
        let wide = f32::from(self.width) >= WIDE_TOOLBAR;
        let muted = cx.theme().muted_foreground;
        let files = &self.code.shown.files;
        let tests = files.iter().filter(|f| is_test_path(&f.path)).count();
        let hidden = if self.code.hide_tests { tests } else { 0 };
        let total = files.len() - hidden;
        let viewed = files
            .iter()
            .filter(|f| !(self.code.hide_tests && is_test_path(&f.path)))
            .filter(|f| self.is_viewed(number, &f.path, cx))
            .count();
        let split = self.code.diff.read(cx).mode() == DiffMode::Split;
        let collapsed = self.all_collapsed(cx);
        let (wrap, hide_ws) = (self.code.wrap, self.code.hide_whitespace);
        let tool = |id: &'static str, icon: IconName, label: &'static str, on: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .selected(on)
                .accessibility_label(label)
                .tooltip(label)
        };
        let owner = cx.entity().downgrade();
        let options = (!wide).then(|| {
            tool(
                "pr-diff-options",
                IconName::Settings2,
                "Diff options",
                false,
            )
            .dropdown_menu(move |menu, _, _| {
                let item = |text: &'static str,
                            checked: bool,
                            pick: fn(&mut PrView, bool, &mut Context<PrView>),
                            to: bool| {
                    let owner = owner.clone();
                    PopupMenuItem::new(text)
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| pick(this, to, cx));
                        })
                };
                menu.item(item(
                    "Hide whitespace changes",
                    hide_ws,
                    PrView::set_hide_whitespace,
                    !hide_ws,
                ))
                .item(item(
                    "Wrap lines",
                    wrap,
                    |this, on, cx| {
                        this.code.wrap = on;
                        cx.notify();
                    },
                    !wrap,
                ))
                .separator()
                .item(item("Stacked", !split, PrView::set_split, false))
                .item(item("Split", split, PrView::set_split, true))
            })
        });
        h_flex()
            .flex_none()
            .h(px(40.))
            .px_4()
            .gap_2()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .children(self.scope_menu(detail, cx))
                    .when(matches!(self.code.load, Load::Ready(_)), |this| {
                        this.child(div().min_w_0().truncate().text_color(muted).child(format!(
                            "{} \u{b7} {viewed} / {total} viewed",
                            count(total, "file")
                        )))
                        .when(wide && hidden > 0, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_color(muted)
                                    .child(format!("{} hidden", count(hidden, "test file"))),
                            )
                        })
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_0p5()
                    .children(options)
                    .when(wide, |this| {
                        this.child(
                            tool(
                                "pr-diff-whitespace",
                                IconName::Pilcrow,
                                if hide_ws {
                                    "Show whitespace changes"
                                } else {
                                    "Hide whitespace changes"
                                },
                                hide_ws,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.set_hide_whitespace(!hide_ws, cx),
                            )),
                        )
                        .child(
                            tool(
                                "pr-diff-stacked",
                                IconName::Rows3,
                                "Stacked diff view",
                                !split,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.set_split(false, cx))),
                        )
                        .child(
                            tool(
                                "pr-diff-split",
                                IconName::Columns2,
                                "Split diff view",
                                split,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.set_split(true, cx))),
                        )
                        .child(
                            tool(
                                "pr-diff-wrap",
                                IconName::TextWrap,
                                if wrap {
                                    "Disable line wrapping"
                                } else {
                                    "Enable line wrapping"
                                },
                                wrap,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.code.wrap = !this.code.wrap;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        tool(
                            "pr-diff-fold",
                            if collapsed {
                                IconName::ChevronsUpDown
                            } else {
                                IconName::ChevronsDownUp
                            },
                            if collapsed {
                                "Expand all files"
                            } else {
                                "Collapse all files"
                            },
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let collapse = !this.all_collapsed(cx);
                            this.code.diff.update(cx, |state, cx| {
                                state.set_all_files_collapsed(collapse, cx)
                            });
                            this.code.open = None;
                            cx.notify();
                        })),
                    )
                    .when(tests > 0, |this| {
                        let on = self.code.hide_tests;
                        this.child(
                            tool(
                                "pr-diff-tests",
                                IconName::FlaskConicalOff,
                                if on {
                                    "Show test files"
                                } else {
                                    "Hide test files"
                                },
                                on,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.code.hide_tests = !on;
                                    this.redraw_diff(cx);
                                },
                            )),
                        )
                    })
                    .when(!files.is_empty(), |this| {
                        let on = self.code.tree;
                        this.child(
                            tool(
                                "pr-diff-tree",
                                IconName::FolderTree,
                                if on {
                                    "Hide file tree"
                                } else {
                                    "Show file tree"
                                },
                                on,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.code.tree = !on;
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The Code tab, which scrolls itself.
    pub(super) fn render_code(&mut self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_diff(cx);
        let number = detail.info.number;
        let muted = cx.theme().muted_foreground;
        let column = v_flex()
            .id("pr-code")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.render_toolbar(detail, cx));
        let centered = || {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .text_sm()
                .text_color(muted)
        };
        let diff = match &self.code.load {
            Load::Loading | Load::Missing => {
                return column
                    .child(
                        centered()
                            .child(Spinner::new().small())
                            .child("Loading pull request diff..."),
                    )
                    .into_any_element();
            }
            Load::Failed(error) => {
                let error = error.clone();
                let large = too_large(&error);
                let url = detail.info.url.clone();
                let host = detail.repository.host.name();
                return column
                    .child(
                        centered()
                            .child(div().text_color(cx.theme().foreground).child(if large {
                                "Diff too large to display."
                            } else {
                                "Couldn't load this diff."
                            }))
                            .child(div().text_xs().child(error))
                            .child(if large {
                                Button::new("pr-diff-open")
                                    .outline()
                                    .xsmall()
                                    .label(format!("Open on {host}"))
                                    .on_click(move |_, _, cx| super::open_link(&url, cx))
                            } else {
                                Button::new("pr-diff-retry")
                                    .outline()
                                    .xsmall()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.code.asked = None;
                                        cx.notify();
                                    }))
                            }),
                    )
                    .into_any_element();
            }
            Load::Ready(diff) => diff.clone(),
        };
        let moved = self
            .code
            .asked
            .as_ref()
            .is_some_and(|wanted| !wanted.commit && wanted.sha != diff.head);
        let note = |text: String| {
            div()
                .flex_none()
                .px_4()
                .py_1()
                .text_xs()
                .text_color(theme::palette(cx).warning)
                .child(text)
        };
        let mut notes = Vec::new();
        if moved {
            notes.push(note(
                "This diff is of a newer commit than the one above. Load new commits to comment \
                 on its lines."
                    .to_string(),
            ));
        }
        if diff.partial {
            notes.push(note(
                "Some files of this diff were not loaded. Open it on the host to read them."
                    .to_string(),
            ));
        }
        if self.code.commit.is_some() {
            notes.push(note(
                "Line comments are written from the whole change.".to_string(),
            ));
        }
        // Line comments that could not be moved to the head on screen stay behind.
        if let Some((shared, _)) = self.shared.get(&number) {
            let head = self.head(detail);
            let comments = &shared.read(cx).drafts.comments;
            let behind = comments.iter().filter(|c| c.head != head).count();
            if behind > 0 {
                let pending = count(behind, "pending line comment");
                notes.push(note(format!(
                    "New commits were pushed. {pending} could not follow and will not be sent."
                )));
            }
        }
        let shown = self.code.shown.clone();
        let (body, off, detached) = self.render_diff(detail, cx);
        let empty = if let Some(error) = &shown.error {
            Some(error.clone())
        } else if shown.files.is_empty() {
            Some(
                if self.code.commit.is_some() {
                    "This commit has no file changes."
                } else {
                    "No file changes."
                }
                .to_string(),
            )
        } else if self.code.diff.read(cx).files().is_empty() {
            Some(format!("{} hidden", count(shown.files.len(), "test file")))
        } else {
            None
        };
        column
            .children(notes)
            .children(self.render_off_diff(detail, off, cx))
            .when(detached, |this| {
                this.child(self.line_box_card(number, true, cx))
            })
            .when(self.code.tree && !shown.files.is_empty(), |this| {
                this.child(self.render_tree(number, cx))
            })
            .child(match empty {
                Some(text) => centered().child(text).into_any_element(),
                None => div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    // Room for the comment button.
                    .pb(px(56.))
                    .child(body)
                    .into_any_element(),
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_files_wait_and_hidden_tests_are_left_out() {
        let mut patch = "diff --git a/big.rs b/big.rs\n--- a/big.rs\n+++ b/big.rs\n\
                         @@ -0,0 +1,5001 @@\n"
            .to_string();
        patch.push_str(&"+x\n".repeat(5001));
        patch.push_str(
            "diff --git a/tests/a.rs b/tests/a.rs\n--- a/tests/a.rs\n\
                        +++ b/tests/a.rs\n@@ -1 +1 @@\n-a\n+b\n",
        );
        let none = HashSet::new();
        let prepared = prepare(&patch, false, true, &none);
        assert_eq!(prepared.files.len(), 2);
        assert_eq!(prepared.files[0].additions, 5001);
        assert_eq!(prepared.shown.len(), 1);
        assert_eq!(prepared.shown[0].additions(), 0);
        let loaded = HashSet::from(["big.rs".to_string()]);
        let prepared = prepare(&patch, false, false, &loaded);
        assert_eq!(prepared.shown.len(), 2);
        assert_eq!(prepared.shown[0].additions(), 5001);
        assert!(prepared.error.is_none());
    }

    #[test]
    fn a_file_without_its_lines_is_listed_with_the_hosts_counts() {
        let patch = "diff --git a/big.rs b/big.rs\nindex 0000000..abc\n";
        let left = OmittedPatch {
            path: "big.rs".into(),
            additions: 9000,
            deletions: 2,
        };
        let prepared = prepare(patch, false, false, &HashSet::new()).count_omitted(&[left]);
        assert!(prepared.error.is_none(), "{:?}", prepared.error);
        assert_eq!(prepared.shown.len(), 1);
        assert_eq!(prepared.files[0].additions, 9000);
    }
}
