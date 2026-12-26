//! The Summary tab: reviewers, labels, description, checks and comments.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex,
    tab::TabBar, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_git::{PrDetail, ReviewDecision, ReviewOutcome, Reviewer};

use super::pickers::Kind;
use super::{DetailTab, PrView, Reading};
use crate::motion::Button;
use crate::theme;
use crate::workspace::scrolls_sideways;

/// The initial of `login` in a circle. GitHub pictures are not fetched.
pub(super) fn avatar(login: &str, size: Pixels, ring: Option<Hsla>, cx: &App) -> AnyElement {
    let initial = login
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    div()
        .flex()
        .flex_none()
        .size(size)
        .rounded_full()
        .items_center()
        .justify_center()
        .bg(theme::palette(cx).inset)
        .text_color(cx.theme().foreground)
        .text_size(size * 0.55)
        .when_some(ring, |this, color| this.border_1().border_color(color))
        .child(initial)
        .into_any_element()
}

/// The words for a reviewer's verdict.
fn verdict(reviewer: &Reviewer) -> &'static str {
    match reviewer.outcome {
        Some(ReviewOutcome::Approved) if reviewer.stale => "Approved earlier changes",
        Some(ReviewOutcome::Approved) => "Approved",
        Some(ReviewOutcome::ChangesRequested) => "Changes requested",
        Some(ReviewOutcome::Dismissed) => "Review dismissed",
        Some(ReviewOutcome::Commented) => "Commented",
        None => "Review requested",
    }
}

/// A labelled row above the sections.
fn fact(icon: IconName, label: &'static str, cx: &App) -> gpui_kit::Div {
    h_flex()
        .px_4()
        .py_1()
        .gap_2()
        .items_start()
        .text_xs()
        .child(
            h_flex()
                .flex_none()
                .w(px(96.))
                .h(px(20.))
                .gap_1p5()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(icon).size_3())
                .child(label),
        )
}

impl PrView {
    pub(super) fn render_tab_bar(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        // The guide is a tab only while review guides are on.
        let tabs: Vec<(DetailTab, &str)> = [
            Some((DetailTab::Summary, "Summary")),
            self.guides_on.then_some((DetailTab::Guide, "Guide")),
            Some((DetailTab::Timeline, "Timeline")),
            Some((DetailTab::Code, "Code")),
            // Only when the runs left something; the open tab stays.
            (self.artifacts_of(detail).is_some() || self.reading.tab == DetailTab::Artifacts)
                .then_some((DetailTab::Artifacts, "Artifacts")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let selected = tabs
            .iter()
            .position(|(tab, _)| *tab == self.reading.tab)
            .unwrap_or_default();
        let status = match self.reading.tab {
            DetailTab::Summary => Some(self.render_checks_button(detail, cx)),
            DetailTab::Timeline => Some(self.render_timeline_status(detail, cx)),
            // The diff has a toolbar of its own, and the guide its own rail.
            DetailTab::Guide | DetailTab::Code | DetailTab::Artifacts => None,
        };
        h_flex()
            .flex_none()
            .px_4()
            .py_2()
            .gap_2()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_none().on_scroll(scrolls_sideways).child(
                    TabBar::new("pr-tabs")
                        .segmented()
                        .xsmall()
                        .selected_index(selected)
                        .children(tabs.iter().map(|(_, label)| *label))
                        .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                            let Some((tab, _)) = tabs.get(*ix) else {
                                return;
                            };
                            this.reading.tab = *tab;
                            // J and K work as soon as the guide is up.
                            if *tab == DetailTab::Guide {
                                this.guide.focus.focus(window, cx);
                                // An agent may have asked for one since.
                                this.load_guide(cx);
                            }
                            // Each tab is read from its top.
                            this.scroll = ScrollHandle::new();
                            this.confirm.disarm();
                            cx.notify();
                        })),
                ),
            )
            .children(status)
            .into_any_element()
    }

    fn render_reviewers(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let decision = match detail.decision {
            Some(ReviewDecision::Approved) => Some(("Approved", palette.added)),
            Some(ReviewDecision::ChangesRequested) => {
                Some(("Changes requested", cx.theme().danger))
            }
            Some(ReviewDecision::ReviewRequired) => Some(("Awaiting review", muted)),
            None => None,
        };
        let faces = detail.reviewers.iter().enumerate().map(|(ix, reviewer)| {
            let ring = match reviewer.outcome {
                Some(ReviewOutcome::Approved) if !reviewer.stale => Some(palette.added),
                Some(ReviewOutcome::ChangesRequested) => Some(cx.theme().danger),
                _ => Some(cx.theme().border),
            };
            let tip: SharedString = format!("{}: {}", reviewer.login, verdict(reviewer)).into();
            div()
                .id(("pr-reviewer", ix))
                .aria_label(tip.clone())
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .child(avatar(&reviewer.login, px(20.), ring, cx))
        });
        fact(IconName::Users, "Reviewers", cx)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(20.))
                    .flex_wrap()
                    .gap_1()
                    .children(faces)
                    .when(detail.reviewers.is_empty(), |this| {
                        this.child(div().text_color(muted).child("None"))
                    })
                    .when(
                        detail.can_write
                            && perihelion_git::host_caps(detail.repository.host).ask_review,
                        |this| this.child(self.render_picker(Kind::Reviewers, cx)),
                    ),
            )
            .when_some(decision, |this, (text, color)| {
                this.child(
                    div()
                        .flex_none()
                        .h(px(20.))
                        .content_center()
                        .text_color(color)
                        .child(text),
                )
            })
            .into_any_element()
    }

    fn render_labels(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let chips = detail.labels.iter().map(|label| {
            let color = label
                .color
                .as_deref()
                .and_then(|hex| theme::parse_hex_color(&format!("#{hex}")));
            h_flex()
                .max_w(px(192.))
                .h(px(20.))
                .gap_1()
                .px_1p5()
                .rounded_full()
                .border_1()
                .border_color(cx.theme().border)
                .when_some(color, |this, color| {
                    this.child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                })
                .child(div().min_w_0().truncate().child(label.name.clone()))
        });
        fact(IconName::Tag, "Labels", cx)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(20.))
                    .flex_wrap()
                    .gap_1()
                    .children(chips)
                    .when(detail.labels.is_empty(), |this| {
                        this.child(div().text_color(muted).child("None"))
                    })
                    .when(
                        detail.can_write
                            && perihelion_git::host_caps(detail.repository.host).labels,
                        |this| this.child(self.render_picker(Kind::Labels, cx)),
                    ),
            )
            .into_any_element()
    }

    /// The head of a section: its title opens and closes it.
    fn section_head(
        &self,
        id: &'static str,
        title: String,
        open: bool,
        toggle: fn(&mut Reading),
        trailing: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .px_4()
            .py_2()
            .gap_2()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .px_1()
                    .accessibility_label(title.clone())
                    .aria_expanded(open)
                    .child(
                        h_flex()
                            .gap_1()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground)
                            .child(title)
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size_3(),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        toggle(&mut this.reading);
                        cx.notify();
                    })),
            )
            .children(trailing)
            .into_any_element()
    }

    fn render_description(&mut self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let number = detail.info.number;
        let editing = self.editors.contains_key(&(number, false));
        let body = if editing {
            self.render_editor(number, false, cx)
        } else if detail.body.trim().is_empty() {
            div()
                .text_sm()
                .italic()
                .text_color(cx.theme().muted_foreground)
                .child("No description provided.")
                .into_any_element()
        } else {
            div()
                .text_sm()
                .child(self.markdown("body".to_string(), &detail.body, cx))
                .into_any_element()
        };
        let held = self.reactions_of(detail).map(|read| read.issue.clone());
        let reactions = held
            .filter(|on| !on.id.is_empty() && !editing)
            .map(|on| self.reactions_bar("body".into(), &on, cx));
        v_flex()
            .px_4()
            .pb_3()
            .gap_1()
            .min_w_0()
            .child(body)
            .children(reactions)
            .into_any_element()
    }

    /// Everything under the tab bar.
    pub(super) fn render_summary(
        &mut self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let description_open = !self.reading.description_closed;
        let checks_open = self.reading.checks_open;
        let comments_open = !self.reading.comments_closed;
        let may_edit =
            detail.can_write || (!detail.viewer.is_empty() && detail.viewer == detail.author);
        let number = detail.info.number;
        let text = detail.body.clone();
        let edit = (description_open && may_edit && !self.editors.contains_key(&(number, false)))
            .then(|| {
                Button::new("pr-edit-body")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Pencil)
                    .accessibility_label("Edit description")
                    .tooltip("Edit description")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit(number, false, text.clone(), window, cx)
                    }))
                    .into_any_element()
            });
        let description = description_open.then(|| self.render_description(detail, cx));
        let checks = checks_open.then(|| self.render_checks(detail, cx));
        let approve = self.approve_button(detail, cx);
        let controls = comments_open
            .then(|| self.render_comment_controls(cx))
            .flatten();
        let comments = comments_open.then(|| self.render_comments(detail, cx));
        v_flex()
            .w_full()
            .min_w_0()
            .pt_2()
            // Room for the comment button.
            .pb(px(56.))
            .child(self.render_reviewers(detail, cx))
            .child(self.render_labels(detail, cx))
            .child(div().h_2())
            .child(self.section_head(
                "pr-section-description",
                "Description".to_string(),
                description_open,
                |reading| reading.description_closed = !reading.description_closed,
                edit,
                cx,
            ))
            .children(description)
            .child(self.section_head(
                "pr-section-checks",
                "Checks".to_string(),
                checks_open,
                |reading| reading.checks_open = !reading.checks_open,
                approve,
                cx,
            ))
            .children(checks)
            .child(self.section_head(
                "pr-section-comments",
                self.comments_title(),
                comments_open,
                |reading| reading.comments_closed = !reading.comments_closed,
                controls,
                cx,
            ))
            .children(comments)
            .into_any_element()
    }
}
