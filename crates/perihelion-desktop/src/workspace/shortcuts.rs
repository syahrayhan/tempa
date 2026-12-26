//! The keyboard shortcuts that move between chats and pages: jumping, cycling,
//! history, stopping a turn, copying its pull request, themes and reopening.

use gpui_kit::{Div, Modifiers, ModifiersChangedEvent, Stateful};

use super::*;
use gpui_kit::component::input as edit;

gpui_kit::actions!(
    perihelion,
    [
        JumpThread1,
        JumpThread2,
        JumpThread3,
        JumpThread4,
        JumpThread5,
        JumpThread6,
        JumpThread7,
        JumpThread8,
        JumpThread9,
        NextThread,
        PreviousThread,
        StopTurn,
        CopyPullRequest,
        CopyPullRequestNumber,
        PopOutThread,
        NavigateBack,
        NavigateForward,
        ChangeTheme,
        CycleAppearance,
        ComposerMode,
        OpenWorkspaceMenu,
        OpenBranchMenu,
        PreviousWorktree,
        ReopenClosedPanel,
        UndoThreadAction,
        FocusNextArea,
        FocusPreviousArea,
        OpenUsage
    ]
);

/// What the shortcuts remember between frames.
#[derive(Default)]
pub(super) struct KeyState {
    /// The main modifier is held, so sidebar rows show their jump numbers.
    pub(super) jump_hints: bool,
    /// Closed panel tabs, newest last, with the chat they were open beside
    /// and the file of a file's tab.
    pub(super) closed: Vec<(ThreadId, Surface, Option<PathBuf>)>,
}

/// The next or previous item of `len`, wrapping around; `None` when empty.
fn cycled(current: Option<usize>, len: usize, forward: bool) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match current {
        Some(ix) if forward => (ix + 1) % len,
        Some(ix) => ix.checked_sub(1).unwrap_or(last),
        None if forward => 0,
        None => last,
    })
}

/// System, then light, then dark: `(follow_system, dark)` after the given one,
/// with `None` for "whatever the system shows".
fn next_appearance(follow_system: bool, dark: bool) -> (bool, Option<bool>) {
    match (follow_system, dark) {
        (true, _) => (false, Some(false)),
        (false, false) => (false, Some(true)),
        (false, true) => (true, None),
    }
}

fn mode_of(dark: bool) -> ThemeMode {
    if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    }
}

impl Workspace {
    /// Attaches the shortcuts of this module to the window's root element.
    pub(super) fn on_shortcuts(
        &self,
        root: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let root = root
            .on_action(cx.listener(Self::toggle_theme_editor))
            .on_action(cx.listener(|this, _: &SendAlternate, window, cx| {
                this.send_key(SendKey::Alternate, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SendInBackground, window, cx| {
                this.send_key(SendKey::Background, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SendAndNewThread, window, cx| {
                this.send_key(SendKey::NewThread, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SendAndNextThread, window, cx| {
                this.send_key(SendKey::NextThread, window, cx)
            }));
        macro_rules! jumps {
            ($root:expr, $($action:ident => $ix:expr),*) => {
                $root$(.on_action(cx.listener(|this, _: &$action, window, cx| {
                    this.jump_to_thread($ix, window, cx)
                })))*
            };
        }
        let root = self.on_recent_threads(root, cx);
        let root = self.on_key_actions(root, cx);
        jumps!(root,
            JumpThread1 => 0, JumpThread2 => 1, JumpThread3 => 2,
            JumpThread4 => 3, JumpThread5 => 4, JumpThread6 => 5,
            JumpThread7 => 6, JumpThread8 => 7, JumpThread9 => 8
        )
        .on_action(
            cx.listener(|this, _: &NextThread, window, cx| this.cycle_thread(true, window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &PreviousThread, window, cx| {
                this.cycle_thread(false, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &StopTurn, window, cx| this.stop_from_key(window, cx)))
        .on_action(cx.listener(|this, _: &CopyPullRequest, window, cx| {
            this.copy_pull_request(false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &PopOutThread, _, cx| this.pop_out_open(cx)))
        .on_action(cx.listener(|this, _: &CopyPullRequestNumber, window, cx| {
            this.copy_pull_request(true, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &NavigateBack, window, cx| {
                this.history_from_key(true, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &NavigateForward, window, cx| {
            this.history_from_key(false, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &ChangeTheme, window, cx| this.open_theme_picker(window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &CycleAppearance, window, cx| this.cycle_appearance(window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &ComposerMode, window, cx| this.open_permissions(window, cx)),
        )
        .on_action(cx.listener(|this, _: &OpenUsage, window, cx| this.toggle_usage(window, cx)))
        .on_action(cx.listener(|this, _: &ReopenClosedPanel, window, cx| {
            this.reopen_closed_panel(window, cx)
        }))
        .on_action(cx.listener(|this, _: &UndoThreadAction, window, cx| {
            if this.covered(cx) {
                return;
            }
            if this.undo.pending() && !this.terminal_focused(window, cx) {
                this.undo_last(window, cx);
            } else {
                cx.propagate();
            }
        }))
        // A new notice owns the text fields' Undo too, until another key.
        .capture_action(cx.listener(|this, _: &edit::Undo, window, cx| {
            if this.undo.pending() && this.undo.claims_undo && !this.covered(cx) {
                this.undo_last(window, cx);
                cx.stop_propagation();
            }
        }))
        // GPUI still gives a key that an interceptor stopped to the first listener on
        // the path: this one, so the next does not see a key that ran a user's rule.
        .capture_key_down(|_, _, _| {})
        .capture_key_down(cx.listener(|this, _, _, _| this.undo.claims_undo = false))
        .on_modifiers_changed(
            cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                this.set_jump_hints(event.modifiers, window, cx);
                this.recent_modifiers(event.modifiers, window, cx);
                if !(event.modifiers.platform || event.modifiers.control) {
                    this.dictation_key_released(cx);
                }
            }),
        )
        .on_key_up(cx.listener(|this, _, _, cx| this.dictation_key_released(cx)))
    }

    /// Watches what the shortcuts depend on outside this window.
    pub(super) fn start_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions.extend([
            cx.observe_window_appearance(window, |this, window, cx| {
                this.match_system_appearance(window, cx)
            }),
            // A modifier released over another app never reaches this window.
            cx.observe_window_activation(window, |this, window, cx| {
                this.set_jump_hints(Modifiers::default(), window, cx);
                if window.is_window_active() {
                    crate::dock_badge::clear(cx);
                }
                if !window.is_window_active() {
                    this.dictation_key_released(cx);
                    this.recent_event(perihelion_engine::SwitcherEvent::Cancel, window, cx);
                }
            }),
            cx.on_focus_lost(window, Self::restore_focus),
        ]);
        self.match_system_appearance(window, cx);
        // A window opened again from the Dock is already in front.
        if window.is_window_active() {
            crate::dock_badge::clear(cx);
        }
    }

    fn set_jump_hints(&mut self, held: Modifiers, window: &mut Window, cx: &mut Context<Self>) {
        let primary = if cfg!(target_os = "macos") {
            held.platform && !held.control
        } else {
            held.control && !held.platform
        };
        // Holding Ctrl is routine in a shell, so no hints over a terminal.
        let show = primary && !held.shift && !held.alt && !self.terminal_focused(window, cx);
        if self.keys.jump_hints != show {
            self.keys.jump_hints = show;
            cx.notify();
        }
    }

    pub(super) fn terminal_focused(&self, window: &Window, cx: &App) -> bool {
        self.terminals.values().flatten().any(|terminal| {
            terminal
                .read(cx)
                .focus_handle()
                .contains_focused(window, cx)
        })
    }

    /// Whether the command palette or Settings lies over the page. The key then
    /// goes on to it rather than acting on what is behind.
    pub(super) fn covered(&self, cx: &mut Context<Self>) -> bool {
        let covered = self.palette.is_some() || self.panel == Panel::Settings;
        if covered {
            cx.propagate();
        }
        covered
    }

    /// Back and forward by shortcut. Off macOS their keys are a terminal's too
    /// (Ctrl+[ is Escape), so a focused terminal keeps them.
    fn history_from_key(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if back && self.panel == Panel::Settings && self.palette.is_none() {
            let typing = self
                .settings_view
                .as_ref()
                .is_some_and(|(view, _)| view.read(cx).terminal_focused(window, cx));
            if cfg!(not(target_os = "macos")) && typing {
                cx.propagate();
                return;
            }
            return self.close_settings(window, cx);
        }
        if self.covered(cx) {
            return;
        }
        if cfg!(not(target_os = "macos")) && self.terminal_focused(window, cx) {
            cx.propagate();
            return;
        }
        self.visit_history(back, window, cx);
    }

    /// Opens the `ix`th chat of the sidebar, counted from the top.
    fn jump_to_thread(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered(cx) {
            return;
        }
        if self.composer_menu_open(window) {
            cx.propagate();
            return;
        }
        if let Some(id) = self.visible_threads().get(ix).cloned() {
            self.selection.clear();
            self.open_thread(&id, window, cx);
            self.focus_content(window, cx);
        }
    }

    fn cycle_thread(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered(cx) {
            return;
        }
        let order = self.visible_threads();
        let current = self
            .open
            .as_ref()
            .and_then(|open| order.iter().position(|id| *id == open.thread.id));
        if let Some(ix) = cycled(current, order.len(), forward) {
            self.selection.clear();
            self.open_thread(&order[ix], window, cx);
            self.focus_content(window, cx);
        }
    }

    /// Escape stops the running turn only while nothing else wants the key: no
    /// menu, dialog, find bar or text field other than an empty composer.
    fn stop_from_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A selection in the sidebar goes first, as in T3 Code.
        if !self.selection.is_empty()
            && self.panel == Panel::Chat
            && self.palette.is_none()
            && !self.composer_menu_open(window)
        {
            self.selection.clear();
            cx.notify();
            return;
        }
        let composer = self.composer.focus_handle(cx).is_focused(window)
            && self.composer.read(cx).value().is_empty();
        let idle_focus = composer || self.idle_focus(window);
        let running = self
            .open
            .as_ref()
            .is_some_and(|open| open.running.is_some());
        if running
            && idle_focus
            && self.panel == Panel::Chat
            && self.palette.is_none()
            && !self.composer_menu_open(window)
            && self.thread_find.is_none()
            // There Escape puts the panel away first.
            && !self.right_panel_floats(window)
        {
            self.stop(cx);
        } else {
            cx.propagate();
        }
    }

    /// Copies the pull request's link or `#number`; without a pull request the
    /// link shortcut copies the thread ID, which pastes as a thread chip.
    fn copy_pull_request(&mut self, number: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered(cx) {
            return;
        }
        if self.terminal_focused(window, cx) || !self.copy_reference(number, cx) {
            cx.propagate();
        }
    }

    /// What the shortcut copies, wherever the focus was: the palette's command calls
    /// this. `false` when there is nothing to copy.
    pub(super) fn copy_reference(&mut self, number: bool, cx: &mut Context<Self>) -> bool {
        let chats = self.open.as_ref().and_then(|open| {
            let pr = open.current_pr.as_ref()?;
            Some((pr.number, pr.url.clone()))
        });
        let (text, notice) = match self.pull_request_on_screen(cx).or(chats) {
            Some((of, _)) if number => (format!("#{of}"), "Copied pull request number."),
            Some((_, url)) => (url, "Copied pull request link."),
            None => match &self.open {
                Some(open) if !number => (open.thread.id.to_string(), "Copied thread ID."),
                _ => return false,
            },
        };
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.notice = Some(notice.into());
        cx.notify();
        true
    }

    /// The pull request read beside a page or the chat: the keys are about it before
    /// the branch's own.
    fn pull_request_on_screen(&self, cx: &App) -> Option<(u64, String)> {
        if let Some(page) = self.shown_page() {
            return page.read(cx).shown_pull_request();
        }
        if !self.chat_panel_shows(Surface::PullRequest) {
            return None;
        }
        self.pr_view.as_ref()?.0.read(cx).shown_link()
    }

    /// The command palette, listing the themes.
    pub(super) fn open_theme_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() {
            self.open_command_palette(window, cx);
        }
        if let Some((palette, _, _)) = &self.palette {
            palette.update(cx, |palette, cx| palette.show_themes(window, cx));
        }
    }

    /// The command palette, listing the projects a new chat can start in.
    pub(super) fn open_project_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() {
            self.open_command_palette(window, cx);
        }
        if let Some((palette, _, _)) = &self.palette {
            palette.update(cx, |palette, cx| palette.show_projects(window, cx));
        }
    }

    /// `None` follows the system; otherwise whether to be dark.
    pub(super) fn set_appearance(
        &mut self,
        mode: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.follow_system_appearance = mode.is_none();
        let dark = mode.unwrap_or_else(|| theme::system_is_dark(window));
        self.show_mode(dark, window, cx);
        self.save_appearance(cx);
    }

    pub(super) fn set_theme(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let custom = self.engine.custom_themes().unwrap_or_default();
        theme::pick_theme(&mut self.settings, &custom, id, None);
        let mode = mode_of(self.settings.dark_mode);
        theme::apply_settings(&self.settings, &custom, mode, Some(window), cx);
        self.save_appearance(cx);
        cx.notify();
    }

    /// Writes only the appearance, over the settings as they are on disk, and
    /// tells an open Settings page.
    pub(super) fn save_appearance(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.store_appearance(cx) {
            self.fail("Couldn't save the appearance", error);
        }
    }

    fn store_appearance(&self, cx: &mut Context<Self>) -> perihelion_engine::Result<AppSettings> {
        if let Some((view, _)) = &self.settings_view {
            let settings = self.settings.clone();
            view.update(cx, |view, cx| view.sync_appearance(&settings, cx));
        }
        self.engine.update_settings(|settings| {
            settings.theme_preset = self.settings.theme_preset.clone();
            settings.theme_light = self.settings.theme_light.clone();
            settings.theme_dark = self.settings.theme_dark.clone();
            settings.dark_mode = self.settings.dark_mode;
            settings.follow_system_appearance = self.settings.follow_system_appearance;
        })
    }

    pub(super) fn cycle_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (follow, dark) =
            next_appearance(self.settings.follow_system_appearance, cx.theme().is_dark());
        self.settings.follow_system_appearance = follow;
        let dark = dark.unwrap_or_else(|| theme::system_is_dark(window));
        self.notice = Some(
            match (follow, dark) {
                (true, _) => "Appearance: System",
                (false, true) => "Appearance: Dark",
                (false, false) => "Appearance: Light",
            }
            .into(),
        );
        self.show_mode(dark, window, cx);
        self.save_appearance(cx);
    }

    fn show_mode(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.dark_mode = dark;
        theme::set_mode(mode_of(dark), Some(window), cx);
        cx.notify();
    }

    /// Matches the system's light or dark mode when the user follows it.
    fn match_system_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dark = theme::system_is_dark(window);
        // Not the mode on screen: a theme preview can show the other one.
        if self.settings.follow_system_appearance && dark != self.settings.dark_mode {
            self.show_mode(dark, window, cx);
            // The system changed it, not the user: a failure must not replace
            // a notice such as the one about unreadable settings.
            if let Err(error) = self.store_appearance(cx) {
                log::warn!("saving the appearance: {error}");
            }
        }
    }

    fn reopen_closed_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered(cx) || self.panel != Panel::Chat {
            return;
        }
        let Some(open) = &self.open else { return };
        let thread = open.thread.id.clone();
        while let Some(ix) = self.keys.closed.iter().rposition(|(id, ..)| *id == thread) {
            let (_, tab, file) = self.keys.closed.remove(ix);
            // Already on screen again; try the one closed before it.
            if self.surface() == Some(tab) {
                continue;
            }
            if let Some(file) = file {
                self.open_file_tab(&file, true, window, cx);
            } else if self.offer_surface(tab, cx) {
                self.open_surface(tab, window, cx);
            }
            break;
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    /// A window on a project with `titles` as its chats, the first one newest.
    pub(in super::super) fn window_with_chats(
        cx: &mut TestAppContext,
        titles: &[&str],
    ) -> (
        Entity<Workspace>,
        AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 2],
    ) {
        window_on(cx, titles, Engine::open)
    }

    /// [`window_with_chats`] with nothing of the machine's: no Keychain.
    pub(in super::super) fn memory_window(
        cx: &mut TestAppContext,
        titles: &[&str],
    ) -> (
        Entity<Workspace>,
        AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 2],
    ) {
        window_on(cx, titles, Engine::in_memory)
    }

    fn window_on(
        cx: &mut TestAppContext,
        titles: &[&str],
        engine: fn(&std::path::Path) -> perihelion_engine::Result<Engine>,
    ) -> (
        Entity<Workspace>,
        AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 2],
    ) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = engine(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let mut ids: Vec<ThreadId> = titles
            .iter()
            .rev()
            .map(|title| {
                // Chats are listed by their last change, to the millisecond.
                std::thread::sleep(Duration::from_millis(2));
                engine
                    .create_thread(&project.id, title, Isolation::ProjectRoot)
                    .unwrap()
                    .id
            })
            .collect();
        ids.reverse();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        (owner.unwrap(), frame.into(), ids, [data, folder])
    }

    /// Focuses the composer, presses `key` and returns the chat then on screen.
    pub(in super::super) fn press(
        cx: &mut TestAppContext,
        (owner, window): (&Entity<Workspace>, AnyWindowHandle),
        key: &str,
    ) -> ThreadId {
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| view.focus_content(window, cx));
            window.render_frame(app);
            window.press(key, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| owner.read(app).open.as_ref().unwrap().thread.id.clone())
    }

    #[gpui_kit::test]
    fn keys_jump_cycle_and_go_back_from_the_composer(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        let ui = (&owner, window);
        assert_eq!(press(cx, ui, &format!("{main}-2")), ids[1]);
        assert_eq!(press(cx, ui, &format!("{main}-3")), ids[2]);
        // Past the end of the list nothing happens; cycling wraps around.
        assert_eq!(press(cx, ui, &format!("{main}-9")), ids[2]);
        assert_eq!(press(cx, ui, "ctrl-tab"), ids[0]);
        assert_eq!(press(cx, ui, "ctrl-shift-tab"), ids[2]);
        assert_eq!(press(cx, ui, &format!("{main}-[")), ids[0]);
        assert_eq!(press(cx, ui, &format!("{main}-]")), ids[2]);
    }

    #[gpui_kit::test]
    fn escape_stops_a_turn_only_from_an_empty_composer(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        // Stopping pauses the chat's queue, which is what shows here.
        let typed = |cx: &mut TestAppContext, text: &'static str| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.open.as_mut().unwrap().running = Some("turn".into());
                    view.composer
                        .update(cx, |state, cx| state.set_value(text, window, cx));
                });
            })
            .unwrap();
            press(cx, (&owner, window), "escape");
            cx.update(|app| owner.read(app).queue.is_paused(&ids[0]))
        };
        assert!(!typed(cx, "half a thought"));
        assert!(typed(cx, ""));
    }

    #[gpui_kit::test]
    fn a_closed_panel_tab_comes_back(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
            window.render_frame(app);
            owner.update(app, |view, cx| {
                view.close_surface(Surface::Files, window, cx)
            });
            window.render_frame(app);
        })
        .unwrap();
        press(cx, (&owner, window), &format!("{main}-shift-t"));
        cx.update(|app| assert_eq!(owner.read(app).surface(), Some(Surface::Files)));
    }

    #[gpui_kit::test]
    fn the_right_panel_first_opens_at_its_own_width(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let width = cx
            .update_window(window, |_, window, app| {
                window.render_frame(app);
                owner.update(app, |view, cx| {
                    view.open_surface(Surface::Files, window, cx)
                });
                window.render_frame(app);
                window.render_frame(app);
                let room = window.viewport_size().width - theme::layout::sidebar_w();
                assert!(room > theme::layout::right_dock_w() + px(300.));
                owner.read(app).columns.read(app).sizes()[2]
            })
            .unwrap();
        assert_eq!(width, theme::layout::right_dock_w());
    }

    #[test]
    fn cycling_wraps_at_both_ends() {
        assert_eq!(cycled(Some(0), 3, true), Some(1));
        assert_eq!(cycled(Some(2), 3, true), Some(0));
        assert_eq!(cycled(Some(0), 3, false), Some(2));
        assert_eq!(cycled(None, 3, true), Some(0));
        assert_eq!(cycled(None, 3, false), Some(2));
        assert_eq!(cycled(None, 0, true), None);
    }

    #[test]
    fn appearance_cycles_system_light_dark() {
        assert_eq!(next_appearance(true, true), (false, Some(false)));
        assert_eq!(next_appearance(false, false), (false, Some(true)));
        assert_eq!(next_appearance(false, true), (true, None));
    }

    #[gpui_kit::test]
    fn nothing_moves_behind_the_command_palette(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
                view.open_command_palette(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        // Not `press`, which would move the focus out of the palette first.
        let mut key = |key: &str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
                window.render_frame(app);
                window.focused(app)
            })
            .unwrap()
        };
        let in_palette = key("f6");
        assert!(key("f6") == in_palette, "F6 left the palette");
        key(&format!("{main}-["));
        cx.update(|app| {
            let view = owner.read(app);
            assert!(view.palette.is_some());
            assert_eq!(view.open.as_ref().unwrap().thread.id, ids[1]);
        });
    }

    #[gpui_kit::test]
    fn new_chat_asks_for_the_project_when_there_are_several(cx: &mut TestAppContext) {
        let (owner, window, ids, _folders) = window_with_chats(cx, &["One"]);
        let project = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update(|app| {
                let this = owner.read(app);
                let open = this.open.as_ref().unwrap();
                (open.project.id.clone(), this.palette.is_some())
            })
        };
        let first = project(cx).0;
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("new-chat", app);
        })
        .unwrap();
        assert_eq!(project(cx), (first.clone(), false), "one project: no list");

        let folder = tempfile::tempdir().unwrap();
        let second = cx.update(|app| {
            owner.update(app, |this, cx| {
                let project = this.engine.add_project(folder.path()).unwrap();
                this.reload_projects();
                cx.notify();
                project.id
            })
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[0], window, cx));
            window.render_frame(app);
            window.click("new-chat", app);
        })
        .unwrap();
        assert_eq!(project(cx), (first.clone(), true), "it asks");
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            // The current project is the first row.
            window.press("down", app);
            window.press("enter", app);
        })
        .unwrap();
        assert_eq!(project(cx), (second.clone(), false));

        let local = if cfg!(target_os = "macos") {
            "cmd-shift-n"
        } else {
            "ctrl-shift-n"
        };
        press(cx, (&owner, window), local);
        assert_eq!(project(cx), (second, false), "it stays where it is");
    }
}
