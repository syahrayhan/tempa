//! The Settings archive page shows the chats the workspace holds.

use gpui_kit::{Context, Window};
use tempa_core::ThreadId;

use super::Workspace;

impl Workspace {
    pub(super) fn sync_archived(&self, cx: &mut Context<Self>) {
        if let Some((view, _)) = &self.settings_view {
            let chats = self.archived.clone();
            view.update(cx, |view, cx| view.show_archived(chats, cx));
        }
    }

    /// Deletes a chat from the archive page, asking first when the settings say so.
    pub(super) fn delete_archived(
        &mut self,
        id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.confirm_delete {
            let owner = cx.entity().downgrade();
            Self::ask_remove(&owner, id, true, true, window, cx);
        } else {
            self.remove_thread(id, true, window, cx);
        }
    }
}
