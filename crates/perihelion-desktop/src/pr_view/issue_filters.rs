//! What narrows and orders the issue list: state, assignee, labels and order, as T3 Code
//! has them.

use gpui_kit::component::{
    Selectable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, px,
};
use perihelion_git::{Assignee, IssueChoices, IssueFilter, IssueState};

use super::new_issue::{Target, targets};
use super::{PrView, error_text};
use crate::motion::Button;

#[derive(Default)]
pub(super) struct Filters {
    pub(super) of: IssueFilter,
    /// The labels and people offered by every place the page lists.
    pub(super) choices: IssueChoices,
    /// Whether they were asked for.
    asked: bool,
}

/// Every place's labels and people, each name once. A person is offered by the name
/// the hosts filter on.
fn all_choices(
    engine: &perihelion_engine::Engine,
    dir: &std::path::Path,
    project: Option<&perihelion_core::ProjectId>,
) -> IssueChoices {
    let mut all = IssueChoices::default();
    for target in targets(engine, dir, project).0 {
        let found = match target {
            Target::Repository(repo) => {
                perihelion_git::issue_choices(dir, &repo).map_err(error_text)
            }
            Target::Tracker { account, scope, .. } => engine
                .tracker_choices(&account, &scope)
                .map_err(|error| error.to_string()),
        };
        match found {
            Ok(found) => {
                all.labels.extend(found.labels);
                all.people.extend(found.people);
            }
            Err(error) => log::warn!("couldn't read labels and people: {error}"),
        }
    }
    all.labels.sort();
    all.labels.dedup();
    all.people.sort_by(|a, b| a.name.cmp(&b.name));
    all.people.dedup_by(|a, b| a.name == b.name);
    all
}

impl PrView {
    /// Has the labels and people read again with the next list.
    pub(super) fn forget_issue_choices(&mut self) {
        self.issue_filter.asked = false;
    }

    /// Reads the labels and people once, with the first list.
    pub(super) fn load_issue_choices(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.issue_filter.asked, true) {
            return;
        }
        let (engine, dir) = (self.engine.clone(), self.worktree.clone());
        let project = self.tracked.project.clone();
        cx.spawn(async move |this, cx| {
            let choices = cx
                .background_spawn(async move { all_choices(&engine, &dir, project.as_ref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.issue_filter.choices = choices;
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies `change` to what the list shows and reads it again.
    pub(super) fn narrow_issues(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Self)) {
        let before = (self.issue_state, self.issue_filter.of.clone());
        change(self);
        if before != (self.issue_state, self.issue_filter.of.clone()) {
            // Rows of the old choice would stay under a failed read.
            self.issues.clear();
            self.tracked.issues.clear();
            self.issues_error = None;
            self.tracked.error = None;
        }
        self.load_issues(cx);
    }

    pub(super) fn issue_filters(&self, cx: &mut Context<Self>) -> AnyElement {
        let states = [
            ("issue-state-open", "Open", IssueState::Open),
            ("issue-state-closed", "Closed", IssueState::Closed),
            ("issue-state-all", "All", IssueState::All),
        ];
        v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_1p5()
            .child(Input::new(&self.issue_search).id("issue-search"))
            .child(
                h_flex()
                    .gap_1()
                    .children(states.map(|(id, label, state)| {
                        Button::new(id)
                            .ghost()
                            .xsmall()
                            .label(label)
                            .accessibility_label(format!("{label} issues"))
                            .selected(self.issue_state == state)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.narrow_issues(cx, |this| this.issue_state = state);
                            }))
                    }))
                    .child(gpui_kit::div().flex_1())
                    .child(
                        Button::new("issue-new")
                            .outline()
                            .xsmall()
                            .label("New issue")
                            .accessibility_label("New issue")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_new_issue(window, cx)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(self.assignee_picker(cx))
                    .child(self.label_picker(cx))
                    .child(self.order_picker(cx)),
            )
            .into_any_element()
    }

    fn assignee_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let chosen = self.issue_filter.of.assignee.clone();
        let label = match &chosen {
            None => "Anyone".to_owned(),
            Some(Assignee::Me) => "Assigned to me".to_owned(),
            Some(Assignee::Named(name)) => name.clone(),
        };
        let people = self.issue_filter.choices.people.clone();
        Button::new("issue-assignee")
            .ghost()
            .xsmall()
            .label(label.clone())
            .accessibility_label(format!("Assignee: {label}"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let fixed = [
                    (None, "Anyone".to_owned()),
                    (Some(Assignee::Me), "Assigned to me".to_owned()),
                ];
                let named = people
                    .iter()
                    .map(|who| (Some(Assignee::Named(who.name.clone())), who.name.clone()));
                fixed.into_iter().chain(named).fold(
                    menu.scrollable(true).min_w(px(200.)).max_h(px(320.)),
                    |menu, (value, name)| {
                        let view = view.clone();
                        menu.item(PopupMenuItem::new(name).checked(value == chosen).on_click(
                            move |_, _, cx| {
                                let value = value.clone();
                                let _ = view.update(cx, |this, cx| {
                                    this.narrow_issues(cx, |this| {
                                        this.issue_filter.of.assignee = value;
                                    });
                                });
                            },
                        ))
                    },
                )
            })
    }

    fn label_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let picked = self.issue_filter.of.labels.clone();
        let label = match picked.len() {
            0 => "Labels".to_owned(),
            1 => picked[0].clone(),
            n => format!("{n} labels"),
        };
        // A picked one the first page of a host lacks can still be seen and cleared.
        let mut names = picked.clone();
        let known = self.issue_filter.choices.labels.iter();
        names.extend(known.filter(|name| !picked.contains(name)).cloned());
        Button::new("issue-labels")
            .ghost()
            .xsmall()
            .label(label.clone())
            .accessibility_label(format!("Labels: {label}"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let menu = menu.scrollable(true).min_w(px(200.)).max_h(px(320.));
                if names.is_empty() {
                    return menu.item(PopupMenuItem::new("No labels found").disabled(true));
                }
                names.iter().fold(menu, |menu, name| {
                    let (view, name) = (view.clone(), name.clone());
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(picked.contains(&name))
                            .on_click(move |_, _, cx| {
                                let name = name.clone();
                                let _ = view.update(cx, |this, cx| {
                                    this.narrow_issues(cx, |this| {
                                        let labels = &mut this.issue_filter.of.labels;
                                        match labels.iter().position(|each| *each == name) {
                                            Some(at) => {
                                                labels.remove(at);
                                            }
                                            None => labels.push(name),
                                        }
                                    });
                                });
                            }),
                    )
                })
            })
    }

    fn order_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let newest = self.issue_filter.of.newest;
        let name = |newest| match newest {
            true => "Newest",
            false => "Recently updated",
        };
        Button::new("issue-sort")
            .ghost()
            .xsmall()
            .label(name(newest))
            .accessibility_label(format!("Sort issues: {}", name(newest)))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                [false, true].into_iter().fold(menu, |menu, value| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new(name(value))
                            .checked(value == newest)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.narrow_issues(cx, |this| {
                                        this.issue_filter.of.newest = value;
                                    });
                                });
                            }),
                    )
                })
            })
    }
}
