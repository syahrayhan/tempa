//! The review that goes with the line comments, and replies to conversations.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex,
    input::Textarea, tab::TabBar, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};
use tempa_git::{PrAction, PrDetail, PrHost, PrState, ReviewResult, ReviewSubmission, Verdict};

use super::drafts::{Field, Sending};
use super::{Load, PrView, PrViewEvent};
use crate::motion::Button;
use crate::theme;

/// The verdicts the reader can give. Their own pull request, or a finished one, takes comments
/// only; GitLab has no request for changes.
fn verdicts(detail: &PrDetail) -> Vec<(Verdict, &'static str)> {
    let mut all = vec![(Verdict::Comment, "Comment")];
    let own = detail.viewer.is_empty() || detail.viewer == detail.author;
    if !own && matches!(detail.state, PrState::Open | PrState::Draft) {
        all.push((Verdict::Approve, "Approve"));
        if detail.repository.host == PrHost::GitHub {
            all.push((Verdict::RequestChanges, "Request changes"));
        }
    }
    all
}

/// An approval says enough; anything else needs words or line comments.
fn can_submit(verdict: Verdict, summary: &str, comments: usize) -> bool {
    verdict == Verdict::Approve || !summary.trim().is_empty() || comments > 0
}

/// What a review that did not get through says.
fn review_failure(result: &ReviewResult, comments: usize) -> Option<String> {
    let error = result.error.as_ref()?;
    let posted = result.posted.len();
    let mut text = if error.unsure {
        "The host gave no clear answer, so the review may have been submitted. Check the \
         conversation before you submit it again."
            .to_string()
    } else {
        "The host refused the review. Your draft is still here to try again.".to_string()
    };
    if posted > 0 {
        text.push_str(&format!(
            " {posted} of {comments} line comments were posted."
        ));
    }
    if result.body_posted {
        text.push_str(" The summary was posted.");
    }
    Some(format!("{text} {}", error.message))
}

impl PrView {
    /// What is being sent for pull request `number`, from any view of it.
    pub(super) fn sending(&self, number: u64, cx: &App) -> Option<Sending> {
        self.shared
            .get(&number)
            .and_then(|(shared, _)| shared.read(cx).sending.clone())
    }

    /// The review form in the composer.
    pub(super) fn review_form(
        &mut self,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let detail = match &self.detail {
            Load::Ready(detail) if detail.info.number == number => detail.clone(),
            _ => return div().into_any_element(),
        };
        let Some(shared) = self.shared.get(&number).map(|(shared, _)| shared.clone()) else {
            return div().into_any_element();
        };
        let me = cx.entity_id();
        let input = shared.update(cx, |shared, cx| {
            shared.owner = Some(me);
            shared.input(
                Field::Summary,
                "Summarize your review (optional)",
                (3, 8),
                window,
                cx,
            )
        });
        let offered = verdicts(&detail);
        let state = shared.read(cx);
        let verdict = offered
            .iter()
            .map(|(verdict, _)| *verdict)
            .find(|verdict| *verdict == state.verdict)
            .unwrap_or_default();
        let comments = state.drafts.comments.len();
        let older = (comments > 0 && state.drafts.head != self.head(&detail))
            .then(|| state.drafts.head.chars().take(7).collect::<String>());
        let submitting = state.sending == Some(Sending::Review);
        let save_error = state.save_error.clone();
        let ready = can_submit(verdict, &input.read(cx).value(), comments);
        let busy = self.busy(cx);
        let muted = cx.theme().muted_foreground;
        let note = |text: String| div().text_xs().text_color(muted).child(text);
        let selected = offered.iter().position(|(v, _)| *v == verdict).unwrap_or(0);
        let picks = offered.clone();
        let approve = PrAction::Approve {
            head: self.head(&detail),
        };
        // Approving takes a second press, as in the header.
        let key = ("pr-review-submit", Some(approve));
        let armed = verdict == Verdict::Approve && self.armed(&key);
        let label = if submitting {
            "Submitting..."
        } else if armed {
            "Confirm approve?"
        } else {
            "Submit review"
        };
        let submit = Button::new("pr-review-submit")
            .primary()
            .xsmall()
            .label(label)
            .loading(submitting)
            .disabled(busy || !ready)
            .on_click(cx.listener(move |this, _, _, cx| this.press_submit(number, cx)));
        let submit = self.disarm_outside(submit, armed, cx);
        v_flex()
            .gap_2()
            .when(offered.len() > 1, |this| {
                this.child(
                    TabBar::new("pr-verdict")
                        .segmented()
                        .xsmall()
                        .selected_index(selected)
                        .children(offered.iter().map(|(_, label)| *label))
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            if let (Some((verdict, _)), Some((shared, _))) =
                                (picks.get(*ix), this.shared.get(&number))
                            {
                                let verdict = *verdict;
                                shared.update(cx, |shared, cx| {
                                    shared.verdict = verdict;
                                    cx.notify();
                                });
                            }
                            this.confirm.disarm();
                        })),
                )
            })
            // Locked while it is sent.
            .child(
                Textarea::new(&input)
                    .readonly(submitting)
                    .aria_label("Review summary"),
            )
            .when(comments > 0, |this| {
                let s = if comments == 1 { "" } else { "s" };
                this.child(note(format!("{comments} line comment{s} pending")))
            })
            .when_some(older, |this, short| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme::palette(cx).warning)
                        .child(format!(
                            "The line comments were written on {short} and are posted to that \
                             commit."
                        )),
                )
            })
            .when(!ready, |this| {
                this.child(note("Summarize your review or add line comments.".into()))
            })
            .when_some(save_error, |this, error| {
                this.child(div().text_xs().text_color(cx.theme().danger).child(error))
            })
            .child(h_flex().justify_end().child(submit))
            .into_any_element()
    }

    /// Drops every pending line comment.
    pub(super) fn discard_button(&self, number: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (shared, _) = self.shared.get(&number)?;
        let state = shared.read(cx);
        if state.drafts.comments.is_empty() {
            return None;
        }
        Some(
            Button::new("pr-review-discard")
                .ghost()
                .xsmall()
                .icon(IconName::Trash)
                .accessibility_label("Discard pending line comments")
                .tooltip("Discard pending line comments")
                .disabled(state.sending.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.reading.settling {
                        return;
                    }
                    if let Some((shared, _)) = this.shared.get(&number) {
                        shared.update(cx, |shared, cx| {
                            let ids: Vec<u64> =
                                shared.drafts.comments.iter().map(|c| c.id).collect();
                            shared.remove_comments(&ids, cx);
                        });
                    }
                }))
                .into_any_element(),
        )
    }

    /// A press of "Submit review" or Cmd/Ctrl+Enter. Approving takes a second one.
    pub(super) fn press_submit(&mut self, number: u64, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        if self.reading.settling || detail.info.number != number {
            return;
        }
        let Some((shared, _)) = self.shared.get(&number) else {
            return;
        };
        let approves = shared.read(cx).verdict == Verdict::Approve
            && verdicts(detail).iter().any(|(v, _)| *v == Verdict::Approve);
        let key = (
            "pr-review-submit",
            Some(PrAction::Approve {
                head: self.head(detail),
            }),
        );
        if !approves || self.press(key, cx) {
            self.submit_review(number, cx);
        }
    }

    fn submit_review(&mut self, number: u64, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        if detail.info.number != number || self.busy(cx) {
            return;
        }
        let Some(shared) = self.shared.get(&number).map(|(shared, _)| shared.clone()) else {
            return;
        };
        let state = shared.read(cx);
        let verdict = verdicts(detail)
            .into_iter()
            .map(|(verdict, _)| verdict)
            .find(|verdict| *verdict == state.verdict)
            .unwrap_or_default();
        let body = state.typed(&Field::Summary);
        let comments = state.drafts.comments.clone();
        if !can_submit(verdict, &body, comments.len()) {
            return;
        }
        let head = if comments.is_empty() {
            self.head(detail)
        } else {
            state.drafts.head.clone()
        };
        let review = ReviewSubmission {
            verdict,
            body: body.clone(),
            comments,
            head,
        };
        let repository = detail.repository.clone();
        shared.update(cx, |shared, cx| {
            shared.sending = Some(Sending::Review);
            cx.notify();
        });
        self.status = None;
        self.confirm.disarm();
        let dir = self.worktree.clone();
        // Detached: what was posted is dropped from the drafts even when this view is gone.
        cx.spawn(async move |this, cx| {
            let count = review.comments.len();
            let result = cx
                .background_spawn(async move {
                    tempa_git::submit_review(&dir, &repository, number, &review).unwrap_or_else(
                        |error| ReviewResult {
                            error: Some(tempa_git::ReviewError {
                                message: super::error_text(error),
                                unsure: false,
                            }),
                            ..ReviewResult::default()
                        },
                    )
                })
                .await;
            shared.update(cx, |shared, cx| shared.finish_review(&result, &body, cx));
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match review_failure(&result, count) {
                    Some(text) => (Some(number), true, text.into()),
                    None => {
                        this.reading.composer_open = false;
                        (Some(number), false, SharedString::from("Review submitted"))
                    }
                });
                this.sent(number, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// After something reached the host: it is read again.
    fn sent(&mut self, number: u64, cx: &mut Context<Self>) {
        self.force_activity = true;
        cx.emit(PrViewEvent::Changed(number));
        self.load(cx);
    }

    fn open_reply(
        &mut self,
        number: u64,
        thread: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((shared, _)) = self.shared.get(&number) else {
            return;
        };
        let me = cx.entity_id();
        shared.update(cx, |shared, cx| {
            shared.owner = Some(me);
            let input = shared.input(Field::Reply(thread.clone()), "Reply", (2, 8), window, cx);
            input.update(cx, |state, cx| state.focus(window, cx));
            shared.replying.insert(thread);
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn submit_reply(&mut self, number: u64, thread: String, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        if detail.info.number != number || self.busy(cx) {
            return;
        }
        let Some(shared) = self.shared.get(&number).map(|(shared, _)| shared.clone()) else {
            return;
        };
        let field = Field::Reply(thread.clone());
        let body = shared.read(cx).typed(&field);
        if body.is_empty() {
            return;
        }
        let repository = detail.repository.clone();
        shared.update(cx, |shared, cx| {
            shared.sending = Some(Sending::Reply(thread.clone()));
            shared.reply_errors.remove(&thread);
            cx.notify();
        });
        let dir = self.worktree.clone();
        cx.spawn(async move |this, cx| {
            let (id, text) = (thread.clone(), body.clone());
            let result = cx
                .background_spawn(async move {
                    tempa_git::reply_to_thread(&dir, &repository, number, &id, &text)
                })
                .await;
            shared.update(cx, |shared, cx| {
                shared.sending = None;
                match result {
                    Ok(()) => {
                        shared.clear_sent(field, &body, cx);
                        shared.replying.remove(&thread);
                    }
                    Err(error) => {
                        let text = if error.unsure() {
                            "The host gave no clear answer, so the reply may have been posted. \
                             Check the conversation before you post it again."
                                .to_string()
                        } else {
                            format!("Could not post the reply. {}", super::error_text(error))
                        };
                        shared.reply_errors.insert(thread, text.into());
                    }
                }
                cx.notify();
            });
            let _ = this.update(cx, |this, cx| this.sent(number, cx));
        })
        .detach();
        cx.notify();
    }

    /// The reply button of a thread, or its box while it is open.
    pub(super) fn render_reply(
        &self,
        number: u64,
        thread: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (shared, _) = self.shared.get(&number)?;
        let state = shared.read(cx);
        let id = thread.to_string();
        let input = state
            .replying
            .contains(thread)
            .then(|| state.existing(&Field::Reply(id.clone())))
            .flatten();
        let Some(input) = input else {
            let kept = !state.typed(&Field::Reply(id.clone())).is_empty();
            return Some(
                h_flex()
                    .child(
                        Button::new(SharedString::from(format!("pr-reply-{thread}")))
                            .ghost()
                            .xsmall()
                            .label(if kept { "Reply (draft)" } else { "Reply" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_reply(number, id.clone(), window, cx)
                            })),
                    )
                    .into_any_element(),
            );
        };
        let replying = state.sending == Some(Sending::Reply(id.clone()));
        let error = state.reply_errors.get(thread).cloned();
        let empty = input.read(cx).value().trim().is_empty();
        let busy = self.busy(cx);
        let (cancel, send) = (id.clone(), id.clone());
        Some(
            v_flex()
                .gap_1p5()
                .child(
                    Textarea::new(&input)
                        .readonly(replying)
                        .aria_label("Reply to this conversation"),
                )
                .when_some(error, |this, error| {
                    this.child(div().text_xs().text_color(cx.theme().danger).child(error))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new(SharedString::from(format!("pr-reply-cancel-{thread}")))
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .disabled(replying)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some((shared, _)) = this.shared.get(&number) {
                                        shared.update(cx, |shared, cx| {
                                            shared.replying.remove(&cancel);
                                            cx.notify();
                                        });
                                    }
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("pr-reply-send-{thread}")))
                                .primary()
                                .xsmall()
                                .label(if replying { "Replying..." } else { "Reply" })
                                .loading(replying)
                                .disabled(busy || empty)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.reading.settling {
                                        this.submit_reply(number, send.clone(), cx);
                                    }
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempa_git::ReviewError;

    #[test]
    fn only_an_approval_may_be_empty_and_a_failure_says_what_got_through() {
        assert!(can_submit(Verdict::Approve, "", 0));
        assert!(!can_submit(Verdict::Comment, "  ", 0));
        assert!(can_submit(Verdict::Comment, "", 1));
        assert!(can_submit(Verdict::RequestChanges, "no", 0));
        let failed = |unsure| ReviewResult {
            posted: vec![1],
            body_posted: false,
            error: Some(ReviewError {
                message: "HTTP 422".into(),
                unsure,
            }),
        };
        let text = review_failure(&failed(false), 3).unwrap();
        assert!(text.contains("still here") && text.contains("1 of 3") && text.ends_with("422"));
        assert!(
            review_failure(&failed(true), 3)
                .unwrap()
                .contains("may have been submitted")
        );
        assert_eq!(review_failure(&ReviewResult::default(), 0), None);
    }
}
