//! Keeps the computer awake while a turn runs, or while Perihelion waits for a
//! pull request's checks to carry on a chat. See [`perihelion_engine::KeepAwake`].

use super::*;

/// How soon the hold follows the work.
const LOOK_EVERY: Duration = Duration::from_secs(1);

impl Workspace {
    pub(super) fn start_keep_awake(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                if this.update(cx, |this, _| this.sync_keep_awake()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn sync_keep_awake(&mut self) {
        let wanted = self.settings.keep_awake && self.has_active_work();
        self.awake.set(wanted);
    }

    /// A chat waiting for an approval or an answer counts: its turn is open.
    fn chats_at_work(&self) -> bool {
        !self.preparing.is_empty()
            || self.live.values().any(|live| live.recorder.is_some())
            || self.side_chats.values().any(side_chat::SideChat::busy)
    }

    /// An agent runs for this window, or a chat's check does.
    pub(super) fn agents_at_work(&self) -> bool {
        self.chats_at_work()
            || self
                .checks
                .values()
                .any(|check| matches!(check, checks::CheckView::Running))
    }

    fn has_active_work(&self) -> bool {
        self.chats_at_work() || !self.ship_waiting.is_empty() || !self.ci_waiting.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn the_computer_is_held_awake_only_while_work_runs_and_the_setting_is_on(
        cx: &mut TestAppContext,
    ) {
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            owner.update(app, |this, _| {
                this.sync_keep_awake();
                assert!(!this.awake.holding());
                this.preparing.insert(ids[0].clone());
                this.sync_keep_awake();
                assert_eq!(this.awake.holding(), cfg!(any(unix, windows)));
                this.settings.keep_awake = false;
                this.sync_keep_awake();
                assert!(!this.awake.holding());
                this.settings.keep_awake = true;
                this.preparing.clear();
                this.ship_waiting.insert(ids[0].clone());
                this.sync_keep_awake();
                assert!(this.awake.holding());
                this.ship_waiting.clear();
                this.sync_keep_awake();
                assert!(!this.awake.holding());
            })
        });
    }
}
