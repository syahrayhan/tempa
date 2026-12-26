//! The controls of the header: approval, Ship it, the one primary action and the `⋯` menu.
//! What can't be taken back runs on the second press of the same control.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{ButtonVariant, ButtonVariants as _},
    h_flex,
    kbd::Kbd,
    popover::Popover,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    ask_prompt, choose_merge_method, explain_prompt, fix_findings_prompt, has_findings,
    resolve_conflicts_prompt,
};
use perihelion_git::{
    MergeMethod, PrAction, PrDetail, PrHost, PrState, PrimaryControl, ReviewOutcome,
    primary_control,
};

use super::header::state_look;
use super::{DetailTab, Load, PrLayout, PrView, PrViewEvent};
use crate::motion::Button;
use crate::theme;
use crate::workspace::{CopyPullRequest, CopyPullRequestNumber};
use perihelion_engine::{GuideRun, ReviewComments};

fn method_label(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "Merge",
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Rebase => "Rebase and merge",
        MergeMethod::FastForward => "Fast-forward merge",
    }
}

/// `MR` on GitLab, `PR` elsewhere.
fn noun(host: PrHost) -> &'static str {
    if host == PrHost::GitLab { "MR" } else { "PR" }
}

/// Whether the reader may change the pull request's state: their own, or write access.
fn can_change(detail: &PrDetail) -> bool {
    detail.can_write || (!detail.viewer.is_empty() && detail.viewer == detail.author)
}

/// One row of the `⋯` menu.
pub(super) struct Row {
    id: &'static str,
    label: SharedString,
    note: Option<SharedString>,
    icon: IconName,
    danger: bool,
    disabled: bool,
    checked: bool,
    /// Waits for its second press.
    armed: bool,
    shortcut: Option<Kbd>,
}

impl Row {
    pub(super) fn new(id: &'static str, label: impl Into<SharedString>, icon: IconName) -> Self {
        Self {
            id,
            label: label.into(),
            note: None,
            icon,
            danger: false,
            disabled: false,
            checked: false,
            armed: false,
            shortcut: None,
        }
    }

    fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub(super) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(super) fn render(
        self,
        cx: &mut Context<PrView>,
        run: impl Fn(&mut PrView, &mut Window, &mut Context<PrView>) + 'static,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let color = if self.danger {
            cx.theme().danger
        } else {
            cx.theme().foreground
        };
        Button::new(self.id)
            .ghost()
            .small()
            .w_full()
            .h_auto()
            .py_1()
            .px_2()
            .justify_start()
            .disabled(self.disabled)
            .accessibility_label(self.label.clone())
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .text_color(if self.disabled { muted } else { color })
                    .child(Icon::new(self.icon).xsmall().mt_0p5())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            // Buttons keep their text on one line; a note may take two.
                            .whitespace_normal()
                            .child(div().text_sm().child(self.label))
                            .when_some(self.note, |this, note| {
                                this.child(div().text_xs().text_color(muted).child(note))
                            }),
                    )
                    .when(self.checked, |this| {
                        this.child(Icon::new(IconName::Check).xsmall())
                    })
                    .children(self.shortcut),
            )
            .when(self.armed, |button| {
                button.on_mouse_down_out(cx.listener(|this, _, _, cx| this.disarm(cx)))
            })
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
            .into_any_element()
    }
}

impl PrView {
    /// The merge method the primary button uses.
    pub(super) fn merge_method(&self, detail: &PrDetail) -> Option<MergeMethod> {
        choose_merge_method(
            &detail.merge_methods,
            self.merge_pick,
            detail.repository.host,
        )
    }

    /// The commit a merge or an approval applies to: the one the reader was shown.
    pub(super) fn head(&self, detail: &PrDetail) -> String {
        match &self.seen_head {
            Some((number, head)) if *number == detail.info.number => head.clone(),
            _ => detail.info.head_sha.clone(),
        }
    }

    pub(super) fn render_ship(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (shipping, _) = self.ship.clone().filter(|_| self.is_branch_pr())?;
        let compact = self.compact();
        let (label, icon) = if shipping {
            ("Stop shipping", IconName::CircleX)
        } else {
            ("Ship it", IconName::Rocket)
        };
        let button = Button::new("pr-ship")
            .xsmall()
            .icon(icon)
            .accessibility_label(label)
            .tooltip(if shipping {
                "Stop pushing, fixing and merging this chat's branch"
            } else {
                "Ship it: push, open a pull request, fix failing checks with the agent, then \
                 squash-merge"
            })
            .when(!compact, |this| this.label(label))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PrViewEvent::Ship(!shipping))));
        Some(button.outline().into_any_element())
    }

    /// On the page, another branch's pull request can be checked out into the worktree.
    pub(super) fn render_checkout(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.layout != PrLayout::Page || self.is_branch_pr() {
            return None;
        }
        let number = detail.info.number;
        let repository = detail.repository.clone();
        Some(
            Button::new("pr-checkout")
                .outline()
                .xsmall()
                .icon(IconName::Download)
                .accessibility_label("Check out this pull request")
                .tooltip("Check out this pull request in the worktree")
                .loading(self.checking_out == Some(number))
                .disabled(self.busy(cx))
                .when(!self.compact(), |this| this.label("Check out"))
                .on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.checkout(repository.clone(), number, cx)
                    }),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_approve(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let own = detail.viewer.is_empty() || detail.viewer == detail.author;
        let comment = perihelion_git::host_caps(detail.repository.host).comment;
        if own || detail.state != PrState::Open || !comment {
            return None;
        }
        let approved = detail.reviewers.iter().any(|reviewer| {
            reviewer.login == detail.viewer
                && reviewer.outcome == Some(ReviewOutcome::Approved)
                && !reviewer.stale
        });
        if approved {
            return Some(
                badge(
                    IconName::Check,
                    "You approved",
                    theme::palette(cx).added,
                    cx,
                )
                .into_any_element(),
            );
        }
        let number = detail.info.number;
        let drafted = self
            .shared
            .get(&number)
            .is_some_and(|(shared, _)| !shared.read(cx).drafts.comments.is_empty());
        if drafted {
            // Approving alone would leave the line comments behind.
            let button = Button::new("pr-finish-review")
                .xsmall()
                .primary()
                .icon(IconName::MessageSquare)
                .label("Finish review")
                .accessibility_label("Finish review")
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.reading.settling {
                        return;
                    }
                    this.reading.composer_open = true;
                    this.reading.review_mode = true;
                    this.confirm.disarm();
                    cx.notify();
                }));
            return Some(button.into_any_element());
        }
        let action = PrAction::Approve {
            head: self.head(detail),
        };
        let key = ("pr-approve", Some(action.clone()));
        let armed = self.armed(&key);
        let pending = matches!(self.pending, Some((_, PrAction::Approve { .. })));
        let label = if pending {
            "Approving..."
        } else if armed {
            "Confirm approve?"
        } else {
            "Approve"
        };
        let merges = matches!(
            primary_control(detail),
            PrimaryControl::Merge | PrimaryControl::EnableAutoMerge
        );
        let show_label = !self.compact() || armed || pending;
        let button = Button::new("pr-approve")
            .xsmall()
            .icon(IconName::Check)
            .accessibility_label(label)
            .tooltip(label)
            .loading(pending)
            .disabled(self.busy(cx))
            .when(show_label, |this| this.label(label))
            .map(|this| {
                if merges {
                    this.outline()
                } else {
                    this.primary()
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.press(key.clone(), cx) {
                    this.run(action.clone(), cx);
                }
            }));
        Some(self.disarm_outside(button, armed, cx).into_any_element())
    }

    pub(super) fn render_primary(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let control = primary_control(detail);
        let armed_badge = detail
            .auto_merge
            .filter(|_| matches!(detail.state, PrState::Open | PrState::Draft))
            .map(|method| {
                let label = format!("Auto-merge ({})", method_label(method).to_lowercase());
                let tip = format!(
                    "{label}: the host will merge this on its own once its requirements \
                             are met"
                );
                badge(
                    IconName::GitMerge,
                    if self.compact() { "Auto" } else { &label },
                    cx.theme().magenta,
                    cx,
                )
                .id("pr-auto-merge-armed")
                .aria_label(tip.clone())
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .into_any_element()
            });
        let primary = match control {
            PrimaryControl::Merged | PrimaryControl::Closed => {
                let (icon, color, word) = state_look(detail.state, cx);
                Some(badge(icon, word, color, cx).into_any_element())
            }
            PrimaryControl::ResolveConflicts => Some(self.render_resolve(detail, cx)),
            // "Merge stack" stands for them: merging one layer would merge it into another's branch.
            PrimaryControl::Merge | PrimaryControl::EnableAutoMerge if self.stack.owns_merge() => {
                None
            }
            PrimaryControl::Ready => Some(self.render_ready(cx)),
            PrimaryControl::EnableAutoMerge => self.merge_method(detail).map(|method| {
                let action = PrAction::EnableAutoMerge {
                    method,
                    head: self.head(detail),
                };
                self.render_merge(
                    "pr-auto-merge",
                    action,
                    [
                        "Auto-merge".to_string(),
                        "Confirm auto-merge?".to_string(),
                        "Enabling...".to_string(),
                    ],
                    format!("Auto-merge ({})", method_label(method).to_lowercase()),
                    cx,
                )
            }),
            PrimaryControl::Merge => self.merge_method(detail).map(|method| {
                let action = PrAction::Merge {
                    method,
                    head: self.head(detail),
                };
                let label = method_label(method).to_string();
                self.render_merge(
                    "pr-merge",
                    action,
                    [
                        label.clone(),
                        "Confirm merge?".to_string(),
                        "Merging...".to_string(),
                    ],
                    label,
                    cx,
                )
            }),
            // The badge stands for it.
            PrimaryControl::AutoMergeArmed | PrimaryControl::None => None,
        };
        if primary.is_none() && armed_badge.is_none() {
            return None;
        }
        Some(
            h_flex()
                .gap_1()
                .children(armed_badge)
                .children(primary)
                .into_any_element(),
        )
    }

    /// One press, or two where a refresh put it where another button was.
    fn render_ready(&self, cx: &mut Context<Self>) -> AnyElement {
        let key = ("pr-ready", Some(PrAction::Ready));
        let armed = self.armed(&key);
        let label = if armed {
            "Confirm ready?"
        } else {
            "Ready for review"
        };
        let button = Button::new("pr-ready")
            .primary()
            .xsmall()
            .icon(if armed {
                IconName::Check
            } else {
                IconName::GitPullRequestArrow
            })
            .accessibility_label(label)
            .tooltip(label)
            .loading(matches!(self.pending, Some((_, PrAction::Ready))))
            .disabled(self.busy(cx))
            .when(!self.compact() || armed, |this| this.label(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.press(key.clone(), cx) {
                    this.run(PrAction::Ready, cx);
                }
            }));
        self.disarm_outside(button, armed, cx).into_any_element()
    }

    /// A merge or auto-merge button. `labels` are resting, armed and running.
    fn render_merge(
        &self,
        id: &'static str,
        action: PrAction,
        labels: [String; 3],
        tip: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [resting, confirm, running] = labels;
        let key = (id, Some(action.clone()));
        let armed = self.armed(&key);
        let pending = self
            .pending
            .as_ref()
            .is_some_and(|(_, pending)| *pending == action);
        let label = if pending {
            running
        } else if armed {
            confirm
        } else {
            resting
        };
        let button = Button::new(id)
            .primary()
            .xsmall()
            .icon(if armed {
                IconName::Check
            } else {
                IconName::GitMerge
            })
            .accessibility_label(label.clone())
            .tooltip(if armed || pending { label.clone() } else { tip })
            .loading(pending)
            .disabled(self.busy(cx))
            .when(!self.compact(), |this| this.label(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.press(key.clone(), cx) {
                    this.run(action.clone(), cx);
                }
            }));
        self.disarm_outside(button, armed, cx).into_any_element()
    }

    fn render_resolve(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        // The thread's own branch is updated in its worktree; any other goes to the composer.
        let update = self.updates_branch();
        let prompt = resolve_conflicts_prompt(&Self::pr_ref(detail));
        // Merging into the worktree takes two presses; writing a prompt changes nothing.
        let key = ("pr-resolve-conflicts", None);
        let armed = update && self.armed(&key);
        let label = if armed {
            "Confirm update?"
        } else {
            "Resolve conflicts"
        };
        let button = Button::new("pr-resolve-conflicts")
            .outline()
            .xsmall()
            .text_color(cx.theme().danger)
            .icon(if armed {
                IconName::Check
            } else {
                IconName::TriangleAlert
            })
            .accessibility_label(label)
            .tooltip(label)
            .when(!self.compact() || armed, |this| this.label(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.reading.settling {
                    return;
                }
                if !update {
                    this.add_to_chat(prompt.clone(), cx);
                } else if this.press(key.clone(), cx) {
                    cx.emit(PrViewEvent::UpdateBranch);
                }
            }));
        self.disarm_outside(button, armed, cx).into_any_element()
    }

    pub(super) fn render_menu(
        &self,
        detail: &PrDetail,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity();
        let number = detail.info.number;
        Popover::new("pr-menu")
            .anchor(gpui_kit::Anchor::TopRight)
            .open(self.reading.menu_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.reading.menu_open = *open;
                this.confirm.disarm();
                cx.notify();
            }))
            .trigger(
                Button::new("pr-more")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .accessibility_label("Pull request actions"),
            )
            .content(move |_, window, cx| {
                owner.update(cx, |this, cx| this.menu(number, window, cx))
            })
            .into_any_element()
    }

    /// Closes the menu.
    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.reading.menu_open = false;
        self.confirm.disarm();
        cx.notify();
    }

    /// A menu row that changes the pull request. It always takes two presses: a refresh moves
    /// rows, so a press aimed at one can land on another.
    fn confirm_row(
        &self,
        row: Row,
        confirm: &'static str,
        action: PrAction,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (row.id, Some(action.clone()));
        let row = if self.armed(&key) {
            Row {
                label: confirm.into(),
                icon: IconName::Check,
                armed: true,
                ..row
            }
        } else {
            row
        };
        row.disabled(self.busy(cx)).render(cx, move |this, _, cx| {
            if this.press(key.clone(), cx) {
                this.close_menu(cx);
                this.run(action.clone(), cx);
            }
        })
    }

    fn menu(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let detail = match &self.detail {
            Load::Ready(detail) if detail.info.number == number => detail.clone(),
            _ => return div().into_any_element(),
        };
        let host = detail.repository.host;
        let host_name = host.name();
        let caps = perihelion_git::repo_caps(&detail.repository);
        let open = matches!(detail.state, PrState::Open | PrState::Draft);
        let change = can_change(&detail);
        let control = primary_control(&detail);
        let (threads, remarks, comments) = self.findings();
        let unread = match comments {
            ReviewComments::Loading => {
                Some("Review comments are still loading and are not included.")
            }
            ReviewComments::Unreadable => {
                Some("Review comments could not be read and are not included.")
            }
            ReviewComments::Read | ReviewComments::Truncated => None,
        };
        // Unread comments may hold findings, so the row stays usable.
        let fixable = unread.is_some()
            || has_findings(
                &threads,
                &remarks.iter().collect::<Vec<_>>(),
                &detail.checks,
            );
        let rule = || div().h(px(1.)).my_1().bg(cx.theme().border);
        let rules = [rule(), rule(), rule()];
        let [first, second, third] = rules;
        let mut rows = Vec::new();

        rows.push(
            Row::new("pr-menu-refresh", "Refresh", IconName::RefreshCw).render(
                cx,
                |this, _, cx| {
                    this.close_menu(cx);
                    this.refresh_all(cx);
                },
            ),
        );
        let ask = ask_prompt(&Self::pr_ref(&detail));
        rows.push(
            Row::new(
                "pr-menu-ask",
                "Ask a question",
                IconName::MessageCircleQuestionMark,
            )
            .note("Adds the pull request to this thread's composer.")
            .render(cx, move |this, _, cx| {
                this.close_menu(cx);
                this.add_to_chat(ask.clone(), cx);
            }),
        );
        let explain = explain_prompt(&Self::pr_ref(&detail));
        rows.push(
            Row::new(
                "pr-menu-explain",
                format!("Explain this {}", noun(host)),
                IconName::BookOpen,
            )
            .note("A walk through the diff and what to read closely.")
            .render(cx, move |this, _, cx| {
                this.close_menu(cx);
                this.add_to_chat(explain.clone(), cx);
            }),
        );
        if self.guides_on {
            let running = self.guide.run == Some(GuideRun::Running);
            let label = if running {
                "Writing guide..."
            } else if self.guide.guide.is_some() {
                "Rewrite guide"
            } else {
                "Write guide"
            };
            rows.push(
                Row::new("pr-menu-guide", label, IconName::ScrollText)
                    .disabled(running)
                    .render(cx, |this, window, cx| {
                        this.close_menu(cx);
                        if this.guide.guide.is_none() {
                            this.reading.tab = DetailTab::Guide;
                            this.guide.focus.focus(window, cx);
                        }
                        this.write_guide(cx);
                    }),
            );
        }
        let fix = fix_findings_prompt(
            &Self::pr_ref(&detail),
            &threads,
            &remarks.iter().collect::<Vec<_>>(),
            &detail.checks,
            comments,
        );
        let mut fix_row = Row::new(
            "pr-menu-fix",
            "Fix findings in this thread",
            IconName::Hammer,
        );
        fix_row.note = unread.map(SharedString::from);
        rows.push(fix_row.disabled(!fixable).render(cx, move |this, _, cx| {
            this.close_menu(cx);
            this.add_to_chat(fix.clone(), cx);
        }));
        rows.push(first.into_any_element());

        if change && detail.state == PrState::Open {
            rows.push(self.confirm_row(
                Row::new(
                    "pr-menu-draft",
                    "Convert to draft",
                    IconName::GitPullRequestDraft,
                ),
                "Confirm draft?",
                PrAction::Draft,
                cx,
            ));
        }
        if change && detail.state == PrState::Draft && control != PrimaryControl::Ready {
            rows.push(self.confirm_row(
                Row::new(
                    "pr-menu-ready",
                    "Ready for review",
                    IconName::GitPullRequestArrow,
                ),
                "Confirm ready?",
                PrAction::Ready,
                cx,
            ));
        }
        let method = self.merge_method(&detail);
        if let Some(method) = method.filter(|_| open && detail.can_write) {
            let head = self.head(&detail);
            let single = !self.stack.owns_merge();
            if single
                && matches!(
                    control,
                    PrimaryControl::EnableAutoMerge | PrimaryControl::AutoMergeArmed
                )
            {
                rows.push(self.confirm_row(
                    Row::new("pr-menu-merge-now", "Merge now", IconName::GitMerge),
                    "Confirm merge?",
                    PrAction::Merge {
                        method,
                        head: head.clone(),
                    },
                    cx,
                ));
            }
            if detail.auto_merge.is_some() {
                rows.push(self.confirm_row(
                    Row::new(
                        "pr-menu-auto-off",
                        "Disable auto-merge",
                        IconName::CircleSlash,
                    ),
                    "Confirm disable?",
                    PrAction::DisableAutoMerge,
                    cx,
                ));
            } else if single && detail.can_auto_merge && control != PrimaryControl::EnableAutoMerge
            {
                rows.push(self.confirm_row(
                    Row::new("pr-menu-auto-on", "Enable auto-merge", IconName::GitMerge),
                    "Confirm auto-merge?",
                    PrAction::EnableAutoMerge { method, head },
                    cx,
                ));
            }
            if detail.merge_methods.len() > 1 {
                for (ix, each) in detail.merge_methods.iter().copied().enumerate() {
                    let id =
                        ["pr-method-0", "pr-method-1", "pr-method-2", "pr-method-3"][ix.min(3)];
                    let mut row = Row::new(id, method_label(each), IconName::GitMerge);
                    row.checked = each == method;
                    rows.push(row.render(cx, move |this, _, cx| {
                        this.pick_method(each, cx);
                    }));
                }
            }
        }
        rows.push(second.into_any_element());

        let url = detail.info.url.clone();
        rows.push(
            Row::new(
                "pr-menu-open",
                format!("Open on {host_name}"),
                IconName::ExternalLink,
            )
            .render(cx, move |this, _, cx| {
                this.close_menu(cx);
                super::open_link(&url, cx);
            }),
        );
        // The shortcuts act on the branch's pull request only.
        let branch = self.is_branch_pr();
        let mut link = Row::new("pr-menu-copy-link", "Copy link", IconName::Link);
        link.shortcut = branch
            .then(|| Kbd::binding_for_action(&CopyPullRequest, None, window))
            .flatten();
        let url = detail.info.url.clone();
        rows.push(link.render(cx, move |this, _, cx| {
            this.close_menu(cx);
            this.copy("pr-copy-link", url.clone(), cx);
        }));
        let (url, title) = (detail.info.url.clone(), detail.info.title.clone());
        rows.push(
            Row::new("pr-menu-link", "Link to this thread", IconName::Link2).render(
                cx,
                move |this, _, cx| {
                    this.close_menu(cx);
                    cx.emit(PrViewEvent::LinkToThread {
                        url: url.clone(),
                        title: title.clone(),
                    });
                },
            ),
        );
        let mut copy_number = Row::new(
            "pr-menu-copy-number",
            format!("Copy {} number", noun(host)),
            IconName::Copy,
        );
        copy_number.shortcut = branch
            .then(|| Kbd::binding_for_action(&CopyPullRequestNumber, None, window))
            .flatten();
        rows.push(copy_number.render(cx, move |this, _, cx| {
            this.close_menu(cx);
            this.copy("pr-copy-number", number.to_string(), cx);
        }));

        let mut last = Vec::new();
        match detail.state {
            PrState::Open | PrState::Draft if change => last.push(
                self.confirm_row(
                    Row::new(
                        "pr-menu-close",
                        "Close pull request",
                        IconName::GitPullRequestClosed,
                    )
                    .danger(),
                    "Confirm close?",
                    PrAction::Close,
                    cx,
                ),
            ),
            PrState::Closed if change && caps.reopen => last.push(self.confirm_row(
                Row::new("pr-menu-reopen", "Reopen pull request", IconName::RotateCcw),
                "Confirm reopen?",
                PrAction::Reopen,
                cx,
            )),
            PrState::Merged if detail.can_write && caps.revert => last.push(self.confirm_row(
                Row::new("pr-menu-revert", "Revert changes", IconName::RotateCcw).danger(),
                "Confirm revert?",
                PrAction::Revert,
                cx,
            )),
            _ => {}
        }
        if caps.delete_branch && !open && !detail.is_fork && detail.can_write {
            let branch = detail.info.head_branch.clone();
            if !last.is_empty() {
                last.push(third.into_any_element());
            }
            last.push(
                Row::new("pr-menu-delete-branch", "Delete branch", IconName::Trash)
                    .note(branch.clone())
                    .danger()
                    .disabled(self.busy(cx))
                    .render(cx, move |this, window, cx| {
                        this.close_menu(cx);
                        this.confirm_delete(number, branch.clone(), window, cx);
                    }),
            );
        }
        if !last.is_empty() {
            rows.push(
                div()
                    .h(px(1.))
                    .my_1()
                    .bg(cx.theme().border)
                    .into_any_element(),
            );
            rows.extend(last);
        }

        v_flex()
            .id("pr-menu-list")
            .w(px(280.))
            .max_h(px(440.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    /// Keeps the method for this repository and uses it at once.
    pub(super) fn pick_method(&mut self, method: MergeMethod, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let repository = detail.repository.clone();
        self.merge_pick = Some(method);
        self.picked = Some((repository.clone(), method));
        self.confirm.disarm();
        let engine = self.engine.clone();
        cx.background_spawn(async move {
            if let Err(error) = engine.set_pr_merge_method(&repository, method) {
                log::warn!("could not keep the merge method: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    /// Deleting a branch asks in a dialog that names it.
    fn confirm_delete(
        &mut self,
        number: u64,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let repository = detail.repository.path.clone();
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let name = branch.clone();
            alert
                .title(format!("Delete branch {branch}?"))
                .description(format!(
                    "This deletes {branch} from {repository}. Local branches and worktrees are \
                     not changed."
                ))
                .confirm()
                .ok_text("Delete branch")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let name = name.clone();
                    let _ = owner.update(cx, |this, cx| {
                        // The dialog was opened for this pull request only.
                        if this.shown_number() == Some(number) {
                            this.run(PrAction::DeleteBranch(name), cx);
                        }
                    });
                    true
                })
        });
    }
}

/// A rounded label with an icon, for a state nobody can press.
fn badge(icon: IconName, text: &str, color: gpui_kit::Hsla, cx: &gpui_kit::App) -> gpui_kit::Div {
    h_flex()
        .h(px(20.))
        .gap_1()
        .px_1p5()
        .rounded(px(6.))
        .border_1()
        .border_color(cx.theme().border)
        .text_xs()
        .font_medium()
        .text_color(color)
        .child(Icon::new(icon).size_3())
        .child(text.to_string())
}
