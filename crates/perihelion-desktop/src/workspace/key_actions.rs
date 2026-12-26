//! What the keys of T3's commands do where Perihelion already had the action on a
//! button or a menu. Their keys are in the shortcut list.

use gpui_kit::{Div, Stateful};

use super::*;
use crate::script_keys::RunAction;

gpui_kit::actions!(
    perihelion,
    [
        NewTerminalTab,
        CloseTerminalTab,
        ToggleModelPicker,
        PreviousModelProvider,
        NextModelProvider,
        PickModel1,
        PickModel2,
        PickModel3,
        PickModel4,
        PickModel5,
        PickModel6,
        PickModel7,
        PickModel8,
        PickModel9,
        PickEffort,
        LowerEffort,
        RaiseEffort,
        OpenFavoriteEditor,
        SettleThread,
        PinThread,
        ToggleRead,
        RegenerateTitle,
        SendFirstQueued,
        EditLastQueued,
        PreviousTurn,
        NextTurn,
        StashPrompt,
        Dictate,
        PasteInline,
        RunSetupScript,
        RunProjectScript,
        RunCheckScript,
        StartSpeaking,
        StopSpeaking
    ]
);

impl Workspace {
    pub(super) fn on_key_actions(
        &self,
        root: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        macro_rules! keys {
            ($root:expr, $($action:ident => |$this:ident, $window:ident, $cx:ident| $body:expr),* $(,)?) => {
                $root$(.on_action(cx.listener(|$this, _: &$action, $window, $cx| {
                    if !$this.covered($cx) {
                        $body
                    }
                })))*
            };
        }
        let root = keys!(root,
            NewTerminalTab => |this, window, cx| this.add_terminal_tab(window, cx),
            CloseTerminalTab => |this, window, cx| this.close_active_terminal(window, cx),
            SplitTerminal => |this, window, cx| this.split_from_key(false, window, cx),
            SplitTerminalVertical => |this, window, cx| this.split_from_key(true, window, cx),
            ToggleModelPicker => |this, window, cx| this.toggle_model_menu(window, cx),
            PreviousModelProvider => |this, _window, cx| this.step_model_rail(false, cx),
            NextModelProvider => |this, _window, cx| this.step_model_rail(true, cx),
            PickModel1 => |this, window, cx| this.jump_to_model(0, window, cx),
            PickModel2 => |this, window, cx| this.jump_to_model(1, window, cx),
            PickModel3 => |this, window, cx| this.jump_to_model(2, window, cx),
            PickModel4 => |this, window, cx| this.jump_to_model(3, window, cx),
            PickModel5 => |this, window, cx| this.jump_to_model(4, window, cx),
            PickModel6 => |this, window, cx| this.jump_to_model(5, window, cx),
            PickModel7 => |this, window, cx| this.jump_to_model(6, window, cx),
            PickModel8 => |this, window, cx| this.jump_to_model(7, window, cx),
            PickModel9 => |this, window, cx| this.jump_to_model(8, window, cx),
            // Effort is a column of the model picker.
            PickEffort => |this, window, cx| this.open_model_menu_from_key(window, cx),
            LowerEffort => |this, _window, cx| {
                if this.panel == Panel::Chat {
                    this.step_effort(false, cx)
                }
            },
            RaiseEffort => |this, _window, cx| {
                if this.panel == Panel::Chat {
                    this.step_effort(true, cx)
                }
            },
            OpenFavoriteEditor => |this, _window, cx| {
                if this.panel == Panel::Chat {
                    this.open_favorite_editor(cx)
                }
            },
            SettleThread => |this, _window, cx| this.toggle_open_settled(cx),
            PinThread => |this, window, cx| {
                if let Some(id) = this.open_thread_id() {
                    this.request_toggle_pin(&id, window, cx)
                }
            },
            ToggleRead => |this, _window, cx| {
                if let Some(id) = this.open_thread_id() {
                    this.toggle_read(&id, cx)
                }
            },
            RegenerateTitle => |this, _window, cx| {
                if let Some(id) = this.open_thread_id() {
                    this.regenerate_title(id, cx)
                }
            },
            SendFirstQueued => |this, window, cx| {
                if this.steers_with_this_key(window, cx) || !this.send_first_queued(window, cx) {
                    cx.propagate()
                }
            },
            EditLastQueued => |this, window, cx| this.edit_last_queued(window, cx),
            PreviousTurn => |this, window, cx| this.step_prompt(-1, window, cx),
            NextTurn => |this, window, cx| this.step_prompt(1, window, cx),
            StashPrompt => |this, window, cx| this.stash_key(window, cx),
            Dictate => |this, window, cx| this.toggle_dictation(true, window, cx),
            PasteInline => |this, window, cx| this.paste_inline(window, cx),
            StartSpeaking => |this, window, cx| this.start_speaking(window, cx),
            StopSpeaking => |this, _window, cx| this.stop_reading(cx),
            CheckForUpdates => |this, window, cx| this.check_for_updates(window, cx),
            RunSetupScript => |this, window, cx| {
                if let Some(scripts) = this.open.as_ref().and_then(|open| open.scripts.clone()) {
                    this.start_setup(&scripts, window, cx)
                }
            },
            RunProjectScript => |this, window, cx| this.toggle_run_script(window, cx),
            RunCheckScript => |this, _window, cx| this.run_check_again(cx),
        );
        // It names its action, which the unit keys above do not.
        root.on_action(cx.listener(|this, run: &RunAction, window, cx| {
            if !this.covered(cx) {
                this.run_action(&run.id, window, cx)
            }
        }))
    }

    fn open_thread_id(&self) -> Option<ThreadId> {
        self.open
            .as_ref()
            .filter(|_| self.panel == Panel::Chat)
            .map(|open| open.thread.id.clone())
    }

    /// With no terminal in focus, or a full group, the key goes on to the shell.
    fn split_from_key(&mut self, stacked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal_focused(window, cx) || !self.split_terminal(stacked, window, cx) {
            cx.propagate()
        }
    }

    pub(super) fn close_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active_terminal.get(&self.terminal_dir()).copied();
        self.ask_close_terminal(ix.unwrap_or(0), window, cx);
    }

    fn toggle_open_settled(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.open_thread_id() else {
            return;
        };
        let Some(flags) = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == id)
            .map(|thread| self.thread_flags(thread))
        else {
            return;
        };
        // As the sidebar button, which a working chat has disabled.
        if flags.settled || !flags.busy {
            self.settle_thread(&id, !flags.settled, cx);
        }
    }

    /// Whether the key is the composer's: where Mod+Enter sends, the default
    /// Mod+Shift+Enter steers with what is typed, as in T3. The extra Ctrl+Enter of macOS
    /// is not the composer's.
    fn steers_with_this_key(&self, window: &Window, cx: &App) -> bool {
        self.settings.send_shortcut == SendShortcut::CmdEnter
            && !(cfg!(target_os = "macos") && window.modifiers().control)
            && !crate::keybindings_file::rules(cx)
                .iter()
                .any(|rule| rule.command == "thread.steerQueuedMessage")
            && self.turn_running()
            && self.composer.focus_handle(cx).is_focused(window)
            && !self.current_draft(cx).is_empty()
    }

    /// Whether there was a follow-up waiting to send.
    pub(super) fn send_first_queued(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let first = self
            .open_thread_id()
            .and_then(|id| self.queue.for_thread(&id).next().map(|item| item.id));
        if let Some(first) = first {
            self.steer_queued(first, window, cx);
        }
        first.is_some()
    }

    fn edit_last_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self
            .open_thread_id()
            // Further on, the caret steps through the message.
            .filter(|_| self.composer.read(cx).cursor() == 0)
            .and_then(|id| self.queue.for_thread(&id).last().map(|item| item.id));
        match last {
            Some(last) => self.edit_queued(last, window, cx),
            // The composer's own Alt+Up then has it.
            None => cx.propagate(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn keys_settle_pin_and_open_the_model_picker(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            w.render_frame(app);
            w.press(&format!("{main}-shift-p"), app);
            w.render_frame(app);
            assert!(
                owner
                    .read(app)
                    .settings
                    .pinned_threads
                    .contains(&ids[0].to_string())
            );
            w.press(&format!("{main}-shift-p"), app);
            w.press(&format!("{main}-shift-s"), app);
            w.render_frame(app);
            let settled = |app: &App| {
                let view = owner.read(app);
                let thread = view.projects.iter().flat_map(|entry| &entry.threads);
                view.thread_flags(thread.into_iter().find(|t| t.id == ids[0]).unwrap())
                    .settled
            };
            assert!(settled(app));
            w.press(&format!("{main}-shift-s"), app);
            w.render_frame(app);
            assert!(!settled(app));
            w.press(&format!("{main}-shift-m"), app);
            w.render_frame(app);
            assert!(owner.read(app).model_menu_open);
            w.press(&format!("{main}-shift-m"), app);
            w.render_frame(app);
            assert!(!owner.read(app).model_menu_open);
            // The picker's own keys, with the focus in its search box.
            w.press(&format!("{main}-shift-m"), app);
            w.render_frame(app);
            w.press(&format!("{main}-shift-down"), app);
            w.render_frame(app);
            assert!(owner.read(app).model_rail.is_some());
            w.press(&format!("{main}-shift-m"), app);
            w.render_frame(app);
            // Alt+Up in the composer takes the last follow-up back.
            owner.update(app, |view, cx| {
                let draft = ComposerDraft {
                    text: "later".into(),
                    ..Default::default()
                };
                view.queue.push_draft(ids[0].clone(), draft);
                view.composer.update(cx, |input, cx| input.focus(w, cx));
            });
            w.render_frame(app);
            w.press("alt-up", app);
            assert_eq!(owner.read(app).composer.read(app).value(), "later");
            // With no turn to steer, Mod+Enter stays the composer's own.
            let entered = std::rc::Rc::new(std::cell::Cell::new(false));
            let seen = entered.clone();
            let composer = owner.read(app).composer.clone();
            app.subscribe(&composer, move |_, event: &InputEvent, _| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    seen.set(true);
                }
            })
            .detach();
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |input, cx| input.set_value("", w, cx));
            });
            w.press(&format!("{main}-enter"), app);
            entered
        })
        .map(|entered| {
            cx.run_until_parked();
            assert!(entered.get());
        })
        .unwrap();
    }

    /// Every shortcut in the list reaches a view: the workspace's root, the
    /// usage page, the browser pane or the terminal under it.
    #[gpui_kit::test]
    fn every_shortcut_has_an_action_a_view_handles(cx: &mut TestAppContext) {
        let (_owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        // Handled by the views that draw them, not by the chat's page.
        let elsewhere = [
            "preview.find",
            "preview.focusUrl",
            "preview.refresh",
            "preview.resetZoom",
            "preview.zoomIn",
            "preview.zoomOut",
            "usage.cost",
            "usage.tokens",
            "usage.limits",
            "usage.period.day",
            "usage.period.week",
            "usage.period.month",
            "usage.period.quarter",
        ];
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            for item in crate::keybindings::SHORTCUTS {
                if !elsewhere.contains(&item.id) {
                    assert!(w.is_action_available(item.action, app), "{}", item.id);
                }
            }
        })
        .unwrap();
    }
}
