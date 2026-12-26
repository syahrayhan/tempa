//! One issue beside the page's list: its text and comments, and commenting, editing, closing
//! and reopening it. What the host returns is written by other people.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EntityId, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, Window, div, prelude::FluentBuilder as _,
};
use perihelion_git::{IssueAction, IssueDetail, IssueReactions, Reaction, RepoId};

use super::reactions::reaction_bar;
use super::{PrView, PrViewEvent, error_text};
use crate::motion::Button;

pub(super) struct Pane {
    pub(super) number: u64,
    /// The repository the issue is of, from the row or link opened or else the first read.
    /// Every later read and every write names it.
    repository: Option<RepoId>,
    /// `None` while it is read.
    pub(super) detail: Option<IssueDetail>,
    /// Empty until read, and when the host gave none.
    reactions: IssueReactions,
    error: Option<SharedString>,
    pub(super) comment: Entity<TextareaState>,
    /// The title and body boxes while the issue is edited.
    pub(super) editing: Option<(Entity<InputState>, Entity<TextareaState>)>,
    busy: bool,
    /// The comment that was posted; a box still holding it is emptied when next drawn.
    posted: Option<String>,
    _task: Task<()>,
}

impl Pane {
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
            || self.editing.as_ref().is_some_and(|(title, body)| {
                self.detail.as_ref().is_some_and(|detail| {
                    *title.read(cx).value() != detail.info.title
                        || *body.read(cx).value() != detail.info.body
                })
            })
    }
}

impl PrView {
    /// Shows issue `number` of `repository`, as the row or link opened names it; without
    /// one, of the repository on the page.
    pub(crate) fn show_issue(
        &mut self,
        repository: Option<RepoId>,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hide_new_issue();
        self.tab = super::list::ListTab::Issues;
        self.tracked.shown = None;
        let wanted = |pane: &Pane| {
            let elsewhere = pane.repository.as_ref().zip(repository.as_ref());
            pane.number == number && elsewhere.is_none_or(|(held, named)| held.same(named))
        };
        if self.issue.as_ref().is_some_and(wanted) {
            return cx.notify();
        }
        // What was typed stays with its issue, as on a pull request.
        let parked = self.parked_issues.iter().position(wanted);
        let parked = parked.map(|at| self.parked_issues.remove(at));
        if let Some(pane) = self.issue.take()
            && pane.holds_state(cx)
        {
            self.parked_issues.push(pane);
        }
        if let Some(pane) = parked {
            self.issue = Some(pane);
            return self.change_issue(None, cx);
        }
        let comment = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("Write a comment")
        });
        self.issue = Some(Pane {
            number,
            repository,
            detail: None,
            reactions: IssueReactions::default(),
            error: None,
            comment,
            editing: None,
            busy: false,
            posted: None,
            _task: Task::ready(()),
        });
        self.change_issue(None, cx);
    }

    /// Asks before the shown issue is closed, as closing a pull request does.
    fn ask_to_close_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = &self.issue else { return };
        // Tells this pane from any other, also one of the same number elsewhere.
        let of = pane.comment.entity_id();
        let repository = pane.repository.as_ref().map(|repo| repo.path.clone());
        let description = format!(
            "{}#{} will be closed.",
            repository.unwrap_or_default(),
            pane.number
        );
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            alert
                .title("Close this issue?")
                .description(description.clone())
                .confirm()
                .ok_text("Close")
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        // Another issue may be shown by now.
                        let shown = this.issue.as_ref();
                        if shown.is_some_and(|pane| pane.comment.entity_id() == of) {
                            this.change_issue(Some(IssueAction::Close), cx);
                        }
                    });
                    true
                })
        });
    }

    /// Applies `action`, if any, to the shown issue and reads it again.
    pub(super) fn change_issue(&mut self, action: Option<IssueAction>, cx: &mut Context<Self>) {
        let dir = self.worktree.clone();
        let Some(pane) = &mut self.issue else { return };
        if pane.busy {
            return cx.notify();
        }
        pane.busy = true;
        pane.error = None;
        let number = pane.number;
        let of = pane.comment.entity_id();
        let known = pane.repository.clone();
        let sent = action.clone();
        pane._task = cx.spawn(async move |this, cx| {
            let (repository, changed, detail, reactions) = cx
                .background_spawn(async move {
                    // Only the first read of a pane opened without a repository resolves one.
                    let repository = match known {
                        Some(repository) => Ok(repository),
                        None => perihelion_git::page_repo(&dir)
                            .map_err(error_text)
                            .and_then(|repo| {
                                repo.ok_or(
                                    "This folder has no remote on a host Perihelion reads.".into(),
                                )
                            }),
                    };
                    let repo = match repository {
                        Ok(repo) => repo,
                        Err(error) => return (None, Err(error.clone()), Err(error), None),
                    };
                    let changed = sent.map_or(Ok(()), |action| {
                        perihelion_git::change_issue(&dir, &repo, number, &action)
                            .map_err(error_text)
                    });
                    let detail =
                        perihelion_git::issue_detail(&dir, &repo, number).map_err(error_text);
                    // The issue reads without them.
                    let reactions = perihelion_git::issue_reactions(&dir, &repo, number)
                        .inspect_err(|error| log::warn!("couldn't read reactions: {error}"))
                        .ok();
                    (Some(repo), changed, detail, reactions)
                })
                .await;
            let _ = this.update(cx, move |this, cx| {
                if let Some(reactions) = reactions {
                    let mut panes = this.issue.iter_mut().chain(&mut this.parked_issues);
                    if let Some(pane) = panes.find(|pane| pane.comment.entity_id() == of) {
                        pane.reactions = reactions;
                    }
                }
                this.issue_answered(of, action, repository, changed, detail, cx);
            });
        });
        cx.notify();
    }

    /// Takes in what came of `action` and the read after it, for the pane whose
    /// comment box is `of`.
    fn issue_answered(
        &mut self,
        of: EntityId,
        action: Option<IssueAction>,
        repository: Option<RepoId>,
        changed: Result<(), String>,
        detail: Result<IssueDetail, String>,
        cx: &mut Context<Self>,
    ) {
        let done = changed.is_ok() && action.is_some();
        // Another issue may be shown by now.
        let mut panes = self.issue.iter_mut().chain(&mut self.parked_issues);
        let Some(pane) = panes.find(|pane| pane.comment.entity_id() == of) else {
            return;
        };
        pane.busy = false;
        pane.repository = pane.repository.take().or(repository);
        match detail {
            Ok(detail) => pane.detail = Some(detail),
            Err(error) => pane.error = Some(error.into()),
        }
        if let Err(error) = changed {
            // What was typed stays in its box.
            pane.error = Some(error.into());
        }
        let action_kind = action.clone();
        if done {
            match action {
                // Boxes typed into since the save stay open.
                Some(IssueAction::Edit { title, body }) => {
                    let same = pane.editing.as_ref().is_some_and(|(name, text)| {
                        *name.read(cx).value() == title && *text.read(cx).value() == body
                    });
                    if same {
                        pane.editing = None;
                    }
                }
                Some(IssueAction::Comment(body)) => pane.posted = Some(body),
                _ => {}
            }
            // The list may show the old title or state.
            if !matches!(action_kind, Some(IssueAction::React { .. })) {
                cx.emit(PrViewEvent::IssuesChanged);
            }
        }
        cx.notify();
    }

    pub(super) fn render_issue(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Clearing the box needs the window, which the answer does not have.
        // Text typed while the comment was sent stays.
        if let Some(pane) = &mut self.issue
            && let Some(sent) = pane.posted.take()
            && *pane.comment.read(cx).value() == sent
        {
            pane.comment
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        let pane = self.issue.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let border = cx.theme().border;
        let (number, busy) = (pane.number, pane.busy);
        let error = pane.error.clone();
        let comment = pane.comment.clone();
        let editing = pane.editing.clone();
        let detail = pane.detail.clone();
        let reactions = pane.reactions.clone();
        let mut column = v_flex()
            .id("issue-detail")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .children(error.map(|error| div().text_sm().text_color(danger).child(error)));
        let Some(detail) = detail else {
            let text = if busy { "Loading issue\u{2026}" } else { "" };
            return Some(
                column
                    .child(div().text_sm().text_color(muted).child(text))
                    .into_any_element(),
            );
        };
        let (url, title) = (detail.info.url.clone(), detail.info.title.clone());
        let state = if detail.closed { "Closed" } else { "Open" };
        // A host whose issues are only read has nothing to edit, close or comment with.
        let writes = perihelion_git::host_caps(detail.info.host).issue_writes;
        let start = detail.info.clone();
        let link = (url.clone(), title.clone());
        let actions = h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("issue-start-thread")
                    .outline()
                    .xsmall()
                    .label("Start thread")
                    .accessibility_label("Start thread")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PrViewEvent::StartFromIssue(start.clone()))
                    })),
            )
            .child(
                Button::new("issue-link")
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
            .children(writes.then(|| {
                let (title, body) = (detail.info.title.clone(), detail.info.body.clone());
                Button::new("issue-edit")
                    .ghost()
                    .xsmall()
                    .label("Edit")
                    .accessibility_label("Edit issue")
                    .disabled(busy || editing.is_some())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let name = cx.new(|cx| InputState::new(window, cx));
                        let text = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16));
                        name.update(cx, |s, cx| s.set_value(title.clone(), window, cx));
                        text.update(cx, |s, cx| s.set_value(body.clone(), window, cx));
                        if let Some(pane) = &mut this.issue {
                            pane.editing = Some((name, text));
                        }
                        cx.notify();
                    }))
            }))
            .children(writes.then(|| {
                let (label, action) = if detail.closed {
                    ("Reopen issue", IssueAction::Reopen)
                } else {
                    ("Close issue", IssueAction::Close)
                };
                Button::new("issue-state")
                    .ghost()
                    .xsmall()
                    .label(label)
                    .accessibility_label(label)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if action == IssueAction::Close {
                            this.ask_to_close_issue(window, cx)
                        } else {
                            this.change_issue(Some(action.clone()), cx)
                        }
                    }))
            }))
            .child({
                let url = url.clone();
                Button::new("issue-browser")
                    .ghost()
                    .xsmall()
                    .label("Open in browser")
                    .accessibility_label("Open in browser")
                    .on_click(move |_, _, cx| super::open_link(&url, cx))
            });
        column = column
            .child(div().text_base().font_medium().child(title))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("#{number} \u{b7} {state} \u{b7} {}", detail.author)),
            )
            .child(actions);
        if let Some((name, text)) = editing {
            let (name_value, text_value) = (name.clone(), text.clone());
            column = column
                .child(Input::new(&name).id("issue-title"))
                .child(Textarea::new(&text))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("issue-save")
                                .primary()
                                .xsmall()
                                .label("Save")
                                .accessibility_label("Save")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let title = name_value.read(cx).value().to_string();
                                    let body = text_value.read(cx).value().to_string();
                                    this.change_issue(Some(IssueAction::Edit { title, body }), cx);
                                })),
                        )
                        .child(
                            Button::new("issue-cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .accessibility_label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(pane) = &mut this.issue {
                                        pane.editing = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                );
        } else if !detail.info.body.trim().is_empty() {
            column = column.child(self.markdown(format!("issue:{number}"), &detail.info.body, cx));
        }
        let react = |subject: &str, cx: &mut Context<Self>| {
            let (view, subject) = (cx.weak_entity(), subject.to_owned());
            move |content: Reaction, on: bool, cx: &mut App| {
                let action = IssueAction::React {
                    subject: subject.clone(),
                    content,
                    on,
                };
                let _ = view.update(cx, |this, cx| this.change_issue(Some(action), cx));
            }
        };
        if !reactions.issue.id.is_empty() {
            let on_react = react(&reactions.issue.id, cx);
            column = column.child(reaction_bar(
                "issue".into(),
                &reactions.issue.reactions,
                busy,
                on_react,
                cx,
            ));
        }
        for (ix, each) in detail.comments.iter().enumerate() {
            let bar = reactions.comments.get(&each.id).map(|held| {
                let on_react = react(&held.id, cx);
                let id = format!("issue-comment-{ix}").into();
                reaction_bar(id, &held.reactions, busy, on_react, cx)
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
                    .child(self.markdown(format!("issue:{number}:{ix}"), &each.body, cx))
                    .children(bar),
            );
        }
        let value = comment.clone();
        Some(
            column
                .children(writes.then(|| Textarea::new(&comment)))
                .children(writes.then(|| {
                    h_flex().justify_end().child(
                        Button::new("issue-comment")
                            .primary()
                            .xsmall()
                            .label("Comment")
                            .accessibility_label("Comment")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let body = value.read(cx).value().to_string();
                                if !body.trim().is_empty() {
                                    this.change_issue(Some(IssueAction::Comment(body)), cx);
                                }
                            })),
                    )
                }))
                .when(busy, |column| {
                    column.child(div().text_xs().text_color(muted).child("Working\u{2026}"))
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::PrLayout;
    use super::super::tests::open;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::input::{InputState, TextareaState};
    use gpui_kit::{AppContext as _, Context, TestAppContext, test::TestWindowExt as _};
    use perihelion_git::IssueAction;

    #[gpui_kit::test]
    fn what_was_typed_stays_with_its_issue(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.show_issue(None, 1, window, cx);
                let comment = view.issue.as_ref().unwrap().comment.clone();
                comment.update(cx, |state, cx| state.set_value("half", window, cx));
                view.show_issue(None, 2, window, cx);
                assert!(view.holds_state(cx) && view.has_unsaved_text(cx));
                view.show_issue(None, 1, window, cx);
                let comment = &view.issue.as_ref().unwrap().comment;
                assert_eq!(*comment.read(cx).value(), *"half");
            });
        })
        .unwrap();
    }

    /// Says the host took `action` and could not be read after it.
    fn answer(view: &mut super::PrView, action: IssueAction, cx: &mut Context<super::PrView>) {
        let of = view.issue.as_ref().unwrap().comment.entity_id();
        let offline = Err("offline".into());
        view.issue_answered(of, Some(action), None, Ok(()), offline, cx);
    }

    #[gpui_kit::test]
    fn what_is_typed_while_a_request_runs_is_kept(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.set_layout(PrLayout::Page, cx);
                view.show_issue(None, 1, window, cx);
                let comment = view.issue.as_ref().unwrap().comment.clone();
                let name = cx.new(|cx| InputState::new(window, cx));
                let text = cx.new(|cx| TextareaState::new(window, cx));
                name.update(cx, |s, cx| s.set_value("Slow 2", window, cx));
                view.issue.as_mut().unwrap().editing = Some((name, text));
                comment.update(cx, |s, cx| s.set_value("sent and more", window, cx));
                assert!(view.has_unsaved_text(cx), "while it is being posted");
                answer(view, IssueAction::Comment("sent".into()), cx);
                let (title, body) = ("Slow".into(), String::new());
                answer(view, IssueAction::Edit { title, body }, cx);
                assert!(view.issue.as_ref().unwrap().editing.is_some());
                let (title, body) = ("Slow 2".into(), String::new());
                answer(view, IssueAction::Edit { title, body }, cx);
                assert!(view.issue.as_ref().unwrap().editing.is_none());
            });
            window.render_frame(app);
            view.update(app, |view, cx| {
                let comment = view.issue.as_ref().unwrap().comment.clone();
                assert_eq!(*comment.read(cx).value(), *"sent and more");
                answer(view, IssueAction::Comment("sent and more".into()), cx);
            });
            window.render_frame(app);
            view.update(app, |view, cx| {
                let comment = &view.issue.as_ref().unwrap().comment;
                assert_eq!(*comment.read(cx).value(), *"");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn closing_an_issue_asks_first(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.show_issue(None, 3, window, cx);
                view.issue.as_mut().unwrap().busy = false;
                view.ask_to_close_issue(window, cx);
                assert!(!view.issue.as_ref().unwrap().busy, "nothing is sent yet");
            });
            assert!(window.has_active_dialog(app));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn issues_of_one_number_in_two_repositories_keep_their_own_text(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        let repo = |url| perihelion_git::repo_of_remote(url).unwrap();
        let [fork, parent] = ["https://github.com/o/r", "https://github.com/up/r"].map(repo);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.show_issue(Some(fork.clone()), 5, window, cx);
                let comment = view.issue.as_ref().unwrap().comment.clone();
                comment.update(cx, |state, cx| state.set_value("for o/r", window, cx));
                view.show_issue(Some(parent), 5, window, cx);
                let comment = view.issue.as_ref().unwrap().comment.clone();
                assert_eq!(*comment.read(cx).value(), *"");
                view.show_issue(Some(fork), 5, window, cx);
                let comment = &view.issue.as_ref().unwrap().comment;
                assert_eq!(*comment.read(cx).value(), *"for o/r");
            });
        })
        .unwrap();
    }
}
