//! The Timeline tab: when the pull request was opened, its commits, reviews and conversations,
//! and how it ended.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex,
    spinner::Spinner, v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::{TimelineEvent, timeline};
use perihelion_git::{PrDetail, PrHost, PrReview, ReviewDecision, ReviewOutcome};

use super::comments::Conversation;
use super::header::commit_count;
use super::summary::avatar;
use super::{Load, PrView, age};
use crate::motion::Button;
use crate::theme;

/// From this width the order switch has its words beside its icon.
const WIDE_ORDER: f32 = 640.;
/// How many events show before the reader asks for older ones.
const PAGE: usize = 50;

/// The words for a review in the timeline.
fn verdict(review: &PrReview, stale: bool) -> &'static str {
    match (review.outcome, stale) {
        (Some(ReviewOutcome::Approved), false) => "approved",
        (Some(ReviewOutcome::Approved), true) => "Approved, before the latest commits",
        (Some(ReviewOutcome::ChangesRequested), false) => "changes requested",
        (Some(ReviewOutcome::ChangesRequested), true) => {
            "Changes requested, before the latest commits"
        }
        (Some(ReviewOutcome::Dismissed), false) => "review dismissed",
        (Some(ReviewOutcome::Dismissed), true) => "Review dismissed, before the latest commits",
        (Some(ReviewOutcome::Commented) | None, _) => "reviewed",
    }
}

impl PrView {
    /// The counts and the order switch beside the tabs.
    pub(super) fn render_timeline_status(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut facts = Vec::new();
        if let Load::Ready(activity) = &self.activity {
            let n = activity.comments.len()
                + activity
                    .threads
                    .iter()
                    .map(|t| t.notes.len())
                    .sum::<usize>()
                + activity
                    .reviews
                    .iter()
                    .filter(|r| !r.note.body.trim().is_empty())
                    .count();
            let s = if n == 1 { "" } else { "s" };
            let more = if activity.truncated { "+" } else { "" };
            facts.push(format!("{n}{more} comment{s}"));
        }
        facts.push(commit_count(detail));
        let decision = match detail.decision {
            Some(ReviewDecision::Approved) => Some("Approved"),
            Some(ReviewDecision::ChangesRequested) => Some("Changes requested"),
            Some(ReviewDecision::ReviewRequired) => Some("Review required"),
            None => None,
        };
        facts.extend(decision.map(str::to_string));
        // The header already counts the commits.
        if self.compact() {
            facts.truncate(1);
        }
        let order = if self.reading.timeline_oldest {
            "Oldest first"
        } else {
            "Newest first"
        };
        h_flex()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(facts.join(" \u{b7} ")),
            )
            .child(
                Button::new("pr-timeline-order")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::ArrowDownUp)
                    .accessibility_label(order)
                    .tooltip(order)
                    .when(f32::from(self.width) >= WIDE_ORDER, |this| {
                        this.label(order)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reading.timeline_oldest = !this.reading.timeline_oldest;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    pub(super) fn render_timeline(
        &mut self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let background = cx.theme().background;
        let gitlab = detail.repository.host == PrHost::GitLab;
        let term = if gitlab {
            "Merge request"
        } else {
            "Pull request"
        };
        let (activity, notice) = match &self.activity {
            Load::Ready(activity) => {
                let cut = activity
                    .truncated
                    .then(|| "This conversation is only partially loaded.".to_string());
                (Some(activity.clone()), cut.map(|text| (text, false)))
            }
            Load::Failed(error) => (
                None,
                Some((
                    format!("Could not load pull request activity. {error}"),
                    true,
                )),
            ),
            _ => (None, None),
        };
        let loading = matches!(self.activity, Load::Loading);
        let mut events = timeline(detail, activity.as_ref(), true);
        let total = events.len();
        events.truncate(PAGE + self.reading.timeline_more);
        let hidden = total - events.len();
        let oldest = self.reading.timeline_oldest;
        if oldest {
            events.reverse();
        }

        let marker = |content: AnyElement| {
            div().flex_none().w(px(48.)).child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded_full()
                    .bg(background)
                    .text_color(muted)
                    .child(content),
            )
        };
        let mut rows = Vec::new();
        for event in events {
            let when = age(event.at());
            let small = move |text: String| div().text_xs().text_color(muted).child(text);
            let (icon, body): (AnyElement, AnyElement) = match event {
                TimelineEvent::Opened { author, .. } => (
                    Icon::new(IconName::GitPullRequestArrow)
                        .size_3p5()
                        .into_any_element(),
                    v_flex()
                        .text_xs()
                        .child(
                            div()
                                .font_medium()
                                .child(format!("{author} \u{b7} {term} opened")),
                        )
                        .child(small(when))
                        .into_any_element(),
                ),
                TimelineEvent::Merged { .. } => (
                    Icon::new(IconName::GitMerge).size_3p5().into_any_element(),
                    v_flex()
                        .text_xs()
                        .child(div().font_medium().child(format!("{term} merged")))
                        .child(small(when))
                        .into_any_element(),
                ),
                TimelineEvent::Closed { .. } => (
                    Icon::new(IconName::GitPullRequestClosed)
                        .size_3p5()
                        .into_any_element(),
                    v_flex()
                        .text_xs()
                        .child(div().font_medium().child(format!("{term} closed")))
                        .child(small(when))
                        .into_any_element(),
                ),
                TimelineEvent::Commit(commit) => {
                    let short: String = commit.oid.chars().take(7).collect();
                    let oid = commit.oid.clone();
                    let subject = if commit.subject.is_empty() {
                        "Untitled commit".to_string()
                    } else {
                        commit.subject.clone()
                    };
                    (
                        Icon::new(IconName::GitCommitHorizontal)
                            .size_3p5()
                            .into_any_element(),
                        Button::new(SharedString::from(format!("pr-commit-{}", commit.oid)))
                            .ghost()
                            .xsmall()
                            .w_full()
                            .h_auto()
                            .justify_start()
                            .px_1()
                            .py_0p5()
                            .accessibility_label(format!("View commit {short}"))
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_start()
                                    .child(
                                        div().max_w_full().truncate().font_medium().child(subject),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .text_color(muted)
                                            .child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .child(short),
                                            )
                                            .child(when),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.show_commit(Some(oid.clone()), cx)
                            }))
                            .into_any_element(),
                    )
                }
                TimelineEvent::Review { review, stale } => {
                    let note = &review.note;
                    let color = match review.outcome {
                        _ if stale => muted,
                        Some(ReviewOutcome::Approved) => theme::palette(cx).added,
                        Some(ReviewOutcome::ChangesRequested) => cx.theme().danger,
                        _ => muted,
                    };
                    let text = (!note.body.trim().is_empty())
                        .then(|| self.markdown(format!("note:{}", note.id), &note.body, cx));
                    let pr = Self::pr_ref(detail);
                    let actions = text.is_some().then(|| {
                        self.conversation_actions(detail, Conversation::Review(review), &pr, cx)
                    });
                    (
                        avatar(&note.author, px(24.), None, cx),
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .text_xs()
                                    .child(div().font_medium().child(note.author.clone()))
                                    .child(div().text_color(color).child(verdict(review, stale))),
                            )
                            .child(small(when))
                            .when_some(text, |this, text| this.child(div().text_sm().child(text)))
                            .children(actions)
                            .into_any_element(),
                    )
                }
                TimelineEvent::Comment(comment) => (
                    avatar(&comment.author, px(24.), None, cx),
                    self.render_conversation(detail, Conversation::Comment(comment), cx),
                ),
                TimelineEvent::Thread(thread) => (
                    Icon::new(IconName::MessageSquare)
                        .size_3p5()
                        .into_any_element(),
                    self.render_conversation(detail, Conversation::Thread(thread), cx),
                ),
            };
            rows.push(
                h_flex()
                    .relative()
                    .items_start()
                    .min_w_0()
                    .child(marker(icon))
                    .child(div().flex_1().min_w_0().pt_1().child(body))
                    .into_any_element(),
            );
        }
        if hidden > 0 {
            let step = hidden.min(PAGE);
            let s = if step == 1 { "" } else { "s" };
            let pager = h_flex()
                .justify_center()
                .child(
                    Button::new("pr-timeline-more")
                        .ghost()
                        .xsmall()
                        .label(format!("Show {step} older event{s} ({hidden} hidden)"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reading.timeline_more += PAGE;
                            cx.notify();
                        })),
                )
                .into_any_element();
            if oldest {
                rows.insert(0, pager);
            } else {
                rows.push(pager);
            }
        }

        let info = |text: String| div().text_xs().text_color(muted).child(text);
        v_flex()
            .w_full()
            .max_w(px(768.))
            .mx_auto()
            .px_4()
            .pt_4()
            // Room for the comment button.
            .pb(px(56.))
            .gap_3()
            .when_some(notice, |this, (text, failed)| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(if failed {
                            info(text).text_color(cx.theme().danger)
                        } else {
                            info(text)
                        })
                        .when(failed, |this| {
                            this.child(
                                h_flex().child(
                                    Button::new("pr-timeline-retry")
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
                        }),
                )
            })
            .when(loading, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(Spinner::new().xsmall())
                        .child(info("Loading comments\u{2026}".into())),
                )
            })
            .when(detail.commits_truncated, |this| {
                this.child(info("Only the newest 100 commits are shown.".into()))
            })
            .child(
                v_flex()
                    .relative()
                    .gap_5()
                    .child(
                        div()
                            .absolute()
                            .left(px(15.))
                            .top(px(12.))
                            .bottom(px(24.))
                            .w(px(1.))
                            .bg(border),
                    )
                    .children(rows),
            )
            .into_any_element()
    }
}
