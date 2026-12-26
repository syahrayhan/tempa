//! The checks of a pull request: the popover in the tab bar and the section of the summary.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, popover::Popover, spinner::Spinner, switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::fix_check_prompt;
use perihelion_git::{
    CheckStatus, ChecksState, DetailCheck, PrAction, PrDetail, check_summary, checks_state,
};

use super::{Load, PrLayout, PrView, PrViewEvent};
use crate::motion::Button;
use crate::theme;

/// What the checks section says while auto-fix is on.
const AUTO_FIX_NOTE: &str = "Auto-fix is on: when every check has finished and one failed, \
     Perihelion sends the failing log to this thread once per push, at most 3 times in a row.";

/// Icon, colour and word of one check.
fn status_look(status: CheckStatus, cx: &App) -> (IconName, Hsla, &'static str) {
    let palette = theme::palette(cx);
    let muted = cx.theme().muted_foreground;
    match status {
        CheckStatus::Pending => (IconName::CircleDashed, palette.warning, "Running"),
        CheckStatus::ActionRequired => (IconName::CircleDot, palette.warning, "Awaiting action"),
        CheckStatus::Success => (IconName::CircleCheck, palette.added, "Passed"),
        CheckStatus::Failure => (IconName::CircleX, cx.theme().danger, "Failed"),
        CheckStatus::Cancelled => (IconName::OctagonX, cx.theme().danger, "Cancelled"),
        CheckStatus::Skipped => (IconName::CircleSlash, muted, "Skipped"),
        CheckStatus::Neutral => (IconName::CircleDot, muted, "Neutral"),
    }
}

fn failing(check: &DetailCheck) -> bool {
    matches!(check.status, CheckStatus::Failure | CheckStatus::Cancelled)
}

/// The heading of the popover. A list the host cut is never said to have all passed.
pub(super) fn checks_heading(checks: &[DetailCheck], truncated: bool) -> String {
    match checks_state(checks) {
        Some(ChecksState::Failing) => "Some checks were not successful".to_string(),
        Some(ChecksState::Pending) => "Some checks haven't completed yet".to_string(),
        _ if truncated => format!("Showing the first {} checks", checks.len()),
        Some(ChecksState::Passing) => "All checks have passed".to_string(),
        None => "No checks reported".to_string(),
    }
}

/// A check and its place in the list.
type Indexed<'a> = Vec<(usize, &'a DetailCheck)>;

/// Failing and running checks, then the rest.
fn split(checks: &[DetailCheck]) -> (Indexed<'_>, Indexed<'_>) {
    checks.iter().enumerate().partition(|(_, check)| {
        failing(check)
            || matches!(
                check.status,
                CheckStatus::Pending | CheckStatus::ActionRequired
            )
    })
}

fn row(prefix: &'static str, ix: usize, check: &DetailCheck, cx: &App) -> gpui_kit::Div {
    let (icon, color, word) = status_look(check.status, cx);
    let link = check.link.clone();
    h_flex()
        .w_full()
        .min_w_0()
        .min_h(px(24.))
        .gap_2()
        .text_xs()
        .child(if check.status == CheckStatus::Pending {
            Spinner::new().xsmall().color(color).into_any_element()
        } else {
            Icon::new(icon)
                .xsmall()
                .text_color(color)
                .into_any_element()
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(check.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(word),
        )
        .when(!link.is_empty(), |this| {
            this.child(
                // Two checks may share a name, so the index is part of the id.
                Button::new(SharedString::from(format!("{prefix}-{ix}-{}", check.name)))
                    .ghost()
                    .xsmall()
                    .label("Details")
                    .accessibility_label(format!("Open {} details", check.name))
                    .on_click(move |_, _, cx| super::open_link(&link, cx)),
            )
        })
}

impl PrView {
    /// The summary of the checks in the tab bar; pressing it lists them.
    pub(super) fn render_checks_button(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let summary = check_summary(&detail.checks, detail.checks_truncated);
        let palette = theme::palette(cx);
        let (icon, color) = match checks_state(&detail.checks) {
            Some(ChecksState::Failing) => (IconName::CircleX, cx.theme().danger),
            Some(ChecksState::Pending) => (IconName::CircleDashed, palette.warning),
            Some(ChecksState::Passing) if !detail.checks_truncated => {
                (IconName::CircleCheck, palette.added)
            }
            _ => (IconName::CircleDot, cx.theme().muted_foreground),
        };
        if detail.checks.is_empty() {
            return div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(summary)
                .into_any_element();
        }
        let number = detail.info.number;
        let owner = cx.entity();
        Popover::new("pr-checks")
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger(
                Button::new("pr-checks-button")
                    .ghost()
                    .xsmall()
                    .min_w_0()
                    .accessibility_label(format!("Checks: {summary}"))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1p5()
                            .child(Icon::new(icon).xsmall().text_color(color))
                            .child(div().min_w_0().truncate().child(summary)),
                    ),
            )
            .content(move |_, _, cx| owner.update(cx, |this, cx| this.checks_popover(number, cx)))
            .into_any_element()
    }

    fn checks_popover(&mut self, number: u64, cx: &mut Context<Self>) -> AnyElement {
        let detail = match &self.detail {
            Load::Ready(detail) if detail.info.number == number => detail,
            _ => return div().into_any_element(),
        };
        let all = self.reading.all_checks;
        let (first, rest) = split(&detail.checks);
        let hidden = rest.len();
        let shown = first.into_iter().chain(rest.into_iter().filter(|_| all));
        v_flex()
            .w(px(300.))
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child(checks_heading(&detail.checks, detail.checks_truncated)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(check_summary(&detail.checks, detail.checks_truncated)),
            )
            .child(
                v_flex()
                    .id("pr-checks-rows")
                    .max_h(px(256.))
                    .overflow_y_scroll()
                    .children(shown.map(|(ix, check)| row("pr-popover-check", ix, check, cx))),
            )
            .when(hidden > 0, |this| {
                this.child(
                    Button::new("pr-checks-all")
                        .ghost()
                        .xsmall()
                        .label(if all { "Show less" } else { "Show all" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reading.all_checks = !this.reading.all_checks;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    /// Asks before the pull request's code runs in the repository's workflows.
    pub(super) fn ask_approve_workflows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let (number, head) = (detail.info.number, detail.info.head_sha.clone());
        let from = if detail.is_fork {
            "from a fork"
        } else {
            "of this pull request"
        };
        let runs = match detail.workflows_waiting {
            1 => "1 workflow run is".to_string(),
            n => format!("{n} workflow runs are"),
        };
        let text = format!(
            "{runs} waiting. Approving runs code {from} in {}'s workflows. Read the changes \
             first.",
            detail.repository.path
        );
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, head) = (owner.clone(), head.clone());
            alert
                .title("Approve workflows to run?")
                .description(text.clone())
                .confirm()
                .ok_text("Approve workflows")
                .on_ok(move |_, _, cx| {
                    let head = head.clone();
                    let _ = owner.update(cx, |this, cx| {
                        // Another pull request may be shown by now.
                        if this.shown_number() == Some(number) {
                            this.run(PrAction::ApproveWorkflows { head }, cx);
                        }
                    });
                    true
                })
        });
    }

    /// Offered on the section's head, so it is seen while the section is closed.
    pub(super) fn approve_button(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        (detail.workflows_waiting > 0).then(|| {
            Button::new("pr-approve-workflows")
                .outline()
                .xsmall()
                .icon(IconName::Play)
                .label("Approve workflows to run")
                .disabled(self.busy(cx))
                .on_click(cx.listener(|this, _, window, cx| this.ask_approve_workflows(window, cx)))
                .into_any_element()
        })
    }

    /// The "Checks" section of the summary, with auto-fix for the branch's pull request.
    pub(super) fn render_checks(&self, detail: &PrDetail, cx: &mut Context<Self>) -> AnyElement {
        let fixable = perihelion_git::host_caps(detail.repository.host).feedback;
        let ours = fixable && self.is_branch_pr();
        // A page has no chat of its own, so there the task goes to a composer instead.
        let page = self.layout == PrLayout::Page;
        let can_fix = (ours || page) && detail.checks.iter().any(failing);
        let auto_fix = self.auto_fix.filter(|_| ours);
        let muted = cx.theme().muted_foreground;
        let (first, rest) = split(&detail.checks);
        let pr = Self::pr_ref(detail);
        let fix_all = detail
            .checks
            .iter()
            .filter(|check| failing(check))
            .map(|check| fix_check_prompt(&pr, check))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut rows = Vec::new();
        for (ix, check) in first.into_iter().chain(rest) {
            let mut line = row("pr-check", ix, check, cx);
            if failing(check) {
                let prompt = fix_check_prompt(&pr, check);
                line = line.child(
                    Button::new(SharedString::from(format!("pr-check-fix-{ix}")))
                        .outline()
                        .xsmall()
                        .label("Fix")
                        .accessibility_label(format!("Fix {}", check.name))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.add_to_chat(prompt.clone(), cx)),
                        ),
                );
            }
            rows.push(line.into_any_element());
        }
        v_flex()
            .px_4()
            .pb_3()
            .gap_2()
            .when(can_fix || auto_fix.is_some(), |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .when_some(auto_fix, |this, on| {
                            this.child(
                                Switch::new("pr-autofix")
                                    .checked(on)
                                    .accessibility_label("Auto-fix")
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.auto_fix = Some(*checked);
                                        cx.emit(PrViewEvent::SetAutoFix(*checked));
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xs().child("Auto-fix"))
                        })
                        .child(div().flex_1())
                        .when(can_fix, |this| {
                            this.child(
                                Button::new("pr-fix-checks")
                                    .outline()
                                    .xsmall()
                                    .icon(IconName::Sparkles)
                                    .label("Fix with agent")
                                    .tooltip(if page {
                                        "Put a task to fix the failing checks in a composer"
                                    } else {
                                        "Send the failing logs to this thread's agent"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if page {
                                            this.add_to_chat(fix_all.clone(), cx);
                                        } else {
                                            cx.emit(PrViewEvent::FixChecks);
                                        }
                                    })),
                            )
                        }),
                )
            })
            .when(auto_fix == Some(true), |this| {
                this.child(div().text_xs().text_color(muted).child(AUTO_FIX_NOTE))
            })
            .when(rows.is_empty(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No checks reported."),
                )
            })
            .children(rows)
            .when(detail.checks_truncated, |this| {
                this.child(div().text_xs().text_color(muted).child(format!(
                    "Showing the first {} checks. Open it on the host to see the rest.",
                    detail.checks.len()
                )))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(status: CheckStatus) -> DetailCheck {
        DetailCheck {
            name: "build".into(),
            status,
            link: String::new(),
        }
    }

    #[test]
    fn the_heading_never_says_all_passed_for_a_cut_list() {
        let passed = [check(CheckStatus::Success)];
        assert_eq!(checks_heading(&passed, false), "All checks have passed");
        assert_eq!(checks_heading(&passed, true), "Showing the first 1 checks");
        assert_eq!(
            checks_heading(&[check(CheckStatus::Cancelled)], false),
            "Some checks were not successful"
        );
        assert_eq!(
            checks_heading(&[check(CheckStatus::ActionRequired)], true),
            "Some checks haven't completed yet"
        );
    }

    #[test]
    fn failing_and_running_checks_come_first_and_keep_their_index() {
        let checks = [
            check(CheckStatus::Success),
            check(CheckStatus::Failure),
            check(CheckStatus::Pending),
        ];
        let (first, rest) = split(&checks);
        assert_eq!(first.iter().map(|(ix, _)| *ix).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(rest.iter().map(|(ix, _)| *ix).collect::<Vec<_>>(), [0]);
    }
}
