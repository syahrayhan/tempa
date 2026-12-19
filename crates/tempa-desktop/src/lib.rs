//! Tempa desktop: the GPUI front end.

use gpui_kit::gpui::{App, SystemNotification};

mod attachment_preview;
pub mod browser_view;
pub mod command_palette;
pub mod device_view;
pub mod file_explorer;
mod motion;
pub mod onboarding;
pub mod pr_view;
pub mod preview_view;
pub mod review_view;
pub mod settings_view;
pub mod terminal_view;
pub mod theme;
mod working_copy;
pub mod workspace;

/// Posts a notification from the app process, so macOS shows Tempa's own icon
/// instead of the one belonging to `osascript`.
pub(crate) fn notify_desktop(
    cx: &mut App,
    engine: &tempa_engine::Engine,
    title: &str,
    body: &str,
    sound: bool,
) {
    #[cfg(target_os = "macos")]
    {
        let _ = engine;
        cx.show_system_notification(SystemNotification {
            tag: title.into(),
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
        });
        if sound {
            let _ = std::process::Command::new("afplay")
                .arg("/System/Library/Sounds/Glass.aiff")
                .spawn();
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cx;
        let _ = sound;
        engine.notify_desktop(title, body);
    }
}
