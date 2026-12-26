//! The review that goes with the line comments, and replies to conversations.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{ButtonVariant, ButtonVariants as _},
    h_flex,
    input::Textarea,
    tab::TabBar,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_git::{
    DraftComment, PrAction, PrDetail, PrHost, PrState, ReviewResult, ReviewSubmission, Verdict,
};

use super::drafts::{Check, Field, Sending};
use super::{Load, PrView, PrViewEvent};
use crate::motion::Button;
use crate::theme;
use crate::workspace::scrolls_sideways;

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
        let head = self.head(&detail);
        let (fresh, stale): (Vec<DraftComment>, Vec<DraftComment>) = state
            .drafts
            .comments
            .iter()
            .cloned()
            .partition(|comment| comment.head == head);
        let comments = fresh.len();
        let check = state
            .check
            .as_ref()
            .filter(|(of, _)| !stale.is_empty() && *of == head)
            .map(|(_, check)| *check);
        let checking = check == Some(Check::Running);
        let submitting = state.sending == Some(Sending::Review);
        let interrupted = state.interrupted();
        let enough = can_submit(verdict, &input.read(cx).value(), comments);
        let busy = self.busy(cx);
        let muted = cx.theme().muted_foreground;
        let note = |text: String| div().text_xs().text_color(muted).child(text);
        let selected = offered.iter().position(|(v, _)| *v == verdict).unwrap_or(0);
        let picks = offered.clone();
        let approve = PrAction::Approve { head };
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
            .disabled(busy || !enough || checking || interrupted)
            .on_click(cx.listener(move |this, _, _, cx| this.press_submit(number, cx)));
        let submit = self.disarm_outside(submit, armed, cx);
        v_flex()
            .gap_2()
            .when(offered.len() > 1, |this| {
                this.child(
                    div().on_scroll(scrolls_sideways).child(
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
                    ),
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
            // What followed its line to the new commits, to be looked at before it goes.
            .children(fresh.iter().any(|c| c.moved_from.is_some()).then(|| {
                v_flex()
                    .id("pr-moved")
                    .test_support()
                    .children(fresh.iter().filter_map(|draft| {
                        let moved = draft.moved_note()?;
                        Some(note(format!("{}: {moved}", draft.path)))
                    }))
            }))
            .when(checking, |this| {
                this.child(note(
                    "Looking for the line comments in the new commits...".into(),
                ))
            })
            .when(!checking && !stale.is_empty(), |this| {
                let failed = check == Some(Check::Failed);
                this.child(self.stale_comments(number, &stale, failed, cx))
            })
            .when(!enough, |this| {
                this.child(note("Summarize your review or add line comments.".into()))
            })
            .children(self.interrupted_note(number, "pr-sent-form", cx))
            .children(self.save_note(number, "review", cx))
            .child(h_flex().justify_end().child(submit))
            .into_any_element()
    }

    /// Why what is typed on pull request `number` is not being saved, shown beside each box.
    pub(super) fn save_note(&self, number: u64, at: &str, cx: &App) -> Option<AnyElement> {
        let (shared, _) = self.shared.get(&number)?;
        let error = shared.read(cx).save_error.clone()?;
        Some(
            div()
                .id(SharedString::from(format!("pr-save-error-{at}")))
                .test_support()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(error)
                .into_any_element(),
        )
    }

    /// The line comments that stay behind, with what can still be done with each.
    fn stale_comments(
        &self,
        number: u64,
        stale: &[DraftComment],
        unread: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let warning = theme::palette(cx).warning;
        let (title, stays) = match stale.len() {
            1 => ("1 line comment stays behind".to_string(), "it is"),
            n => (format!("{n} line comments stay behind"), "they are"),
        };
        let why = if unread {
            "The new diff could not be read"
        } else {
            "The code changed"
        };
        let cards = stale.iter().map(|draft| {
            let (id, body) = (draft.id, draft.body.clone());
            let short: String = draft.head.chars().take(7).collect();
            v_flex()
                .gap_1()
                .p_2()
                .rounded(px(8.))
                .border_1()
                .border_dashed()
                .border_color(cx.theme().border)
                .child(div().text_xs().text_color(warning).child(why))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{}, written on {short}", draft.place())),
                )
                .child(div().text_sm().child(draft.body.clone()))
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new(("pr-stale-copy", id as usize))
                                .ghost()
                                .xsmall()
                                .label("Copy")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy("pr-stale-copy", body.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new(("pr-stale-discard", id as usize))
                                .ghost()
                                .xsmall()
                                .label("Discard")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.discard_comment(number, id, cx)
                                })),
                        ),
                )
        });
        v_flex()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .text_color(warning)
                    .child(format!("{title}: {stays} not sent.")),
            )
            .child(
                v_flex()
                    .id("pr-stale")
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .gap_1p5()
                    .children(cards),
            )
            .into_any_element()
    }

    /// Drops one line comment the reader pressed the discard button of.
    pub(super) fn discard_comment(&mut self, number: u64, id: u64, cx: &mut Context<Self>) {
        if self.reading.settling {
            return;
        }
        if let Some((shared, _)) = self.shared.get(&number) {
            shared.update(cx, |shared, cx| shared.remove_comments(&[id], cx));
        }
    }

    /// Looks for the line comments of older commits in the diff of the head on screen.
    pub(super) fn check_drafts(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let (number, head) = (detail.info.number, self.head(detail));
        let repository = detail.repository.clone();
        let Some(shared) = self.shared.get(&number).map(|(shared, _)| shared.clone()) else {
            return;
        };
        let state = shared.read(cx);
        let looked = state
            .check
            .as_ref()
            .is_some_and(|(of, check)| *of == head && *check != Check::Failed);
        let stale: Vec<DraftComment> = state
            .drafts
            .comments
            .iter()
            .filter(|comment| comment.head != head)
            .cloned()
            .collect();
        if looked || stale.is_empty() {
            return;
        }
        let revision = shared.update(cx, |shared, cx| shared.start_check(head.clone(), cx));
        let dir = self.worktree.clone();
        cx.spawn(async move |_, cx| {
            let wanted = head.clone();
            let looked_for = stale.clone();
            let moved = cx
                .background_spawn(async move {
                    let diff = perihelion_git::pr_diff(&dir, &repository, number, None)
                        .map_err(super::error_text)?;
                    if diff.head != wanted {
                        return Err("there are newer commits".to_string());
                    }
                    Ok(perihelion_git::moved_drafts(&diff.patch, &stale, &wanted))
                })
                .await;
            shared.update(cx, |shared, cx| {
                shared.checked(head, revision, &looked_for, moved, cx)
            });
        })
        .detach();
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
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_to_discard(number, false, window, cx)
                }))
                .into_any_element(),
        )
    }

    /// Asks before every pending line comment goes, and with a review that was cut off
    /// (`sent_off`) its summary too.
    fn ask_to_discard(
        &mut self,
        number: u64,
        sent_off: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reading.settling {
            return;
        }
        let Some((shared, _)) = self.shared.get(&number) else {
            return;
        };
        // The drafts are this pull request's own, whatever is shown when "Discard" is pressed.
        let shared = shared.downgrade();
        let count = self.shared[&number].0.read(cx).drafts.comments.len();
        let comments = match count {
            1 => "1 line comment".to_string(),
            n => format!("{n} line comments"),
        };
        let (title, description) = if sent_off {
            (
                "Discard this review?",
                format!("Its summary and {comments} are deleted. This cannot be undone."),
            )
        } else {
            (
                "Discard pending line comments?",
                format!("{comments} will be deleted. This cannot be undone."),
            )
        };
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let shared = shared.clone();
            alert
                .title(title)
                .description(description.clone())
                .confirm()
                .ok_text("Discard")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let _ = shared.update(cx, |shared, cx| {
                        if sent_off {
                            shared.decide_interrupted(true, cx);
                        } else if shared.sending != Some(Sending::Review) {
                            shared.drafts.comments.clear();
                            shared.save(cx);
                            cx.notify();
                        }
                    });
                    true
                })
        });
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
        if shared.read(cx).interrupted() {
            return;
        }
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
        let head = self.head(detail);
        // Comments on code that changed stay behind.
        let comments: Vec<DraftComment> = state
            .drafts
            .comments
            .iter()
            .filter(|comment| comment.head == head)
            .cloned()
            .collect();
        let checking = state.check == Some((head.clone(), Check::Running))
            && comments.len() < state.drafts.comments.len();
        if checking || state.interrupted() || !can_submit(verdict, &body, comments.len()) {
            return;
        }
        let review = ReviewSubmission {
            verdict,
            body: body.clone(),
            comments,
            head,
        };
        let repository = detail.repository.clone();
        let marked = shared.update(cx, |shared, cx| {
            shared.sending = Some(Sending::Review);
            shared.mark_in_flight(cx)
        });
        self.status = None;
        self.confirm.disarm();
        let dir = self.worktree.clone();
        // Detached: what was posted is dropped from the drafts even when this view is gone.
        cx.spawn(async move |this, cx| {
            let count = review.comments.len();
            let refused = |message: String| ReviewResult {
                error: Some(perihelion_git::ReviewError {
                    message,
                    unsure: false,
                }),
                ..ReviewResult::default()
            };
            let saved = marked.recv().await.unwrap_or(false);
            let result = if saved {
                let (tx, rx) = async_channel::unbounded();
                let work = cx.background_spawn(async move {
                    // Dropped with the call, which ends the loop below.
                    let mut report = move |part| {
                        let _ = tx.try_send(part);
                    };
                    perihelion_git::submit_review(&dir, &repository, number, &review, &mut report)
                        .unwrap_or_else(|error| refused(super::error_text(error)))
                });
                // Each part is saved as gone while the next is sent.
                while let Ok(part) = rx.recv().await {
                    shared.update(cx, |shared, cx| shared.posted(part, &body, cx));
                }
                work.await
            } else {
                refused(String::new())
            };
            shared.update(cx, |shared, cx| shared.finish_review(&result, &body, cx));
            let _ = this.update(cx, |this, cx| {
                if !saved {
                    let text = "Nothing was sent: the draft could not be saved.";
                    this.status = Some((Some(number), true, text.into()));
                    cx.notify();
                    return;
                }
                this.review_done(number, &result, count, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Says how the review of pull request `number` with `count` line comments ended. Another
    /// one may be on screen by now, and its composer stays as it is.
    pub(super) fn review_done(
        &mut self,
        number: u64,
        result: &ReviewResult,
        count: usize,
        cx: &mut Context<Self>,
    ) {
        self.status = Some(match review_failure(result, count) {
            Some(text) => (Some(number), true, text.into()),
            None => {
                if self.shown_number() == Some(number) {
                    self.reading.composer_open = false;
                }
                (Some(number), false, SharedString::from("Review submitted"))
            }
        });
        self.sent(number, cx);
    }

    /// Asks what to do with a review that may have been submitted already.
    pub(super) fn interrupted_note(
        &self,
        number: u64,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Load::Ready(detail) = &self.detail else {
            return None;
        };
        let (shared, _) = self.shared.get(&number)?;
        if detail.info.number != number || !shared.read(cx).interrupted() {
            return None;
        }
        let host = if detail.repository.host == PrHost::GitLab {
            "GitLab"
        } else {
            "GitHub"
        };
        let decide = |discard: bool, label: &'static str| {
            Button::new(SharedString::from(format!("{id}-{discard}")))
                .outline()
                .xsmall()
                .label(label)
        };
        Some(
            v_flex()
                .gap_1p5()
                .text_xs()
                .child(div().text_color(theme::palette(cx).warning).child(format!(
                    "This review may have been submitted. Check it on {host} first."
                )))
                .child(
                    h_flex()
                        .gap_2()
                        .child(decide(false, "Send again").on_click(
                            cx.listener(move |this, _, _, cx| this.send_again(number, cx)),
                        ))
                        .child(decide(true, "Discard").on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.ask_to_discard(number, true, window, cx)
                            },
                        ))),
                )
                .into_any_element(),
        )
    }

    /// Lets the cut-off review be submitted again.
    fn send_again(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.reading.settling {
            return;
        }
        if let Some((shared, _)) = self.shared.get(&number) {
            shared.update(cx, |shared, cx| shared.decide_interrupted(false, cx));
        }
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
                    perihelion_git::reply_to_thread(&dir, &repository, number, &id, &text)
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
        let unsaved = self.save_note(number, thread, cx);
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
                .children(unsaved)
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
    use perihelion_git::ReviewError;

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
