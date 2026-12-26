//! The conversation of a pull request: review threads, review remarks and comments.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Textarea, TextareaState},
    popover::Popover,
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    PrRef, ReviewComments, chat_note_prompt, chat_thread_prompt, fix_note_prompt, fix_thread_prompt,
};
use perihelion_git::{
    IssueReactions, PrAction, PrActivity, PrDetail, PrHost, PrNote, PrReview, PrThread, Reactable,
    ReviewOutcome,
};

use super::reactions::reaction_bar;
use super::summary::avatar;
use super::{Editor, Load, PrLayout, PrView, PrViewEvent, age};
use crate::motion::Button;
use crate::theme;

/// What the section says while auto-send is on.
const AUTO_SEND_NOTE: &str = "Auto-send is on: new comments from the repository's team go to \
     this thread's agent while the app is open. Comments from other people wait for Send to agent.";

/// How many conversations are shown before the reader asks for more.
const PAGE: usize = 10;
/// How much of a collapsed conversation its one line shows.
const PREVIEW_CHARS: usize = 80;

/// One entry of the conversation.
#[derive(Clone, Copy)]
pub(super) enum Conversation<'a> {
    Thread(&'a PrThread),
    Comment(&'a PrNote),
    Review(&'a PrReview),
}

impl<'a> Conversation<'a> {
    fn first(self) -> Option<&'a PrNote> {
        match self {
            Self::Thread(thread) => thread.notes.first(),
            Self::Comment(note) => Some(note),
            Self::Review(review) => Some(&review.note),
        }
    }

    /// Resolved threads and dismissed reviews take one line until opened.
    fn settled(self) -> Option<&'static str> {
        match self {
            Self::Thread(thread) if thread.resolved => Some("Resolved"),
            Self::Review(review) if review.outcome == Some(ReviewOutcome::Dismissed) => {
                Some("Review dismissed")
            }
            _ => None,
        }
    }
}

/// Every conversation, newest first. A review that only commented and said nothing is left out.
fn conversations(activity: &PrActivity) -> Vec<Conversation<'_>> {
    let threads = activity
        .threads
        .iter()
        .filter(|thread| !thread.notes.is_empty())
        .map(Conversation::Thread);
    let comments = activity.comments.iter().map(Conversation::Comment);
    let reviews = activity
        .reviews
        .iter()
        .filter(|review| {
            !review.note.body.trim().is_empty()
                || !matches!(review.outcome, None | Some(ReviewOutcome::Commented))
        })
        .map(Conversation::Review);
    let mut all: Vec<_> = threads.chain(comments).chain(reviews).collect();
    // RFC 3339 times sort as text.
    all.sort_by(|a, b| {
        let at = |c: &Conversation<'_>| c.first().map(|note| note.at.clone());
        at(b).cmp(&at(a))
    });
    all
}

/// The conversations the reader's filter lets through.
fn filtered<'a>(
    all: &[Conversation<'a>],
    show_bots: bool,
    show_settled: bool,
) -> Vec<Conversation<'a>> {
    all.iter()
        .copied()
        .filter(|c| show_bots || !c.first().is_some_and(|note| note.is_bot))
        .filter(|c| show_settled || c.settled().is_none())
        .collect()
}

/// What an empty list says.
fn empty_text(total: usize) -> String {
    match total {
        0 => "No comments yet.".to_string(),
        1 => "The only comment is hidden by the filter.".to_string(),
        n => format!("All {n} comments are hidden by the filter."),
    }
}

fn preview(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(PREVIEW_CHARS) {
        Some((end, _)) => format!("{}\u{2026}", &line[..end]),
        None => line,
    }
}

/// `src/lib.rs:12`, or just the path when the line is gone.
fn place(thread: &PrThread) -> String {
    match thread.line {
        _ if thread.path.is_empty() => String::new(),
        Some(line) => format!("{}:{line}", thread.path),
        None => thread.path.clone(),
    }
}

impl PrView {
    /// Open threads and the review remarks that ask for something, for "Fix findings".
    pub(super) fn findings(&self) -> (Vec<PrThread>, Vec<PrNote>, ReviewComments) {
        let activity = match &self.activity {
            Load::Ready(activity) => activity,
            Load::Loading => return (Vec::new(), Vec::new(), ReviewComments::Loading),
            Load::Missing | Load::Failed(_) => {
                return (Vec::new(), Vec::new(), ReviewComments::Unreadable);
            }
        };
        let remarks = activity
            .reviews
            .iter()
            .filter(|review| {
                !matches!(
                    review.outcome,
                    Some(ReviewOutcome::Approved | ReviewOutcome::Dismissed)
                ) && !review.note.body.trim().is_empty()
            })
            .map(|review| review.note.clone())
            .collect();
        let comments = if activity.truncated {
            ReviewComments::Truncated
        } else {
            ReviewComments::Read
        };
        (activity.threads.clone(), remarks, comments)
    }

    /// `Comments (n)`, or `Comments` while they are not read.
    pub(super) fn comments_title(&self) -> String {
        match &self.activity {
            Load::Ready(activity) => format!("Comments ({})", conversations(activity).len()),
            _ => "Comments".to_string(),
        }
    }

    /// The filter and order controls of the section head.
    pub(super) fn render_comment_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Load::Ready(activity) = &self.activity else {
            return None;
        };
        let all = conversations(activity);
        if all.is_empty() {
            return None;
        }
        let hidden =
            all.len() - filtered(&all, self.reading.show_bots, self.reading.show_resolved).len();
        let filter = if hidden > 0 {
            format!("{hidden} hidden")
        } else {
            "Filter".to_string()
        };
        let order = if self.reading.oldest_first {
            "Oldest first"
        } else {
            "Newest first"
        };
        let owner = cx.entity();
        Some(
            h_flex()
                .gap_1()
                .child(
                    Popover::new("pr-comment-filter")
                        .anchor(gpui_kit::Anchor::TopRight)
                        .trigger(
                            Button::new("pr-comment-filter-button")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ListFilter)
                                .label(filter),
                        )
                        .content(move |_, _, cx| {
                            owner.update(cx, |this, cx| this.comment_filter(cx))
                        }),
                )
                .child(
                    Button::new("pr-comment-order")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowDownUp)
                        .label(order)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reading.oldest_first = !this.reading.oldest_first;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn comment_filter(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let line = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id)
                .ghost()
                .small()
                .w_full()
                .justify_start()
                .accessibility_label(label)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .text_sm()
                        .child(div().flex_1().child(label))
                        .when(on, |this| this.child(Icon::new(IconName::Check).xsmall())),
                )
        };
        v_flex()
            .w(px(220.))
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Show"),
            )
            .child(
                line("pr-show-bots", "Bot comments", self.reading.show_bots).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.reading.show_bots = !this.reading.show_bots;
                        cx.notify();
                    },
                )),
            )
            .child(
                line(
                    "pr-show-resolved",
                    "Resolved or dismissed",
                    self.reading.show_resolved,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.reading.show_resolved = !this.reading.show_resolved;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    pub(super) fn render_comments(
        &mut self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: SharedString| div().text_xs().text_color(muted).child(text);
        let section = v_flex().px_4().pb_3().gap_2();
        let activity = match &self.activity {
            Load::Ready(activity) => activity.clone(),
            Load::Failed(error) => {
                let error = error.clone();
                return section
                    .child(
                        div()
                            .text_sm()
                            .child("Could not load pull request activity"),
                    )
                    .child(note(error))
                    .child(
                        h_flex().child(
                            Button::new("pr-retry-activity")
                                .outline()
                                .xsmall()
                                .label("Retry")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.activity = Load::Loading;
                                    this.load_activity(cx);
                                    cx.notify();
                                })),
                        ),
                    )
                    .into_any_element();
            }
            _ => {
                return section
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Spinner::new().xsmall())
                            .child(note("Loading comments\u{2026}".into())),
                    )
                    .into_any_element();
            }
        };
        let all = conversations(&activity);
        let mut visible = filtered(&all, self.reading.show_bots, self.reading.show_resolved);
        let total = visible.len();
        let more = self.reading.more;
        visible.truncate(PAGE + more);
        let hidden = total - visible.len();
        if self.reading.oldest_first {
            visible.reverse();
        }

        let mut cards = Vec::new();
        for conversation in visible {
            cards.push(self.render_conversation(detail, conversation, cx));
        }
        let pager = if hidden > 0 {
            let step = hidden.min(PAGE);
            let word = if step == 1 {
                "conversation"
            } else {
                "conversations"
            };
            Some(
                Button::new("pr-comments-more")
                    .ghost()
                    .xsmall()
                    .label(format!("Show {step} older {word} ({hidden} hidden)"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reading.more += PAGE;
                        cx.notify();
                    })),
            )
        } else if more > 0 && total > PAGE {
            Some(
                Button::new("pr-comments-less")
                    .ghost()
                    .xsmall()
                    .label("Show only 10 recent conversations")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reading.more = 0;
                        cx.notify();
                    })),
            )
        } else {
            None
        };
        // The button sits where the older conversations are.
        if let Some(pager) = pager {
            let pager = h_flex().justify_center().child(pager).into_any_element();
            if self.reading.oldest_first {
                cards.insert(0, pager);
            } else {
                cards.push(pager);
            }
        }

        let host = detail.repository.host;
        let github = perihelion_git::host_caps(host).feedback;
        // Sending keeps a record on the chat, and a page has none; "Fix" still works there.
        let ours = github && self.is_branch_pr() && self.layout == PrLayout::Panel;
        let auto_send = self.auto_send.filter(|_| ours);
        let can_send = ours
            && (activity.threads.iter().any(|t| !t.resolved)
                || !activity.comments.is_empty()
                || !activity.reviews.is_empty());
        section
            .when(can_send || auto_send.is_some(), |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .when_some(auto_send, |this, on| {
                            this.child(
                                Switch::new("pr-autosend")
                                    .checked(on)
                                    .accessibility_label("Auto-send")
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.auto_send = Some(*checked);
                                        cx.emit(PrViewEvent::SetAutoSendReview(*checked));
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xs().child("Auto-send"))
                        })
                        .child(div().flex_1())
                        .when(can_send, |this| {
                            this.child(
                                Button::new("pr-send-review")
                                    .outline()
                                    .xsmall()
                                    .icon(IconName::Sparkles)
                                    .label("Send to agent")
                                    .tooltip(
                                        "Send the comments not sent yet to this thread's agent",
                                    )
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::SendReview)),
                                    ),
                            )
                        }),
                )
            })
            .when(auto_send == Some(true), |this| {
                this.child(note(AUTO_SEND_NOTE.into()))
            })
            .when(activity.truncated, |this| {
                this.child(note(
                    format!(
                        "This conversation is only partially loaded. {} comments are loaded; open \
                         it on the host to read the rest.",
                        all.len()
                    )
                    .into(),
                ))
            })
            .when(total == 0, |this| {
                this.child(note(empty_text(all.len()).into()))
            })
            .children(cards)
            .into_any_element()
    }

    pub(super) fn render_conversation(
        &mut self,
        detail: &PrDetail,
        conversation: Conversation<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(first) = conversation.first() else {
            return div().into_any_element();
        };
        let id = match conversation {
            Conversation::Thread(thread) => thread.id.clone(),
            _ => first.id.clone(),
        };
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let settled = conversation.settled();
        let open = settled.is_none() || self.reading.opened.contains(&id);
        let replies = match conversation {
            Conversation::Thread(thread) => &thread.notes[1..],
            _ => &[],
        };
        if let Some(word) = settled
            && !open
        {
            let replies = match replies.len() {
                0 => String::new(),
                1 => " \u{b7} 1 reply".to_string(),
                n => format!(" \u{b7} {n} replies"),
            };
            let line = format!("{word}{replies} \u{b7} {}", preview(&first.body));
            return self.settled_line(id, line, false, cx);
        }

        let pr = Self::pr_ref(detail);
        let palette = theme::palette(cx);
        let outcome = match conversation {
            Conversation::Review(review) => match review.outcome {
                Some(ReviewOutcome::Approved) => Some(("Approved", palette.added)),
                Some(ReviewOutcome::ChangesRequested) => {
                    Some(("Changes requested", cx.theme().danger))
                }
                Some(ReviewOutcome::Dismissed) => Some(("Review dismissed", muted)),
                _ => None,
            },
            _ => None,
        };
        let location = match conversation {
            Conversation::Thread(thread) => {
                Some((place(thread), thread.outdated)).filter(|(place, _)| !place.is_empty())
            }
            _ => None,
        };
        let mut head = self.note_head(detail.repository.host, first, cx);
        if let Some((word, color)) = outcome {
            head = head.child(div().flex_none().text_color(color).child(word));
        }
        let actions = self.conversation_actions(detail, conversation, &pr, cx);
        let number = detail.info.number;
        let on_line = matches!(conversation, Conversation::Thread(_));
        let body = self.note_body(detail, first, on_line, cx);
        let mut reply_rows = Vec::new();
        for reply in replies {
            let head = self.note_head(detail.repository.host, reply, cx);
            let body = self.note_body(detail, reply, on_line, cx);
            reply_rows.push(
                v_flex()
                    .ml_2()
                    .pl_2()
                    .border_l_1()
                    .border_color(border)
                    .gap_1()
                    .child(head)
                    .child(body),
            );
        }
        let reply = match conversation {
            Conversation::Thread(thread)
                if perihelion_git::host_caps(detail.repository.host).reply =>
            {
                self.render_reply(number, &thread.id, cx)
            }
            _ => None,
        };
        let collapse = settled.map(|word| self.settled_line(id, word.to_string(), true, cx));
        v_flex()
            .w_full()
            .min_w_0()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .children(collapse)
            .child(
                v_flex()
                    .px_2p5()
                    .py_1p5()
                    .gap_1()
                    .bg(palette.inset)
                    .child(head)
                    .child(actions),
            )
            .child(
                v_flex()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .when_some(location, |this, (place, outdated)| {
                        this.child(
                            h_flex()
                                .gap_2()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(place),
                                )
                                .when(outdated, |this| this.child("Outdated")),
                        )
                    })
                    .child(body)
                    .children(reply_rows)
                    .children(reply),
            )
            .into_any_element()
    }

    /// The one line of a resolved or dismissed conversation; pressing it opens or closes it.
    fn settled_line(
        &self,
        id: String,
        line: String,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let element = SharedString::from(format!("pr-settled-{id}"));
        Button::new(element)
            .ghost()
            .xsmall()
            .w_full()
            .justify_start()
            .accessibility_label(line.clone())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size_3(),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(line)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.reading.opened.remove(&id) {
                    this.reading.opened.insert(id.clone());
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// A note's text or its editor, then its reactions and, on the reader's own, Edit.
    fn note_body(
        &mut self,
        detail: &PrDetail,
        note: &PrNote,
        on_line: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let held = self
            .reactions_of(detail)
            .and_then(|read| read.comments.get(&note.id))
            .cloned();
        let column = v_flex().min_w_0().gap_1();
        if self.note_editors.contains_key(&note.id) {
            let editor = self.render_note_editor(detail.info.number, &note.id, on_line, cx);
            return column.child(editor).into_any_element();
        }
        let text = (!note.body.trim().is_empty())
            .then(|| self.markdown(format!("note:{}", note.id), &note.body, cx));
        let column = column.when_some(text, |this, text| this.child(div().text_sm().child(text)));
        let Some(held) = held else {
            return column.into_any_element();
        };
        let (id, was) = (note.id.clone(), note.body.clone());
        let edit = held.editable.then(|| {
            Button::new(SharedString::from(format!("pr-edit-note-{id}")))
                .ghost()
                .xsmall()
                .label("Edit")
                .accessibility_label("Edit your comment")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.edit_note(id.clone(), was.clone(), window, cx)
                }))
        });
        let bar = self.reactions_bar(format!("note-{}", note.id).into(), &held, cx);
        column
            .child(h_flex().flex_wrap().gap_1().child(bar).children(edit))
            .into_any_element()
    }

    /// The reactions read for `detail`, not for another pull request shown before it.
    pub(super) fn reactions_of(&self, detail: &PrDetail) -> Option<&IssueReactions> {
        let (url, read) = &self.reactions;
        (*url == detail.info.url).then_some(read)
    }

    pub(super) fn reactions_bar(
        &self,
        of: SharedString,
        on: &Reactable,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (owner, subject) = (cx.entity().downgrade(), on.id.clone());
        let react = move |content, on, app: &mut App| {
            let subject = subject.clone();
            let _ = owner.update(app, |this, cx| {
                this.run(
                    PrAction::React {
                        subject,
                        content,
                        on,
                    },
                    cx,
                )
            });
        };
        reaction_bar(of, &on.reactions, self.busy(cx), react, cx)
    }

    pub(super) fn edit_note(
        &mut self,
        id: String,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).auto_grow(3, 14);
            state.set_value(text.clone(), window, cx);
            state
        });
        state.update(cx, |state, cx| state.focus(window, cx));
        self.note_editors.insert(id, Editor { state, was: text });
        cx.notify();
    }

    /// A comment being edited, with Cancel and Save. The text stays when the host refuses.
    fn render_note_editor(
        &self,
        number: u64,
        id: &str,
        on_line: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.note_editors.get(id) else {
            return div().into_any_element();
        };
        let saving = matches!(
            &self.pending,
            Some((_, PrAction::EditComment { id: of, .. })) if of == id
        );
        let (cancelled, saved) = (id.to_string(), id.to_string());
        v_flex()
            .gap_2()
            // Locked while saving because success closes it.
            .child(Textarea::new(&editor.state).readonly(saving))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new(SharedString::from(format!("pr-note-cancel-{id}")))
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .disabled(saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.note_editors.remove(&cancelled);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("pr-note-save-{id}")))
                            .primary()
                            .xsmall()
                            .label(if saving { "Saving..." } else { "Save" })
                            .disabled(self.busy(cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(editor) = this.note_editors.get(&saved) else {
                                    return;
                                };
                                let body = editor.state.read(cx).value().trim().to_string();
                                if body.is_empty() || this.shown_number() != Some(number) {
                                    return;
                                }
                                this.run(
                                    PrAction::EditComment {
                                        id: saved.clone(),
                                        line: on_line,
                                        body,
                                    },
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Who wrote a note and when.
    fn note_head(&self, host: PrHost, note: &PrNote, cx: &App) -> gpui_kit::Div {
        let palette = theme::palette(cx);
        h_flex()
            .min_w_0()
            .gap_1p5()
            .text_xs()
            .child(avatar(&note.author, px(16.), None, cx))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_medium()
                    .child(note.author.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground)
                    .child(age(&note.at)),
            )
            // GitLab does not say who belongs to the project.
            .when(
                perihelion_git::host_caps(host).membership && !note.trusted,
                |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_color(palette.warning)
                            .child("Outside the team"),
                    )
                },
            )
    }

    pub(super) fn conversation_actions(
        &self,
        detail: &PrDetail,
        conversation: Conversation<'_>,
        pr: &PrRef,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let Some(first) = conversation.first() else {
            return div();
        };
        let key = match conversation {
            Conversation::Thread(thread) => thread.id.clone(),
            _ => first.id.clone(),
        };
        let button = |name: &str, label: &'static str| {
            Button::new(SharedString::from(format!("pr-{name}-{key}")))
                .ghost()
                .xsmall()
                .label(label)
        };
        let fix = match conversation {
            Conversation::Thread(thread) if !thread.resolved => Some(fix_thread_prompt(pr, thread)),
            Conversation::Review(review)
                if !first.body.trim().is_empty()
                    && !matches!(
                        review.outcome,
                        Some(ReviewOutcome::Approved | ReviewOutcome::Dismissed)
                    ) =>
            {
                Some(fix_note_prompt(pr, first))
            }
            _ => None,
        };
        let chat = match conversation {
            Conversation::Thread(thread) => chat_thread_prompt(pr, thread),
            _ => chat_note_prompt(pr, first),
        };
        let resolve = match conversation {
            Conversation::Thread(thread)
                if perihelion_git::host_caps(detail.repository.host).resolve
                    && (detail.can_write
                        || (!detail.viewer.is_empty() && detail.viewer == detail.author)) =>
            {
                Some((thread.id.clone(), thread.resolved))
            }
            _ => None,
        };
        let url = first.url.clone();
        h_flex()
            .flex_wrap()
            .gap_1()
            .when_some(fix, |this, prompt| {
                this.child(button("fix", "Fix").on_click(
                    cx.listener(move |this, _, _, cx| this.add_to_chat(prompt.clone(), cx)),
                ))
            })
            .when_some(resolve, |this, (id, resolved)| {
                let label = if resolved { "Unresolve" } else { "Resolve" };
                this.child(
                    button("resolve", label)
                        .disabled(self.busy(cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // Another conversation may just have moved here.
                            if !this.reading.settling {
                                this.run(
                                    PrAction::ResolveThread {
                                        id: id.clone(),
                                        resolved: !resolved,
                                    },
                                    cx,
                                )
                            }
                        })),
                )
            })
            .child(
                button("chat", "Add to chat").on_click(
                    cx.listener(move |this, _, _, cx| this.add_to_chat(chat.clone(), cx)),
                ),
            )
            .when(!url.is_empty(), |this| {
                this.child(
                    Button::new(SharedString::from(format!("pr-open-note-{key}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ExternalLink)
                        .accessibility_label("Open comment in the browser")
                        .tooltip("Open in browser")
                        .on_click(move |_, _, cx| super::open_link(&url, cx)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, at: &str, is_bot: bool) -> PrNote {
        PrNote {
            id: id.into(),
            author: "ana".into(),
            is_bot,
            trusted: true,
            body: "Rename this.".into(),
            url: String::new(),
            at: at.into(),
        }
    }

    fn thread(resolved: bool) -> PrThread {
        PrThread {
            id: "T".into(),
            path: "src/lib.rs".into(),
            line: Some(12),
            old_side: false,
            resolved,
            outdated: false,
            notes: vec![note("1", "2026-01-02T00:00:00Z", false)],
        }
    }

    #[test]
    fn newest_first_and_bots_and_resolved_stay_hidden_until_asked() {
        let activity = PrActivity {
            threads: vec![thread(true)],
            comments: vec![
                note("2", "2026-01-01T00:00:00Z", false),
                note("3", "2026-01-03T00:00:00Z", true),
            ],
            reviews: vec![PrReview {
                note: PrNote {
                    body: String::new(),
                    ..note("4", "2026-01-04T00:00:00Z", false)
                },
                outcome: Some(ReviewOutcome::Commented),
                commit: None,
            }],
            truncated: false,
        };
        let all = conversations(&activity);
        let ids = |list: &[Conversation<'_>]| {
            list.iter()
                .map(|c| c.first().unwrap().id.clone())
                .collect::<Vec<_>>()
        };
        // The empty review is not a conversation.
        assert_eq!(ids(&all), ["3", "1", "2"]);
        assert_eq!(ids(&filtered(&all, false, false)), ["2"]);
        assert_eq!(ids(&filtered(&all, true, true)), ["3", "1", "2"]);
    }

    #[test]
    fn a_thread_names_its_line_and_an_empty_list_says_why() {
        assert_eq!(place(&thread(false)), "src/lib.rs:12");
        assert_eq!(
            place(&PrThread {
                line: None,
                ..thread(false)
            }),
            "src/lib.rs"
        );
        assert_eq!(empty_text(0), "No comments yet.");
        assert_eq!(empty_text(1), "The only comment is hidden by the filter.");
        assert_eq!(empty_text(3), "All 3 comments are hidden by the filter.");
        assert_eq!(preview("  a\n b  "), "a b");
    }
}
