//! What Perihelion keeps on disk: sizes, the cleanup rules and what the last
//! cleanup did. Rule names and wording follow T3 Code's.

use super::{Look, SettingsEvent, SettingsView, format_bytes, setting_row};
use crate::motion::Button;
use crate::review_view::relative_age;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, div,
};
use perihelion_core::now_ms;
use perihelion_engine::{CleanupOutcome, CleanupReport, KeepWhen};

const DAYS: [(&str, Option<u32>); 6] = [
    ("Off", None),
    ("1 day", Some(1)),
    ("7 days", Some(7)),
    ("14 days", Some(14)),
    ("30 days", Some(30)),
    ("90 days", Some(90)),
];

const SETTLED_DAYS: [(&str, Option<u32>); 7] = [
    ("Off", None),
    ("0 days", Some(0)),
    ("1 day", Some(1)),
    ("7 days", Some(7)),
    ("14 days", Some(14)),
    ("30 days", Some(30)),
    ("90 days", Some(90)),
];

pub(super) const REMOVING: &str = "Removing unused worktrees…";

impl SettingsView {
    /// The rules that remove worktrees, shown on the Worktrees page.
    pub(super) fn cleanup_rule_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rules = self.settings.cleanup;
        let mut rows = vec![
            self.switch_row(
                look,
                "cleanup-deleted",
                "Delete worktrees with deleted threads",
                "Remove unused worktrees when active or archived threads are deleted. Worktrees with local changes are kept.",
                rules.worktree_on_delete,
                |s, v| s.cleanup.worktree_on_delete = v,
                cx,
            ),
            self.switch_row(
                look,
                "cleanup-merged",
                "Delete merged worktrees",
                "Remove worktrees whose pull request is merged and whose commits are included in the default branch.",
                rules.worktree_on_merge,
                |s, v| s.cleanup.worktree_on_merge = v,
                cx,
            ),
        ];
        let inactive = self.segmented(
            "cleanup-inactive",
            "Delete inactive worktrees",
            &DAYS,
            rules.worktree_after_days,
            |this, days, _, cx| this.set(cx, |s| s.cleanup.worktree_after_days = days),
            cx,
        );
        rows.push(setting_row(
            look,
            "Delete inactive worktrees",
            Some("Remove worktrees after their threads have been inactive for this many days. Branches and thread history are kept.".into()),
            inactive,
        ));
        let settled = self.segmented(
            "cleanup-settled",
            "Delete settled worktrees",
            &SETTLED_DAYS,
            rules.worktree_settled_after_days,
            |this, days, _, cx| this.set(cx, |s| s.cleanup.worktree_settled_after_days = days),
            cx,
        );
        rows.push(setting_row(
            look,
            "Delete settled worktrees",
            Some("Remove worktrees this many days after their thread settles. Set 0 days to remove them at the next cleanup. Branches and thread history are kept.".into()),
            settled,
        ));
        rows.push(self.switch_row(
            look,
            "cleanup-unchanged",
            "Delete unchanged worktrees",
            "Remove worktrees with no commits beyond the default branch.",
            rules.worktree_unchanged,
            |s, v| s.cleanup.worktree_unchanged = v,
            cx,
        ));
        let keep = self.segmented(
            "cleanup-keep",
            "Keep worktrees with local changes",
            &[
                ("Any local files", KeepWhen::AnyLocalFiles),
                ("Uncommitted changes", KeepWhen::UncommittedChanges),
            ],
            rules.keep_when,
            |this, keep, _, cx| this.set(cx, |s| s.cleanup.keep_when = keep),
            cx,
        );
        let note = match rules.keep_when {
            KeepWhen::AnyLocalFiles => "Includes ignored files, except node_modules.",
            KeepWhen::UncommittedChanges => {
                "Keeps edits and untracked files. Deletes ignored files, including .env."
            }
        };
        rows.push(setting_row(
            look,
            "Keep worktrees with local changes",
            Some(format!("{note} Commits that are not pushed always keep a worktree.").into()),
            keep,
        ));
        rows
    }

    /// What "Remove unused" removed and kept, until the rules run again.
    pub(super) fn unused_result_rows(&self, look: &Look) -> Vec<AnyElement> {
        match &self.last_cleanup {
            Some(report) if report.unused_only => result_rows(report, look),
            _ => Vec::new(),
        }
    }

    /// Ages for captures and logs, "Delete now" and the last run.
    pub(super) fn cleanup_run_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rules = self.settings.cleanup;
        let artifacts = self.segmented(
            "cleanup-artifacts",
            "Delete old browser artifacts",
            &DAYS,
            rules.artifacts_after_days,
            |this, days, _, cx| this.set(cx, |s| s.cleanup.artifacts_after_days = days),
            cx,
        );
        let logs = self.segmented(
            "cleanup-logs",
            "Delete old rotated logs",
            &DAYS,
            rules.logs_after_days,
            |this, days, _, cx| this.set(cx, |s| s.cleanup.logs_after_days = days),
            cx,
        );
        let button = Button::new("cleanup-now")
            .outline()
            .small()
            .label(if self.cleaning {
                "Working…"
            } else {
                "Delete now"
            })
            .disabled(self.cleaning || !self.engine.cleanup_enabled())
            .on_click(cx.listener(|this, _, _, cx| {
                this.cleaning = true;
                cx.emit(SettingsEvent::CleanUpNow);
                cx.notify();
            }));
        let mut rows = vec![
            setting_row(
                look,
                "Delete old browser artifacts",
                Some("Delete saved browser and device captures after this many days. Older messages no longer show those pictures.".into()),
                artifacts,
            ),
            setting_row(
                look,
                "Delete old rotated logs",
                Some("Delete inactive rotated log files after this many days. Current logs are kept.".into()),
                logs,
            ),
            setting_row(look, "Delete now", Some(run_summary(self.engine.cleanup_enabled(), self.last_cleanup.as_ref())), button),
        ];
        if let Some(report) = &self.last_cleanup {
            rows.extend(result_rows(report, look));
        }
        rows
    }

    /// The user looked at what would go and kept it.
    pub(crate) fn cleanup_cancelled(&mut self, cx: &mut Context<Self>) {
        self.cleaning = false;
        self.end_status(REMOVING);
        cx.notify();
    }

    /// What a cleanup did, once it is done.
    pub(crate) fn show_cleanup(
        &mut self,
        result: Result<CleanupReport, String>,
        cx: &mut Context<Self>,
    ) {
        self.cleaning = false;
        self.end_status(REMOVING);
        match result {
            Ok(report) => {
                if report.unused_only {
                    self.status = Some(match report.removed {
                        0 => "No unused worktrees to remove.".into(),
                        n => format!("Removed {n} unused worktree(s).").into(),
                    });
                }
                self.last_cleanup = Some(report);
            }
            Err(error) => self.notice = Some(format!("Couldn't clean up: {error}").into()),
        }
        self.refresh_stats(cx);
        cx.notify();
    }
}

fn run_summary(enabled: bool, report: Option<&CleanupReport>) -> SharedString {
    if !enabled {
        return "Turn on a cleanup rule to use this.".into();
    }
    let Some(report) = report else {
        return "Cleanup hasn't run yet.".into();
    };
    let when = relative_age(now_ms().max(0) as u64, report.finished_at.max(0) as u64);
    let failed = match report.failed {
        0 => String::new(),
        n => format!(", {n} failed"),
    };
    format!(
        "Last run {when}. {} removed, {} kept{failed}. {} recovered.",
        report.removed,
        report.kept,
        format_bytes(report.bytes_freed)
    )
    .into()
}

/// One row for each thing the last run removed, kept or could not remove.
fn result_rows(report: &CleanupReport, look: &Look) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = report
        .entries
        .iter()
        .map(|entry| {
            let name = entry.path.file_name().map_or_else(
                || entry.path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let outcome = match entry.outcome {
                CleanupOutcome::Removed => format_bytes(entry.bytes),
                CleanupOutcome::Kept => "Kept".to_owned(),
                CleanupOutcome::Failed => "Failed".to_owned(),
            };
            let detail = match &entry.thread_title {
                Some(title) => format!("{title} · {}", entry.reason),
                None => entry.reason.clone(),
            };
            h_flex()
                .px_4()
                .py_2()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_xs().truncate().child(name))
                        .child(div().text_xs().text_color(look.muted).child(detail)),
                )
                .child(div().text_xs().text_color(look.muted).child(outcome))
                .into_any_element()
        })
        .collect();
    let omitted = (report.removed + report.kept + report.failed) - report.entries.len();
    if omitted > 0 {
        rows.push(
            div()
                .px_4()
                .py_2()
                .text_xs()
                .text_color(look.muted)
                .child(format!("{omitted} more results."))
                .into_any_element(),
        );
    }
    rows
}
