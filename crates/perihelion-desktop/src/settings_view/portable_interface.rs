//! The newer interface preferences a preset carries. An older preset has none
//! and leaves them as they are.

use perihelion_engine::{AppSettings, ChatWidth, HtmlPreviewWidth, QuitShortcut, TimeFormat};
use serde::{Deserialize, Serialize};

fn on_off(on: &bool) -> String {
    if *on { "On" } else { "Off" }.to_owned()
}

macro_rules! portable {
    ($($field:ident: $type:ty => $label:literal, $show:expr;)+) => {
        #[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(default, deny_unknown_fields)]
        pub(super) struct Interface {
            $(pub(super) $field: $type,)+
        }

        impl Default for Interface {
            fn default() -> Self {
                Self::from_settings(&AppSettings::default())
            }
        }

        impl Interface {
            pub(super) fn from_settings(settings: &AppSettings) -> Self {
                Self {
                    $($field: settings.$field.clone(),)+
                }
                .clamped()
            }

            pub(super) fn apply(&self, settings: &mut AppSettings) {
                $(settings.$field = self.$field.clone();)+
            }

            /// One line for each preference `self` would change.
            pub(super) fn changes(&self, before: &Self) -> Vec<String> {
                let mut rows = Vec::new();
                $(if before.$field != self.$field {
                    let show: fn(&$type) -> String = $show;
                    rows.push(format!(
                        "{}: {} → {}",
                        $label,
                        show(&before.$field),
                        show(&self.$field)
                    ));
                })+
                rows
            }
        }
    };
}

portable! {
    desktop_notifications: bool => "System notifications", on_off;
    notification_sound: bool => "Notification sound", on_off;
    notify_on_completed: bool => "Finished thread alerts", on_off;
    notify_on_approval: bool => "Approval alerts", on_off;
    notify_on_failed: bool => "Failure alerts", on_off;
    in_app_notifications: bool => "In-app notifications", on_off;
    confirm_unpin: bool => "Unpin confirmation", on_off;
    quit_shortcut: QuitShortcut => "Quit shortcut", |v| v.label().to_owned();
    time_format: TimeFormat => "Time format", |v| v.label().to_owned();
    show_usage_consumed: bool => "Show usage consumed", on_off;
    appearance_contrast: u16 => "Contrast", |v| format!("{v}%");
    shared_panel_width: bool => "Shared panel width", on_off;
    message_width: ChatWidth => "Chat width", |v| v.label().to_owned();
    html_preview_width: HtmlPreviewWidth => "HTML preview width", |v| v.label().to_owned();
    prompt_font_size: u16 => "Prompt font size", |v| format!("{v} px");
    terminal_font_size: u16 => "Terminal font size", |v| format!("{v} px");
}

impl Interface {
    /// With each number one that Settings offers.
    pub(super) fn clamped(self) -> Self {
        Self {
            appearance_contrast: self.appearance_contrast.clamp(50, 200),
            prompt_font_size: self.prompt_font_size.clamp(12, 20),
            terminal_font_size: self.terminal_font_size.clamp(8, 20),
            ..self
        }
    }
}
