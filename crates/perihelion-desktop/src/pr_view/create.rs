//! What stands in the column without a pull request: loading, not found, failed, and the form
//! that opens one for the branch.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, Textarea},
    skeleton::Skeleton,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{Load, PrLayout, PrTarget, PrView, PrViewEvent, error_text, host_supported};
use crate::motion::Button;
use crate::review_view::{ANOTHER_GIT_STEP, git_busy, release_git};
use crate::theme;

/// What the column says when the remote has no pull requests Perihelion can read.
pub(super) const UNSUPPORTED: &str =
    "Pull requests are only supported for GitHub and GitLab remotes.";
/// The usual reason a supported host answers nothing.
const CLI_HINT: &str = "Check that `gh` or `glab` is installed and signed in.";

impl PrView {
    pub(super) fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let content = match &self.detail {
            // A pull request on screen is drawn by the column itself.
            Load::Ready(_) => return div().into_any_element(),
            Load::Loading => return self.render_skeleton(cx),
            Load::Failed(error) => message(
                "Could not load pull requests",
                error.clone(),
                Some(CLI_HINT),
                cx,
            )
            .child(h_flex().justify_center().child(self.retry(cx))),
            Load::Missing => match self.target {
                PrTarget::Number(number) => message(
                    format!("Pull request #{number} not found"),
                    "It may be an issue rather than a pull request, or this account can't see it."
                        .into(),
                    None,
                    cx,
                )
                .child(h_flex().justify_center().child(self.retry(cx))),
                PrTarget::Branch if self.host.is_some_and(|host| !host_supported(host)) => div()
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .text_color(muted)
                            .child(UNSUPPORTED),
                    ),
                PrTarget::Branch => self.render_empty_branch(cx),
            },
        };
        v_flex()
            .id("pr-placeholder")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_4()
            .py_6()
            .child(content)
            .into_any_element()
    }

    fn retry(&self, cx: &mut Context<Self>) -> Button {
        Button::new("pr-retry")
            .outline()
            .small()
            .label("Retry")
            .loading(self.loading)
            .on_click(cx.listener(|this, _, _, cx| {
                this.detail = Load::Loading;
                this.refresh_all(cx);
            }))
    }

    fn render_skeleton(&self, cx: &mut Context<Self>) -> AnyElement {
        // The page's list already knows the title.
        let title = match self.target {
            PrTarget::Number(number) => self
                .prs
                .iter()
                .find(|pr| pr.number == number)
                .map(|pr| pr.title.clone()),
            PrTarget::Branch => None,
        };
        v_flex()
            .px_4()
            .py_3()
            .gap_3()
            .map(|this| match title {
                Some(title) => this.child(div().text_base().font_semibold().child(title)),
                None => this.child(Skeleton::new().w(gpui_kit::relative(0.7))),
            })
            .child(Skeleton::new().w(gpui_kit::relative(0.45)))
            .child(Skeleton::new().secondary().w(gpui_kit::relative(0.6)))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(Skeleton::new().secondary())
            .child(Skeleton::new().secondary().w(gpui_kit::relative(0.8)))
            .into_any_element()
    }

    /// The branch has no pull request: open one, ship the branch, or look at the others.
    fn render_empty_branch(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child("No pull request for this branch"),
            )
            .child(self.render_form(cx))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(self.render_ship(cx))
                    .when(self.layout == PrLayout::Panel, |this| {
                        this.child(
                            Button::new("pr-open-page")
                                .ghost()
                                .xsmall()
                                .icon(IconName::GitPullRequest)
                                .label("Open pull requests")
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::OpenPage)),
                                ),
                        )
                    }),
            )
            .child(div().text_xs().text_color(muted).child(format!(
                "If you expected a pull request, {}",
                "check that `gh` or `glab` is installed and signed in."
            )))
    }

    pub(super) fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let creating = self.creating;
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(match &self.form_repo {
                        Some(repo) => format!(
                            "Pushes the current branch, then opens the PR in {}/{}.",
                            repo.domain, repo.path
                        ),
                        None => "Pushes the current branch, then opens the PR.".to_owned(),
                    }),
            )
            .child(
                Input::new(&self.title_input)
                    // Locked while creating because success clears the form.
                    .readonly(creating)
                    .px_3()
                    .h(theme::layout::input_h()),
            )
            .child(Textarea::new(&self.body_input).readonly(creating))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("pr-draft")
                            .checked(self.draft)
                            .accessibility_label("Draft")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.draft = *checked;
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().child("Draft"))
                    .child(div().flex_1())
                    .when(self.writer.is_some(), |this| {
                        let writing = self.generating.is_some();
                        this.child(
                            Button::new("pr-write")
                                .ghost()
                                .small()
                                .label(if writing { "Cancel" } else { "Generate" })
                                .accessibility_label(if writing {
                                    "Cancel writing the pull request"
                                } else {
                                    "Generate a title and description"
                                })
                                .tooltip("Write the title and description from the branch")
                                .disabled(creating)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_text(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("pr-create")
                            .primary()
                            .small()
                            .label("Create")
                            .loading(creating)
                            .disabled(self.busy(cx))
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy(cx) {
            return;
        }
        let title = self.title_input.read(cx).value().trim().to_string();
        if title.is_empty() {
            self.status = Some((None, true, "Write a title first.".into()));
            cx.notify();
            return;
        }
        let body = self.body_input.read(cx).value().trim().to_string();
        let draft = self.draft;
        // The one the form names, wherever the folder's default has moved since.
        let repo = self.form_repo.clone();
        let busy = git_busy(cx);
        let worktree = self.worktree.clone();
        let claimed = worktree.clone();
        // The push must not run while another step rewrites the folder.
        if !busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(claimed.clone())
        }) {
            self.status = Some((None, true, ANOTHER_GIT_STEP.into()));
            cx.notify();
            return;
        }
        // What "Generate" still writes is not what goes out.
        self.stop_generating();
        self.creating = true;
        self.status = None;
        // Detached: the folder is freed even when this view is gone.
        cx.spawn_in(window, async move |this, cx| {
            let sent = (title.clone(), body.clone());
            let result = cx
                .background_spawn(async move {
                    let repo = repo.ok_or_else(|| {
                        perihelion_git::Error::InvalidInput(
                            "Perihelion could not read which repository this pull request would open \
                             in. Refresh, then try again."
                                .into(),
                        )
                    })?;
                    perihelion_git::create_pr_from(&worktree, &repo, &title, &body, draft)
                })
                .await;
            release_git(&busy, &claimed, cx);
            let _ = this.update_in(cx, |this, window, cx| {
                this.created((&sent.0, &sent.1), result, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes the host's answer to a new pull request with the `sent` title and description.
    pub(super) fn created(
        &mut self,
        sent: (&str, &str),
        result: perihelion_git::Result<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.creating = false;
        match result {
            Ok(url) => {
                let url = url.trim();
                let text: SharedString = format!("PR created: {url}").into();
                self.status = Some((None, false, text));
                self.form_open = false;
                self.draft = false;
                // Only what was sent is cleared.
                if self.title_input.read(cx).value().trim() == sent.0 {
                    self.title_input
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
                if self.body_input.read(cx).value().trim() == sent.1 {
                    self.body_input
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
                if let Some(number) = url.rsplit('/').next().and_then(|last| last.parse().ok()) {
                    cx.emit(PrViewEvent::Changed(number));
                }
                self.refresh_all(cx);
            }
            Err(error) if error.unsure() => {
                self.status = Some((
                    None,
                    true,
                    "The host gave no clear answer, so the pull request may have been created. \
                     Check the repository before you create it again."
                        .into(),
                ));
                self.refresh_all(cx);
            }
            Err(error) => self.status = Some((None, true, error_text(error).into())),
        }
        cx.notify();
    }
}

/// A heading, the reason and a hint, centred.
fn message(
    title: impl Into<SharedString>,
    reason: SharedString,
    hint: Option<&'static str>,
    cx: &gpui_kit::App,
) -> gpui_kit::Div {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .gap_2()
        .items_center()
        .text_center()
        .child(div().text_sm().font_medium().child(title.into()))
        .child(div().text_sm().text_color(muted).child(reason))
        .when_some(hint, |this, hint| {
            this.child(div().text_xs().text_color(muted).child(hint))
        })
}
