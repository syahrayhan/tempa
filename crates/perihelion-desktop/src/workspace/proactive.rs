//! Opening a panel on its own when a turn leaves something to look at.

use super::*;

impl Workspace {
    /// With the setting on, shows the changes of the turn `ordinal` that just finished in
    /// `thread_id`,
    /// unless the user is looking at something else.
    pub(super) fn open_changes_after_turn(
        &mut self,
        thread_id: &ThreadId,
        ordinal: u32,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.open_changes_proactively {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = thread_id.clone();
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let id = thread_id.clone();
            let changed = cx
                .background_spawn(
                    async move { engine.last_turn_changed(&id, ordinal).unwrap_or(false) },
                )
                .await;
            if !changed {
                return;
            }
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let open = this.open.as_ref().map(|open| &open.thread.id);
                    if open == Some(&thread_id) && this.panel == Panel::Chat {
                        this.open_review(window, cx);
                        cx.notify();
                    }
                })
            });
        })
        .detach();
    }
}
