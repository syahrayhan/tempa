//! Picking who reviews a pull request and which labels it has.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    popover::Popover,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_git::{PrAction, PrDetail, PrHost, PrLabel};

use super::{Load, PrView, error_text};
use crate::motion::Button;
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Reviewers,
    Labels,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Reviewers => "Request a review",
            Self::Labels => "Change labels",
        }
    }
}

/// The open picker.
pub(super) struct Picker {
    kind: Kind,
    number: u64,
    /// The choices and whether the repository has more. A reviewer's name is its label's.
    load: Load<(Vec<PrLabel>, bool)>,
    query: Entity<InputState>,
    _subscription: Subscription,
    _task: Task<()>,
}

/// Whether the pull request has `name` now: a review asked for and not yet given, or the label.
fn picked(kind: Kind, detail: &PrDetail, name: &str) -> bool {
    match kind {
        Kind::Reviewers => detail
            .reviewers
            .iter()
            .any(|r| r.login == name && r.outcome.is_none()),
        Kind::Labels => detail.labels.iter().any(|label| label.name == name),
    }
}

impl PrView {
    fn open_picker(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let (repository, number) = (detail.repository.clone(), detail.info.number);
        let placeholder = match kind {
            Kind::Reviewers => "Search people with access",
            Kind::Labels => "Search labels",
        };
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe(&query, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let dir = self.worktree.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match kind {
                        Kind::Reviewers => perihelion_git::pr_collaborators(&dir, &repository).map(
                            |(logins, more)| {
                                let people = logins
                                    .into_iter()
                                    .map(|name| PrLabel { name, color: None })
                                    .collect();
                                (people, more)
                            },
                        ),
                        Kind::Labels => perihelion_git::pr_labels(&dir, &repository),
                    }
                    .map_err(error_text)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(picker) = &mut this.picker
                    && picker.kind == kind
                    && picker.number == number
                {
                    picker.load = match result {
                        Ok(found) => Load::Ready(found),
                        Err(error) => Load::Failed(error.into()),
                    };
                    cx.notify();
                }
            });
        });
        self.picker = Some(Picker {
            kind,
            number,
            load: Load::Loading,
            query,
            _subscription: subscription,
            _task: task,
        });
        cx.notify();
    }

    fn open_kind(&self) -> Option<Kind> {
        let picker = self.picker.as_ref()?;
        (Some(picker.number) == self.shown_number()).then_some(picker.kind)
    }

    /// The add button of the reviewers or labels row.
    pub(super) fn render_picker(&self, kind: Kind, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity();
        let (id, trigger) = match kind {
            Kind::Reviewers => ("pr-reviewers-picker", "pr-add-reviewer"),
            Kind::Labels => ("pr-labels-picker", "pr-add-label"),
        };
        Popover::new(id)
            .anchor(gpui_kit::Anchor::TopRight)
            .open(self.open_kind() == Some(kind))
            .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
                if *open {
                    this.open_picker(kind, window, cx);
                } else {
                    this.picker = None;
                    cx.notify();
                }
            }))
            .trigger(
                Button::new(trigger)
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .accessibility_label(kind.title())
                    .tooltip(kind.title()),
            )
            .content(move |_, _, cx| owner.update(cx, |this, cx| this.picker_list(kind, cx)))
            .into_any_element()
    }

    fn picker_list(&mut self, kind: Kind, cx: &mut Context<Self>) -> AnyElement {
        let (Some(picker), Load::Ready(detail)) = (&self.picker, &self.detail) else {
            return div().into_any_element();
        };
        if picker.kind != kind || picker.number != detail.info.number {
            return div().into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        let note = |text: &str| {
            div()
                .p_2()
                .text_xs()
                .text_color(muted)
                .child(text.to_string())
        };
        let panel = v_flex()
            .w(px(288.))
            .gap_1()
            .child(div().text_sm().font_medium().child(kind.title()))
            .child(Input::new(&picker.query).small());
        let (choices, more) = match &picker.load {
            Load::Ready((choices, more)) => (choices.clone(), *more),
            Load::Failed(error) => {
                let error = error.clone();
                return panel
                    .child(note(&error))
                    .child(
                        h_flex().child(
                            Button::new("pr-picker-retry")
                                .outline()
                                .xsmall()
                                .label("Retry")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_picker(kind, window, cx)
                                })),
                        ),
                    )
                    .into_any_element();
            }
            _ => {
                return panel
                    .child(h_flex().p_2().child(Spinner::new().xsmall()))
                    .into_any_element();
            }
        };
        let typed = picker.query.read(cx).value().trim().to_string();
        let query = typed.to_lowercase();
        let mut choices = choices;
        // These list nobody to choose from, so the name typed is the choice.
        let unlisted = matches!(
            detail.repository.host,
            PrHost::AzureDevOps | PrHost::TanStackSource
        );
        if kind == Kind::Reviewers && unlisted {
            let names = detail.reviewers.iter().map(|r| r.login.clone());
            for name in names.chain(Some(typed).filter(|typed| !typed.is_empty())) {
                if !choices.iter().any(|c| c.name == name) {
                    choices.push(PrLabel { name, color: None });
                }
            }
        }
        let author = (kind == Kind::Reviewers).then(|| detail.author.clone());
        let matching: Vec<&PrLabel> = choices
            .iter()
            .filter(|c| author.as_deref() != Some(c.name.as_str()))
            .filter(|c| c.name.to_lowercase().contains(&query))
            .collect();
        let empty = match kind {
            Kind::Reviewers => "Nobody with access matches that.",
            Kind::Labels if choices.is_empty() => "This repository has no labels.",
            Kind::Labels => "No labels match that.",
        };
        let busy = self.busy(cx);
        let rows: Vec<AnyElement> = matching
            .iter()
            .enumerate()
            .map(|(ix, choice)| {
                let name = choice.name.clone();
                let on = picked(kind, detail, &name);
                let color = choice
                    .color
                    .as_deref()
                    .and_then(|hex| theme::parse_hex_color(&format!("#{hex}")));
                let label: SharedString = name.clone().into();
                Button::new(("pr-pick", ix))
                    .ghost()
                    .xsmall()
                    .w_full()
                    .justify_start()
                    .accessibility_label(label.clone())
                    .disabled(busy)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .when_some(color, |this, color| {
                                this.child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                            })
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .when(on, |this| this.child(Icon::new(IconName::Check).size_3())),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.reading.settling {
                            return;
                        }
                        let name = name.clone();
                        let action = match (kind, on) {
                            (Kind::Reviewers, true) => PrAction::UnaskReview(name),
                            (Kind::Reviewers, false) => PrAction::AskReview(name),
                            (Kind::Labels, true) => PrAction::RemoveLabel(name),
                            (Kind::Labels, false) => PrAction::AddLabel(name),
                        };
                        this.run(action, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        panel
            .child(
                v_flex()
                    .id("pr-picker-list")
                    .max_h(px(288.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when(matching.is_empty(), |this| this.child(note(empty)))
            .when(more, |this| {
                this.child(note("Only the first 100 are listed."))
            })
            .into_any_element()
    }
}
