//! "Days of inactivity before auto-settle": a number from 1 to 90.

use gpui_kit::component::input::{InputEvent, InputState, NumberInput};

use super::*;

/// T3 Code's default when auto-settling is turned on.
const DEFAULT_DAYS: u32 = 7;
const MAX_DAYS: u32 = 90;

pub(super) struct SettleDays {
    input: Entity<InputState>,
    _changed: Subscription,
}

impl SettleDays {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>, days: u32) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .min(1.)
                .max(f64::from(MAX_DAYS))
                .step(1.)
                .default_value(shown(days))
        });
        let changed = cx.subscribe_in(
            &input,
            window,
            |this: &mut SettingsView, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && this.settings.auto_settle_days > 0
                    && let Ok(days) = read_text(input, cx).trim().parse::<u32>()
                    && (1..=MAX_DAYS).contains(&days)
                    && days != this.settings.auto_settle_days
                {
                    this.set(cx, |s| s.auto_settle_days = days);
                }
            },
        );
        Self {
            input,
            _changed: changed,
        }
    }

    pub(super) fn show(&self, days: u32, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.input.update(cx, |input, cx| {
            input.set_value(shown(days), window, cx);
        });
    }
}

fn shown(days: u32) -> String {
    if days == 0 { DEFAULT_DAYS } else { days }.to_string()
}

impl SettingsView {
    /// The rows of "Auto-settle", in T3 Code's order.
    pub(super) fn settle_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let s = &self.settings;
        let locked = self.locked_by(&["auto_settle_days"]);
        let inactive = Switch::new("auto-settle-inactive")
            .checked(s.auto_settle_days > 0)
            .disabled(locked.is_some())
            .accessibility_label("Auto-settle inactive threads")
            .on_click(cx.listener(|this, on: &bool, window, cx| {
                let days = if *on { DEFAULT_DAYS } else { 0 };
                this.set(cx, |s| s.auto_settle_days = days);
                this.settle_days.show(days, window, cx);
            }));
        let mut rows = vec![
            self.switch_row(
                look,
                "auto-settle-merged",
                "Auto-settle merged threads",
                "Settle a thread when its pull request merges. Closed pull requests still settle automatically.",
                s.auto_settle_merged,
                |s, v| s.auto_settle_merged = v,
                cx,
            ),
            setting_row(
                look,
                "Auto-settle inactive threads",
                Some("Sidebar threads with no activity for this long settle automatically.".into()),
                managed_note(locked.clone(), inactive),
            ),
        ];
        if s.auto_settle_days > 0 {
            rows.push(setting_row(
                look,
                "Days of inactivity before auto-settle",
                Some("Any new activity un-settles a thread automatically.".into()),
                managed_note(
                    locked.clone(),
                    div().w(px(120.)).child(
                        NumberInput::new(&self.settle_days.input)
                            .accessibility_label("Days of inactivity before auto-settle")
                            .disabled(locked.is_some()),
                    ),
                ),
            ));
            rows.push(self.switch_row(
                look,
                "settle-keep-pr",
                "Keep threads with a PR",
                "Inactivity does not settle threads with a pull request. Merge and close still do.",
                s.settle_keep_pr,
                |s, v| s.settle_keep_pr = v,
                cx,
            ));
        }
        rows.push(self.switch_row(
            look,
            "archive-merged",
            "Archive merged threads",
            "Archive a thread when its pull request merges, and remove its clean worktree. The branch stays.",
            s.archive_merged_chats,
            |s, v| s.archive_merged_chats = v,
            cx,
        ));
        rows
    }
}
