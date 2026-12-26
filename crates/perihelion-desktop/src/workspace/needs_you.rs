//! The sidebar's "Needs you" section: threads waiting on the user, across
//! every project, so nothing sits unnoticed in a collapsed group.

use super::*;

/// The reason of a chat that finished off screen.
pub(super) const DONE_UNSEEN: &str = "Done, not seen yet";

/// The reason for a chat whose agent asks a question.
pub(super) const NEEDS_INPUT: &str = "Needs input";

/// Why a thread needs the user, most pressing first; `None` when it doesn't.
pub(super) fn needs_you_reason(
    status: ThreadStatus,
    unseen: bool,
    check_failed: bool,
    queue_paused: bool,
) -> Option<&'static str> {
    match status {
        ThreadStatus::NeedsApproval => Some("Needs approval"),
        // A failure the user has already looked at stays in its group.
        ThreadStatus::Failed => unseen.then_some("Failed"),
        ThreadStatus::Running | ThreadStatus::Archived => None,
        ThreadStatus::Idle if check_failed => Some("Check fails"),
        ThreadStatus::Idle if queue_paused => Some("Queue paused"),
        ThreadStatus::Idle if unseen => Some(DONE_UNSEEN),
        ThreadStatus::Idle => None,
    }
}

/// Order of reasons in the section.
fn urgency(reason: &str) -> u8 {
    match reason {
        "Needs approval" | NEEDS_INPUT => 0,
        "Failed" => 1,
        "Check fails" => 2,
        "Queue paused" => 3,
        _ => 4,
    }
}

impl Workspace {
    /// Threads that need the user, with the reason, most pressing first.
    pub(super) fn threads_needing_you(&self) -> Vec<(&Thread, &Project, &'static str)> {
        let mut out: Vec<(&Thread, &Project, &'static str)> = self
            .projects
            .iter()
            .flat_map(|entry| {
                entry.threads.iter().filter_map(|thread| {
                    let reason = self.needs_you_reason(thread)?;
                    Some((thread, &entry.project, reason))
                })
            })
            .collect();
        out.sort_by(|a, b| {
            urgency(a.2)
                .cmp(&urgency(b.2))
                .then(b.0.updated_at.cmp(&a.0.updated_at))
        });
        out
    }

    /// Why `thread` needs the user, if it does.
    pub(super) fn needs_you_reason(&self, thread: &Thread) -> Option<&'static str> {
        let check_failed = matches!(
            self.checks.get(&thread.id),
            Some(checks::CheckView::Done(outcome)) if !outcome.passed
        );
        let paused = self.queue.is_paused(&thread.id) && self.queue.has(&thread.id);
        // The thread on screen is already in front of the user, unless it
        // waits on a decision.
        let on_screen = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread.id);
        if thread.status == ThreadStatus::NeedsApproval
            && self.question_card_of(&thread.id).is_some()
        {
            return Some(NEEDS_INPUT);
        }
        needs_you_reason(
            thread.status,
            // A chat on screen is unread only when the user marked it so.
            self.unseen.contains(&thread.id),
            check_failed && !on_screen,
            paused && !on_screen,
        )
    }

    /// Marks a thread's finished turn as not yet seen when it ended off
    /// screen. One watched to its end is read, also after "Mark unread".
    pub(super) fn mark_unseen(&mut self, thread_id: &ThreadId, cx: &App) {
        if self.popout_focused(thread_id, cx) {
            self.unseen.remove(thread_id);
            return;
        }
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id);
        if !open {
            self.unseen.insert(thread_id.clone());
        } else if self.panel == Panel::Chat {
            self.unseen.remove(thread_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::shortcuts::tests::window_with_chats;

    #[gpui_kit::test]
    fn a_turn_watched_to_its_end_reads_a_chat_marked_unread(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.unseen.extend(ids.iter().cloned());
                view.panel = Panel::Board;
                view.mark_unseen(&ids[0], cx);
                assert!(view.unseen.contains(&ids[0]), "nobody saw it");
                view.panel = Panel::Chat;
                view.mark_unseen(&ids[0], cx);
                assert_eq!(view.unseen, HashSet::from([ids[1].clone()]));
            });
        })
        .unwrap();
    }

    #[test]
    fn decisions_come_before_finished_work() {
        use ThreadStatus::*;
        assert_eq!(
            needs_you_reason(NeedsApproval, false, false, false),
            Some("Needs approval")
        );
        assert_eq!(needs_you_reason(Failed, true, true, true), Some("Failed"));
        assert_eq!(needs_you_reason(Failed, false, false, false), None);
        assert_eq!(
            needs_you_reason(Idle, true, true, false),
            Some("Check fails")
        );
        assert_eq!(
            needs_you_reason(Idle, true, false, true),
            Some("Queue paused")
        );
        assert_eq!(
            needs_you_reason(Idle, true, false, false),
            Some("Done, not seen yet")
        );
        assert_eq!(needs_you_reason(Idle, false, false, false), None);
        assert_eq!(needs_you_reason(Running, true, true, true), None);
        assert_eq!(needs_you_reason(Archived, true, false, false), None);
        assert!(urgency("Needs approval") < urgency("Done, not seen yet"));
    }
}
