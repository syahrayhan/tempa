//! The command palette's way into Settings: every row search finds, and
//! opening the page it is on.

use gpui_kit::{Context, Window};

use super::SettingsView;
use super::navigation::{Found, Group};

/// A settings row, to open from outside.
#[derive(Clone, Copy, Debug)]
pub struct SettingKey(Found);

pub(crate) struct SettingEntry {
    pub key: SettingKey,
    pub title: &'static str,
    pub page: &'static str,
    /// Other words a person might search for.
    pub words: String,
}

pub(crate) fn setting_entries() -> Vec<SettingEntry> {
    Group::entries()
        .into_iter()
        .map(|(found, page, words)| SettingEntry {
            key: SettingKey(found),
            title: found.title,
            page,
            words,
        })
        .collect()
}

impl SettingsView {
    pub(crate) fn show_setting(
        &mut self,
        key: SettingKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_found(key.0, window, cx);
    }
}
