//! Local delivery policy for automatic desktop notifications. This never
//! changes thread status, permission cards, or other in-app feedback.

use gpui_kit::gpui::App;
use perihelion_core::RunStatus;
use perihelion_engine::{AppSettings, Engine};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NoticeKind {
    Completed,
    Approval,
    Failed,
    // Existing informational notifications, e.g. scheduled chat starts.
    Other,
}

impl NoticeKind {
    pub(crate) fn from_outcome(outcome: RunStatus) -> Option<(Self, &'static str)> {
        match outcome {
            RunStatus::Completed => Some((Self::Completed, "finished")),
            RunStatus::Failed => Some((Self::Failed, "failed")),
            RunStatus::Interrupted | RunStatus::RolledBack | RunStatus::Running => None,
        }
    }

    fn allowed(self, settings: &AppSettings, foreground: bool) -> bool {
        settings.desktop_notifications
            && (!settings.notify_only_in_background || !foreground)
            && match self {
                Self::Completed => settings.notify_on_completed,
                Self::Approval => settings.notify_on_approval,
                Self::Failed => settings.notify_on_failed,
                Self::Other => true,
            }
    }
}

fn app_in_foreground(cx: &App) -> bool {
    // AppKit's mainWindow can still be set after another application has focus.
    #[cfg(target_os = "macos")]
    {
        let _ = cx;
        objc2_app_kit::NSRunningApplication::currentApplication().isActive()
    }
    #[cfg(not(target_os = "macos"))]
    {
        cx.active_window().is_some()
    }
}

pub(crate) fn allows_automatic(cx: &App, settings: &AppSettings, kind: NoticeKind) -> bool {
    kind.allowed(
        settings,
        settings.notify_only_in_background && app_in_foreground(cx),
    )
}

pub(crate) fn post(cx: &mut App, engine: &Engine, settings: &AppSettings, body: &str) {
    // Keep the bundle icon (Heat Bend), platform transport and sound behavior.
    crate::notify_desktop(cx, engine, "Perihelion", body, settings.notification_sound);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_each_event_filter_are_independent() {
        let settings = AppSettings::default();
        type Disable = fn(&mut AppSettings);
        let cases: [(NoticeKind, Disable); 3] = [
            (NoticeKind::Completed, |s| s.notify_on_completed = false),
            (NoticeKind::Approval, |s| s.notify_on_approval = false),
            (NoticeKind::Failed, |s| s.notify_on_failed = false),
        ];
        for (disabled, disable) in cases {
            let mut preferences = settings.clone();
            disable(&mut preferences);
            for kind in [
                NoticeKind::Completed,
                NoticeKind::Approval,
                NoticeKind::Failed,
                NoticeKind::Other,
            ] {
                assert!(kind.allowed(&settings, true));
                for foreground in [false, true] {
                    assert_eq!(kind.allowed(&preferences, foreground), kind != disabled);
                }
            }
        }
    }

    #[test]
    fn master_and_background_rule_cover_every_automatic_notice() {
        let mut settings = AppSettings {
            notify_only_in_background: true,
            ..AppSettings::default()
        };
        for kind in [
            NoticeKind::Completed,
            NoticeKind::Approval,
            NoticeKind::Failed,
            NoticeKind::Other,
        ] {
            assert!(kind.allowed(&settings, false));
            assert!(!kind.allowed(&settings, true));
            let mut muted = settings.clone();
            muted.desktop_notifications = false;
            assert!(!kind.allowed(&muted, false));
        }
        settings.notify_on_approval = false;
        assert!(!NoticeKind::Approval.allowed(&settings, false));
    }

    #[test]
    fn cancellation_is_not_announced_as_success_or_failure() {
        assert_eq!(
            NoticeKind::from_outcome(RunStatus::Completed),
            Some((NoticeKind::Completed, "finished"))
        );
        assert_eq!(
            NoticeKind::from_outcome(RunStatus::Failed),
            Some((NoticeKind::Failed, "failed"))
        );
        for status in [
            RunStatus::Interrupted,
            RunStatus::RolledBack,
            RunStatus::Running,
        ] {
            assert_eq!(NoticeKind::from_outcome(status), None);
        }
    }
}
