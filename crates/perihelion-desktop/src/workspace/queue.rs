//! Follow-ups typed while an agent works: each waits in a per-thread queue
//! and goes out as its own turn, in order, once the running turn ends.
//!
//! Stopping a turn pauses that thread's queue so nothing leaves behind the
//! user's back; steering stops the turn and sends one follow-up first.

use std::collections::HashSet;

use perihelion_core::ThreadId;

use super::*;

/// One waiting follow-up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QueuedPrompt {
    pub id: u64,
    pub thread_id: ThreadId,
    pub draft: ComposerDraft,
    /// Sent with `/clear` armed: it starts a fresh session.
    pub fresh: bool,
    /// The chat whose agent rewrote it; it is held to that chat's permissions.
    pub agent: Option<ThreadId>,
}

impl QueuedPrompt {
    /// The first line with words on it, for a one-line row.
    pub fn preview(&self) -> String {
        let text = cite::written_out(&self.draft.text, &self.draft.references);
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .or_else(|| {
                let first = self.draft.comments.first()?;
                Some(first.text.as_str())
            })
            .or_else(|| self.draft.references.first().map(|r| r.title()))
            .unwrap_or("")
            .to_owned()
    }
}

/// Follow-ups of every thread, oldest first within a thread.
#[derive(Debug, Default)]
pub(super) struct FollowUpQueue {
    items: Vec<QueuedPrompt>,
    next_id: u64,
    /// Threads whose queue waits for the user (after a plain Stop).
    paused: HashSet<ThreadId>,
}

impl FollowUpQueue {
    /// Adds `text` at the end of `thread_id`'s queue and returns its id.
    pub fn push(&mut self, thread_id: ThreadId, text: String) -> u64 {
        self.push_draft(
            thread_id,
            ComposerDraft {
                text,
                ..ComposerDraft::default()
            },
        )
    }

    pub fn push_draft(&mut self, thread_id: ThreadId, draft: ComposerDraft) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.items.push(QueuedPrompt {
            id,
            thread_id,
            draft,
            fresh: false,
            agent: None,
        });
        id
    }

    /// Gives the follow-up `id` the words an agent wrote. Its attachments stay.
    pub fn rewrite(&mut self, id: u64, text: String, agent: Option<ThreadId>) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.draft.text = text;
            item.draft.references.clear();
            item.agent = agent;
        }
    }

    /// Moves `id` before `before` of the same chat, or to its end.
    pub fn move_before(&mut self, id: u64, before: Option<u64>) {
        let Some(item) = self.remove(id) else { return };
        let ix = self
            .items
            .iter()
            .position(|q| Some(q.id) == before && q.thread_id == item.thread_id)
            .unwrap_or(self.items.len());
        self.items.insert(ix, item);
    }

    /// Makes the follow-up `id` start a fresh session.
    pub fn mark_fresh(&mut self, id: u64) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.fresh = true;
        }
    }

    pub fn has_fresh(&self, thread_id: &ThreadId) -> bool {
        self.for_thread(thread_id).any(|item| item.fresh)
    }

    /// The waiting follow-ups of `thread_id`, in sending order.
    pub fn for_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
    ) -> impl Iterator<Item = &'a QueuedPrompt> + 'a {
        self.items.iter().filter(move |q| q.thread_id == *thread_id)
    }

    /// Every waiting follow-up, of every thread.
    pub fn iter(&self) -> impl Iterator<Item = &QueuedPrompt> {
        self.items.iter()
    }

    pub fn drafts(&self) -> impl Iterator<Item = (&ThreadId, &ComposerDraft)> {
        self.iter().map(|item| (&item.thread_id, &item.draft))
    }

    pub fn has(&self, thread_id: &ThreadId) -> bool {
        self.for_thread(thread_id).next().is_some()
    }

    pub fn len_for(&self, thread_id: &ThreadId) -> usize {
        self.for_thread(thread_id).count()
    }

    /// Takes the next follow-up of `thread_id`, unless its queue is paused.
    pub fn pop_next(&mut self, thread_id: &ThreadId) -> Option<QueuedPrompt> {
        if self.paused.contains(thread_id) {
            return None;
        }
        let ix = self.items.iter().position(|q| q.thread_id == *thread_id)?;
        Some(self.items.remove(ix))
    }

    /// Puts `item` back at the front of its thread's queue (it couldn't go).
    pub fn put_back(&mut self, item: QueuedPrompt) {
        let ix = self
            .items
            .iter()
            .position(|q| q.thread_id == item.thread_id)
            .unwrap_or(self.items.len());
        self.items.insert(ix, item);
    }

    pub fn remove(&mut self, id: u64) -> Option<QueuedPrompt> {
        let ix = self.items.iter().position(|q| q.id == id)?;
        Some(self.items.remove(ix))
    }

    /// Swaps `id` with the follow-up before it in the same thread.
    pub fn move_up(&mut self, id: u64) {
        let Some(ix) = self.items.iter().position(|q| q.id == id) else {
            return;
        };
        let thread = self.items[ix].thread_id.clone();
        if let Some(prev) = self.items[..ix].iter().rposition(|q| q.thread_id == thread) {
            self.items.swap(prev, ix);
        }
    }

    /// Moves `id` to the front of its thread's queue.
    pub fn move_to_front(&mut self, id: u64) {
        if let Some(item) = self.remove(id) {
            self.put_back(item);
        }
    }

    /// Drops the follow-ups and pauses of chats that are gone.
    pub fn forget(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.items.retain(|item| !gone(&item.thread_id));
        self.paused.retain(|id| !gone(id));
    }

    pub fn pause(&mut self, thread_id: ThreadId) {
        self.paused.insert(thread_id);
    }

    pub fn resume(&mut self, thread_id: &ThreadId) {
        self.paused.remove(thread_id);
    }

    pub fn is_paused(&self, thread_id: &ThreadId) -> bool {
        self.paused.contains(thread_id)
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.items.clear();
        self.paused.clear();
    }
}

impl Workspace {
    /// Edits a waiting follow-up: its words go back into the composer.
    pub(super) fn edit_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if !self
            .queue
            .for_thread(&open.thread.id)
            .any(|item| item.id == id)
        {
            return;
        }
        let Some(item) = self.queue.remove(id) else {
            return;
        };
        let current = self.current_draft(cx);
        if !current.is_empty() {
            self.spare_drafts
                .entry(item.thread_id.clone())
                .or_default()
                .push_back(current);
            self.persist_spare_drafts(&item.thread_id);
        }
        self.apply_composer_draft(item.draft, true, window, cx);
        cx.notify();
    }

    /// Sends a waiting follow-up now: when the agent is busy, its turn is
    /// stopped and this follow-up goes first.
    pub(super) fn steer_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let running = open.running.is_some();
        self.queue.move_to_front(id);
        self.queue.resume(&thread_id);
        if running {
            self.stop_turn(cx);
        } else {
            self.dispatch_queued(window, cx);
        }
        cx.notify();
    }

    /// The composer's Steer: stops the running turn and sends the composer's
    /// words as soon as it ends, ahead of anything already queued.
    pub(super) fn steer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation_takes_send(dictation::SendAs::Steer, cx) {
            return;
        }
        let mut draft = self.current_draft(cx);
        draft.boxes.clear();
        if self.holding_send() || !self.check_reply_draft(&draft, cx) {
            return;
        }
        let Some(open) = &self.open else { return };
        if !draft.says_something() || open.running.is_none() {
            return;
        }
        // A fresh session never joins the running turn: it waits its turn, as in T3 Code.
        if self.fresh_session_due(&open.thread.id) {
            self.send(window, cx);
            return;
        }
        if self.still_attaching(cx)
            || self.refuses_long_message(&draft, cx)
            || self.refuses_attachments(&draft.files, cx)
        {
            return;
        }
        let Some(open) = &self.open else { return };
        let id = self.queue.push_draft(open.thread.id.clone(), draft);
        self.clear_composer(window, cx);
        self.steer_queued(id, window, cx);
    }

    /// Lets a paused queue go: the next follow-up leaves now if the thread is idle.
    pub(super) fn resume_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        self.queue.resume(&thread_id);
        self.dispatch_queued(window, cx);
        cx.notify();
    }

    /// The waiting follow-ups of the open thread, above the composer.
    pub(super) fn render_queue(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let thread_id = &open.thread.id;
        if !self.queue.has(thread_id) {
            return None;
        }
        let palette = theme::palette(cx);
        let paused = self.queue.is_paused(thread_id);
        let running = open.running.is_some();
        let count = self.queue.len_for(thread_id);
        let title = match (paused, count) {
            (true, 1) => "1 follow-up paused".to_string(),
            (true, n) => format!("{n} follow-ups paused"),
            (false, 1) => "1 follow-up queued".to_string(),
            (false, n) => format!("{n} follow-ups queued"),
        };
        let header = h_flex()
            .gap_2()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .font_medium()
                    .text_color(palette.text_secondary)
                    .child(title),
            )
            .when(paused && !running, |this| {
                this.child(
                    Button::new("queue-resume")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Play)
                        .label("Send next")
                        .tooltip("Send the next follow-up now")
                        .on_click(cx.listener(|this, _, window, cx| this.resume_queue(window, cx))),
                )
            })
            .child(
                Button::new("queue-clear")
                    .ghost()
                    .xsmall()
                    .label("Clear")
                    .tooltip("Drop every queued follow-up")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(open) = &this.open {
                            let ids: Vec<u64> = this
                                .queue
                                .for_thread(&open.thread.id)
                                .map(|q| q.id)
                                .collect();
                            for id in ids {
                                this.queue.remove(id);
                            }
                        }
                        cx.notify();
                    })),
            );
        let rows = self
            .queue
            .for_thread(thread_id)
            .enumerate()
            .map(|(ix, item)| {
                let id = item.id;
                h_flex()
                    .id(("queued", id as usize))
                    .gap_1()
                    .text_xs()
                    .child(
                        div()
                            .flex_none()
                            .w_4()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}.", ix + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(item.preview()),
                    )
                    .child(
                        Button::new(("queued-steer", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::ArrowUp)
                            .accessibility_label("Send now")
                            .tooltip(if running {
                                "Stop the agent and send this now"
                            } else {
                                "Send this now"
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.steer_queued(id, window, cx)
                            })),
                    )
                    .when(ix > 0, |this| {
                        this.child(
                            Button::new(("queued-up", id as usize))
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronUp)
                                .accessibility_label("Move up")
                                .tooltip("Send this one earlier")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.queue.move_up(id);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new(("queued-edit", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Pencil)
                            .accessibility_label("Edit")
                            .tooltip("Edit in the composer")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_queued(id, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("queued-remove", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Remove")
                            .tooltip("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.queue.remove(id);
                                cx.notify();
                            })),
                    )
            })
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .px_3()
                .py_1p5()
                .gap_1()
                .rounded(cx.theme().radius)
                .bg(palette.inset)
                .child(header)
                .children(rows)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_ups_leave_one_at_a_time_in_order() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        let b = ThreadId::generate();
        queue.push(a.clone(), "first".into());
        queue.push(b.clone(), "other thread".into());
        queue.push(a.clone(), "second".into());
        assert_eq!(queue.len_for(&a), 2);
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "first");
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "second");
        assert!(queue.pop_next(&a).is_none());
        assert!(queue.has(&b));
    }

    #[test]
    fn a_paused_queue_keeps_its_follow_ups() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        queue.push(a.clone(), "wait".into());
        queue.pause(a.clone());
        assert!(queue.pop_next(&a).is_none());
        queue.resume(&a);
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "wait");
    }

    #[test]
    fn reordering_stays_within_a_thread() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        let b = ThreadId::generate();
        let one = queue.push(a.clone(), "one".into());
        queue.push(b.clone(), "b".into());
        let two = queue.push(a.clone(), "two".into());
        let three = queue.push(a.clone(), "three".into());
        queue.move_up(two);
        let order: Vec<_> = queue.for_thread(&a).map(|q| q.id).collect();
        assert_eq!(order, vec![two, one, three]);
        queue.move_to_front(three);
        let order: Vec<_> = queue.for_thread(&a).map(|q| q.id).collect();
        assert_eq!(order, vec![three, two, one]);
        // Moving the first one up does nothing.
        queue.move_up(three);
        assert_eq!(queue.for_thread(&a).next().unwrap().id, three);
        assert_eq!(queue.len_for(&b), 1);
    }

    #[test]
    fn a_follow_up_that_could_not_go_returns_to_the_front() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        queue.push(a.clone(), "one".into());
        queue.push(a.clone(), "two".into());
        let first = queue.pop_next(&a).unwrap();
        queue.put_back(first);
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "one");
    }

    #[test]
    fn queued_input_keeps_text_and_removable_files_across_a_refused_dispatch() {
        let mut queue = FollowUpQueue::default();
        let chat = ThreadId::generate();
        let draft = ComposerDraft {
            text: "  retry this  ".into(),
            files: vec!["photo.png".into(), "main.rs".into()],
            ..ComposerDraft::default()
        };
        let id = queue.push_draft(chat.clone(), draft.clone());
        let item = queue.pop_next(&chat).unwrap();
        assert_eq!(item.preview(), "retry this");
        queue.put_back(item);
        assert_eq!(queue.remove(id).unwrap().draft, draft);
    }

    #[test]
    fn comments_alone_make_a_queued_message() {
        let comment =
            crate::review_comment::ReviewComment::on_file("src/a.rs", "one", 1, 1, "Rename this")
                .unwrap();
        let item = QueuedPrompt {
            id: 1,
            thread_id: ThreadId::generate(),
            fresh: false,
            agent: None,
            draft: ComposerDraft {
                comments: vec![comment],
                ..ComposerDraft::default()
            },
        };
        assert!(!item.draft.is_empty());
        assert_eq!(item.preview(), "Rename this");
        assert!(item.draft.prompt().starts_with("<review_comment "));
    }

    #[test]
    fn preview_skips_blank_lines() {
        let item = QueuedPrompt {
            id: 1,
            thread_id: ThreadId::generate(),
            fresh: false,
            agent: None,
            draft: ComposerDraft {
                text: "\n\n  fix the test  \nmore".into(),
                ..ComposerDraft::default()
            },
        };
        assert_eq!(item.preview(), "fix the test");
    }
}
