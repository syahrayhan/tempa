//! "Move thread to project": the chat keeps its conversation and runs in
//! another project's folder, or in none, from the next message on.

use gpui_kit::component::{WindowExt as _, menu::PopupMenu};

use super::render::context_menu;
use super::*;

/// Where a chat can go; `None` is "No project".
type Destination = Option<ProjectId>;

struct MoveForm {
    owner: WeakEntity<Workspace>,
    thread: ThreadId,
    folder: SharedString,
    worktree: bool,
    choices: Vec<(Destination, SharedString)>,
    target: Option<Destination>,
}

impl Render for MoveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let text = |text: SharedString| div().text_xs().text_color(muted).child(text);
        let choices = self
            .choices
            .iter()
            .enumerate()
            .map(|(ix, (id, name))| {
                let id = id.clone();
                Button::new(("move-to", ix))
                    .ghost()
                    .w_full()
                    .accessibility_label(name.clone())
                    .child(div().w_full().child(name.clone()))
                    .selected(self.target.as_ref() == Some(&id))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.target = Some(id.clone());
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        v_flex()
            .gap_3()
            .child(text(
                "The conversation stays with the thread. Files stay in their current folder."
                    .into(),
            ))
            .when(self.worktree, |form| {
                form.child(text("Its worktree and branch stay on disk.".into()))
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Current folder"))
                    .child(text(self.folder.clone())),
            )
            .child(
                v_flex()
                    .id("move-destinations")
                    // Room for a focus ring inside the scrolled area.
                    .p_0p5()
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .children(choices),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("move-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("move-thread")
                            .primary()
                            .label("Move thread")
                            .disabled(self.target.is_none())
                            .on_click(cx.listener(|this, _, window, cx| {
                                let Some(target) = this.target.clone() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                let thread = this.thread.clone();
                                let _ = this.owner.update(cx, |owner, cx| {
                                    owner.move_chat(&thread, target, window, cx)
                                });
                            })),
                    ),
            )
    }
}

impl Workspace {
    /// The "Move to project…" entry of a thread's menu.
    pub(super) fn move_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        busy: bool,
    ) -> PopupMenu {
        let (owner, id) = (owner.clone(), thread_id.clone());
        menu.item(
            context_menu::command("Move to project…")
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ =
                        owner.update(cx, |this, cx| this.open_move_thread(&id, None, window, cx));
                }),
        )
    }

    /// Asks before moving, with `chosen` already picked.
    pub(super) fn open_move_thread(
        &mut self,
        thread_id: &ThreadId,
        chosen: Option<Destination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((entry, thread)) = self.projects.iter().find_map(|entry| {
            let thread = entry.threads.iter().find(|t| t.id == *thread_id)?;
            Some((entry, thread))
        }) else {
            return;
        };
        let mut choices: Vec<(Destination, SharedString)> = self
            .projects
            .iter()
            .filter(|other| {
                !other.scratch && !other.meta.archived && other.project.id != entry.project.id
            })
            .map(|other| {
                (
                    Some(other.project.id.clone()),
                    other.project.name.clone().into(),
                )
            })
            .collect();
        if !entry.scratch && self.engine.scratch_available() {
            choices.push((None, perihelion_engine::SCRATCH_PROJECT_NAME.into()));
        }
        let folder = self
            .engine
            .workdir(thread)
            .map(|folder| folder.display().to_string())
            .unwrap_or_default();
        let form = MoveForm {
            owner: cx.entity().downgrade(),
            thread: thread_id.clone(),
            folder: folder.into(),
            worktree: thread.worktree_path.is_some(),
            target: chosen.filter(|chosen| choices.iter().any(|(id, _)| id == chosen)),
            choices,
        };
        let form = cx.new(|_| form);
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .title("Move thread to project")
                .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(440.)))
                .child(form.clone())
        });
    }

    pub(super) fn move_chat(
        &mut self,
        thread_id: &ThreadId,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = thread_id.clone();
        let change = move |engine: &Engine| engine.move_thread(&id, target.as_ref()).map(|_| None);
        self.change_folder(vec![thread_id.clone()], change, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use crate::command_palette::PaletteEvent;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_chat_moves_to_the_project_picked(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        let other = owner.update(cx, |owner, _| {
            let other = owner.engine.add_project(folder.path()).unwrap().id;
            owner.reload_projects();
            other
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_move_thread(&chats[0], None, window, cx)
            });
            window.render_frame(app);
            window.click(("move-to", 0usize), app);
            window.render_frame(app);
            window.click("move-thread", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
            // Git runs off the UI thread, and no turn starts meanwhile.
            assert!(owner.read(app).preparing.contains(&chats[0]));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(owner.read_with(cx, |owner, _| owner.preparing.is_empty()));
        owner.read_with(cx, |owner, _| {
            let entry = owner
                .projects
                .iter()
                .find(|entry| entry.project.id == other)
                .unwrap();
            assert!(entry.threads.iter().any(|thread| thread.id == chats[0]));
        });
    }

    #[gpui_kit::test]
    fn the_palette_moves_a_chat_only_after_it_is_confirmed(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        let other = owner.update(cx, |owner, _| {
            let other = owner.engine.add_project(folder.path()).unwrap().id;
            owner.reload_projects();
            other
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.open_command_palette(window, cx));
            let (palette, ..) = owner.read(app).palette.as_ref().unwrap();
            palette.clone().update(app, |_, cx| {
                cx.emit(PaletteEvent::MoveTo(chats[0].clone(), Some(other.clone())))
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.has_active_dialog(app));
            assert!(owner.read(app).preparing.is_empty());
            // The project picked in the palette is already chosen.
            window.click("move-thread", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let entry = owner
                .projects
                .iter()
                .find(|entry| entry.project.id == other)
                .unwrap();
            assert!(entry.threads.iter().any(|thread| thread.id == chats[0]));
        });
    }

    #[gpui_kit::test]
    fn the_palette_copies_the_chat_over_settings_and_offers_no_areas(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        // Whether the palette offers to focus the next area.
        let open = |cx: &mut TestAppContext, settings: bool| {
            cx.update_window(window, |_, window, app| {
                if settings {
                    owner.update(app, |owner, cx| owner.open_settings(window, cx));
                    window.render_frame(app);
                }
                owner.update(app, |owner, cx| owner.open_command_palette(window, cx));
                window.render_frame(app);
                window.input(">focus next", app);
            })
            .unwrap();
            // The palette ranks once the input has told it.
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                (0..5usize).any(|row| {
                    window
                        .try_find(("palette-row", row))
                        .is_some_and(|row| row.label() == Some("Focus next workspace area"))
                })
            })
            .unwrap()
        };
        assert!(open(cx, false));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.close_palette(window, cx));
        })
        .unwrap();
        assert!(!open(cx, true));
        cx.update_window(window, |_, _, app| {
            let (palette, ..) = owner.read(app).palette.as_ref().unwrap();
            palette
                .clone()
                .update(app, |_, cx| cx.emit(PaletteEvent::CopyChatLink));
        })
        .unwrap();
        cx.run_until_parked();
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(chats[0].as_str()));
    }

    #[gpui_kit::test]
    fn a_chat_opened_under_the_palette_closes_it(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&chats[0], window, cx);
                owner.open_command_palette(window, cx);
                // Reading the chat again is no change.
                owner.open_thread(&chats[0], window, cx);
                assert!(owner.palette.is_some());
                owner.open_thread(&chats[1], window, cx);
                assert!(owner.palette.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_event_that_names_another_chat_is_refused(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let folder = cx.update(|app| {
            let owner = owner.read(app);
            let thread = owner.engine.store().get_thread(&chats[0]).unwrap().unwrap();
            owner.engine.workdir(&thread).unwrap()
        });
        std::fs::write(folder.join("a.txt"), "a\n").unwrap();
        let file = |thread: &perihelion_core::ThreadId| PaletteEvent::OpenFile {
            thread: Some(thread.clone()),
            path: "a.txt".into(),
            line: None,
        };
        let send = |cx: &mut TestAppContext, event: PaletteEvent| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |owner, cx| {
                    owner.open_thread(&chats[0], window, cx);
                    owner.open_command_palette(window, cx);
                    let view = owner.palette.as_ref().unwrap().0.clone();
                    view.update(cx, |_, cx| cx.emit(event));
                });
            })
            .unwrap();
        };
        send(cx, PaletteEvent::RegenerateTitle(chats[1].clone()));
        owner.read_with(cx, |owner, _| assert!(owner.regenerating_titles.is_empty()));
        send(cx, PaletteEvent::InitializeGit(chats[1].clone()));
        send(cx, file(&chats[1]));
        cx.run_until_parked();
        assert!(!folder.join(".git").exists());
        owner.read_with(cx, |owner, _| assert!(owner.file_explorer.is_none()));
        // The same event for the open chat goes through.
        send(cx, file(&chats[0]));
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| assert!(owner.file_explorer.is_some()));
    }

    #[gpui_kit::test]
    fn a_working_chat_is_not_offered_a_move(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        owner.update(cx, |owner, _| {
            owner.engine.add_project(folder.path()).unwrap();
            owner.reload_projects();
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&chats[0], window, cx);
                owner.preparing.insert(chats[0].clone());
                owner.open_command_palette(window, cx);
            });
            window.render_frame(app);
            window.input("move to project", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let offered: Vec<_> = (0..5usize)
                .filter_map(|row| window.try_find(("palette-row", row)))
                .filter_map(|row| row.label().map(str::to_string))
                .filter(|label| label.starts_with("Move to project"))
                .collect();
            assert!(offered.is_empty(), "{offered:?}");
        })
        .unwrap();
    }
}
