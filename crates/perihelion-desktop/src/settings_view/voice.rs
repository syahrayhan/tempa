//! Settings → Voice.

use super::*;

impl SettingsView {
    pub(crate) fn show_voice(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }
}
