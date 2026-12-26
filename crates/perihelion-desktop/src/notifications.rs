//! Local delivery policy for automatic desktop notifications. This never
//! changes thread status, permission cards, or other in-app feedback.

use gpui_kit::gpui::App;
use perihelion_core::RunStatus;
use perihelion_engine::{AppSettings, Engine};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NoticeKind {
    Completed,
    Approval,
    Input,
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

    /// Whether the settings want a system notification or a sound for it.
    pub(crate) fn alerts(self, settings: &AppSettings) -> bool {
        match self {
            // "Only when a thread needs you" turns this off.
            Self::Completed => settings.notify_on_completed,
            Self::Approval | Self::Input => settings.notify_on_approval,
            Self::Failed => settings.notify_on_failed,
            Self::Other => true,
        }
    }

    /// The title of its in-app notification; informational notices have none.
    pub(crate) fn heading(self) -> Option<&'static str> {
        match self {
            Self::Completed => Some("Thread completed"),
            Self::Approval => Some("Approval needed"),
            Self::Input => Some("Input needed"),
            Self::Failed => Some("Thread failed"),
            Self::Other => None,
        }
    }
}

pub(crate) fn app_in_foreground(cx: &App) -> bool {
    // AppKit's mainWindow can still be set after another application has focus.
    #[cfg(all(target_os = "macos", not(test)))]
    {
        let _ = cx;
        objc2_app_kit::NSRunningApplication::currentApplication().isActive()
    }
    #[cfg(any(not(target_os = "macos"), test))]
    {
        cx.active_window().is_some()
    }
}

/// Whether a notification is posted, and whether only the sound plays.
fn way(settings: &AppSettings, front: bool) -> (bool, bool) {
    let post = settings.desktop_notifications && !front;
    let muted = front && settings.notify_only_in_background;
    (post, settings.notification_sound && !post && !muted)
}

/// A system notification while Perihelion is in the background, and a sound
/// wherever it is, as "Thread notifications" asks. `true` when one was posted.
pub(crate) fn deliver(
    cx: &mut App,
    engine: &Engine,
    settings: &AppSettings,
    kind: NoticeKind,
    body: &str,
) -> bool {
    if !kind.alerts(settings) {
        return false;
    }
    let (post, sound) = way(settings, app_in_foreground(cx));
    if post {
        // Keep the bundle icon, platform transport and sound behavior.
        crate::notify_desktop(cx, engine, "Perihelion", body, settings.notification_sound);
    } else if sound {
        crate::play_notification_sound();
    }
    post
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sound_plays_in_front_unless_an_older_version_muted_it_there() {
        let mut settings = AppSettings {
            desktop_notifications: true,
            notification_sound: true,
            ..AppSettings::default()
        };
        assert_eq!(way(&settings, true), (false, true));
        assert_eq!(way(&settings, false), (true, false));
        settings.notify_only_in_background = true;
        assert_eq!(way(&settings, true), (false, false));
        assert_eq!(way(&settings, false), (true, false));
    }

    #[test]
    fn each_event_filter_is_independent() {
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
                assert!(kind.alerts(&settings));
                assert_eq!(kind.alerts(&preferences), kind != disabled);
            }
        }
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
