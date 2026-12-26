//! The form that files a new issue in the repository or in a Linear team or Jira project
//! bound to the project. It stays while something is typed in it.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::TrackerKind;
use perihelion_git::{IssueChoices, NewIssue, RepoId};

use super::{IssueKey, PrLayout, PrView, PrViewEvent, error_text, host_supported};
use crate::motion::Button;

/// Where a new issue can go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Repository(RepoId),
    Tracker {
        /// The project it was bound to.
        project: ProjectId,
        account: String,
        kind: TrackerKind,
        scope: String,
    },
}

impl Target {
    fn label(&self) -> String {
        match self {
            Self::Repository(repo) => repo.path.clone(),
            Self::Tracker { kind, scope, .. } => format!("{} {scope}", kind.name()),
        }
    }
}

pub(super) struct Form {
    /// In the column; another issue opened from the list takes its place.
    pub(super) shown: bool,
    /// `None` while they are read.
    pub(super) targets: Option<Vec<Target>>,
    /// `None` when the place it was going to is gone: the reader picks the next one.
    pub(super) target: Option<usize>,
    pub(super) title: Entity<InputState>,
    pub(super) body: Entity<TextareaState>,
    labels: Vec<String>,
    assignee: Option<String>,
    choices: IssueChoices,
    pub(super) busy: bool,
    pub(super) error: Option<SharedString>,
    /// `error` tells what became of the last filing.
    failed: bool,
    /// Only the latest read of the choices is kept.
    revision: u64,
}

impl Form {
    fn picked(&self) -> Option<&Target> {
        self.targets.as_ref()?.get(self.target?)
    }

    pub(super) fn has_unsaved_text(&self, cx: &App) -> bool {
        !self.title.read(cx).value().trim().is_empty()
            || !self.body.read(cx).value().trim().is_empty()
    }
}

/// The repository of the page and the teams and projects its project reads.
pub(super) fn targets(
    engine: &perihelion_engine::Engine,
    dir: &std::path::Path,
    project: Option<&perihelion_core::ProjectId>,
) -> (Vec<Target>, Option<String>) {
    let mut targets = Vec::new();
    let mut error = None;
    let bound = project.map(|project| {
        engine.tracker_binding(project).and_then(|binding| {
            let accounts = engine.tracker_accounts()?;
            Ok(binding.and_then(|binding| {
                let account = accounts.into_iter().find(|a| a.id == binding.account)?;
                Some((account, binding.scopes))
            }))
        })
    });
    match bound {
        Some(Ok(Some((account, scopes)))) => {
            if let Some(project) = project {
                targets.extend(scopes.into_iter().map(|scope| Target::Tracker {
                    project: project.clone(),
                    account: account.id.clone(),
                    kind: account.kind,
                    scope,
                }));
            }
        }
        Some(Err(failed)) => error = Some(failed.to_string()),
        _ => {}
    }
    match perihelion_git::page_repo(dir) {
        Ok(Some(repo))
            if host_supported(repo.host) && perihelion_git::host_caps(repo.host).issue_writes =>
        {
            targets.push(Target::Repository(repo))
        }
        Ok(_) => {}
        Err(failed) => error = error.or(Some(error_text(failed))),
    }
    (targets, error)
}

impl PrView {
    pub(super) fn open_new_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The page draws the form on this tab only.
        self.tab = super::list::ListTab::Issues;
        if let Some(form) = &mut self.new_issue {
            form.shown = true;
            // Read again when the last read came up empty.
            if form.targets.as_ref().is_some_and(Vec::is_empty) {
                if !form.failed {
                    form.targets = None;
                    form.error = None;
                }
                self.read_targets(cx);
            }
            return cx.notify();
        }
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(6, 20)
                .placeholder("Description (Markdown)")
        });
        self.new_issue = Some(Form {
            shown: true,
            targets: None,
            target: None,
            title,
            body,
            labels: Vec::new(),
            assignee: None,
            choices: IssueChoices::default(),
            busy: false,
            error: None,
            failed: false,
            revision: 0,
        });
        self.read_targets(cx);
        cx.notify();
    }

    fn read_targets(&mut self, cx: &mut Context<Self>) {
        let (engine, dir) = (self.engine.clone(), self.worktree.clone());
        let project = self.tracked.project.clone();
        cx.spawn(async move |this, cx| {
            let (found, error) = cx
                .background_spawn(async move { targets(&engine, &dir, project.as_ref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(form) = &mut this.new_issue else {
                    return;
                };
                let kept = match form.picked() {
                    Some(picked) => found.iter().position(|each| each == picked),
                    None => None,
                };
                let first = form.targets.replace(found).is_none();
                // What became of the filing matters more than this read.
                if let (None, Some(error)) = (&form.error, error) {
                    form.error = Some(error.into());
                }
                // The same place keeps its labels and person.
                if kept.is_some() {
                    form.target = kept;
                    cx.notify();
                } else {
                    this.pick_new_issue_target(first.then_some(0), cx);
                }
            });
        })
        .detach();
    }

    /// Chooses where the issue goes and reads what that place offers.
    fn pick_new_issue_target(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let (engine, dir) = (self.engine.clone(), self.worktree.clone());
        let Some(form) = &mut self.new_issue else {
            return;
        };
        form.target = index;
        // Labels and people belong to the place they were read from.
        form.labels.clear();
        form.assignee = None;
        form.choices = IssueChoices::default();
        form.revision += 1;
        let revision = form.revision;
        if let Some(target) = form.picked().cloned() {
            cx.spawn(async move |this, cx| {
                let choices = cx
                    .background_spawn(async move {
                        match target {
                            Target::Repository(repo) => {
                                perihelion_git::issue_choices(&dir, &repo).map_err(error_text)
                            }
                            Target::Tracker { account, scope, .. } => engine
                                .tracker_choices(&account, &scope)
                                .map_err(|error| error.to_string()),
                        }
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let Some(form) = &mut this.new_issue else {
                        return;
                    };
                    if form.revision != revision {
                        return;
                    }
                    match choices {
                        Ok(choices) => form.choices = choices,
                        // The issue can be filed without them.
                        Err(error) => log::warn!("couldn't read labels and people: {error}"),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Files what the form holds. One press files one issue: nothing is sent again by itself.
    pub(super) fn file_new_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, dir) = (self.engine.clone(), self.worktree.clone());
        let Some(form) = &mut self.new_issue else {
            return;
        };
        let (Some(target), false) = (form.picked().cloned(), form.busy) else {
            return;
        };
        let issue = NewIssue {
            title: form.title.read(cx).value().trim().to_owned(),
            body: form.body.read(cx).value().to_string(),
            labels: form.labels.clone(),
            assignees: form.assignee.iter().cloned().collect(),
        };
        if issue.title.is_empty() {
            form.error = Some("Enter a title.".into());
            return cx.notify();
        }
        form.busy = true;
        form.error = None;
        form.failed = false;
        cx.spawn_in(window, async move |this, cx| {
            let filed = cx
                .background_spawn(async move {
                    match target {
                        Target::Repository(repo) => {
                            perihelion_git::create_issue(&dir, &repo, &issue)
                                .map(|made| IssueKey::Repository(repo, made.number))
                                .map_err(error_text)
                        }
                        Target::Tracker {
                            project,
                            account,
                            scope,
                            ..
                        } => engine
                            .create_tracker_issue(&project, &account, &scope, &issue)
                            .map(|made| IssueKey::Tracker(account, made.key))
                            .map_err(|error| error.to_string()),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match filed {
                    Ok(filed) => {
                        let shown = this.new_issue.take().is_some_and(|form| form.shown);
                        cx.emit(PrViewEvent::IssuesChanged);
                        cx.emit(PrViewEvent::IssueFiled(filed.clone()));
                        // Left for another issue meanwhile, the reader stays there.
                        match filed {
                            IssueKey::Repository(repo, number) if shown => {
                                this.show_issue(Some(repo), number, window, cx)
                            }
                            IssueKey::Tracker(account, key) if shown => {
                                this.show_tracker_issue(account, key, window, cx)
                            }
                            _ => {}
                        }
                    }
                    Err(error) => {
                        if let Some(form) = &mut this.new_issue {
                            form.busy = false;
                            form.error = Some(error.into());
                            form.failed = true;
                        }
                        // What it offers may be what changed.
                        this.read_targets(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The column beside the list while the form is shown.
    pub(super) fn render_new_issue(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.new_issue.as_ref().filter(|form| form.shown)?;
        let muted = cx.theme().muted_foreground;
        let view = cx.weak_entity();
        let note = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let mut column = v_flex()
            .id("new-issue")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(div().text_base().font_medium().child("New issue"));
        let targets = form.targets.clone();
        match &targets {
            None => column = column.child(note("Looking for places to file it\u{2026}")),
            Some(all) if all.is_empty() => {
                column = column.child(note(
                    "This project has no hosted repository, Linear team or Jira project to file in.",
                ));
            }
            Some(_) => {}
        }
        let all = targets.unwrap_or_default();
        if !all.is_empty() {
            let (view, at) = (view.clone(), form.target);
            let names: Vec<String> = all.iter().map(Target::label).collect();
            let label = form.picked().map(Target::label);
            let spoken = label.as_ref().map(|label| format!("File in {label}"));
            let unset = || "Choose a place".to_owned();
            column = column.child(
                h_flex().child(
                    Button::new("new-issue-target")
                        .outline()
                        .xsmall()
                        .label(label.unwrap_or_else(unset))
                        .accessibility_label(spoken.unwrap_or_else(unset))
                        .disabled(form.busy)
                        .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                            names.iter().enumerate().fold(
                                menu.scrollable(true).min_w(px(200.)).max_h(px(320.)),
                                |menu, (ix, name)| {
                                    let view = view.clone();
                                    menu.item(
                                        PopupMenuItem::new(name.clone())
                                            .checked(Some(ix) == at)
                                            .on_click(move |_, _, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    this.pick_new_issue_target(Some(ix), cx)
                                                });
                                            }),
                                    )
                                },
                            )
                        }),
                ),
            );
        }
        column = column
            // Locked while it files: what is typed then would be gone on success.
            .child(
                Input::new(&form.title)
                    .id("new-issue-title")
                    .disabled(form.busy),
            )
            .child(Textarea::new(&form.body).disabled(form.busy));
        let mut pickers = h_flex().flex_wrap().gap_2();
        if !form.choices.labels.is_empty() {
            let (view, names, picked) = (
                view.clone(),
                form.choices.labels.clone(),
                form.labels.clone(),
            );
            let label = match picked.is_empty() {
                true => "Labels".to_owned(),
                false => picked.join(", "),
            };
            pickers = pickers.child(
                Button::new("new-issue-labels")
                    .outline()
                    .xsmall()
                    .label(label)
                    .accessibility_label("Labels")
                    .disabled(form.busy)
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                        names.iter().fold(
                            menu.scrollable(true).min_w(px(200.)).max_h(px(320.)),
                            |menu, name| {
                                let (view, chosen) = (view.clone(), name.clone());
                                menu.item(
                                    PopupMenuItem::new(name.clone())
                                        .checked(picked.contains(name))
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                if let Some(form) = &mut this.new_issue {
                                                    match form
                                                        .labels
                                                        .iter()
                                                        .position(|l| *l == chosen)
                                                    {
                                                        Some(at) => {
                                                            form.labels.remove(at);
                                                        }
                                                        None => form.labels.push(chosen.clone()),
                                                    }
                                                }
                                                cx.notify();
                                            });
                                        }),
                                )
                            },
                        )
                    }),
            );
        }
        if !form.choices.people.is_empty() {
            let (people, chosen) = (form.choices.people.clone(), form.assignee.clone());
            let label = people
                .iter()
                .find(|who| Some(&who.id) == chosen.as_ref())
                .map_or_else(|| "Assignee".to_owned(), |who| who.name.clone());
            pickers = pickers.child(
                Button::new("new-issue-assignee")
                    .outline()
                    .xsmall()
                    .label(label)
                    .accessibility_label("Assignee")
                    .disabled(form.busy)
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                        let nobody = (None, "Nobody".to_owned());
                        let all = people
                            .iter()
                            .map(|who| (Some(who.id.clone()), who.name.clone()));
                        std::iter::once(nobody).chain(all).fold(
                            menu.scrollable(true).min_w(px(200.)).max_h(px(320.)),
                            |menu, (id, name)| {
                                let view = view.clone();
                                menu.item(PopupMenuItem::new(name).checked(id == chosen).on_click(
                                    move |_, _, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            if let Some(form) = &mut this.new_issue {
                                                form.assignee.clone_from(&id);
                                            }
                                            cx.notify();
                                        });
                                    },
                                ))
                            },
                        )
                    }),
            );
        }
        let error = form.error.clone();
        let busy = form.busy;
        let nowhere = form.picked().is_none();
        Some(
            column
                .child(pickers)
                .children(error.map(|e| div().text_sm().text_color(cx.theme().danger).child(e)))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("new-issue-create")
                                .primary()
                                .xsmall()
                                .label(if busy {
                                    "Creating\u{2026}"
                                } else {
                                    "Create issue"
                                })
                                .accessibility_label("Create issue")
                                .disabled(busy || nowhere)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.file_new_issue(window, cx)
                                })),
                        )
                        .child(
                            Button::new("new-issue-cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .accessibility_label("Cancel")
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.new_issue = None;
                                    // Its tab goes with it.
                                    if this.layout == PrLayout::Page {
                                        cx.emit(PrViewEvent::Close);
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// An issue picked in the list takes the form's place; what was typed stays.
    pub(super) fn hide_new_issue(&mut self) {
        if let Some(form) = &mut self.new_issue {
            form.shown = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::PrLayout;
    use super::super::tests::open;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_title_and_text_are_locked_while_it_files(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.set_layout(PrLayout::Page, cx);
                view.open_new_issue(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        for (busy, wanted) in [(true, ""), (false, "x")] {
            cx.update_window(window.into(), |_, window, app| {
                view.update(app, |view, cx| {
                    view.new_issue.as_mut().unwrap().busy = busy;
                    cx.notify();
                });
                let form = view.read(app).new_issue.as_ref().unwrap();
                let (title, body) = (form.title.clone(), form.body.clone());
                window.render_frame(app);
                title.update(app, |state, cx| state.focus(window, cx));
                window.render_frame(app);
                window.input("x", app);
                body.update(app, |state, cx| state.focus(window, cx));
                window.render_frame(app);
                window.input("x", app);
                assert_eq!(*title.read(app).value(), *wanted, "busy: {busy}");
                assert_eq!(*body.read(app).value(), *wanted, "busy: {busy}");
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn what_was_typed_survives_a_failure_and_another_issue(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.set_layout(PrLayout::Page, cx);
                view.open_new_issue(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                let form = view.new_issue.as_mut().unwrap();
                let repo = RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap();
                form.targets = Some(vec![Target::Repository(repo)]);
                let title = form.title.clone();
                title.update(cx, |state, cx| state.set_value("Crash", window, cx));
                assert!(view.holds_state(cx) && view.has_unsaved_text(cx));
                // Reading the places again fails too.
                view.tracked.project = Some(ProjectId::from("p".to_owned()));
                let store = view.engine.store();
                store.set_setting("issue_trackers", "{").unwrap();
                view.file_new_issue(window, cx);
                assert!(view.new_issue.as_ref().unwrap().busy);
            });
        })
        .unwrap();
        // The worktree is missing, so nothing can be sent.
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                let form = view.new_issue.as_ref().unwrap();
                let error = form.error.as_ref().unwrap();
                assert!(!form.busy && !error.contains("issue tracker accounts"));
                // The place is gone too: none is picked in its stead.
                assert_eq!(form.target, None);
                view.show_issue(None, 3, window, cx);
                assert!(!view.new_issue.as_ref().unwrap().shown);
                view.open_new_issue(window, cx);
                // Opened again it still says what became of the filing.
                assert!(view.new_issue.as_ref().unwrap().error.is_some());
                let title = view.new_issue.as_ref().unwrap().title.clone();
                assert_eq!(*title.read(cx).value(), *"Crash");
            });
            window.render_frame(app);
            assert!(window.try_find("new-issue-create").is_some());
        })
        .unwrap();
    }
}
