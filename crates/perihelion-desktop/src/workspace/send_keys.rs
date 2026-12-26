//! The send keys beyond plain sending. In a new chat they send and open the
//! next empty draft; in an idle chat they send and open the next chat of the
//! sidebar; while the agent works they steer.

use super::*;

/// The send keys that can be bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendKey {
    Alternate,
    Background,
    NewThread,
    NextThread,
}

/// What a press of Enter in the composer asks for: `Some(false)` sends,
/// `Some(true)` is the other send chord, `None` is neither.
fn enter_press(setting: SendShortcut, secondary: bool, shift: bool) -> Option<bool> {
    match setting {
        SendShortcut::Enter => (!shift).then_some(secondary),
        SendShortcut::CmdEnter => secondary.then_some(shift),
    }
}

impl Workspace {
    pub(super) fn composer_enter(
        &mut self,
        secondary: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match enter_press(self.settings.send_shortcut, secondary, shift) {
            Some(false) => self.submit(window, cx),
            // The send keys have this chord; it comes here when none of them took it.
            Some(true) => {
                // Off macOS this is also Ctrl+Enter, which sends the first queued one.
                let queued = cfg!(not(target_os = "macos"))
                    && self.current_draft(cx).is_empty()
                    && self.send_first_queued(window, cx);
                if !queued {
                    self.submit(window, cx);
                }
            }
            None => {}
        }
    }

    /// A bound send key, in T3's `when` state for it; in any other it passes
    /// the key on.
    pub(super) fn send_key(&mut self, key: SendKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return cx.propagate();
        };
        let (running, draft) = (open.running.is_some(), open.items.is_empty());
        let applies = match key {
            SendKey::Alternate => running,
            SendKey::Background => draft && !running,
            SendKey::NewThread => !draft,
            SendKey::NextThread => !draft && !running,
        };
        // With nothing written and nothing being said, the key is another's:
        // "send first queued", or the composer's own.
        if !applies || (self.current_draft(cx).is_empty() && !self.is_dictating()) {
            return cx.propagate();
        }
        if key == SendKey::NewThread {
            self.send_and_new_thread(window, cx);
        } else {
            self.send_chord(window, cx);
        }
    }

    pub(super) fn send_chord(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A command is not a message to move on from.
        let text = self.composer.read(cx).value().trim().to_string();
        if perihelion_engine::match_workflow(&self.settings.workflows, &text).is_some()
            || slash_parse(&text).is_some()
        {
            self.submit(window, cx);
            return;
        }
        if self.holding_send() || self.dictation_takes_send(dictation::SendAs::Chord, cx) {
            return;
        }
        let Some(open) = &self.open else { return };
        if open.running.is_some() {
            // The other of "Follow-up behavior", for this one message.
            if self.settings.queue_follow_ups && self.can_steer(&text) {
                self.steer(window, cx);
            } else {
                self.send(window, cx);
            }
            return;
        }
        // Several models start in the background anyway; this chat stays.
        if self.several_models().is_some() {
            self.send(window, cx);
        } else if open.items.is_empty() {
            self.send_in_background(window, cx);
        } else {
            self.send_and_go_to_next(window, cx);
        }
    }

    /// Whether `text` may stop the running turn to go now. A command of the
    /// agent waits for the turn, as does anything while it compacts.
    pub(super) fn can_steer(&self, text: &str) -> bool {
        let command = text
            .trim_start()
            .strip_prefix('/')
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|name| !name.contains('/'));
        let compacting = self.open.as_ref().is_some_and(|open| {
            let asked = (open.items.iter().rev()).find(|item| item.kind == ItemKind::UserMessage);
            asked.is_some_and(|item| item.text.trim_start().starts_with("/compact"))
        });
        self.turn_running() && !command && !compacting
    }

    /// Sends the new chat's message and opens another empty one like it.
    fn send_in_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if self.creating {
            self.notice =
                Some("Another chat is still being created. Send again in a moment.".into());
            cx.notify();
            return;
        }
        let source = open.thread.id.clone();
        let project = open.project.id.clone();
        let isolation = if open.workspace == WorkspaceChoice::Current {
            Isolation::ProjectRoot
        } else {
            Isolation::Worktree
        };
        let pick = self.composer_pick();
        if self.send(window, cx) {
            self.save_chat_pick();
            self.carried_pick = Some(pick);
            self.new_chat_isolated(&project, isolation, window, cx);
            // What is typed until it opens goes with it.
            self.moving_draft = Some(source);
        }
    }

    /// Sends and opens a new chat; this one goes on.
    fn send_and_new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let source = open.thread.id.clone();
        if self.creating {
            self.notice =
                Some("Another chat is still being created. Send again in a moment.".into());
            cx.notify();
            return;
        }
        if self.holding_send() || !self.send(window, cx) {
            return;
        }
        self.save_chat_pick();
        self.new_chat(window, cx);
        if self.creating {
            self.moving_draft = Some(source);
        }
    }

    /// Sends, then opens the chat listed after this one; after the last, a new one.
    fn send_and_go_to_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let source = open.thread.id.clone();
        // Read before sending, which can move this chat in the list.
        let next = match self.onward(&source, false) {
            Some(onward::Onward::Chat(next)) => Some(next),
            _ => None,
        };
        if next.is_none() && self.creating {
            self.notice =
                Some("Another chat is still being created. Send again in a moment.".into());
            cx.notify();
            return;
        }
        if !self.send(window, cx) {
            return;
        }
        match next {
            Some(next) => {
                self.open_thread(&next, window, cx);
                self.composer
                    .update(cx, |state, cx| state.focus(window, cx));
            }
            None => {
                self.save_chat_pick();
                self.new_chat(window, cx);
                if self.creating {
                    self.moving_draft = Some(source);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::{memory_window, window_with_chats};
    use super::*;
    use crate::keybindings::Overrides;
    use gpui_kit::{AnyWindowHandle, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_follow_up_queues_or_steers_as_chosen(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.open.as_mut().unwrap().running = Some("turn".into());
                let mut send = |view: &mut Workspace, text: &str, other: bool| {
                    view.composer
                        .update(cx, |input, cx| input.set_value(text.to_owned(), w, cx));
                    if other {
                        view.send_chord(w, cx);
                    } else {
                        view.submit(w, cx);
                    }
                };
                let queued = |view: &Workspace| -> Vec<String> {
                    view.queue.drafts().map(|(_, d)| d.text.clone()).collect()
                };
                // "Steer" puts its message ahead of what waits.
                view.settings.queue_follow_ups = false;
                send(view, "first", true);
                send(view, "second", false);
                assert_eq!(queued(view), ["second", "first"]);
                // A command of the agent waits for the turn.
                send(view, "/review this", false);
                assert_eq!(queued(view), ["second", "first", "/review this"]);
                // "Queue" turns the two keys around.
                view.settings.queue_follow_ups = true;
                send(view, "third", false);
                send(view, "fourth", true);
                assert_eq!(
                    queued(view),
                    ["fourth", "second", "first", "/review this", "third"]
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_send_keys_can_be_rebound_and_share_a_chord(cx: &mut TestAppContext) {
        use crate::keybindings::{self, SHORTCUTS};
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        let write = |cx: &mut TestAppContext, text: &str, chord: String| {
            cx.update_window(window, |_, w, app| {
                owner.update(app, |view, cx| {
                    view.composer.update(cx, |input, cx| {
                        input.set_value(text.to_owned(), w, cx);
                        input.focus(w, cx);
                    });
                });
                w.render_frame(app);
                w.press(&chord, app);
            })
            .unwrap();
            cx.run_until_parked();
            owner.read_with(cx, |view, _| {
                (view.queue.drafts().map(|(_, d)| d.text.clone())).collect::<Vec<_>>()
            })
        };
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.open.as_mut().unwrap().running = Some("turn".into());
                view.settings.queue_follow_ups = true;
            });
        })
        .unwrap();
        // The default: the other of "queue" is "steer", which goes first.
        assert_eq!(write(cx, "one", format!("{main}-enter")), ["one"]);
        assert_eq!(write(cx, "two", format!("{main}-enter")), ["two", "one"]);
        // Its own key instead; two send keys may share it, other actions may not.
        let chosen = keybindings::rules_from(&Overrides::from([
            (
                "composer.sendAlternate".into(),
                Some("mod-shift-j".to_owned()),
            ),
            (
                "composer.sendAndNextThread".into(),
                Some("mod-shift-j".into()),
            ),
        ]))
        .0;
        cx.update(|app| {
            let item = |id: &str| *SHORTCUTS.iter().find(|item| item.id == id).unwrap();
            let alternate = item("composer.sendAlternate");
            assert!(keybindings::validate(alternate, "mod-shift-j", &chosen, app).is_ok());
            let taken = keybindings::validate(alternate, "mod-n", &chosen, app).unwrap_err();
            assert!(taken.contains("Chat: New"), "{taken}");
            keybindings::install(&chosen, app);
            let keys = keybindings::effective(&chosen);
            assert_eq!(
                keys["composer.sendAlternate"].as_deref(),
                Some("mod-shift-j")
            );
            let shifted = keybindings::as_sent(alternate, "mod-enter", SendShortcut::CmdEnter);
            assert_eq!(shifted, "mod-shift-enter");
        });
        assert_eq!(
            write(cx, "three", format!("{main}-shift-j")),
            ["three", "two", "one"]
        );
        // The old chord is a plain send again, which queues.
        assert_eq!(
            write(cx, "four", format!("{main}-enter")),
            ["three", "two", "one", "four"]
        );
    }

    /// A window on a chat with a running turn that queues follow-ups.
    fn busy_chat(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::Entity<Workspace>,
        AnyWindowHandle,
        [tempfile::TempDir; 2],
    ) {
        let (owner, window, ids, dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.open.as_mut().unwrap().running = Some("turn".into());
                view.settings.queue_follow_ups = true;
            });
        })
        .unwrap();
        (owner, window, dirs)
    }

    /// Presses the main modifier and `chord` over `text` in the composer, and reads
    /// the queue after it.
    fn press(
        cx: &mut TestAppContext,
        owner: &gpui_kit::Entity<Workspace>,
        window: AnyWindowHandle,
        text: &str,
        chord: &str,
    ) -> Vec<String> {
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.composer.update(cx, |input, cx| {
                    input.set_value(text.to_owned(), w, cx);
                    input.focus(w, cx);
                });
            });
            w.render_frame(app);
            w.press(&format!("{main}-{chord}"), app);
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |view, _| {
            (view.queue.drafts().map(|(_, d)| d.text.clone())).collect()
        })
    }

    #[gpui_kit::test]
    fn a_stored_send_key_moves_into_the_file_and_still_sends(cx: &mut TestAppContext) {
        use crate::keybindings_file;
        let (owner, window, _dirs) = busy_chat(cx);
        let engine = owner.read_with(cx, |view, _| view.engine.clone());
        engine
            .update_settings(|settings| {
                settings
                    .keybindings
                    .insert("composer.sendAlternate".into(), Some("mod-shift-j".into()));
            })
            .unwrap();
        // The file is read again only when it changed.
        std::fs::write(keybindings_file::path(&engine), "[]").unwrap();
        cx.update(|app| {
            let text = perihelion_engine::keybindings_text(&keybindings_file::path(&engine));
            keybindings_file::apply(&engine, text, app);
        });
        assert!(engine.settings().unwrap().keybindings.is_empty());
        let file = std::fs::read_to_string(keybindings_file::path(&engine)).unwrap();
        let file: serde_json::Value = serde_json::from_str(&file).unwrap();
        assert_eq!(
            file,
            serde_json::json!([{
                "key": "mod+shift+j",
                "command": "composer.sendAlternate",
                "when": "composerFocus && turnRunning",
            }])
        );
        // "Steer" goes ahead of what waits; a plain send would queue behind it.
        assert_eq!(press(cx, &owner, window, "one", "shift-j"), ["one"]);
        assert_eq!(press(cx, &owner, window, "two", "shift-j"), ["two", "one"]);
    }

    #[gpui_kit::test]
    fn a_send_key_shares_send_first_queued_s_key_as_before(cx: &mut TestAppContext) {
        use crate::keybindings;
        let (owner, window, _dirs) = busy_chat(cx);
        // Sending needs the modifier: the other send chord is "send first queued"'s.
        cx.update(|app| {
            owner.update(app, |view, _| {
                view.settings.send_shortcut = SendShortcut::CmdEnter;
            });
            keybindings::install_for(&[], SendShortcut::CmdEnter, app);
        });
        assert_eq!(press(cx, &owner, window, "one", "shift-enter"), ["one"]);
        assert_eq!(
            press(cx, &owner, window, "two", "shift-enter"),
            ["two", "one"]
        );
        // With nothing written the send key passes it on, and the first one goes now:
        // it moves ahead and the turn is stopped for it.
        owner.update(cx, |view, _| {
            let chat = view.open.as_ref().unwrap().thread.id.clone();
            let second = view.queue.for_thread(&chat).nth(1).unwrap().id;
            view.queue.move_to_front(second);
        });
        assert_eq!(press(cx, &owner, window, "", "shift-enter"), ["one", "two"]);
        // A send key chosen on that key takes it from "send first queued", as before.
        let chosen = Overrides::from([(
            "composer.sendAlternate".into(),
            Some("mod-shift-enter".to_owned()),
        )]);
        let chosen = keybindings::rules_from(&chosen).0;
        let keys = keybindings::effective(&chosen);
        assert_eq!(keys["thread.steerQueuedMessage"], None);
        assert_eq!(
            keys["composer.sendAlternate"].as_deref(),
            Some("mod-shift-enter")
        );
    }

    #[test]
    fn the_other_chord_adds_shift_when_sending_already_needs_a_modifier() {
        use SendShortcut::{CmdEnter, Enter};
        assert_eq!(enter_press(Enter, false, false), Some(false));
        assert_eq!(enter_press(Enter, true, false), Some(true));
        assert_eq!(enter_press(Enter, false, true), None);
        assert_eq!(enter_press(Enter, true, true), None);
        assert_eq!(enter_press(CmdEnter, false, false), None);
        assert_eq!(enter_press(CmdEnter, true, false), Some(false));
        assert_eq!(enter_press(CmdEnter, true, true), Some(true));
    }
}
