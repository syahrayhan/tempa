//! The card beside the chat that says where it runs and what comes next:
//! folder, scripts, branch, pull request, changes and use.

use super::*;
use crate::find_bar;
use crate::menus;
use crate::workspace::details_rows::ITEMS;
use crate::workspace::header::icon_button;

/// Card width and its distance to the chat's edges.
const CARD_W: f32 = 280.;
const CARD_GAP: f32 = 12.;
/// Room between the messages and the card.
const CLEARANCE: f32 = 32.;
/// The card sits beside the chat only when this much is left for messages.
const MIN_CHAT_W: f32 = 640.;

/// The git step a chat needs next, as the card names it. `None` when its work
/// is all on the pull request.
fn next_git_step(dirty: bool, ahead: bool, has_pr: bool) -> Option<&'static str> {
    match (dirty, ahead, has_pr) {
        (true, _, false) => Some("Commit, push & PR"),
        (true, _, true) => Some("Commit & push"),
        (false, _, false) => Some("Push & create PR"),
        (false, true, true) => Some("Push"),
        (false, false, true) => None,
    }
}

fn separated(section: gpui_kit::Div, cx: &App) -> gpui_kit::Div {
    section
        .px_2()
        .pt_2()
        .pb_2p5()
        .border_t_1()
        .border_color(cx.theme().border.opacity(0.65))
}

/// A line of the card: icon, label and whatever follows.
pub(in crate::workspace) fn row(
    id: impl Into<gpui_kit::ElementId>,
    icon: IconName,
    label: &str,
    cx: &App,
) -> Button {
    let hover = if cx.theme().is_dark() {
        gpui_kit::white().opacity(0.08)
    } else {
        gpui_kit::black().opacity(0.035)
    };
    let ink = cx.theme().foreground.opacity(0.8);
    Button::new(id)
        .custom(
            timeline::quiet(cx)
                .hover(hover)
                .active(hover)
                .foreground(ink)
                .hover_foreground(ink),
        )
        .small()
        .h(px(32.))
        .px_2p5()
        .min_w_0()
        .rounded(px(8.))
        .justify_start()
        .accessibility_label(label.to_owned())
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2p5()
                .text_size(px(13.))
                .font_medium()
                .child(
                    Icon::new(icon)
                        .size(px(16.))
                        .flex_none()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(div().min_w_0().truncate().child(label.to_owned())),
        )
}

fn chevron(cx: &App) -> Icon {
    Icon::new(IconName::ChevronDown)
        .size(px(16.))
        .flex_none()
        // In line with the split rows' buttons.
        .mr(px(-2.))
        .text_color(cx.theme().muted_foreground)
}

impl Workspace {
    /// Whether the card fits beside a chat this wide.
    fn details_fit(&self) -> bool {
        // Zero before the first layout; wide windows are the common case.
        let width = f32::from(self.chat_area.get());
        width == 0. || width - CARD_W - CARD_GAP - CLEARANCE - 24. >= MIN_CHAT_W
    }

    /// Keeps the chat's width, and draws again when it changed.
    pub(super) fn measure_chat(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (area, owner) = (self.chat_area.clone(), cx.entity().downgrade());
        gpui_kit::canvas(
            move |bounds, _, cx| {
                if area.replace(bounds.size.width) != bounds.size.width {
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// Room to keep free at the chat's right edge.
    pub(super) fn details_inset(&self) -> Pixels {
        if self.settings.show_details && self.details_fit() {
            px(CARD_W + CARD_GAP + CLEARANCE - 24.)
        } else {
            px(0.)
        }
    }

    pub(in crate::workspace) fn details_shown(&self) -> bool {
        if self.details_fit() {
            self.settings.show_details
        } else {
            self.details_over_chat
        }
    }

    pub(in crate::workspace) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        if self.details_fit() {
            self.edit_settings(
                |settings| settings.show_details = !settings.show_details,
                cx,
            );
        } else {
            self.details_over_chat = !self.details_over_chat;
            cx.notify();
        }
    }

    pub(in crate::workspace) fn edit_settings(
        &mut self,
        edit: impl FnOnce(&mut AppSettings),
        cx: &mut Context<Self>,
    ) {
        match self.engine.update_settings(edit) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't save the setting", error),
        }
        cx.notify();
    }

    /// Git actions are one setting: the card's row and the changes panel's commit row.
    pub(in crate::workspace) fn show_git_actions(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.edit_settings(|settings| settings.show_git_actions = shown, cx);
        if let Some((review, _)) = &self.review {
            let shown = self.settings.show_git_actions;
            review.update(cx, |review, cx| review.set_git_actions(shown, cx));
        }
    }

    pub(in crate::workspace) fn details_item(&self, id: &str) -> bool {
        // Hidden until turned on, unlike the other items.
        if id == "git" {
            return self.settings.show_git_actions;
        }
        !self.settings.hidden_details.iter().any(|item| item == id)
    }

    pub(super) fn render_details_card(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.details_shown() {
            return None;
        }
        let show = |id| self.details_item(id);
        let mut place: Vec<AnyElement> = Vec::new();
        if show("workspace") {
            place.push(self.render_workspace_row(open, cx));
        }
        if show("open-in") {
            place.extend(self.render_open_in_row(open, cx));
        }
        if show("scripts") {
            place.extend(self.render_script_row(cx));
            place.extend(self.action_rows(cx));
        }
        let mut git: Vec<AnyElement> = Vec::new();
        // The project's branch and changes are not those of a worktree still to be made.
        let waiting = matches!(open.workspace, WorkspaceChoice::NewWorktree { .. });
        if show("branch") && !waiting {
            git.push(self.render_branch_row(open, cx));
            git.extend(open.current_pr.clone().map(|pr| {
                row(
                    "current-pr",
                    IconName::GitPullRequest,
                    &pr_badge(pr.number, &open.pr_checks),
                    cx,
                )
                .w_full()
                .tooltip(pr.title.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_link(&pr.url, false, window, cx)
                }))
                .into_any_element()
            }));
        }
        if !open.branches.is_empty() && !waiting {
            if show("git") {
                git.extend(self.render_git_row(open, cx));
            }
            if show("repositories") {
                git.extend(self.repository_rows(open, cx));
            }
            if show("changes") {
                git.push(self.render_changes_row(open, cx));
            }
        }
        let servers = if show("servers") {
            self.server_rows(open, cx)
        } else {
            Vec::new()
        };
        let lineage = if show("lineage") {
            self.lineage_rows(open, cx)
        } else {
            Vec::new()
        };
        let linked = if show("linked") {
            self.linked_rows(open, cx)
        } else {
            Vec::new()
        };
        let mut worktree: Vec<AnyElement> = Vec::new();
        worktree.extend(merged::merged_archive_button(open, cx));
        worktree.extend(spotlight::spotlight_buttons(open, cx));
        let usage = self.render_usage_rows(open, cx);
        let sections: Vec<_> = [place, git, linked, worktree, servers, lineage, usage]
            .into_iter()
            .filter(|rows| !rows.is_empty())
            .collect();
        let empty = sections.is_empty();
        let floating = !self.details_fit();
        let owner = cx.entity().downgrade();
        let hidden = self.settings.hidden_details.clone();
        let git_shown = self.settings.show_git_actions;
        let card = v_flex()
            .id("details-card")
            .test_support()
            .occlude()
            .w(px(CARD_W))
            .max_h_full()
            .overflow_y_scroll()
            .rounded(px(16.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(theme::palette(cx).surface)
            .when(floating, |card| card.shadow_lg())
            .children(sections.into_iter().enumerate().map(|(nth, rows)| {
                separated(v_flex(), cx)
                    .when(nth == 0, |section| section.border_t_0())
                    .children(rows)
            }))
            .when(empty, |card| {
                card.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_size(px(13.))
                        .text_color(cx.theme().muted_foreground)
                        .child("Right-click to choose what to show"),
                )
            })
            .context_menu(move |menu, _, _| {
                let reset = owner.clone();
                let rows =
                    ITEMS.iter().fold(menu, |menu, &(id, label)| {
                        let owner = owner.clone();
                        let shown = match id {
                            "git" => git_shown,
                            _ => !hidden.iter().any(|item| item == id),
                        };
                        menu.item(PopupMenuItem::new(label).checked(shown).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    if id == "git" {
                                        return this.show_git_actions(!shown, cx);
                                    }
                                    this.edit_settings(
                                        |settings| {
                                            settings.hidden_details.retain(|item| item != id);
                                            if shown {
                                                settings.hidden_details.push(id.to_owned());
                                            }
                                        },
                                        cx,
                                    )
                                });
                            },
                        ))
                    });
                rows.separator()
                    .item(
                        PopupMenuItem::new("Reset to default").on_click(move |_, _, cx| {
                            let _ = reset.update(cx, |this, cx| this.reset_details(cx));
                        }),
                    )
            });
        // The find bar stands in the same corner.
        let above = if self.finds_in(&open.thread.id) {
            find_bar::HEIGHT + find_bar::GAP
        } else {
            px(0.)
        };
        let placed = div()
            .absolute()
            .top(px(CARD_GAP) + above)
            .bottom(px(CARD_GAP))
            .right(px(CARD_GAP))
            .w(px(CARD_W))
            .child(card);
        if !floating {
            return Some(placed.into_any_element());
        }
        // A click on the chat closes the card and still reaches the chat. The
        // card's own menus reach past its edge, so "outside the card" would
        // be too much.
        Some(
            div()
                .absolute()
                .size_full()
                .child(
                    div()
                        .id("details-backdrop")
                        .test_support()
                        .absolute()
                        .size_full()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.details_over_chat = false;
                            cx.notify();
                        })),
                )
                .child(placed)
                .into_any_element(),
        )
    }

    fn render_workspace_row(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let worktree = open.worktree().is_some();
        let waiting = matches!(open.workspace, WorkspaceChoice::NewWorktree { .. });
        let folder = open.workdir.clone();
        row(
            "details-folder",
            if worktree || waiting {
                IconName::FolderGit2
            } else {
                IconName::Folder
            },
            if worktree {
                "Worktree"
            } else if waiting {
                "New worktree"
            } else {
                "Local checkout"
            },
            cx,
        )
        .w_full()
        .tooltip(format!("{}\n{REVEAL_LABEL}", folder.display()))
        .on_click(move |_, _, cx| cx.reveal_path(&folder))
        .into_any_element()
    }

    fn render_open_in_row(&self, open: &OpenThread, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editors = open_in::installed();
        let preferred = self.settings.preferred_editor.as_deref();
        let (editor, _) = editors
            .iter()
            .find(|(editor, _)| Some(editor.label) == preferred)
            .or(editors.first())?;
        let label = editor.label;
        let owner = cx.entity().downgrade();
        let folder = open.workdir.clone();
        Some(
            h_flex()
                .w_full()
                .child(
                    row(
                        "open-in-editor",
                        IconName::SquareArrowOutUpRight,
                        "Open in editor",
                        cx,
                    )
                    .flex_1()
                    .tooltip(format!("Open {} in {label}", folder.display()))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_in_editor(label, cx))),
                )
                .child(
                    icon_button("choose-editor", IconName::ChevronDown)
                        .size(px(32.))
                        .text_color(cx.theme().muted_foreground)
                        .accessibility_label("Choose an editor")
                        .tooltip("Choose an editor")
                        .dropdown_menu(move |menu, _, _| {
                            editors.iter().fold(menu, |menu, (editor, _)| {
                                let owner = owner.clone();
                                menu.item(
                                    PopupMenuItem::new(editor.label)
                                        .checked(editor.label == label)
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.open_in_editor(editor.label, cx)
                                            });
                                        }),
                                )
                            })
                        }),
                )
                .into_any_element(),
        )
    }

    /// The editor picked last, or the first one installed.
    pub(in crate::workspace) fn open_favorite_editor(&mut self, cx: &mut Context<Self>) {
        let preferred = self.settings.preferred_editor.as_deref();
        let editors = open_in::installed();
        if let Some((editor, _)) = editors
            .iter()
            .find(|(editor, _)| Some(editor.label) == preferred)
            .or(editors.first())
        {
            self.open_in_editor(editor.label, cx);
        }
    }

    /// Opens the chat's folder in an editor and keeps that editor as the pick.
    fn open_in_editor(&mut self, label: &'static str, cx: &mut Context<Self>) {
        let Some(folder) = self.open.as_ref().map(|open| open.workdir.clone()) else {
            return;
        };
        let Some((_, path)) = open_in::installed()
            .iter()
            .find(|(editor, _)| editor.label == label)
        else {
            return;
        };
        if self.settings.preferred_editor.as_deref() != Some(label) {
            self.edit_settings(
                |settings| settings.preferred_editor = Some(label.to_owned()),
                cx,
            );
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { open_in::open(path, &folder) })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    this.fail(&format!("Couldn't open {label}"), error);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_script_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.has_run_script() {
            return None;
        }
        let running = self.run_script_running(cx);
        let (icon, label, tooltip) = if running {
            (IconName::CircleStop, "Stop", "Stop the run script")
        } else {
            (
                IconName::Play,
                "Run",
                "Start the project's run script (perihelion.json)",
            )
        };
        Some(
            row("run-script", icon, label, cx)
                .w_full()
                .tooltip(tooltip)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_run_script(window, cx)))
                .into_any_element(),
        )
    }

    /// The branch, with a menu to switch, start, fetch or push one.
    fn render_branch_row(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let label = open.branch().unwrap_or("Project folder");
        if open.branches.is_empty() {
            return row("branch-picker", IconName::GitBranch, label, cx)
                .w_full()
                .disabled(true)
                .into_any_element();
        }
        let branches: Vec<(String, SharedString, bool)> = open
            .branches
            .iter()
            .map(|branch| {
                let mut label = branch.name.clone();
                if branch.ahead > 0 {
                    label.push_str(&format!("  \u{2191}{}", branch.ahead));
                }
                if branch.behind > 0 {
                    label.push_str(&format!("  \u{2193}{}", branch.behind));
                }
                (branch.name.clone(), label.into(), branch.is_current)
            })
            .collect();
        let busy = self.git_step_blocked(open, cx);
        let owner = cx.entity().downgrade();
        let current = open.branches.iter().find(|branch| branch.is_current);
        let current = current.map(|branch| branch.name.clone());
        let picker = row("branch-picker", IconName::GitBranch, label, cx)
            .w_full()
            .child(chevron(cx))
            .disabled(busy)
            .tooltip("Switch branch, or start a new one")
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.max_h(px(320.)).scrollable(true);
                for (name, label, current) in &branches {
                    let owner = owner.clone();
                    let name = name.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(*current)
                            .disabled(*current)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    owner.update(cx, |this, cx| this.checkout(name.clone(), cx));
                            }),
                    );
                }
                let (new_owner, fetch_owner) = (owner.clone(), owner.clone());
                menu.separator()
                    .item(
                        PopupMenuItem::new("New branch…").on_click(move |_, window, cx| {
                            let _ =
                                new_owner.update(cx, |this, cx| this.toggle_branch_bar(window, cx));
                        }),
                    )
                    .item(
                        PopupMenuItem::new("Fetch origin").on_click(move |_, _, cx| {
                            let _ = fetch_owner.update(cx, |this, cx| this.fetch_origin(cx));
                        }),
                    )
            });
        menus::copies_on_right_click("branch-picker-line", "Copy branch name", current, picker)
    }

    /// The next git step as one click, the single steps in its menu.
    fn render_git_row(&self, open: &OpenThread, cx: &mut Context<Self>) -> Option<AnyElement> {
        let current = open.branches.iter().find(|branch| branch.is_current)?;
        let protected = perihelion_git::is_protected_branch(&current.name);
        let dirty = !open.changes.is_empty();
        let has_pr = has_open_pr(open);
        let unpushed = current.ahead > 0 || current.upstream.is_none();
        // A chat that hasn't run yet has nothing to push.
        let step =
            next_git_step(dirty, unpushed, has_pr).filter(|_| dirty || !open.items.is_empty());
        let busy = self.git_step_blocked(open, cx);
        let owner = cx.entity().downgrade();
        let menu_branch = current.name.clone();
        let act =
            move |label: &'static str,
                  enabled: bool,
                  run: fn(&mut Self, String, &mut Window, &mut Context<Self>)| {
                let (owner, branch) = (owner.clone(), menu_branch.clone());
                PopupMenuItem::new(label)
                    .disabled(!enabled)
                    .on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| run(this, branch.clone(), window, cx));
                    })
            };
        let worktree = open.thread.worktree_path.is_some();
        let branch = current.name.clone();
        Some(
            h_flex()
                .w_full()
                .child(
                    row(
                        "git-next-step",
                        IconName::GitCommitHorizontal,
                        step.unwrap_or("Up to date"),
                        cx,
                    )
                    .flex_1()
                    .disabled(busy || protected || step.is_none())
                    .tooltip(if protected {
                        "This branch is protected. Switch to another one to commit or push."
                    } else {
                        "Uses the chat's title for the commit and the pull request"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.publish(branch.clone(), true, !has_pr, cx)
                    })),
                )
                .child(
                    icon_button("git-actions", IconName::ChevronDown)
                        .size(px(32.))
                        .text_color(cx.theme().muted_foreground)
                        .accessibility_label("Git actions")
                        .tooltip("Git actions")
                        .disabled(busy)
                        .dropdown_menu(move |menu, _, _| {
                            menu.item(act("Review and commit…", dirty, |this, _, window, cx| {
                                this.open_review(window, cx)
                            }))
                            .item(act("Push branch", !protected, |this, branch, _, cx| {
                                this.publish(branch, false, false, cx)
                            }))
                            .item(act(
                                "Create pull request",
                                !protected && !has_pr,
                                |this, branch, _, cx| this.publish(branch, false, true, cx),
                            ))
                            .separator()
                            .item(act("Ship it…", worktree, |this, _, window, cx| {
                                this.confirm_ship(window, cx)
                            }))
                            .separator()
                            .item(act(
                                "Hide Git actions",
                                true,
                                |this, _, _, cx| this.show_git_actions(false, cx),
                            ))
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_changes_row(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        let (additions, deletions) = open.changes.iter().fold((0, 0), |(a, d), change| {
            (
                a + u64::from(change.additions),
                d + u64::from(change.deletions),
            )
        });
        row("details-changes", IconName::FileDiff, "Changes", cx)
            .w_full()
            .child(crate::change_tree::diff_stat(additions, deletions, cx))
            .tooltip("Review what this chat changed since the last commit")
            .on_click(cx.listener(|this, _, window, cx| this.open_review(window, cx)))
            .into_any_element()
    }

    /// Context, cost and account limits of the picked agent, once it reports them.
    fn render_usage_rows(&self, open: &OpenThread, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let agent = self.picked_agent();
        let context = agent.and_then(|agent| {
            open.sessions
                .iter()
                .find(|session| {
                    session.provider == agent.provider
                        && session.account_id.as_deref() == agent.account_id()
                        && session.model == agent.model
                })
                .and_then(|session| Some((session.used_tokens?, session.context_window?)))
        });
        let fact = |id: &'static str, icon, label: &'static str, value: String, tight, tip| {
            h_flex()
                .id(id)
                .h(px(32.))
                .px_2p5()
                .gap_2p5()
                .text_size(px(13.))
                .child(
                    Icon::new(icon)
                        .size(px(16.))
                        .flex_none()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .font_medium()
                        .text_color(cx.theme().foreground.opacity(0.8))
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if tight {
                            theme::palette(cx).warning
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(value),
                )
                .tooltip(move |window, cx| {
                    let tip: &String = &tip;
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .into_any_element()
        };
        if self.details_item("context")
            && let Some((used, size)) = context
        {
            let percent = (used as f64 / size.max(1) as f64 * 100.).round();
            let tight = percent >= 80.;
            let mut tip = format!(
                "{} of {} tokens in this agent's context",
                compact(used as u64),
                compact(size as u64)
            );
            if tight {
                tip.push_str(
                    ". It will start forgetting soon; a fork or a new thread starts fresh.",
                );
            }
            let value = format!("{percent:.0}%");
            rows.push(fact(
                "context-meter",
                IconName::Gauge,
                "Context window",
                value,
                tight,
                tip,
            ));
        }
        if self.details_item("cost")
            && let Some((micros, currency)) = thread_cost(&open.sessions)
        {
            rows.push(fact(
                "cost-meter",
                IconName::CircleDollarSign,
                "Cost",
                format_cost(micros, &currency),
                false,
                "What this thread's agents have reported spending so far".to_owned(),
            ));
        }
        if self.details_item("usage") {
            rows.extend(self.render_live_quota(cx));
            rows.extend(self.render_source_limits(cx));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_git_row_names_the_step_that_is_left() {
        assert_eq!(next_git_step(true, true, false), Some("Commit, push & PR"));
        assert_eq!(next_git_step(true, false, true), Some("Commit & push"));
        assert_eq!(next_git_step(false, true, false), Some("Push & create PR"));
        assert_eq!(next_git_step(false, true, true), Some("Push"));
        assert_eq!(next_git_step(false, false, true), None);
    }

    #[gpui_kit::test]
    fn the_card_sits_beside_a_wide_chat_and_floats_over_a_narrow_one(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        cx.update(gpui_kit::init);
        for (width, beside) in [(1400., true), (900., false)] {
            let data = tempfile::tempdir().unwrap();
            let folder = tempfile::tempdir().unwrap();
            let engine = Engine::open(data.path()).unwrap();
            let project = engine.add_project(folder.path()).unwrap();
            let thread = engine
                .create_thread(&project.id, "Card", Isolation::ProjectRoot)
                .unwrap();
            let mut workspace = None;
            let frame = cx.open_window(gpui_kit::size(px(width), px(780.)), |w, app| {
                let entity = app.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
                workspace = Some(entity.clone());
                Root::new(entity, w, app)
            });
            let workspace = workspace.unwrap();
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, w, app| {
                workspace.update(app, |ws, cx| ws.open_thread(&thread.id, w, cx));
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                assert_eq!(w.try_find("details-card").is_some(), beside);
                w.click("toggle-details", app);
                assert_eq!(w.try_find("details-card").is_some(), !beside);
                // Only the docked card is a lasting choice.
                let saved = workspace.read(app).engine.settings().unwrap();
                assert_eq!(saved.show_details, !beside);
                if !beside {
                    // The button that opened it closes it, and so does the chat.
                    w.click("toggle-details", app);
                    assert!(w.try_find("details-card").is_none());
                    w.click("toggle-details", app);
                    w.click_at("details-backdrop", gpui_kit::point(px(20.), px(200.)), app);
                    assert!(w.try_find("details-card").is_none());
                }
            })
            .unwrap();
        }
    }
}
