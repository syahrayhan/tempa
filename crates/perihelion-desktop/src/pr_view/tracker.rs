//! Linear and Jira issues on the page: their rows beside the repository's own, and one
//! issue with commenting, editing and moving it. What a tracker returns is written by
//! other people.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, EntityId, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::{TrackerAction, TrackerIssue, TrackerIssueDetail};
use perihelion_git::Reaction;

use super::reactions::reaction_bar;
use super::{PrView, PrViewEvent};
use crate::motion::Button;

/// What the page holds of the project's trackers.
#[derive(Default)]
pub(super) struct Tracked {
    /// Whose bindings the page lists.
    pub(super) project: Option<ProjectId>,
    pub(super) issues: Vec<TrackerIssue>,
    pub(super) loading: bool,
    pub(super) error: Option<SharedString>,
    /// Keeps the tracker read from answering.
    #[cfg(test)]
    pub(super) hold: bool,
    /// The issue beside the list, as its account and key.
    pub(super) shown: Option<(String, String)>,
    /// The shown issue, and others left with something typed in them.
    pub(super) panes: Vec<Pane>,
}

/// The boxes of an issue being edited.
#[derive(Clone)]
struct Editing {
    title: Entity<InputState>,
    /// `None` when the description can't be written back.
    body: Option<Entity<TextareaState>>,
    /// What the tracker held when the edit started.
    was_title: String,
    was_body: String,
    /// What the title box held for `was_title`: it drops tabs.
    boxed_title: String,
}

impl Editing {
    /// The title to send: the tracker's own while the box was not changed.
    fn title(&self, cx: &App) -> String {
        let typed = self.title.read(cx).value();
        match *typed == self.boxed_title {
            true => self.was_title.clone(),
            false => typed.to_string(),
        }
    }

    fn action(&self, cx: &App) -> TrackerAction {
        let body = self.body.as_ref();
        TrackerAction::Edit {
            title: self.title(cx),
            body: body.map(|body| body.read(cx).value().to_string()),
            was_title: self.was_title.clone(),
            was_body: self.was_body.clone(),
        }
    }
}

pub(super) struct Pane {
    account: String,
    key: String,
    /// `None` while it is read.
    pub(super) detail: Option<TrackerIssueDetail>,
    error: Option<SharedString>,
    pub(super) comment: Entity<TextareaState>,
    editing: Option<Editing>,
    /// A service desk comment goes to the customer instead of staying internal.
    reply_to_customer: bool,
    busy: bool,
    /// The comment that was posted; a box still holding it is emptied when next drawn.
    posted: Option<String>,
    _task: Task<()>,
}

impl Pane {
    fn is(&self, account: &str, key: &str) -> bool {
        self.account == account && self.key == key
    }

    /// Whether dropping the pane would lose something typed or a step it runs.
    pub(super) fn holds_state(&self, cx: &App) -> bool {
        let value = self.comment.read(cx).value();
        let typed = !value.is_empty() && !self.was_posted(&value);
        typed || self.editing.is_some() || self.busy
    }

    /// Whether the comment box only waits to be emptied.
    fn was_posted(&self, value: &str) -> bool {
        self.posted.as_deref() == Some(value)
    }

    pub(super) fn has_unsaved_text(&self, cx: &App) -> bool {
        let value = self.comment.read(cx).value();
        let typed = !value.trim().is_empty() && !self.was_posted(&value);
        typed
            || self.editing.as_ref().is_some_and(|editing| {
                editing.title(cx) != editing.was_title
                    || editing
                        .body
                        .as_ref()
                        .is_some_and(|body| *body.read(cx).value() != editing.was_body)
            })
    }
}

impl Pane {
    /// Closes the boxes that still hold what was saved. Typed into since, they stay.
    fn saved(&mut self, title: String, body: Option<String>, cx: &App) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        let same = editing.title(cx) == title
            && (editing.body.as_ref().zip(body.as_ref()))
                .is_none_or(|(input, sent)| *input.read(cx).value() == *sent);
        if same {
            self.editing = None;
            return;
        }
        if title != editing.was_title {
            editing.boxed_title.clone_from(&title);
        }
        // The next save starts from what the tracker holds now.
        let held = self.detail.as_ref();
        (editing.was_title, editing.was_body) = match held {
            Some(detail) => (detail.info.title.clone(), detail.body.clone()),
            None => (title, body.unwrap_or_else(|| editing.was_body.clone())),
        };
    }
}

impl PrView {
    /// Names the project whose bound teams and projects the page lists.
    pub(crate) fn set_project(&mut self, project: ProjectId) {
        self.tracked.project = Some(project);
    }

    /// Shows the Linear or Jira issue `key`, read with `account`.
    pub(crate) fn show_tracker_issue(
        &mut self,
        account: String,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab = super::list::ListTab::Issues;
        self.hide_new_issue();
        self.load_issue_choices(cx);
        if !self.issues_loaded && !self.issues_loading {
            self.load_issues(cx);
        }
        // What was typed stays with its issue.
        self.tracked
            .panes
            .retain(|pane| pane.is(&account, &key) || pane.holds_state(cx));
        self.tracked.shown = Some((account.clone(), key.clone()));
        if !self
            .tracked
            .panes
            .iter()
            .any(|pane| pane.is(&account, &key))
        {
            let comment = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder("Write a comment")
            });
            self.tracked.panes.push(Pane {
                account,
                key,
                detail: None,
                error: None,
                comment,
                editing: None,
                reply_to_customer: false,
                busy: false,
                posted: None,
                _task: Task::ready(()),
            });
        }
        self.change_tracker_issue(None, cx);
    }

    fn shown_tracker_pane(&mut self) -> Option<&mut Pane> {
        let (account, key) = self.tracked.shown.as_ref()?;
        self.tracked
            .panes
            .iter_mut()
            .find(|pane| pane.is(account, key))
    }

    /// Applies `action`, if any, to the shown issue and reads it again.
    pub(super) fn change_tracker_issue(
        &mut self,
        action: Option<TrackerAction>,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let Some(pane) = self.shown_tracker_pane() else {
            return;
        };
        if pane.busy {
            return cx.notify();
        }
        pane.busy = true;
        pane.error = None;
        let (account, key) = (pane.account.clone(), pane.key.clone());
        let of = pane.comment.entity_id();
        let sent = action.clone();
        pane._task = cx.spawn(async move |this, cx| {
            let (changed, detail) = cx
                .background_spawn(async move {
                    let changed = sent.map_or(Ok(()), |action| {
                        engine.change_tracker_issue(&account, &key, &action)
                    });
                    let detail = engine.tracker_issue(&account, &key);
                    (changed, detail)
                })
                .await;
            let _ = this.update(cx, move |this, cx| {
                let changed = changed.map_err(|error| error.to_string());
                let detail = detail.map_err(|error| error.to_string());
                this.tracker_answered(of, action, changed, detail, cx);
            });
        });
        cx.notify();
    }

    /// Takes in what came of `action` and the read after it, for the pane whose
    /// comment box is `of`.
    fn tracker_answered(
        &mut self,
        of: EntityId,
        action: Option<TrackerAction>,
        changed: Result<(), String>,
        detail: Result<TrackerIssueDetail, String>,
        cx: &mut Context<Self>,
    ) {
        let done = changed.is_ok() && action.is_some();
        let mut panes = self.tracked.panes.iter_mut();
        let Some(pane) = panes.find(|pane| pane.comment.entity_id() == of) else {
            return;
        };
        pane.busy = false;
        match detail {
            Ok(detail) => pane.detail = Some(detail),
            Err(error) => {
                // What was read before the edit is not what the next one starts from.
                if done && matches!(action, Some(TrackerAction::Edit { .. })) {
                    pane.detail = None;
                }
                pane.error = Some(error.into());
            }
        }
        if let Err(error) = changed {
            // What was typed stays in its box.
            pane.error = Some(error.into());
        }
        let reacted = matches!(action, Some(TrackerAction::React { .. }));
        if done {
            match action {
                Some(TrackerAction::Edit { title, body, .. }) => pane.saved(title, body, cx),
                Some(TrackerAction::Comment { body, .. }) => {
                    pane.posted = Some(body);
                    // The next comment is internal again.
                    pane.reply_to_customer = false;
                }
                _ => {}
            }
            // The list may show the old title or state.
            if !reacted {
                self.load_issues(cx);
            }
        }
        cx.notify();
    }

    fn start_tracker_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.shown_tracker_pane() else {
            return;
        };
        let Some(detail) = &pane.detail else { return };
        let (title, body) = (detail.info.title.clone(), detail.body.clone());
        let name = cx.new(|cx| InputState::new(window, cx));
        name.update(cx, |state, cx| state.set_value(title, window, cx));
        let text = detail.body_editable.then(|| {
            let text = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16));
            text.update(cx, |state, cx| state.set_value(body, window, cx));
            text
        });
        let boxed_title = name.read(cx).value().to_string();
        pane.editing = Some(Editing {
            boxed_title,
            title: name,
            body: text,
            was_title: detail.info.title.clone(),
            was_body: detail.body.clone(),
        });
        cx.notify();
    }

    /// The tracker's rows, above the repository's issues.
    pub(super) fn tracker_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let border = cx.theme().border;
        let active = cx.theme().list_active;
        let shown = self.tracked.shown.as_ref();
        let rows = self.tracked.issues.iter().enumerate().map(|(ix, issue)| {
            let (account, key) = (issue.account.clone(), issue.key.clone());
            let start = (account.clone(), key.clone());
            let url = issue.url.clone();
            let selected = shown.is_some_and(|(a, k)| *a == account && *k == key);
            let mut note = format!("{} \u{b7} {}", issue.kind.name(), issue.state);
            for label in &issue.labels {
                note.push_str(" \u{b7} ");
                note.push_str(label);
            }
            h_flex()
                .id(("tracker-row", ix))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_tracker_issue(account.clone(), key.clone(), window, cx)
                }))
                .when(selected, |row| row.bg(active))
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_2p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(muted)
                                        .child(issue.key.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .truncate()
                                        .child(issue.title.clone()),
                                ),
                        )
                        .child(div().text_xs().truncate().text_color(muted).child(note)),
                )
                .child(
                    Button::new(("tracker-start", ix))
                        .outline()
                        .xsmall()
                        .icon(IconName::Play)
                        .label("Start thread")
                        .tooltip("New thread that works on this issue")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let (account, key) = start.clone();
                            cx.emit(PrViewEvent::StartFromTrackerIssue { account, key })
                        })),
                )
                .child(
                    Button::new(("tracker-open", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ExternalLink)
                        .accessibility_label(format!("Open issue {} in the browser", issue.key))
                        .tooltip("Open in browser")
                        .on_click(move |_, _, cx| super::open_link(&url, cx)),
                )
                .into_any_element()
        });
        rows.collect()
    }

    /// The column beside the list while a tracker issue is shown.
    pub(super) fn render_tracker_issue(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.shown_tracker_pane()?;
        // Clearing the box needs the window, which the answer does not have. Text
        // typed while the comment was sent stays.
        if let Some(sent) = pane.posted.take()
            && *pane.comment.read(cx).value() == sent
        {
            pane.comment
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        let (busy, key) = (pane.busy, pane.key.clone());
        let error = pane.error.clone();
        let comment = pane.comment.clone();
        let editing = pane.editing.clone();
        let reply_to_customer = pane.reply_to_customer;
        let detail = pane.detail.clone();
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let column = v_flex()
            .id("tracker-detail")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .children(error.map(|e| div().text_sm().text_color(cx.theme().danger).child(e)));
        let Some(detail) = detail else {
            let text = if busy { "Loading issue\u{2026}" } else { "" };
            let column = column.child(div().text_sm().text_color(muted).child(text));
            // A save whose read failed keeps what was typed since on screen.
            let boxes = editing.map(|editing| self.edit_boxes(&editing, busy, cx));
            return Some(
                column
                    .children(boxes.into_iter().flatten())
                    .into_any_element(),
            );
        };
        let info = detail.info.clone();
        let actions = self.tracker_actions(&detail, busy, editing.is_some(), cx);
        let mut column = column
            .child(div().text_base().font_medium().child(info.title.clone()))
            .child(div().text_xs().text_color(muted).child(format!(
                "{} \u{b7} {} \u{b7} {} \u{b7} {}",
                info.kind.name(),
                info.key,
                info.state,
                detail.author
            )))
            .child(actions);
        for (ix, (title, url)) in detail.linked_prs.iter().enumerate() {
            let url = url.clone();
            column = column.child(
                div().child(
                    Button::new(("tracker-pr", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::GitPullRequest)
                        .label(title.clone())
                        .accessibility_label(format!("Open linked pull request {title}"))
                        .on_click(move |_, _, cx| super::open_link(&url, cx)),
                ),
            );
        }
        if let Some(editing) = editing {
            let newer = detail.body != editing.was_body;
            column = column.children(self.edit_boxes(&editing, busy, cx));
            // Changed by someone else: shown under the boxes, which keep what was typed.
            if newer {
                let now = format!("Description now in {}:", info.kind.name());
                column = column
                    .child(div().text_xs().text_color(muted).child(now))
                    .child(self.markdown(format!("tracker:{key}"), &detail.body, cx));
            }
        } else if !detail.body.trim().is_empty() {
            column = column.child(self.markdown(format!("tracker:{key}"), &detail.body, cx));
        }
        let react = |comment: Option<String>, cx: &mut Context<Self>| {
            let view = cx.weak_entity();
            move |content: Reaction, on: bool, cx: &mut App| {
                let action = TrackerAction::React {
                    comment: comment.clone(),
                    content,
                    on,
                };
                let _ = view.update(cx, |this, cx| this.change_tracker_issue(Some(action), cx));
            }
        };
        if let Some(reactions) = &detail.reactions {
            let on_react = react(None, cx);
            column = column.child(reaction_bar(
                "tracker".into(),
                &reactions.issue.reactions,
                busy,
                on_react,
            ));
        }
        for (ix, each) in detail.comments.iter().enumerate() {
            let held = detail.reactions.as_ref();
            let bar = held.and_then(|all| all.comments.get(&each.id)).map(|held| {
                let on_react = react(Some(each.id.clone()), cx);
                let id = format!("tracker-comment-{ix}").into();
                reaction_bar(id, &held.reactions, busy, on_react)
            });
            column = column.child(
                v_flex()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} \u{b7} {}", each.author, each.at)),
                    )
                    .child(self.markdown(format!("tracker:{key}:{ix}"), &each.body, cx))
                    .children(bar),
            );
        }
        let send = match (detail.internal_notes, reply_to_customer) {
            (true, true) => "Reply to customer",
            (true, false) => "Add internal note",
            (false, _) => "Comment",
        };
        let value = comment.clone();
        let audience = detail.internal_notes.then(|| {
            Switch::new("tracker-audience")
                .checked(reply_to_customer)
                .label("Reply to customer")
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    if let Some(pane) = this.shown_tracker_pane() {
                        pane.reply_to_customer = *on;
                    }
                    cx.notify();
                }))
        });
        Some(
            column
                .child(Textarea::new(&comment))
                .child(
                    h_flex()
                        .justify_end()
                        .items_center()
                        .gap_3()
                        .children(audience)
                        .child(
                            Button::new("tracker-comment")
                                .primary()
                                .xsmall()
                                .label(send)
                                .accessibility_label(send)
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let body = value.read(cx).value().to_string();
                                    if !body.trim().is_empty() {
                                        let comment = TrackerAction::Comment {
                                            body,
                                            reply_to_customer,
                                        };
                                        this.change_tracker_issue(Some(comment), cx);
                                    }
                                })),
                        ),
                )
                .when(busy, |column| {
                    column.child(div().text_xs().text_color(muted).child("Working\u{2026}"))
                })
                .into_any_element(),
        )
    }

    /// The boxes of an edit with Save and Cancel.
    fn edit_boxes(&self, editing: &Editing, busy: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let text = match &editing.body {
            Some(text) => Textarea::new(text).into_any_element(),
            None => div()
                .text_xs()
                .text_color(muted)
                .child(
                    "This description has formatting Perihelion can't write back, so only the title changes here.",
                )
                .into_any_element(),
        };
        let sent = editing.clone();
        let buttons = h_flex()
            .gap_2()
            .child(
                Button::new("tracker-issue-save")
                    .primary()
                    .xsmall()
                    .label("Save")
                    .accessibility_label("Save")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let edit = sent.action(cx);
                        this.change_tracker_issue(Some(edit), cx);
                    })),
            )
            .child(
                Button::new("tracker-issue-cancel")
                    .ghost()
                    .xsmall()
                    .label("Cancel")
                    .accessibility_label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(pane) = this.shown_tracker_pane() {
                            pane.editing = None;
                        }
                        cx.notify();
                    })),
            );
        vec![
            Input::new(&editing.title)
                .id("tracker-title")
                .into_any_element(),
            text,
            buttons.into_any_element(),
        ]
    }

    fn tracker_actions(
        &self,
        detail: &TrackerIssueDetail,
        busy: bool,
        editing: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let info = &detail.info;
        let (account, key) = (info.account.clone(), info.key.clone());
        let link = (info.url.clone(), info.title.clone());
        let url = info.url.clone();
        let states = detail.states.clone();
        let current = info.state.clone();
        let view = cx.weak_entity();
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("tracker-start-thread")
                    .outline()
                    .xsmall()
                    .label("Start thread")
                    .accessibility_label("Start thread")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let (account, key) = (account.clone(), key.clone());
                        cx.emit(PrViewEvent::StartFromTrackerIssue { account, key })
                    })),
            )
            .child(
                Button::new("tracker-link")
                    .outline()
                    .xsmall()
                    .label("Link to this thread")
                    .accessibility_label("Link to this thread")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PrViewEvent::LinkToThread {
                            url: link.0.clone(),
                            title: link.1.clone(),
                        })
                    })),
            )
            .child(
                Button::new("tracker-edit")
                    .ghost()
                    .xsmall()
                    .label("Edit")
                    .accessibility_label("Edit issue")
                    .disabled(busy || editing)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.start_tracker_edit(window, cx);
                    })),
            )
            .when(!states.is_empty(), |row| {
                row.child(
                    Button::new("tracker-state")
                        .ghost()
                        .xsmall()
                        .label("Change state")
                        .accessibility_label("Change state")
                        .disabled(busy)
                        .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                            states.iter().fold(
                                menu.scrollable(true).min_w(px(180.)).max_h(px(320.)),
                                |menu, state| {
                                    let (view, id) = (view.clone(), state.id.clone());
                                    menu.item(
                                        PopupMenuItem::new(state.name.clone())
                                            .checked(state.name == current)
                                            .on_click(move |_, _, cx| {
                                                let change = TrackerAction::SetState(id.clone());
                                                let _ = view.update(cx, |this, cx| {
                                                    this.change_tracker_issue(Some(change), cx)
                                                });
                                            }),
                                    )
                                },
                            )
                        }),
                )
            })
            .child(
                Button::new("tracker-browser")
                    .ghost()
                    .xsmall()
                    .label("Open in browser")
                    .accessibility_label("Open in browser")
                    .on_click(move |_, _, cx| super::open_link(&url, cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::PrLayout;
    use super::super::tests::open;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::{
        TrackerAction, TrackerIssue, TrackerIssueDetail, TrackerKind, TrackerState,
    };

    #[gpui_kit::test]
    fn a_tracker_issue_draws_its_row_and_pane(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.set_layout(PrLayout::Page, cx);
                view.show_tracker_issue("a".into(), "OPS-3".into(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, _| {
                let info = TrackerIssue {
                    kind: TrackerKind::Jira,
                    account: "a".into(),
                    key: "OPS-3".into(),
                    title: "Printer".into(),
                    url: "https://acme.atlassian.net/browse/OPS-3".into(),
                    labels: vec!["office".into()],
                    state: "Open".into(),
                    closed: false,
                };
                view.tracked.issues = vec![info.clone()];
                view.shown_tracker_pane().unwrap().detail = Some(TrackerIssueDetail {
                    info,
                    body: "It jams.".into(),
                    body_editable: true,
                    author: "Kim".into(),
                    comments: Vec::new(),
                    states: vec![TrackerState {
                        id: "1".into(),
                        name: "Done".into(),
                    }],
                    linked_prs: Vec::new(),
                    internal_notes: true,
                    reactions: Some(perihelion_git::IssueReactions {
                        issue: perihelion_git::Reactable {
                            id: "i".into(),
                            reactions: vec![perihelion_git::ReactionCount {
                                content: perihelion_git::Reaction::Heart,
                                count: 2,
                                mine: true,
                            }],
                        },
                        comments: Default::default(),
                    }),
                });
            });
            window.render_frame(app);
            for id in [
                "tracker-comment",
                "tracker-audience",
                "tracker-state",
                "tracker-edit",
                "react-tracker",
                "react-tracker-heart",
            ] {
                assert!(window.try_find(id).is_some(), "{id}");
            }
        })
        .unwrap();
    }

    fn read(body: &str) -> TrackerIssueDetail {
        let info = TrackerIssue {
            kind: TrackerKind::Jira,
            account: "a".into(),
            key: "OPS-3".into(),
            title: "Printer".into(),
            url: "https://acme.atlassian.net/browse/OPS-3".into(),
            labels: Vec::new(),
            state: "Open".into(),
            closed: false,
        };
        TrackerIssueDetail {
            info,
            body: body.into(),
            body_editable: true,
            author: "Kim".into(),
            comments: Vec::new(),
            states: Vec::new(),
            linked_prs: Vec::new(),
            internal_notes: false,
            reactions: None,
        }
    }

    #[gpui_kit::test]
    fn an_edit_never_starts_from_what_was_read_before_it(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.show_tracker_issue("a".into(), "OPS-3".into(), window, cx);
                view.shown_tracker_pane().unwrap().detail = Some(read("old"));
                view.start_tracker_edit(window, cx);
                let pane = view.shown_tracker_pane().unwrap();
                let of = pane.comment.entity_id();
                let edit = TrackerAction::Edit {
                    title: "Printer".into(),
                    body: Some("new".into()),
                    was_title: "Printer".into(),
                    was_body: "old".into(),
                };
                let lost = Err("offline".into());
                view.tracker_answered(of, Some(edit), Ok(()), lost, cx);
                view.start_tracker_edit(window, cx);
                let pane = view.shown_tracker_pane().unwrap();
                assert!(pane.detail.is_none());
                assert!(
                    pane.editing
                        .as_ref()
                        .is_none_or(|editing| editing.was_body != "old")
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn what_is_typed_while_a_request_runs_is_kept(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        let comment = |body: &str| TrackerAction::Comment {
            body: body.into(),
            reply_to_customer: false,
        };
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.set_layout(PrLayout::Page, cx);
                view.show_tracker_issue("a".into(), "OPS-3".into(), window, cx);
                view.shown_tracker_pane().unwrap().detail = Some(read("old"));
                view.start_tracker_edit(window, cx);
                let pane = view.shown_tracker_pane().unwrap();
                let of = pane.comment.entity_id();
                let (input, editing) = (pane.comment.clone(), pane.editing.clone().unwrap());
                input.update(cx, |s, cx| s.set_value("sent and more", window, cx));
                assert!(view.has_unsaved_text(cx), "while it is being posted");
                view.tracker_answered(of, Some(comment("sent")), Ok(()), Ok(read("old")), cx);
                editing
                    .title
                    .update(cx, |s, cx| s.set_value("Printer 2", window, cx));
                let edit = TrackerAction::Edit {
                    title: "Printer".into(),
                    body: Some("old".into()),
                    was_title: "Printer".into(),
                    was_body: "old".into(),
                };
                view.tracker_answered(of, Some(edit), Ok(()), Ok(read("old")), cx);
                assert!(view.shown_tracker_pane().unwrap().editing.is_some());
            });
            window.render_frame(app);
            view.update(app, |view, cx| {
                let input = view.shown_tracker_pane().unwrap().comment.clone();
                assert_eq!(*input.read(cx).value(), *"sent and more");
                // Posted whole, the box empties.
                let of = input.entity_id();
                let all = comment("sent and more");
                view.tracker_answered(of, Some(all), Ok(()), Ok(read("old")), cx);
            });
            window.render_frame(app);
            view.update(app, |view, cx| {
                let input = &view.shown_tracker_pane().unwrap().comment;
                assert_eq!(*input.read(cx).value(), *"");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn what_was_typed_stays_with_its_tracker_issue(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                let show = |view: &mut super::PrView, key: &str, window: &mut _, cx: &mut _| {
                    view.show_tracker_issue("a".into(), key.into(), window, cx)
                };
                show(view, "ENG-1", window, cx);
                let comment = view.shown_tracker_pane().unwrap().comment.clone();
                comment.update(cx, |state, cx| state.set_value("half", window, cx));
                show(view, "ENG-2", window, cx);
                assert!(view.holds_state(cx) && view.has_unsaved_text(cx));
                show(view, "ENG-1", window, cx);
                let comment = &view.shown_tracker_pane().unwrap().comment;
                assert_eq!(*comment.read(cx).value(), *"half");
                // A repository issue takes the column back.
                view.show_issue(None, 3, window, cx);
                assert!(view.tracked.shown.is_none() && view.has_unsaved_text(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn boxes_typed_into_stay_when_the_read_after_a_save_fails(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.set_layout(PrLayout::Page, cx);
                view.show_tracker_issue("a".into(), "OPS-3".into(), window, cx);
                view.shown_tracker_pane().unwrap().detail = Some(read("old"));
                view.start_tracker_edit(window, cx);
                let pane = view.shown_tracker_pane().unwrap();
                let of = pane.comment.entity_id();
                let editing = pane.editing.clone().unwrap();
                let edit = editing.action(cx);
                let text = editing.body.unwrap();
                text.update(cx, |s, cx| s.set_value("more", window, cx));
                view.tracker_answered(of, Some(edit), Ok(()), Err("offline".into()), cx);
            });
            window.render_frame(app);
            assert!(window.try_find("tracker-issue-save").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_title_the_box_cannot_hold_is_not_rewritten(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.show_tracker_issue("a".into(), "OPS-3".into(), window, cx);
                let mut detail = read("old");
                detail.info.title = "Printer\tjams".into();
                view.shown_tracker_pane().unwrap().detail = Some(detail);
                view.start_tracker_edit(window, cx);
                assert!(!view.has_unsaved_text(cx));
                let editing = view.shown_tracker_pane().unwrap().editing.clone().unwrap();
                let TrackerAction::Edit {
                    title, was_title, ..
                } = editing.action(cx)
                else {
                    unreachable!()
                };
                assert_eq!(
                    (title.as_str(), was_title.as_str()),
                    ("Printer\tjams", "Printer\tjams")
                );
            });
        })
        .unwrap();
    }
}
