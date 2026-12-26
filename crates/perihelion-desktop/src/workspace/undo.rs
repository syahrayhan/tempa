//! The five-second "Undo" notice after pinning, settling, snoozing or
//! archiving a chat.

use super::*;
use gpui_kit::{Hsla, TestSupportExt as _};
use perihelion_engine::Placement;

/// How long a change can be taken back.
const UNDO_FOR: Duration = Duration::from_secs(5);

/// How one change is taken back.
pub(super) enum Revert {
    Place(ThreadId, Placement),
    /// An archived chat, whether it was the one on screen, and the status and
    /// age it had.
    Archive(ThreadId, bool, ThreadStatus, i64),
    /// The thread group a chat was dragged out of, by id and name; `None`
    /// when it was in none. It goes with the [`Revert::Place`] of the drag.
    Group(ThreadId, Option<(String, String)>),
    /// The unsent message of a chat.
    Draft(ThreadId, Box<ComposerDraft>),
}

impl Revert {
    fn thread(&self) -> &ThreadId {
        match self {
            Self::Place(id, _)
            | Self::Group(id, _)
            | Self::Archive(id, ..)
            | Self::Draft(id, _) => id,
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
    pub(super) round: u64,
    /// The notice owns `mod+z`, even in a text field, until another key.
    pub(super) claims_undo: bool,
}

impl UndoState {
    /// What the notice says was done.
    pub(super) fn verb(&self) -> &'static str {
        self.verb
    }

    pub(super) fn pending(&self) -> bool {
        !self.reverts.is_empty()
    }

    /// A later change to `id` that offers no undo makes a pending one stale.
    pub(super) fn forget(&mut self, id: &ThreadId) {
        self.reverts.retain(|revert| revert.thread() != id);
    }

    /// How many chats the notice speaks of.
    fn changed(&self) -> usize {
        let extra = |revert: &&Revert| matches!(revert, Revert::Group(..));
        self.reverts.len() - self.reverts.iter().filter(extra).count()
    }

    fn summary(&self) -> String {
        let noun = match self.reverts.first() {
            Some(Revert::Draft(..)) => "draft",
            _ => "thread",
        };
        match self.changed() {
            1 => format!("{} 1 {noun}", self.verb),
            n => format!("{} {n} {noun}s", self.verb),
        }
    }

    /// Short enough for the room beside the footer's icons.
    fn short(&self) -> String {
        match self.changed() {
            1 => format!("{},", self.verb),
            n => format!("{} {n},", self.verb),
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
        self.offer_undos(verb, [revert], cx);
    }

    /// [`Self::offer_undo`] for several changes made at once.
    pub(super) fn offer_undos(
        &mut self,
        verb: &'static str,
        reverts: impl IntoIterator<Item = Revert>,
        cx: &mut Context<Self>,
    ) {
        let mut round = None;
        for revert in reverts {
            round = Some(self.undo.push(verb, revert));
        }
        let Some(round) = round else { return };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.undo.round == round {
                    for revert in std::mem::take(&mut this.undo.reverts) {
                        if let Revert::Draft(id, draft) = revert {
                            this.drop_recordings(&id, &draft.files);
                        }
                    }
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
        let places: Vec<_> = reverts
            .iter()
            .rev()
            .filter_map(|revert| match revert {
                Revert::Place(id, place) => Some((id.as_str(), *place)),
                _ => None,
            })
            .collect();
        if !places.is_empty() {
            match self.engine.restore_placements(&places) {
                Ok(settings) => self.settings = settings,
                Err(error) => self.fail("Couldn't undo", error),
            }
        }
        for revert in reverts.into_iter().rev() {
            match revert {
                Revert::Place(..) => {}
                Revert::Group(id, from) => self.restore_group(&id, from, cx),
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

    /// "Settled, ⌘Z to undo", in the free room of the sidebar's footer.
    pub(super) fn undo_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = (
            theme::palette(cx).sidebar_muted,
            cx.theme().sidebar_foreground,
        );
        self.undo_text(colors, cx)
    }

    /// The notice in the quiet colour and that of its button, which differ with what it lies on.
    fn undo_text(
        &self,
        (quiet, strong): (Hsla, Hsla),
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.undo.pending() {
            return None;
        }
        let keys = crate::keybindings::effective(crate::keybindings_file::rules(cx));
        let label = match keys.get("thread.undo").and_then(|key| key.as_deref()) {
            // The sign, since the word leaves no room for what was done.
            Some(chord) => {
                let chord = crate::keybindings::display_chord(chord).replace("Cmd+", "⌘");
                format!("{chord} to undo")
            }
            None => "Undo".to_owned(),
        };
        Some(
            h_flex()
                .id("undo-notice")
                .test_support()
                .flex_1()
                .min_w_0()
                .justify_end()
                .gap_1()
                .text_size(px(11.))
                .text_color(quiet)
                .child(div().min_w_0().truncate().child(self.undo.short()))
                .child(
                    div()
                        .id("undo-thread-action")
                        .test_support()
                        .flex_none()
                        .cursor_pointer()
                        .tab_index(0)
                        .role(gpui_kit::Role::Button)
                        .aria_label(format!("Undo: {}", self.undo.summary()))
                        .text_color(strong)
                        .hover(|style| style.underline())
                        .focus_visible(|style| style.underline())
                        .child(label)
                        .on_click(cx.listener(|this, _, window, cx| this.undo_last(window, cx))),
                )
                .into_any_element(),
        )
    }

    /// The notice for a window whose sidebar is hidden.
    pub(super) fn render_undo(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = (cx.theme().muted_foreground, cx.theme().foreground);
        let notice = (!self.sidebar_open).then(|| self.undo_text(colors, cx))??;
        Some(
            div()
                .absolute()
                .bottom_3()
                .left_3()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .shadow_md()
                .occlude()
                .child(notice)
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
    fn undo_after_a_users_own_shortcut_takes_back_the_action_too(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update(|app| {
            let overrides = [("thread.pin".to_owned(), Some("mod-g".to_owned()))].into();
            crate::keybindings::install(&crate::keybindings::rules_from(&overrides).0, app);
            owner.update(app, |view, _| assert!(!view.undo.pending()));
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |state, cx| state.focus(window, cx));
            });
            window.render_frame(app);
            // Typed, so the text field has something of its own to undo.
            window.input("hey", app);
        })
        .unwrap();
        cx.run_until_parked();
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        press(cx, (&owner, window), &format!("{main}-g"));
        cx.update(|app| assert_eq!(owner.read(app).settings.pinned_threads.len(), 1));
        press(cx, (&owner, window), &format!("{main}-z"));
        cx.update(|app| {
            let view = owner.read(app);
            assert!(view.settings.pinned_threads.is_empty());
            assert_eq!(view.composer.read(app).value().as_ref(), "hey");
        });
    }

    #[gpui_kit::test]
    fn the_notice_sits_in_the_sidebar_or_floats_without_one(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            for sidebar in [true, false] {
                owner.update(app, |view, cx| {
                    if view.sidebar_open != sidebar {
                        view.toggle_sidebar(window, cx);
                    }
                    view.toggle_pin(&ids[1], cx);
                });
                window.render_frame(app);
                window.click("undo-thread-action", app);
                assert!(owner.read(app).settings.pinned_threads.is_empty());
                assert!(window.try_find("undo-notice").is_none());
            }
        })
        .unwrap();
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
