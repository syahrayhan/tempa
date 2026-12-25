//! "Mark as read / unread". A chat is unread when a turn ended off screen or
//! the user says so, and stays so over a restart.

use super::*;

const UNSEEN_KEY: &str = "unseen_chats";

pub(super) fn saved_unseen(engine: &Engine) -> HashSet<ThreadId> {
    engine
        .store()
        .get_setting(UNSEEN_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
        .into_iter()
        .map(ThreadId::from)
        .collect()
}

impl Workspace {
    /// Writes the unread chats when they changed.
    pub(super) fn save_unseen(&mut self) {
        if self.unseen == self.unseen_saved {
            return;
        }
        let ids: Vec<&ThreadId> = self.unseen.iter().collect();
        let saved = serde_json::to_string(&ids)
            .ok()
            .is_some_and(|raw| self.engine.store().set_setting(UNSEEN_KEY, &raw).is_ok());
        if saved {
            self.unseen_saved = self.unseen.clone();
        }
    }

    /// Whether `thread_id` is unread; `None` when that can't be changed: it
    /// is at work, or no turn of it has ended.
    pub(super) fn unread(&self, thread_id: &ThreadId) -> Option<bool> {
        if self.unseen.contains(thread_id) {
            return Some(true);
        }
        let working = self.thread_busy(thread_id)
            || self
                .projects
                .iter()
                .flat_map(|entry| &entry.threads)
                .any(|thread| {
                    thread.id == *thread_id
                        && matches!(
                            thread.status,
                            ThreadStatus::Running | ThreadStatus::NeedsApproval
                        )
                });
        let ended = || {
            self.engine
                .store()
                .list_runs(thread_id)
                .is_ok_and(|runs| runs.iter().any(|run| run.finished_at.is_some()))
        };
        (!working && ended()).then_some(false)
    }

    pub(super) fn toggle_read(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        match self.unread(thread_id) {
            Some(true) => {
                self.unseen.remove(thread_id);
            }
            Some(false) => {
                self.unseen.insert(thread_id.clone());
            }
            None => return,
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::shortcuts::tests::window_with_chats;

    #[gpui_kit::test]
    fn a_chat_marked_unread_stays_so_over_a_restart(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let engine = cx.update(|app| owner.read(app).engine.clone());
        cx.update_window(window, |_, _, app| {
            owner.update(app, |view, cx| {
                // No turn has ended: nothing to mark.
                assert_eq!(view.unread(&ids[0]), None);
                view.toggle_read(&ids[0], cx);
                assert!(view.unseen.is_empty());
                view.unseen.insert(ids[1].clone());
                view.toggle_read(&ids[1], cx);
                assert!(!view.unseen.contains(&ids[1]));
                view.unseen.insert(ids[0].clone());
                cx.notify();
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(saved_unseen(&engine), HashSet::from([ids[0].clone()]));
    }
}
