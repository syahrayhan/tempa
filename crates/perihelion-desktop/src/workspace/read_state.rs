//! "Mark as read / unread". A chat is unread when a turn ended off screen or
//! the user says so, and stays so over a restart.

use super::*;

/// One key for each unread chat. `perihelion-store` drops it with the chat.
const UNREAD_PREFIX: &str = "thread_unread.";

pub(super) fn saved_unseen(engine: &Engine) -> HashSet<ThreadId> {
    engine
        .store()
        .settings_with_prefix(UNREAD_PREFIX)
        .unwrap_or_default()
        .into_iter()
        .map(|(key, _)| ThreadId::from(key[UNREAD_PREFIX.len()..].to_owned()))
        .collect()
}

impl Workspace {
    /// Writes the unread chats when they changed.
    pub(super) fn save_unseen(&mut self) {
        if self.unseen == self.unseen_saved {
            return;
        }
        let store = self.engine.store();
        let key = |id: &ThreadId| format!("{UNREAD_PREFIX}{id}");
        let added = self
            .unseen
            .difference(&self.unseen_saved)
            .all(|id| store.set_setting(&key(id), "1").is_ok());
        let removed = self
            .unseen_saved
            .difference(&self.unseen)
            .all(|id| store.delete_setting(&key(id)).is_ok());
        if added && removed {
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
        // A deleted chat takes its mark with it.
        engine.delete_thread(&ids[0], false).unwrap();
        assert!(saved_unseen(&engine).is_empty());
    }
}
