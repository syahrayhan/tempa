//! The shells on screen, as T3 Code's terminal drawer: the open group side by
//! side or stacked, the list of groups from two shells on, and their buttons.

use super::terminal_groups::{Group, MAX_PER_GROUP};
use super::*;
use crate::terminal_view::KEY_CONTEXT as TERMINAL_CONTEXT;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{EntityId, FocusHandle};

/// The narrowest and lowest a pane gets; a group that needs more room scrolls
/// to its active pane.
const PANE_MIN_W: f32 = 120.;
const PANE_MIN_H: f32 = 56.;
const LIST_W: f32 = 144.;
const LIST_BAR_H: f32 = 24.;

/// One button of the terminal's bar.
fn action(id: &'static str, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(icon)
        .accessibility_label(label)
}

/// A list row's content, from the left edge: a button centres its own label.
fn row_text(content: gpui_kit::Div) -> gpui_kit::Div {
    content.flex_1().min_w_0().text_left()
}

impl Workspace {
    fn terminal_ids(&self, cwd: &std::path::Path) -> Vec<EntityId> {
        let shells = self.terminals.get(cwd).into_iter().flatten();
        shells.map(Entity::entity_id).collect()
    }

    pub(super) fn terminals_here(&self) -> &[Entity<TerminalView>] {
        self.terminals
            .get(&self.terminal_dir())
            .map_or(&[], Vec::as_slice)
    }

    /// Which of [`Self::terminals_here`] `handle` is in.
    pub(super) fn shell_around(
        &self,
        handle: &FocusHandle,
        window: &Window,
        cx: &App,
    ) -> Option<usize> {
        let mut shells = self.terminals_here().iter();
        shells.position(|shell| shell.read(cx).pane().contains(handle, window))
    }

    /// The pane with the focus is the active one, however the focus got there:
    /// what closes, splits or clears a shell must hit the one being typed in.
    pub(super) fn note_focused_shell(&mut self, window: &Window, cx: &App) {
        let focused = window.focused(cx);
        if let Some(ix) = focused.and_then(|focused| self.shell_around(&focused, window, cx)) {
            self.active_terminal.insert(self.terminal_dir(), ix);
        }
    }

    /// Starts a shell beside the active one, or under it when `stacked`.
    /// False when there is none to split or its group is full.
    pub(super) fn split_terminal(
        &mut self,
        stacked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cwd = self.terminal_dir();
        let Some(anchor) = self.active_terminal_view().map(Entity::entity_id) else {
            return false;
        };
        let mut ids = self.terminal_ids(&cwd);
        let groups = self.terminal_groups.get(&cwd).cloned().unwrap_or_default();
        if groups.full(&ids, anchor) {
            return false;
        }
        self.push_terminal(cwd.clone(), window, cx);
        // No new shell: push_terminal said why.
        let Some(&new) = self.terminal_ids(&cwd).get(ids.len()) else {
            return true;
        };
        ids.push(new);
        let groups = self.terminal_groups.entry(cwd).or_default();
        groups.split(&ids, anchor, new, stacked);
        self.focus_terminal(window, cx);
        cx.notify();
        true
    }

    /// Shows the shell `step` places from the active one, wrapping around.
    /// False when there is no other.
    pub(super) fn cycle_terminal_tab(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cwd = self.terminal_dir();
        let ids = self.terminal_ids(&cwd);
        let Some(active) = self.active_terminal_view().map(Entity::entity_id) else {
            return false;
        };
        let groups = self.terminal_groups.get(&cwd).cloned().unwrap_or_default();
        let order = groups.order(&ids);
        let Some(at) = order.iter().position(|id| *id == active) else {
            return false;
        };
        if order.len() < 2 {
            return false;
        }
        let next = order[(at as isize + step).rem_euclid(order.len() as isize) as usize];
        if let Some(ix) = ids.iter().position(|id| *id == next) {
            self.select_terminal_tab(ix, window, cx);
        }
        true
    }

    /// The buttons T3 has, then the ones for this shell that are Perihelion's own.
    fn terminal_actions(&self, full: bool, cx: &mut Context<Self>) -> [Vec<Button>; 2] {
        let split = |id, icon, label: &'static str, keys: &dyn gpui_kit::Action| {
            let button = action(id, icon, label).disabled(full);
            if full {
                button.tooltip(format!("{label} (max {MAX_PER_GROUP} per group)"))
            } else {
                button.tooltip_with_action(label, keys, Some(TERMINAL_CONTEXT))
            }
        };
        let mut layout = vec![
            split(
                "terminal-split",
                IconName::SquareSplitHorizontal,
                "Split Terminal Horizontally",
                &SplitTerminal,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.split_terminal(false, window, cx);
            })),
            split(
                "terminal-split-vertical",
                IconName::SquareSplitVertical,
                "Split Terminal Vertically",
                &SplitTerminalVertical,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.split_terminal(true, window, cx);
            })),
            action("terminal-add", IconName::Plus, "New Terminal")
                .tooltip_with_action("New Terminal", &NewTerminalTab, Some(TERMINAL_CONTEXT))
                .on_click(cx.listener(|this, _, window, cx| this.add_terminal_tab(window, cx))),
            action("terminal-trash", IconName::Trash, "Close Terminal")
                .tooltip_with_action("Close Terminal", &CloseTerminalTab, Some(TERMINAL_CONTEXT))
                .on_click(
                    cx.listener(|this, _, window, cx| this.close_active_terminal(window, cx)),
                ),
        ];
        // The panel's tab is what closes it there.
        if self.terminal_open {
            layout.push(
                action("terminal-close", IconName::X, "Hide Terminal")
                    .tooltip_with_action("Hide Terminal", &ToggleTerminal, Some(super::KEY_CONTEXT))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_terminal(window, cx))),
            );
        }
        let folder = short_path(&self.terminal_dir());
        let shell = vec![
            action("terminal-to-chat", IconName::MessageSquare, "Send to chat")
                .tooltip("Put this shell's recent output in the message box")
                .on_click(cx.listener(|this, _, window, cx| this.terminal_to_chat(window, cx))),
            action("terminal-clear", IconName::Eraser, "Clear")
                .tooltip("Clear the screen")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(terminal) = this.active_terminal_view().cloned() {
                        terminal.update(cx, |terminal, cx| terminal.clear(cx));
                    }
                })),
            action("terminal-restart", IconName::RefreshCw, "Restart shell")
                .tooltip(format!("Restart this shell in {folder}"))
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(terminal) = this.active_terminal_view().cloned() {
                        terminal.update(cx, |terminal, cx| terminal.restart_shell(cx));
                        // Its find bar goes, and the focus may have been in there.
                        this.focus_terminal(window, cx);
                    }
                })),
        ];
        [layout, shell]
    }

    pub(super) fn render_terminal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let cwd = self.terminal_dir();
        let active = self.active_terminal_view()?.entity_id();
        let ids = self.terminal_ids(&cwd);
        let groups = self.terminal_groups.get(&cwd).cloned().unwrap_or_default();
        let groups = groups.of(&ids);
        let group = groups.iter().find(|group| group.ids.contains(&active))?;
        let several = ids.len() > 1;
        let actions = self.terminal_actions(group.ids.len() >= MAX_PER_GROUP, cx);
        let palette = theme::palette(cx);
        let panes = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_terminal_panes(group, active, cx));
        let body = h_flex()
            .size_full()
            .when(self.terminal_open, |this| this.border_t_1())
            .border_color(cx.theme().border)
            .bg(palette.terminal);
        Some(if several {
            body.child(panes)
                .child(self.render_terminal_list(&cwd, &groups, active, actions, cx))
                .into_any_element()
        } else {
            let [layout, shell] = actions;
            let rule = || div().w(px(1.)).h_4().bg(cx.theme().border);
            let bar = h_flex()
                .absolute()
                .top_1()
                .right_2()
                .gap_0p5()
                .p_0p5()
                .rounded(crate::theme::layout::radius_lg())
                .border_1()
                .border_color(cx.theme().border)
                .bg(palette.terminal)
                .occlude()
                .children(shell)
                .child(rule())
                .children(layout);
            body.child(panes.child(bar)).into_any_element()
        })
    }

    /// The panes of the open group, T3's lines between them.
    fn render_terminal_panes(
        &self,
        group: &Group<EntityId>,
        active: EntityId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shells = self.terminals.get(&self.terminal_dir());
        let stacked = group.stacked;
        if self.terminal_shown.replace(Some(active)) != Some(active)
            && let Some(at) = group.ids.iter().position(|id| *id == active)
        {
            self.terminal_scroll.scroll_to_item(at);
        }
        let border = cx.theme().border;
        let panes = group.ids.iter().enumerate().filter_map(|(at, &id)| {
            let shells = shells?;
            let ix = shells.iter().position(|shell| shell.entity_id() == id)?;
            Some(
                div()
                    .id(SharedString::from(format!("terminal-pane-{at}")))
                    .flex_1()
                    .map(|pane| {
                        if stacked {
                            pane.min_h(px(PANE_MIN_H))
                                .w_full()
                                .when(at > 0, |pane| pane.border_t_1())
                        } else {
                            pane.min_w(px(PANE_MIN_W))
                                .h_full()
                                .when(at > 0, |pane| pane.border_l_1())
                        }
                    })
                    .border_color(if id == active {
                        border
                    } else {
                        border.opacity(0.7)
                    })
                    .px_2()
                    .py_1()
                    // Any press moves the focus here. In the active pane it stays
                    // where it is, such as in the find field.
                    .when(id != active, |pane| {
                        pane.capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                            this.select_terminal_tab(ix, window, cx)
                        }))
                    })
                    .child(shells[ix].clone())
                    .test_support(),
            )
        });
        div()
            .id("terminal-panes")
            .size_full()
            .flex()
            .when(stacked, |this| this.flex_col())
            .overflow_scroll()
            .on_scroll(scrolls_sideways)
            .track_scroll(&self.terminal_scroll)
            .children(panes)
            .into_any_element()
    }

    /// The column at the side: the buttons, then every group with its shells.
    fn render_terminal_list(
        &self,
        cwd: &std::path::Path,
        groups: &[Group<EntityId>],
        active: EntityId,
        actions: [Vec<Button>; 2],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = cx.theme().border;
        let bar = |buttons: Vec<Button>| {
            h_flex()
                .h(px(LIST_BAR_H))
                .flex_none()
                .justify_end()
                .px_0p5()
                .border_b_1()
                .border_color(border)
                .children(buttons)
        };
        let shells = self.terminals.get(cwd);
        let mut rows: Vec<AnyElement> = Vec::new();
        for (group_ix, group) in groups.iter().enumerate() {
            let here = group.ids.contains(&active);
            let (icon, name) = match (group.ids.len(), group.stacked) {
                (1, _) => (IconName::Square, "Single"),
                (_, true) => (IconName::SquareSplitVertical, "Stacked"),
                (_, false) => (IconName::SquareSplitHorizontal, "Side by side"),
            };
            let Some(shells) = shells else { break };
            let index = |id: EntityId| shells.iter().position(|shell| shell.entity_id() == id);
            let first = if here { active } else { group.ids[0] };
            let Some(first) = index(first) else { continue };
            rows.push(
                Button::new(SharedString::from(format!("terminal-group-{group_ix}")))
                    .ghost()
                    .xsmall()
                    .w_full()
                    .accessibility_label(name)
                    .child(row_text(
                        h_flex()
                            .gap_1()
                            .child(Icon::new(icon).xsmall())
                            .child(div().flex_1().child(name))
                            .child(group.ids.len().to_string()),
                    ))
                    .selected(here)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_terminal_tab(first, window, cx)
                    }))
                    .into_any_element(),
            );
            for &id in &group.ids {
                let Some(ix) = index(id) else { continue };
                rows.push(self.render_terminal_row(ix, &shells[ix], id == active, cx));
            }
        }
        let [layout, shell] = actions;
        v_flex()
            .w(px(LIST_W))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(border)
            .child(bar(layout))
            .child(bar(shell))
            .child(
                v_flex()
                    .id("terminal-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_1()
                    .gap_0p5()
                    .children(rows),
            )
            .into_any_element()
    }

    /// One shell in the list: its icon, which closes it under the pointer or
    /// the keyboard, and its name.
    fn render_terminal_row(
        &self,
        ix: usize,
        shell: &Entity<TerminalView>,
        is_active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = self.terminal_label(ix, shell, cx);
        let close_label = format!("Close {label}");
        let close = Button::new(SharedString::from(format!("terminal-tab-close-{ix}")))
            .ghost()
            .xsmall()
            .icon(IconName::X)
            .accessibility_label(close_label.clone());
        let close = if is_active {
            close.tooltip_with_action(close_label, &CloseTerminalTab, Some(TERMINAL_CONTEXT))
        } else {
            close.tooltip(close_label)
        };
        let hover = SharedString::from(format!("terminal-row-{ix}"));
        let under = if is_active {
            cx.theme().accent
        } else {
            theme::palette(cx).terminal
        };
        h_flex()
            .group(hover.clone())
            .h_6()
            .flex_none()
            .w_full()
            .rounded(crate::theme::layout::radius_lg())
            .when(is_active, |row| row.bg(cx.theme().accent))
            .child(
                div()
                    .relative()
                    .size_6()
                    .flex_none()
                    .child(
                        div()
                            .absolute()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .group_hover(hover.clone(), |icon| icon.opacity(0.))
                            .child(Icon::new(IconName::SquareTerminal).xsmall()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("terminal-row-close-{ix}")))
                            .absolute()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .group_hover(hover, |button| button.opacity(1.))
                            // The keyboard reaches it too, over the icon.
                            .focusable()
                            .in_focus(move |button| button.opacity(1.).bg(under))
                            .child(close.on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_close_terminal(ix, window, cx)
                            }))),
                    ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Button::new(SharedString::from(format!("terminal-tab-{ix}")))
                        .ghost()
                        .xsmall()
                        .w_full()
                        .accessibility_label(label.clone())
                        .child(row_text(div().truncate().child(label)))
                        .toggled(is_active)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_terminal_tab(ix, window, cx)
                        })),
                ),
            )
            .into_any_element()
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};
    use std::os::unix::fs::PermissionsExt as _;

    /// A workspace with a chat whose shells are `cat`, so nothing a test types
    /// reaches a shell of this machine.
    fn window_with_cat(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 3],
    ) {
        window_with_shell(cx, "exec cat")
    }

    /// The same with `script` as the shell.
    pub(in super::super) fn window_with_shell(
        cx: &mut TestAppContext,
        script: &str,
    ) -> (
        Entity<Workspace>,
        AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 3],
    ) {
        cx.executor().allow_parking();
        let (owner, window, ids, [data, folder]) =
            super::super::shortcuts::tests::window_with_chats(cx, &["One"]);
        let bin = tempfile::tempdir().unwrap();
        let shell = bin.path().join("cat-shell");
        std::fs::write(&shell, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.settings.terminal_shell = shell.display().to_string();
                view.settings.confirm_terminal_close = false;
                view.open_thread(&ids[0], window, cx);
                view.toggle_terminal(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        (owner, window, ids, [data, folder, bin])
    }

    /// The groups as indexes into the folder's shells, the active one, and
    /// whether it holds the focus.
    fn state(
        view: &Workspace,
        window: &Window,
        cx: &App,
    ) -> (Vec<(Vec<usize>, bool)>, usize, bool) {
        let cwd = view.terminal_dir();
        let ids = view.terminal_ids(&cwd);
        let at = |id: &EntityId| ids.iter().position(|other| other == id).unwrap();
        let groups = view.terminal_groups.get(&cwd).cloned().unwrap_or_default();
        let groups = groups
            .of(&ids)
            .iter()
            .map(|group| (group.ids.iter().map(at).collect(), group.stacked))
            .collect();
        let active = view.active_terminal_view();
        let focused = active.is_some_and(|it| it.read(cx).focus_handle().is_focused(window));
        let active = active.map_or(0, |it| at(&it.entity_id()));
        (groups, active, focused)
    }

    fn press(
        cx: &mut TestAppContext,
        owner: &Entity<Workspace>,
        window: AnyWindowHandle,
        key: &str,
    ) -> (Vec<(Vec<usize>, bool)>, usize, bool) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.press(key, app);
            window.render_frame(app);
            state(owner.read(app), window, app)
        })
        .unwrap()
    }

    fn mod_key(key: &str) -> String {
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        format!("{main}-{key}")
    }

    #[gpui_kit::test]
    fn keys_split_move_and_close(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        let next = if cfg!(target_os = "macos") {
            "cmd-}"
        } else {
            "ctrl-alt-]"
        };
        let mut key = |key: &str| press(cx, &owner, window, key);
        assert_eq!(key(&mod_key("d")), (vec![(vec![0, 1], false)], 1, true));
        assert_eq!(
            key(&mod_key("shift-d")),
            (vec![(vec![0, 1, 2], true)], 2, true)
        );
        assert_eq!(
            key(&mod_key("d")),
            (vec![(vec![0, 1, 2, 3], false)], 3, true)
        );
        // A full group takes no fifth shell.
        assert_eq!(
            key(&mod_key("d")),
            (vec![(vec![0, 1, 2, 3], false)], 3, true)
        );
        assert_eq!(
            key(&mod_key("n")),
            (vec![(vec![0, 1, 2, 3], false), (vec![4], false)], 4, true)
        );
        assert_eq!(key(next).1, 0);
        assert_eq!(key(next).1, 1);
        // The closed shell's neighbour in the group takes over.
        assert_eq!(
            key(&mod_key("w")),
            (vec![(vec![0, 1, 2], false), (vec![3], false)], 1, true)
        );
        key(&mod_key("w"));
        key(&mod_key("w"));
        // The last of the group goes, and the group with it.
        assert_eq!(key(&mod_key("w")), (vec![(vec![0], false)], 0, true));
    }

    #[gpui_kit::test]
    fn a_press_moves_typing_to_the_pane_and_the_shells_stay(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        press(cx, &owner, window, &mod_key("shift-d"));
        let shells = cx.read(|app| {
            let view = owner.read(app);
            view.terminals[&view.terminal_dir()].clone()
        });
        let pressed = cx
            .update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click("terminal-pane-0", app);
                window.render_frame(app);
                app.write_to_clipboard(gpui_kit::ClipboardItem::new_string("typed\n".into()));
                window.dispatch_action(Box::new(crate::terminal_view::PasteClipboard), app);
                state(owner.read(app), window, app)
            })
            .unwrap();
        assert_eq!(pressed, (vec![(vec![0, 1], true)], 0, true));
        cx.run_until_parked();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !cx.read(|app| shells[0].read(app).recent_text(10).contains("typed")) {
            assert!(std::time::Instant::now() < deadline, "nothing was typed");
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.read(|app| assert!(!shells[1].read(app).recent_text(10).contains("typed")));
        // Hiding the drawer, the panel and back ends and starts no shell.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.toggle_terminal(window, cx);
                view.toggle_terminal(window, cx);
                view.open_surface(Surface::Terminal, window, cx);
            });
            window.render_frame(app);
            assert!(window.try_find("terminal-pane-1").is_some());
            // The tab of the panel closes it there.
            assert!(window.try_find("terminal-close").is_none());
        })
        .unwrap();
        cx.read(|app| {
            let view = owner.read(app);
            assert_eq!(view.terminals[&view.terminal_dir()], shells);
            assert!(shells.iter().all(|shell| shell.read(app).is_alive()));
        });
        // In the panel the keys work as in the drawer.
        let split = press(cx, &owner, window, &mod_key("d"));
        assert_eq!(split, (vec![(vec![0, 2, 1], false)], 2, true));
    }

    #[gpui_kit::test]
    fn f6_comes_back_to_the_active_pane(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        press(cx, &owner, window, &mod_key("d"));
        let click = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
                window.render_frame(app);
            })
            .unwrap();
        };
        for in_panel in [false, true] {
            if in_panel {
                cx.update_window(window, |_, window, app| {
                    owner.update(app, |view, cx| {
                        view.open_surface(Surface::Terminal, window, cx)
                    });
                })
                .unwrap();
            }
            click(cx, "terminal-pane-0");
            assert!(!press(cx, &owner, window, "f6").2);
            click(cx, "terminal-pane-1");
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| view.focus_content(window, cx));
            })
            .unwrap();
            // Round the areas until the shells have the keyboard again.
            let back = (0..6).any(|_| {
                press(cx, &owner, window, "f6");
                cx.update_window(window, |_, window, app| {
                    let area = owner.read(app).focused_area(window, app);
                    area.is_some_and(|area| owner.read(app).shows_shells(area))
                })
                .unwrap()
            });
            assert!(back);
            let now =
                cx.update_window(window, |_, window, app| state(owner.read(app), window, app));
            assert_eq!(now.unwrap(), (vec![(vec![0, 1], false)], 1, true));
        }
        assert_eq!(
            press(cx, &owner, window, &mod_key("w")),
            (vec![(vec![0], false)], 0, true)
        );
    }

    #[gpui_kit::test]
    fn the_pane_the_keyboard_walks_into_is_the_active_one(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        let find = if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-shift-f"
        };
        press(cx, &owner, window, &mod_key("d"));
        for pane in ["terminal-pane-0", "terminal-pane-1"] {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(pane, app);
            })
            .unwrap();
            press(cx, &owner, window, find);
        }
        // Out of the find bar of the second pane, into that of the first.
        let walked = (0..6).any(|_| press(cx, &owner, window, "shift-tab").1 == 0);
        assert!(walked);
        let left = (vec![(vec![0, 1], false)], 0, true);
        assert_eq!(press(cx, &owner, window, "escape"), left);
    }

    #[gpui_kit::test]
    fn f6_ignores_a_pane_left_before_the_shells_moved(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        press(cx, &owner, window, &mod_key("d"));
        let click = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            press(cx, &owner, window, "f6");
        };
        click(cx, "terminal-pane-0");
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Terminal, window, cx)
            });
        })
        .unwrap();
        click(cx, "terminal-pane-1");
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.toggle_terminal(window, cx);
                view.focus_content(window, cx);
            });
        })
        .unwrap();
        for _ in 0..8 {
            let (_, active, _) = press(cx, &owner, window, "f6");
            assert_eq!(active, 1);
        }
    }

    #[gpui_kit::test]
    fn the_list_shows_from_two_shells_on(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("terminal-split").is_some());
            assert!(window.try_find("terminal-tab-0").is_none());
            window.click("terminal-split", app);
            window.render_frame(app);
            assert!(window.try_find("terminal-group-0").is_some());
            assert!(window.try_find("terminal-tab-1").is_some());
            window.click("terminal-add", app);
            window.render_frame(app);
            window.click("terminal-tab-0", app);
            window.render_frame(app);
            assert_eq!(
                state(owner.read(app), window, app),
                (vec![(vec![0, 1], false), (vec![2], false)], 0, true)
            );
            window.click("terminal-group-1", app);
            window.render_frame(app);
            assert_eq!(state(owner.read(app), window, app).1, 2);
            window.click("terminal-trash", app);
            window.render_frame(app);
            assert_eq!(state(owner.read(app), window, app).0.len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_chat_gets_the_output_of_the_pane_in_focus(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_cat(cx);
        press(cx, &owner, window, &mod_key("d"));
        let shells = cx.read(|app| {
            let view = owner.read(app);
            view.terminals[&view.terminal_dir()].clone()
        });
        cx.read(|app| shells[0].read(app).send_text("left\n"));
        cx.read(|app| shells[1].read(app).send_text("right\n"));
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !cx.read(|app| {
            shells[0].read(app).recent_text(10).contains("left")
                && shells[1].read(app).recent_text(10).contains("right")
        }) {
            assert!(std::time::Instant::now() < deadline, "no output");
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("terminal-pane-0", app);
            window.render_frame(app);
            window.click("terminal-to-chat", app);
            let draft = owner.read(app).composer.read(app).value().to_string();
            assert!(
                draft.contains("left") && !draft.contains("right"),
                "{draft}"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_run_script_started_again_keeps_its_pane(cx: &mut TestAppContext) {
        let (owner, window, _ids, dirs) = window_with_cat(cx);
        // Not the login shell of this machine, and no home of its own.
        let env = vec![
            ("SHELL".to_owned(), "/bin/sh".to_owned()),
            ("HOME".to_owned(), dirs[2].path().display().to_string()),
        ];
        let run = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.open_script_tab("Run", "exit 0", env.clone(), window, cx)
                });
                window.render_frame(app);
                state(owner.read(app), window, app)
            })
            .unwrap()
        };
        assert_eq!(run(cx).0, [(vec![0], false), (vec![1], false)]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |view, cx| view.split_terminal(true, window, cx));
        })
        .unwrap();
        let again = run(cx);
        assert_eq!(again.0, [(vec![0], false), (vec![1, 2], true)]);
        assert_eq!(again.1, 1);
    }
}
