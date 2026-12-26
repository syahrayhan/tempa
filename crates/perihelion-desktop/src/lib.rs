//! Perihelion desktop: the GPUI front end.

use gpui_kit::gpui::{App, SystemNotification};

mod attachment_preview;
pub mod broadcast;
pub mod browser_view;
mod change_tree;
mod code_colors;
pub mod command_palette;
pub mod device_view;
mod dialogs;
mod dock_badge;
pub mod file_clipboard;
mod file_explorer;
mod find_bar;
mod keybindings;
mod keybindings_file;
mod later;
mod links;
mod math;
mod mcp_sign_in;
mod menus;
mod mermaid;
mod motion;
pub mod motion_preference;
mod notifications;
pub mod onboarding;
pub mod pr_view;
pub mod preview_view;
mod review_comment;
pub mod review_view;
mod script_keys;
pub mod settings_view;
pub mod snapshot;
pub mod terminal_view;
pub mod theme;
pub mod updates;
pub mod voice;
pub mod window_place;
mod working_copy;
pub mod workspace;
mod writer;
pub mod zoom;

/// The sound of a notification. Elsewhere than macOS it comes with the system's
/// notification, so "Sound only" is silent there.
pub(crate) fn play_notification_sound() {
    // Never fork a sound process from the test binary into the real session.
    #[cfg(target_os = "macos")]
    if !cfg!(test)
        && let Ok(mut player) = std::process::Command::new("afplay")
            .arg("/System/Library/Sounds/Glass.aiff")
            .spawn()
    {
        std::thread::spawn(move || {
            let _ = player.wait();
        });
    }
}

/// Posts from Perihelion itself on macOS so Notification Center can use the app
/// bundle's `CFBundleIconFile` as the sender icon; never route through a helper.
pub(crate) fn notify_desktop(
    cx: &mut App,
    engine: &perihelion_engine::Engine,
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
            play_notification_sound();
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cx;
        let _ = sound;
        engine.notify_desktop(title, body);
    }
}
