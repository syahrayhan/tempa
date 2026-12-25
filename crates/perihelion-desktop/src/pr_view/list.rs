//! The "Pull requests" page: the repository's open pull requests and issues beside the column.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    list::ListItem,
    resizable::{h_resizable, resizable_panel},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    MouseMoveEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{PrListFilter, PrListState};
use perihelion_git::{IssueState, ItemRef, PrHost, PullRequestInfo, RepoId, StackPlace};

use super::{PrTarget, PrView, PrViewEvent, error_text, host_supported};
use crate::motion::Button;
use crate::theme;

/// How many open PRs the left pane asks for.
const LIST_LIMIT: usize = 30;

/// How many open issues the Issues tab asks for.
const ISSUE_LIMIT: usize = 50;

/// What the left pane lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListTab {
    PullRequests,
    Issues,
}

/// Short label of the detected host for the header badge.
fn host_label(host: PrHost) -> &'static str {
    match host {
        PrHost::GitHub => "GitHub",
        PrHost::GitLab => "GitLab",
        PrHost::Bitbucket => "Bitbucket",
        PrHost::Forgejo => "Forgejo",
        PrHost::AzureDevOps => "Azure DevOps",
        PrHost::Other => "No host",
    }
}

/// Where the listed pull requests sit in stacks; the list is shown without that when it
/// cannot be read.
fn stack_places(dir: &std::path::Path, prs: &[PullRequestInfo]) -> HashMap<u64, StackPlace> {
    let Some(repository) = prs.first().and_then(|pr| RepoId::from_pr_url(&pr.url)) else {
        return HashMap::new();
    };
    let numbers: Vec<u64> = prs.iter().map(|pr| pr.number).collect();
    perihelion_git::pr_stack_places(dir, &repository, &numbers).unwrap_or_else(|error| {
        log::warn!("could not read the stacks of the list: {error}");
        HashMap::new()
    })
}

/// What the PR list shows when it is empty.
fn empty_list_hint(host: Option<PrHost>, filtered: bool) -> &'static str {
    match host {
        Some(h) if !host_supported(h) => super::create::UNSUPPORTED,
        _ if filtered => "No pull requests match.",
        _ => {
            "No open pull requests. If you expected some, check that `gh` or `glab` is installed and signed in."
        }
    }
}

impl PrView {
    pub(super) fn load_list(&mut self, cx: &mut Context<Self>) {
        if self.tab == ListTab::Issues {
            self.load_issues(cx);
        }
        self.load_views();
        self.list_revision += 1;
        let revision = self.list_revision;
        self.list_loading = true;
        let dir = self.worktree.clone();
        let filter = self.views.filter.clone();
        self._list_task = cx.spawn(async move |this, cx| {
            let (result, places) = cx
                .background_spawn(async move {
                    let result = super::views::read_list(&dir, &filter, LIST_LIMIT);
                    let places = result
                        .as_ref()
                        .map_or_else(|_| Default::default(), |prs| stack_places(&dir, prs));
                    (result, places)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.list_revision != revision {
                    return;
                }
                this.list_loading = false;
                match result {
                    Ok(prs) => {
                        this.prs = prs;
                        this.stack.places = places;
                        this.list_error = None;
                    }
                    Err(error) => this.list_error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn show_tab(&mut self, tab: ListTab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == ListTab::Issues && !self.issues_loaded && !self.issues_loading {
            self.load_issues(cx);
        }
        cx.notify();
    }

    fn show_issue_state(&mut self, state: IssueState, cx: &mut Context<Self>) {
        if self.issue_state != state {
            // Rows of the other state would stay under a failed read.
            self.issues.clear();
            self.tracked.issues.clear();
            self.issues_error = None;
            self.tracked.error = None;
        }
        self.issue_state = state;
        self.load_issues(cx);
    }

    pub(super) fn load_issues(&mut self, cx: &mut Context<Self>) {
        self.issues_revision += 1;
        let revision = self.issues_revision;
        self.issues_loading = true;
        let dir = self.worktree.clone();
        let state = self.issue_state;
        let query = self.issue_search.read(cx).value().to_string();
        // Read apart, so a tracker that hangs holds back none of the repository's issues.
        if let Some(project) = self.tracked.project.clone() {
            self.tracked.loading = true;
            let (engine, query) = (self.engine.clone(), query.clone());
            #[cfg(test)]
            let hold = self.tracked.hold;
            cx.spawn(async move |this, cx| {
                let tracked = cx
                    .background_spawn(async move {
                        #[cfg(test)]
                        if hold {
                            std::future::pending::<()>().await;
                        }
                        engine.tracker_issues(&project, state, &query, ISSUE_LIMIT)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.issues_revision != revision {
                        return;
                    }
                    this.tracked.loading = false;
                    match tracked {
                        Ok(issues) => {
                            this.tracked.issues = issues;
                            this.tracked.error = None;
                        }
                        Err(error) => this.tracked.error = Some(error.to_string().into()),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        self._issues_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    perihelion_git::list_issues(&dir, state, &query, ISSUE_LIMIT)
                        .map_err(error_text)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.issues_revision != revision {
                    return;
                }
                this.issues_loading = false;
                this.issues_loaded = true;
                match result {
                    Ok(issues) => {
                        this.issues = issues;
                        this.issues_error = None;
                    }
                    Err(error) => this.issues_error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// The page: its header, then the list beside `column`.
    pub(super) fn render_page(&mut self, column: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let form = self.form_open.then(|| {
            div()
                .flex_none()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(self.render_form(cx))
        });
        v_flex()
            .size_full()
            .min_h_0()
            .child(self.render_page_header(cx))
            .children(form)
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("pr-panes")
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(220.)..px(480.))
                                .child(self.render_list(cx)),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(360.)..px(4000.))
                                .child(column),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_page_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        theme::layout::panel_header(cx)
            .child(
                Button::new("pr-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to chat")
                    .tooltip("Back to chat")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::Close))),
            )
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child("Pull requests & issues"),
            )
            .when_some(self.host, |this, host| {
                this.child(badge(
                    host_label(host),
                    palette.text_secondary,
                    palette.inset,
                ))
            })
            .child(div().flex_1())
            .child(
                Button::new("pr-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("Refresh")
                    .loading(self.list_loading || self.loading || self.issues_loading)
                    .tooltip("Reload pull requests, checks and issues")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx))),
            )
            .child(
                Button::new("pr-new")
                    .outline()
                    .small()
                    .icon(IconName::Plus)
                    .label("New PR")
                    .selected(self.form_open)
                    .tooltip("Open the create pull request form")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.form_open = !this.form_open;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = match self.tab {
            ListTab::PullRequests => self.render_pr_rows(cx),
            ListTab::Issues => self.render_issue_rows(cx),
        };
        let tab = self.tab;
        let issue_label = if self.issues_loaded {
            format!("Issues ({})", self.issues.len() + self.tracked.issues.len())
        } else {
            "Issues".to_string()
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .h(theme::layout::subbar_h())
                    .px_3()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("pr-tab-prs")
                            .ghost()
                            .xsmall()
                            .label(match self.views.filter.state {
                                PrListState::Open => format!("Open PRs ({})", self.prs.len()),
                                _ => format!("PRs ({})", self.prs.len()),
                            })
                            .selected(tab == ListTab::PullRequests)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_tab(ListTab::PullRequests, cx)
                            })),
                    )
                    .child(
                        Button::new("pr-tab-issues")
                            .ghost()
                            .xsmall()
                            .label(issue_label)
                            .selected(tab == ListTab::Issues)
                            .tooltip("Issues of this project")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.show_tab(ListTab::Issues, cx)),
                            ),
                    ),
            )
            .child(match tab {
                ListTab::PullRequests => self.pr_filters(cx),
                ListTab::Issues => self.issue_filters(cx),
            })
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn issue_filters(&self, cx: &mut Context<Self>) -> AnyElement {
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
                h_flex().child(
                    Button::new("issue-new")
                        .outline()
                        .xsmall()
                        .icon(IconName::Plus)
                        .label("New issue")
                        .accessibility_label("New issue")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_new_issue(window, cx)),
                        ),
                ),
            )
            .child(h_flex().gap_1().children(states.map(|(id, label, state)| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .label(label)
                    .accessibility_label(format!("{label} issues"))
                    .selected(self.issue_state == state)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_issue_state(state, cx)))
            })))
            .into_any_element()
    }

    /// A centred spinner, error or hint for an empty list.
    fn render_empty(
        &self,
        loading: bool,
        loading_text: &'static str,
        error: Option<SharedString>,
        hint: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let content = if loading {
            v_flex()
                .items_center()
                .gap_3()
                .child(Spinner::new())
                .child(div().text_sm().text_color(muted).child(loading_text))
                .into_any_element()
        } else if let Some(error) = error {
            div()
                .text_sm()
                .text_center()
                .text_color(cx.theme().danger)
                .child(error)
                .into_any_element()
        } else {
            div()
                .text_sm()
                .text_center()
                .text_color(muted)
                .child(hint)
                .into_any_element()
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px_4()
            .child(content)
            .into_any_element()
    }

    fn render_issue_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.issues.is_empty() && self.tracked.issues.is_empty() {
            let hint = match self.host {
                Some(h) if !host_supported(h) => {
                    "Issues are only supported for GitHub and GitLab remotes."
                }
                _ => "No issues match.",
            };
            return self.render_empty(
                self.issues_loading || self.tracked.loading,
                "Loading issues\u{2026}",
                self.tracked.error.clone().or(self.issues_error.clone()),
                hint,
                cx,
            );
        }
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let border = cx.theme().border;
        let rows = self.issues.iter().enumerate().map(|(ix, issue)| {
            let number = issue.number;
            let url = issue.url.clone();
            let shown = self
                .issue
                .as_ref()
                .is_some_and(|pane| pane.number == number && self.tracked.shown.is_none());
            let start = issue.clone();
            let repository = ItemRef::parse(&issue.url).map(|item| item.repo);
            h_flex()
                .id(("issue-row", ix))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_issue(repository.clone(), number, window, cx)
                }))
                .when(shown, |row| row.bg(cx.theme().list_active))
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
                                        .child(format!("#{number}")),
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
                        .when(!issue.labels.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(muted)
                                    .child(issue.labels.join(" \u{b7} ")),
                            )
                        }),
                )
                .child(
                    Button::new(("issue-start", ix))
                        .outline()
                        .xsmall()
                        .icon(IconName::Play)
                        .label("Start thread")
                        .tooltip("New thread that works on this issue")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(PrViewEvent::StartFromIssue(start.clone()))
                        })),
                )
                .child(
                    Button::new(("issue-open", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ExternalLink)
                        .accessibility_label(format!("Open issue #{number} in the browser"))
                        .tooltip("Open in browser")
                        .on_click(move |_, _, cx| super::open_link(&url, cx)),
                )
        });
        // One source failing does not hide what the other gave.
        let danger = cx.theme().danger;
        let errors = [&self.tracked.error, &self.issues_error]
            .into_iter()
            .flatten()
            .map(|error| {
                div()
                    .px_3p5()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error.clone())
            })
            .collect::<Vec<_>>();
        let rows = rows.collect::<Vec<_>>();
        v_flex()
            .id("issue-list")
            .size_full()
            .overflow_y_scroll()
            .children(errors)
            .children(self.tracker_rows(cx))
            .children(rows)
            .into_any_element()
    }

    fn render_pr_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let shown = match self.target {
            PrTarget::Number(number) => Some(number),
            PrTarget::Branch => self.shown_number(),
        };
        if self.prs.is_empty() {
            return self.render_empty(
                self.list_loading,
                "Loading pull requests\u{2026}",
                self.list_error.clone(),
                empty_list_hint(self.host, self.views.filter != PrListFilter::default()),
                cx,
            );
        }
        let rows = self.prs.iter().enumerate().map(|(ix, pr)| {
            let number = pr.number;
            let open = pr.state == "OPEN";
            let swept = self.views.swept(&pr.url);
            let close = (open && (self.views.speed || swept))
                .then(|| self.close_button(ix, number, pr.url.clone(), cx));
            let place = self.render_place(number, RepoId::from_pr_url(&pr.url), cx);
            let selected = shown == Some(number) || swept;
            let item = ListItem::new(SharedString::from(format!("pr-row:{number}")))
                .selected(selected)
                .px_3p5()
                .py_2p5()
                .w_full()
                .min_w_0()
                .accessibility_label(format!("#{number} {}", pr.title))
                .on_click({
                    let repository = RepoId::from_pr_url(&pr.url);
                    cx.listener(move |this, _, _, cx| {
                        this.show_of(repository.clone(), number, cx);
                    })
                })
                .child(
                    v_flex()
                        .w_full()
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
                                        .child(format!("#{number}")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .truncate()
                                        .child(pr.title.clone()),
                                )
                                .when(!open, |this| {
                                    this.child(badge(
                                        if pr.state == "MERGED" {
                                            "Merged"
                                        } else {
                                            "Closed"
                                        },
                                        palette.text_secondary,
                                        palette.inset,
                                    ))
                                })
                                .when(pr.is_draft && open, |this| {
                                    this.child(badge(
                                        "Draft",
                                        palette.text_secondary,
                                        palette.inset,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(format!("{} \u{2192} {}", pr.head_branch, pr.base_branch)),
                        ),
                );
            h_flex()
                .id(("pr-row-line", ix))
                .w_full()
                .min_w_0()
                .items_center()
                .on_mouse_move(cx.listener(move |this, _, _, cx| this.drag_sweep(ix, cx)))
                .child(div().flex_1().min_w_0().child(item))
                .when(place.is_some() || close.is_some(), |row| {
                    // The row's colour goes on behind its buttons.
                    let buttons = h_flex().self_stretch().flex_none().pr_2();
                    row.child(
                        buttons
                            .when(selected, |el| el.bg(cx.theme().list_active))
                            .children(place)
                            .children(close),
                    )
                })
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .id("pr-list")
            .size_full()
            .overflow_y_scroll()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.views.speed != event.modifiers.shift {
                    this.views.speed = event.modifiers.shift;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.views.speed {
                    this.views.speed = false;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish_sweep(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish_sweep(window, cx)),
            )
            .children(rows)
            .into_any_element()
    }
}

/// A small rounded label.
fn badge(text: &str, fg: Hsla, bg: Hsla) -> AnyElement {
    div()
        .flex_none()
        .px_1p5()
        .rounded(px(4.))
        .text_xs()
        .text_color(fg)
        .bg(bg)
        .child(text.to_string())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::super::tests::open;
    use super::*;
    use gpui_kit::TestAppContext;
    use perihelion_core::ProjectId;

    #[gpui_kit::test]
    fn the_repositorys_issues_do_not_wait_for_a_tracker(cx: &mut TestAppContext) {
        let (view, _window, _data) = open(cx);
        view.update(cx, |view, cx| {
            view.set_project(ProjectId::from("p"));
            view.tracked.hold = true;
            view.load_issues(cx);
        });
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert!(view.issues_loaded && !view.issues_loading);
            assert!(view.tracked.loading);
        });
    }

    #[gpui_kit::test]
    fn another_state_starts_without_the_rows_of_the_last(cx: &mut TestAppContext) {
        let (view, _window, _data) = open(cx);
        view.update(cx, |view, cx| {
            view.issues = vec![perihelion_git::IssueInfo {
                host: PrHost::GitHub,
                number: 1,
                title: "Old".into(),
                url: String::new(),
                labels: Vec::new(),
                body: String::new(),
            }];
            view.show_issue_state(IssueState::Closed, cx);
            assert!(view.issues.is_empty());
        });
    }

    #[test]
    fn host_labels_and_support() {
        assert_eq!(host_label(PrHost::AzureDevOps), "Azure DevOps");
        assert_eq!(host_label(PrHost::GitHub), "GitHub");
        assert!(host_supported(PrHost::GitLab));
        assert!(!host_supported(PrHost::Bitbucket));
        assert!(empty_list_hint(Some(PrHost::Forgejo), false).contains("only supported"));
        assert!(empty_list_hint(Some(PrHost::GitHub), false).contains("`gh`"));
        assert!(empty_list_hint(Some(PrHost::GitHub), true).contains("match"));
    }
}
