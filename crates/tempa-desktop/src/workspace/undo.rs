//! The five-second "Undo" notice after pinning, settling, snoozing or
//! archiving a chat.

use super::*;
use tempa_engine::Placement;

/// How long a change can be taken back.
const UNDO_FOR: Duration = Duration::from_secs(5);

/// How one change is taken back.
pub(super) enum Revert {
    Place(ThreadId, Placement),
    /// An archived chat, whether it was the one on screen, and the status and
    /// age it had.
    Archive(ThreadId, bool, ThreadStatus, i64),
    /// The unsent message of a chat.
    Draft(ThreadId, Box<ComposerDraft>),
}

impl Revert {
    fn thread(&self) -> &ThreadId {
        match self {
            Self::Place(id, _) | Self::Archive(id, ..) | Self::Draft(id, _) => id,
        }
    }
}

/// The changes the notice offers to undo.
#[derive(Default)]
pub(super) struct UndoState {
    /// What was done ("Settled"); changes of one kind are undone together.
    verb: &'static str,
    reverts: Vec<Revert>,
    /// Bumped by every change, so an older notice's timer does nothing.
    round: u64,
    /// The notice owns `mod+z`, even in a text field, until another key.
    pub(super) claims_undo: bool,
}

impl UndoState {
    pub(super) fn pending(&self) -> bool {
        !self.reverts.is_empty()
    }

    /// A later change to `id` that offers no undo makes a pending one stale.
    pub(super) fn forget(&mut self, id: &ThreadId) {
        self.reverts.retain(|revert| revert.thread() != id);
    }

    fn summary(&self) -> String {
        let noun = match self.reverts.first() {
            Some(Revert::Draft(..)) => "draft",
            _ => "thread",
        };
        match self.reverts.len() {
            1 => format!("{} 1 {noun}", self.verb),
            n => format!("{} {n} {noun}s", self.verb),
        }
    }

    fn push(&mut self, verb: &'static str, revert: Revert) -> u64 {
        if self.verb != verb {
            self.reverts.clear();
            self.verb = verb;
        }
        self.reverts.push(revert);
        self.claims_undo = true;
        self.round += 1;
        self.round
    }
}

impl Workspace {
    /// Offers to take `revert` back for a few seconds.
    pub(super) fn offer_undo(
        &mut self,
        verb: &'static str,
        revert: Revert,
        cx: &mut Context<Self>,
    ) {
        let round = self.undo.push(verb, revert);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.undo.round == round {
                    this.undo.reverts.clear();
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn undo_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reverts = std::mem::take(&mut self.undo.reverts);
        // Newest first, so each chat goes back to where it was before.
        for revert in reverts.into_iter().rev() {
            match revert {
                Revert::Place(id, place) => {
                    match self.engine.restore_placement(id.as_str(), place) {
                        Ok(settings) => self.settings = settings,
                        Err(error) => self.fail("Couldn't undo", error),
                    }
                }
                Revert::Draft(id, draft) => self.recover_draft(&id, *draft, window, cx),
                Revert::Archive(id, was_open, status, updated_at) => {
                    match self.engine.undo_archive(&id, status, updated_at) {
                        Ok(()) => {
                            self.reload_projects();
                            if was_open {
                                self.open_thread(&id, window, cx);
                            }
                        }
                        Err(error) => self.fail("Couldn't undo", error),
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn render_undo(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.undo.pending() {
            return None;
        }
        let keys = crate::keybindings::effective(&self.settings.keybindings, cx);
        let shortcut = keys
            .get("thread.undo")
            .copied()
            .flatten()
            .map(crate::keybindings::display_chord);
        Some(
            h_flex()
                .id("undo-notice")
                .absolute()
                .bottom_3()
                .left_3()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .text_color(cx.theme().popover_foreground)
                .shadow_md()
                .text_sm()
                .occlude()
                .child(self.undo.summary())
                .when_some(shortcut, |this, shortcut| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(shortcut),
                    )
                })
                .child(
                    Button::new("undo-thread-action")
                        .outline()
                        .small()
                        .label("Undo")
                        .on_click(cx.listener(|this, _, window, cx| this.undo_last(window, cx))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::{press, window_with_chats};
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn mod_z_takes_back_a_pin_without_touching_typed_text(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |state, cx| state.set_value("draft", window, cx));
                view.toggle_pin(&ids[0], cx);
                view.toggle_pin(&ids[1], cx);
                assert_eq!(view.undo.summary(), "Pinned 2 threads");
            });
        })
        .unwrap();
        press(cx, (&owner, window), &format!("{main}-z"));
        cx.update(|app| {
            let view = owner.read(app);
            assert!(view.settings.pinned_threads.is_empty());
            assert!(!view.undo.pending());
            assert_eq!(view.composer.read(app).value().as_ref(), "draft");
        });
        // The offer lapses.
        cx.update(|app| owner.update(app, |view, cx| view.toggle_pin(&ids[0], cx)));
        cx.executor().advance_clock(UNDO_FOR * 2);
        cx.run_until_parked();
        cx.update(|app| assert!(!owner.read(app).undo.pending()));
    }

    #[gpui_kit::test]
    fn an_undone_archive_keeps_the_status_and_age(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                let mut thread = view.engine.store().get_thread(&ids[1]).unwrap().unwrap();
                thread.status = ThreadStatus::Failed;
                thread.updated_at = 1;
                view.engine.store().update_thread(&thread).unwrap();
                view.reload_projects();
                view.remove_thread(ids[1].clone(), false, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| view.undo_last(window, cx));
            let thread = owner.read(app).engine.store().get_thread(&ids[1]).unwrap();
            let thread = thread.unwrap();
            assert_eq!(
                (thread.status, thread.updated_at),
                (ThreadStatus::Failed, 1)
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_later_change_without_undo_drops_the_offer(cx: &mut TestAppContext) {
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.settle_thread(&ids[0], true, cx);
                view.settle_thread(&ids[1], true, cx);
                view.settle_thread(&ids[0], false, cx);
                assert_eq!(view.undo.summary(), "Settled 1 thread");
                view.snooze_thread(&ids[0], None, cx);
                view.wake_thread(&ids[0], cx);
                assert!(!view.undo.pending());
            });
        });
    }
}
