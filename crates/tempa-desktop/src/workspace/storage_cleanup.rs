//! Runs the storage cleanup rules, at launch, every hour and on "Delete now",
//! keeping clear of every folder something of this window is using.

use super::*;
use tempa_core::now_ms;

const EVERY: Duration = Duration::from_secs(60 * 60);
/// Lets the launch settle first.
const FIRST_AFTER: Duration = Duration::from_secs(60);

impl Workspace {
    pub(super) fn start_cleanup(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = FIRST_AFTER;
            loop {
                cx.background_executor().timer(wait).await;
                wait = EVERY;
                let due = this.update(cx, |this, cx| {
                    if this.settings.cleanup.any() {
                        this.run_cleanup(cx);
                    }
                });
                if due.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn run_cleanup(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let in_use = self.folders_in_use(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine
                        .storage_cleanup(&in_use, now_ms())
                        .map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((view, _)) = &this.settings_view {
                    view.update(cx, |view, cx| view.show_cleanup(result, cx));
                } else if let Err(error) = result {
                    log::warn!("storage cleanup failed: {error}");
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Where an agent, a terminal, a review or the screen works right now.
    fn folders_in_use(&self, cx: &App) -> Vec<PathBuf> {
        let terminals = self
            .terminals
            .iter()
            .filter(|(_, tabs)| !tabs.is_empty())
            .map(|(dir, _)| dir.clone());
        let threads = self
            .live
            .values()
            .map(|live| live.thread_id.clone())
            .chain(self.side_chats.keys().cloned())
            .chain(self.preparing.iter().cloned())
            .chain(self.open.iter().map(|open| open.thread.id.clone()))
            .chain(self.split.iter().map(|split| split.thread.id.clone()))
            .filter_map(|id| self.engine.workdir_of(&id).ok());
        terminals
            .chain(threads)
            .chain(self.reviews.iter().map(|(dir, _)| dir.clone()))
            .chain(self.pull_requests.iter().map(|(dir, _)| dir.clone()))
            .chain(self.git_busy.read(cx).iter().cloned())
            .collect()
    }
}
