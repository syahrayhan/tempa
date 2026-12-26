//! The top of the column: repository and number with the actions, the title, who wrote it and
//! the branches. Scrolling the body folds it into two lines.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, input::Textarea, menu::ContextMenuExt as _,
    popover::Popover, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    canvas, div, prelude::FluentBuilder as _, px,
};
use perihelion_git::{Mergeability, PrDetail, PrHost, PrState};

use super::summary::avatar;
use super::{Editor, PrAction, PrLayout, PrView, PrViewEvent, age};
use crate::menus;
use crate::motion::Button;
use crate::theme;

/// Height of the line that replaces the folded title, author and branches.
pub(super) const CONDENSED_ROW_H: Pixels = px(28.);

/// Below this column width action labels turn into icons.
pub(super) const COMPACT_W: Pixels = px(480.);

/// Icon, colour and word of a pull request's state.
pub(super) fn state_look(state: PrState, cx: &App) -> (IconName, Hsla, &'static str) {
    let palette = theme::palette(cx);
    match state {
        PrState::Open => (IconName::GitPullRequestArrow, palette.added, "Open"),
        PrState::Draft => (
            IconName::GitPullRequestDraft,
            cx.theme().muted_foreground,
            "Draft",
        ),
        PrState::Closed => (IconName::GitPullRequestClosed, cx.theme().danger, "Closed"),
        PrState::Merged => (IconName::GitMerge, cx.theme().magenta, "Merged"),
    }
}

/// `3 commits`, or `250+ commits` when the host holds more than were read.
pub(super) fn commit_count(detail: &PrDetail) -> String {
    let count = detail.commits.len();
    if detail.commits_truncated {
        format!("{count}+ commits")
    } else if count == 1 {
        "1 commit".to_string()
    } else {
        format!("{count} commits")
    }
}

fn file_count(files: u32) -> String {
    if files == 1 {
        "1 file".to_string()
    } else {
        format!("{files} files")
    }
}

/// The command that checks a pull request out in a terminal.
fn checkout_command(detail: &PrDetail) -> String {
    let number = detail.info.number;
    match detail.repository.host {
        PrHost::GitLab => format!("glab mr checkout {number}"),
        // `fj` does not check out by number, so the command is one any clone can run.
        PrHost::Forgejo => {
            let url = detail.info.url.split("/pulls/").next().unwrap_or_default();
            let url = url.replace('\'', "'\\''");
            format!(
                "git fetch '{url}' refs/pull/{number}/head && git checkout -B pulls/{number} FETCH_HEAD"
            )
        }
        PrHost::Bitbucket => bitbucket_checkout(detail),
        // `az` checks out a branch of the repository itself, never a fork's.
        PrHost::AzureDevOps if detail.is_fork => String::new(),
        PrHost::AzureDevOps => format!("az repos pr checkout --id {number}"),
        PrHost::GitCafe => format!("cafe pr checkout {number}"),
        PrHost::TanStackSource => format!("src pr checkout {number}"),
        PrHost::CursorOrigin => format!("origin pr checkout {number}"),
        _ => format!("gh pr checkout {number}"),
    }
}

/// Empty for a fork on Cloud, whose branch is in a repository no address here names.
fn bitbucket_checkout(detail: &PrDetail) -> String {
    let number = detail.info.number;
    let branch = detail.info.head_branch.replace('\'', "'\\''");
    if !detail.is_fork {
        format!("git fetch origin '{branch}' && git switch '{branch}'")
    } else if detail.repository.domain != "bitbucket.org" {
        format!(
            "git fetch origin refs/pull-requests/{number}/from && \
             git checkout -B pulls/{number} FETCH_HEAD"
        )
    } else {
        String::new()
    }
}

fn line_counts(detail: &PrDetail, cx: &App) -> AnyElement {
    let palette = theme::palette(cx);
    // GitLab reports no line counts.
    if detail.additions == 0 && detail.deletions == 0 {
        return div().into_any_element();
    }
    h_flex()
        .gap_1p5()
        .child(
            div()
                .text_color(palette.added)
                .child(format!("+{}", detail.additions)),
        )
        .child(
            div()
                .text_color(palette.removed)
                .child(format!("-{}", detail.deletions)),
        )
        .into_any_element()
}

impl PrView {
    /// Header without a pull request: the way out, and nothing to act on.
    pub(super) fn render_bare_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = match self.target {
            super::PrTarget::Number(number) => format!("#{number}"),
            super::PrTarget::Branch => "Pull request".to_string(),
        };
        h_flex()
            .flex_none()
            .h(px(36.))
            .pl_4()
            .pr_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_1().min_w_0().truncate().child(title))
            .child(
                Button::new("pr-refresh-bare")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .accessibility_label("Refresh")
                    .tooltip("Refresh")
                    .loading(self.loading)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx))),
            )
            .children(self.render_close(cx))
            .into_any_element()
    }

    fn render_close(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (self.layout == PrLayout::Panel).then(|| {
            Button::new("pr-close")
                .ghost()
                .xsmall()
                .icon(IconName::PanelRight)
                .accessibility_label("Collapse pull request panel")
                .tooltip("Collapse pull request panel")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(PrViewEvent::Close)))
                .into_any_element()
        })
    }

    pub(super) fn render_header(
        &mut self,
        detail: &PrDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let condensed = self.reading.condensed;
        let fold = self.fold_height.clone();
        let body = if condensed {
            self.render_condensed_row(detail, cx)
        } else {
            v_flex()
                .relative()
                .child(
                    canvas(
                        move |bounds, _, _| fold.set(bounds.size.height),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(self.render_title(detail, cx))
                .child(self.render_meta(detail, cx))
                .child(self.render_branches(detail, cx))
                .into_any_element()
        };
        v_flex()
            .id("pr-header")
            .flex_none()
            .pt_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_crumbs(detail, window, cx))
            .child(body)
            .into_any_element()
    }

    fn render_crumbs(
        &mut self,
        detail: &PrDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let number = detail.info.number;
        let url = detail.info.url.clone();
        let (icon, color, state) = state_look(detail.state, cx);
        let repository = detail.repository.path.clone();
        let repository_url = format!(
            "https://{}/{}",
            detail.repository.domain, detail.repository.path
        );
        let link = Button::new("pr-number")
            .ghost()
            .xsmall()
            .px_1()
            .flex_none()
            .text_color(color)
            .accessibility_label(format!("{state}: open #{number} in the browser"))
            .tooltip(format!("{state}. Open in the browser"))
            .child(
                h_flex()
                    .gap_0p5()
                    .font_medium()
                    .child(Icon::new(icon).xsmall())
                    .child(format!("#{number}"))
                    .child(Icon::new(IconName::ExternalLink).size_2p5()),
            )
            .on_click({
                let url = url.clone();
                move |_, _, cx| super::open_link(&url, cx)
            })
            .context_menu(move |menu, window, cx| {
                menus::fill(menu, &super::link_entries(&url), window, cx)
            });
        let crumbs = h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .overflow_hidden()
            .text_xs()
            .text_color(muted)
            .map(|this| {
                if self.reading.condensed {
                    this.child(link).child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(detail.info.title.clone()),
                    )
                } else {
                    this.child(
                        Button::new("pr-repository")
                            .ghost()
                            .xsmall()
                            .px_0()
                            .min_w_0()
                            .accessibility_label(format!("Open {repository} repository"))
                            .tooltip(format!("Open {repository}"))
                            .child(div().min_w_0().truncate().child(repository))
                            .on_click(move |_, _, cx| super::open_link(&repository_url, cx)),
                    )
                    .child(link)
                }
            });
        let compact = self.compact();
        h_flex()
            .h(px(28.))
            .pl_4()
            .pr_3()
            .gap_2()
            .min_w_0()
            .child(crumbs)
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .when(detail.is_private, |this| {
                        this.child(
                            h_flex()
                                .id("pr-private")
                                .gap_1()
                                .px_1p5()
                                .h(px(20.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(cx.theme().border)
                                .text_xs()
                                .text_color(muted)
                                .aria_label("Private repository")
                                .child(Icon::new(IconName::Lock).size_3())
                                .when(!compact, |this| this.child("Private")),
                        )
                    })
                    .children(self.render_approve(detail, cx))
                    .children(self.render_ship(cx))
                    .children(self.render_stack(detail, cx))
                    .children(self.render_primary(detail, cx))
                    .children(self.render_checkout(detail, cx))
                    .child(self.render_menu(detail, window, cx))
                    .children(self.render_close(cx)),
            )
            .into_any_element()
    }

    pub(super) fn compact(&self) -> bool {
        self.width > px(0.) && self.width < COMPACT_W
    }

    fn render_title(&mut self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let number = detail.info.number;
        if self.editors.contains_key(&(number, true)) {
            return div()
                .px_4()
                .pt_2()
                .child(self.render_editor(number, true, cx))
                .into_any_element();
        }
        let title = detail.info.title.clone();
        h_flex()
            .px_4()
            .pt_2()
            .gap_1()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_base()
                    .font_semibold()
                    .overflow_hidden()
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(detail.info.title.clone()),
            )
            .when(detail.can_write, |this| {
                this.child(
                    Button::new("pr-edit-title")
                        .ghost()
                        .xsmall()
                        .flex_none()
                        .icon(IconName::Pencil)
                        .accessibility_label("Edit title")
                        .tooltip("Edit title")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit(number, true, title.clone(), window, cx)
                        })),
                )
            })
            .into_any_element()
    }

    /// Opens the title or description for editing.
    pub(super) fn edit(
        &mut self,
        number: u64,
        title: bool,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = cx.new(|cx| {
            let mut state = gpui_kit::component::input::TextareaState::new(window, cx)
                .auto_grow(if title { 1 } else { 4 }, if title { 3 } else { 14 });
            state.set_value(text.clone(), window, cx);
            state
        });
        state.update(cx, |state, cx| state.focus(window, cx));
        self.editors
            .insert((number, title), Editor { state, was: text });
        cx.notify();
    }

    /// The open title or description editor with Cancel and Save.
    pub(super) fn render_editor(
        &self,
        number: u64,
        title: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (number, title);
        let Some(editor) = self.editors.get(&key) else {
            return div().into_any_element();
        };
        let saving = matches!(
            &self.pending,
            Some((of, action)) if *of == number && match action {
                PrAction::SetTitle(_) => title,
                PrAction::SetBody(_) => !title,
                _ => false,
            }
        );
        let (cancel, save) = if title {
            ("pr-title-cancel", "pr-title-save")
        } else {
            ("pr-body-cancel", "pr-body-save")
        };
        v_flex()
            .gap_2()
            // Locked while saving because success closes it.
            .child(Textarea::new(&editor.state).readonly(saving))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new(cancel)
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .disabled(saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.editors.remove(&key);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(save)
                            .primary()
                            .xsmall()
                            .label(if saving { "Saving..." } else { "Save" })
                            .disabled(self.busy(cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(editor) = this.editors.get(&key) else {
                                    return;
                                };
                                let text = editor.state.read(cx).value().trim().to_string();
                                // A title is required, a description may be emptied.
                                if (title && text.is_empty()) || this.shown_number() != Some(number)
                                {
                                    return;
                                }
                                this.run(
                                    if title {
                                        PrAction::SetTitle(text)
                                    } else {
                                        PrAction::SetBody(text)
                                    },
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_meta(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let command = checkout_command(detail);
        let copied = self.copied == Some("pr-copy-checkout");
        let label = if copied {
            "Checkout command copied"
        } else {
            "Copy checkout command"
        };
        let narrow = self.compact();
        let text: SharedString = command.clone().into();
        let updated = age(&detail.updated_at);
        h_flex()
            .px_4()
            .mt_2()
            .min_h(px(20.))
            .gap_1p5()
            .min_w_0()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(avatar(&detail.author, px(16.), None, cx))
            .child(div().min_w_0().truncate().child(detail.author.clone()))
            .when(!updated.is_empty(), |this| {
                this.child("·")
                    .child(div().flex_none().child(format!("updated {updated}")))
            })
            .child("·")
            .child(div().flex_none().child(commit_count(detail)))
            .child(div().flex_1())
            .children((!command.is_empty()).then(|| {
                Button::new("pr-copy-checkout")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .accessibility_label(label)
                    .tooltip(if narrow {
                        format!("{label}: {command}")
                    } else {
                        label.to_string()
                    })
                    .when(!narrow, |this| {
                        this.child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(text),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy("pr-copy-checkout", command.clone(), cx)
                    }))
            }))
            .into_any_element()
    }

    fn render_branches(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let head = detail.info.head_branch.clone();
        let copied = self.copied == Some("pr-copy-branch");
        h_flex()
            .px_4()
            .mt_4()
            .pb_2()
            .gap_1p5()
            .min_w_0()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .text_color(muted)
            .children(self.render_base_warning(detail, cx))
            .child(
                div()
                    .flex_none()
                    .max_w(gpui_kit::relative(0.4))
                    .truncate()
                    .child(detail.info.base_branch.clone()),
            )
            .child(Icon::new(IconName::ArrowLeft).flex_none().size_3())
            .child(
                // Takes what is left, so a long name is cut instead of pushing the counts out.
                h_flex().flex_1().min_w_0().overflow_hidden().child(
                    Button::new("pr-copy-branch")
                        .ghost()
                        .xsmall()
                        .px_1()
                        .min_w_0()
                        .max_w_full()
                        .flex_shrink_1()
                        .accessibility_label(if copied {
                            "Branch name copied"
                        } else {
                            "Copy pull request branch"
                        })
                        .tooltip(if copied {
                            "Branch name copied".to_string()
                        } else {
                            format!("Copy {head}")
                        })
                        .child(div().w_full().min_w_0().truncate().child(head.clone()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy("pr-copy-branch", head.clone(), cx)
                        })),
                ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    // Azure DevOps counts none, and a count of nothing says nothing.
                    .children((detail.changed_files > 0).then(|| {
                        h_flex()
                            .gap_1()
                            .child(Icon::new(IconName::FileDiff).size_3())
                            .child(file_count(detail.changed_files))
                    }))
                    .child(line_counts(detail, cx)),
            )
            .into_any_element()
    }

    /// The warning beside the base branch: conflicts, or a branch that is behind.
    fn render_base_warning(&self, detail: &PrDetail, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = matches!(detail.state, PrState::Open | PrState::Draft);
        let conflicting = detail.mergeable == Mergeability::Conflicting;
        if !open || !(conflicting || detail.behind_base) {
            return None;
        }
        let palette = theme::palette(cx);
        let base = detail.info.base_branch.clone();
        let (color, message): (Hsla, String) = if conflicting {
            (cx.theme().danger, format!("Conflicts with {base}"))
        } else {
            (
                palette.warning,
                format!("This branch is out-of-date with {base}."),
            )
        };
        let clean = detail.mergeable == Mergeability::Mergeable;
        let update = self.updates_branch() && !conflicting;
        let busy = self.busy(cx);
        let key = ("pr-update", None);
        let armed = self.armed(&key);
        let owner = cx.entity().downgrade();
        let label = message.clone();
        Some(
            Popover::new("pr-behind")
                .trigger(
                    Button::new("pr-behind-button")
                        .ghost()
                        .xsmall()
                        .px_0()
                        .icon(Icon::new(IconName::TriangleAlert).text_color(color))
                        .accessibility_label(label),
                )
                .content(move |_, _, cx| {
                    let (owner, outside, key) = (owner.clone(), owner.clone(), key.clone());
                    v_flex()
                        .gap_2()
                        .max_w(px(260.))
                        .text_xs()
                        .child(message.clone())
                        .when(clean, |this| {
                            this.child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Changes can be cleanly merged."),
                            )
                        })
                        .when(update, |this| {
                            this.child(
                                Button::new("pr-update")
                                    .outline()
                                    .xsmall()
                                    .label(if armed {
                                        "Confirm update?"
                                    } else {
                                        "Update branch"
                                    })
                                    .disabled(busy)
                                    .tooltip(
                                        "Merge the base branch into this branch; the agent \
                                         resolves conflicts",
                                    )
                                    .when(armed, |button| {
                                        button.on_mouse_down_out(move |_, _, cx| {
                                            let _ = outside.update(cx, |this, cx| this.disarm(cx));
                                        })
                                    })
                                    .on_click(move |_, _, cx| {
                                        let _ = owner.update(cx, |this, cx| {
                                            if this.press(key.clone(), cx) {
                                                cx.emit(PrViewEvent::UpdateBranch);
                                            }
                                        });
                                    }),
                            )
                        })
                })
                .into_any_element(),
        )
    }

    fn render_condensed_row(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .h(CONDENSED_ROW_H)
            .px_4()
            .gap_2()
            .min_w_0()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(avatar(&detail.author, px(16.), None, cx))
            .child(div().flex_none().child(age(&detail.updated_at)))
            .child(div().w(px(1.)).h(px(12.)).bg(cx.theme().border))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(
                        div()
                            .max_w(gpui_kit::relative(0.4))
                            .truncate()
                            .child(detail.info.base_branch.clone()),
                    )
                    .child(Icon::new(IconName::ArrowLeft).size_3())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(detail.info.head_branch.clone()),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    // Azure DevOps counts none, and a count of nothing says nothing.
                    .children((detail.changed_files > 0).then(|| {
                        h_flex()
                            .gap_1()
                            .child(Icon::new(IconName::FileDiff).size_3())
                            .child(detail.changed_files.to_string())
                    }))
                    .child(line_counts(detail, cx)),
            )
            .into_any_element()
    }
}
