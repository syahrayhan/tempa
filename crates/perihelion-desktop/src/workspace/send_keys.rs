//! The send keys beyond plain sending. In a new chat they send and open the
//! next empty draft; in an idle chat they send and open the next chat of the
//! sidebar; while the agent works they steer.

use super::*;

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
            Some(true) => self.send_chord(window, cx),
            None => {}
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
        // Off macOS this is also Ctrl+Enter, which sends the first queued one.
        if cfg!(not(target_os = "macos"))
            && self.current_draft(cx).is_empty()
            && self.send_first_queued(window, cx)
        {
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
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::TestAppContext;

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
