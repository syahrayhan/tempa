//! A file link of the chat, shown in a dialog over it ("Open file links in"):
//! the side panel's file view on its own, so the panel stays as it is.

use std::path::{Path, PathBuf};

use gpui_kit::{
    base::TestSupportExt as _,
    component::{WindowExt as _, dialog::DialogId},
};

use super::*;
use crate::file_explorer::{FileExplorerEvent, FileExplorerView};
use crate::links::LinkOpener;

pub(super) struct FileDialog {
    /// Kept after the dialog closes, so a save still on its way is heard of.
    pub(super) view: Entity<FileExplorerView>,
    pub(super) id: DialogId,
    /// What it shows, as the view takes it, and the line of the link.
    rel: PathBuf,
    place: Option<(u32, u32)>,
    /// Where the user is going, once what was typed is on disk.
    leaving: Option<Leave>,
    _subscription: Subscription,
}

enum Leave {
    Close,
    Panel,
    /// A folder of the crumbs, from the dialog's own root.
    Folder(String),
}

impl Workspace {
    /// What a click on a link of the chat calls: a file opens where the
    /// settings say, anything else as [`Self::open_link`] has it.
    pub(super) fn chat_link_opener(cx: &mut Context<Self>) -> LinkOpener {
        let this = cx.weak_entity();
        let other = Self::link_opener(cx);
        std::sync::Arc::new(move |url, default_browser, window, cx| {
            let shown = this.update(cx, |this, cx| this.open_chat_file(url, window, cx));
            if !shown.unwrap_or(false) {
                other(url, default_browser, window, cx);
            }
        })
    }

    /// Opens `url` when it names a file: in the dialog, or in the side panel.
    pub(super) fn open_chat_file(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.settings.open_file_links_in_panel {
            return self.open_file_link(url, window, cx);
        }
        let Some((path, place)) = self.file_of_link(url) else {
            return false;
        };
        let Some(open) = &self.open else { return false };
        let rel = path.strip_prefix(&open.workdir).unwrap_or(&path).to_owned();
        // A folder has no page of its own, and typing kept in the panel is
        // only shown there.
        let typed = (self.file_explorer.as_ref())
            .zip(rel.to_str())
            .is_some_and(|((panel, _), rel)| panel.read(cx).is_unsaved(rel, cx));
        if path.is_dir() {
            self.show_folder_in_panel(&rel, window, cx);
        } else if typed {
            return self.open_file_link(url, window, cx);
        } else {
            self.open_file_dialog(rel, place, window, cx);
        }
        true
    }

    fn show_folder_in_panel(&mut self, rel: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_explorer(window, cx);
        self.open_surface(right_panel::Surface::Files, window, cx);
        let rel = rel.to_string_lossy().into_owned();
        if let Some((panel, _)) = &self.file_explorer
            && !rel.is_empty()
            && !Path::new(&rel).is_absolute()
        {
            panel.update(cx, |files, cx| files.go_to(&rel, true, window, cx));
        }
    }

    fn open_file_dialog(
        &mut self,
        rel: PathBuf,
        place: Option<(u32, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let (root, changes) = (open.workdir.clone(), open.changes.clone());
        if let Some(shown) = self.file_dialog.take() {
            window.close_dialog_by_id(shown.id, cx);
        }
        let view = cx.new(|cx| FileExplorerView::new(root, changes, window, cx));
        view.update(cx, |view, cx| {
            view.set_pending_comments(self.review_comments.clone(), self.file_box.clone(), cx);
            view.set_prefs(self.settings.file_view, cx);
            view.set_in_dialog();
        });
        let subscription = cx.subscribe_in(&view, window, Self::on_file_dialog_event);

        let name = rel.file_name().unwrap_or(rel.as_os_str());
        let name = SharedString::from(name.to_string_lossy().into_owned());
        let owner = cx.weak_entity();
        let shown = view.clone();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let size = window.viewport_size();
            let width = (size.width - px(64.)).clamp(px(280.), px(1024.));
            let height = (size.height * 0.85 - px(120.)).clamp(px(160.), px(780.));
            let owner = owner.clone();
            let closing = owner.clone();
            let title = h_flex()
                .gap_3()
                .pr_8()
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .child(
                    Button::new("file-dialog-panel")
                        .ghost()
                        .xsmall()
                        .icon(IconName::PanelRight)
                        .label("Open in panel")
                        .on_click(move |_, window, cx| {
                            let _ = owner
                                .update(cx, |this, cx| this.leave_dialog(Leave::Panel, window, cx));
                        }),
                );
            let body = div()
                .id("file-dialog")
                .h(height)
                .w_full()
                .child(shown.clone())
                .test_support();
            // Escape, the close button and a click beside it all ask first.
            let dialog = dialog
                .centered()
                .border_color(crate::theme::dialog_line(cx));
            dialog
                .title(title)
                .w(width)
                .child(body)
                .on_cancel(move |_, window, cx| {
                    closing
                        .update(cx, |this, cx| this.dialog_may_close(window, cx))
                        .unwrap_or(true)
                })
        });

        let shown = rel.to_string_lossy().into_owned();
        view.update(cx, |view, cx| {
            view.show(&shown, window, cx);
            view.take_focus(window, cx);
            if let Some((line, column)) = place {
                view.open_at(&shown, line, column, window, cx);
            }
        });
        self.file_dialog = Some(FileDialog {
            view,
            id,
            rel,
            place,
            leaving: None,
            _subscription: subscription,
        });
    }

    /// Saves what is typed; true when the dialog may close right away.
    fn dialog_may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = &self.file_dialog else {
            return true;
        };
        let view = dialog.view.clone();
        view.update(cx, FileExplorerView::save_edits);
        if view.read(cx).has_unwritten(cx) {
            self.leave_dialog(Leave::Close, window, cx);
            return false;
        }
        true
    }

    /// Leaves the dialog once what was typed is on disk, as the panel does when an editor
    /// closes: a save that fails or meets a change keeps it, with the bar that says so.
    fn leave_dialog(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.file_dialog else {
            return;
        };
        dialog.leaving = Some(leave);
        dialog.view.clone().update(cx, FileExplorerView::save_edits);
        self.try_leave_dialog(window, cx);
    }

    fn try_leave_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.file_dialog else {
            return;
        };
        let view = dialog.view.read(cx);
        if view.has_unwritten(cx) {
            // Said, not swallowed: the file that holds the dialog comes on show.
            if let Some(rel) = view.blocked_file(cx)
                && dialog.leaving.take().is_some()
            {
                dialog
                    .view
                    .clone()
                    .update(cx, |view, cx| view.show_edits(&rel, window, cx));
            }
            return;
        }
        // The dialog's own folder, whichever chat is open by now.
        let (root, selected) = (view.root().to_owned(), view.selected().map(PathBuf::from));
        let Some(leave) = dialog.leaving.take() else {
            return;
        };
        let (id, rel, place) = (dialog.id, dialog.rel.clone(), dialog.place);
        window.close_dialog_by_id(id, cx);
        match leave {
            Leave::Close => {}
            // Under the open chat's folder as given; else its whole path, read only.
            Leave::Panel => {
                // The crumbs may have led to another file.
                let shown = selected.unwrap_or_else(|| rel.clone());
                let place = place.filter(|_| shown == rel);
                let path = root.join(&shown);
                let Some(open) = &self.open else { return };
                let rel = path.strip_prefix(&open.workdir).unwrap_or(&path).to_owned();
                self.open_file_tab(&rel, false, window, cx);
                self.focus_file(window, cx);
                if let (Some((line, column)), Some(rel), Some((panel, _))) =
                    (place, rel.to_str(), &self.file_explorer)
                {
                    panel.update(cx, |files, cx| files.open_at(rel, line, column, window, cx));
                }
            }
            Leave::Folder(folder) => {
                let path = root.join(folder);
                let Some(open) = &self.open else { return };
                let rel = path.strip_prefix(&open.workdir).unwrap_or(&path).to_owned();
                self.show_folder_in_panel(&rel, window, cx);
            }
        }
    }

    fn on_file_dialog_event(
        &mut self,
        view: &Entity<FileExplorerView>,
        event: &FileExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // A folder of the crumbs: the dialog gives way to the panel.
            FileExplorerEvent::Open { rel, .. } => {
                if view.read(cx).root().join(rel).is_dir() {
                    self.leave_dialog(Leave::Folder(rel.clone()), window, cx);
                }
            }
            // A save that was waited for has landed, or failed.
            FileExplorerEvent::Edited(_) => self.try_leave_dialog(window, cx),
            FileExplorerEvent::PrefsChanged(prefs) => {
                let prefs = *prefs;
                self.edit_settings(
                    |settings| {
                        let explorer_open = settings.file_view.explorer_open;
                        settings.file_view = prefs;
                        settings.file_view.explorer_open = explorer_open;
                    },
                    cx,
                );
            }
            FileExplorerEvent::FileSaved(root)
                if self.open.as_ref().is_some_and(|open| &open.workdir == root) =>
            {
                self.refresh_side_data(cx);
                if let Some((panel, _)) = &self.file_explorer {
                    panel.update(cx, |files, cx| files.refresh(cx));
                }
                if let Some((review, _)) = &self.review {
                    review.update(cx, |view, cx| view.refresh(cx));
                }
            }
            _ => {}
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::test::TestWindowExt as _;

    /// A window with one chat in each of two folders, the first one open.
    fn two_folders(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        Entity<Workspace>,
        gpui_kit::AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 3],
    ) {
        let data = tempfile::tempdir().unwrap();
        let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let engine = Engine::in_memory(data.path()).unwrap();
        let ids: Vec<ThreadId> = folders
            .iter()
            .map(|folder| {
                let project = engine.add_project(folder.path()).unwrap();
                engine
                    .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
                    .unwrap()
                    .id
            })
            .collect();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[0], window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let [one, two] = folders;
        (owner, frame.into(), ids, [data, one, two])
    }

    #[gpui_kit::test]
    fn the_dialog_follows_the_disk_and_stays_while_typed_text_cannot_be_saved(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (owner, window, _ids, _dirs) = two_folders(cx);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let text = |app: &App| {
            let view = owner.read(app).file_dialog.as_ref().unwrap().view.clone();
            view.read(app).editor_text("a.txt", app)
        };
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_chat_file("a.txt", window, cx));
            });
        });
        step(&mut |_, _| {});
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        step(&mut |_, app| owner.update(app, |this, cx| this.refresh_side_data(cx)));
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert_eq!(text(app).unwrap(), "two\n", "the dialog follows the file");
            window.input("!", app);
        });
        // The agent rewrites the file before the autosave runs.
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        step(&mut |window, app| window.press("escape", app));
        step(&mut |window, app| {
            assert!(
                window.has_active_dialog(app),
                "the typed text stays in sight"
            );
            assert!(window.try_find("file-conflict-load").is_some());
            assert!(text(app).unwrap().contains('!'));
            window.click("file-dialog-panel", app);
        });
        step(&mut |window, app| {
            assert!(window.has_active_dialog(app));
            assert_eq!(owner.read(app).surface(), None);
            window.click("file-edit-discard", app);
        });
        step(&mut |window, app| window.press("escape", app));
        step(&mut |window, app| assert!(!window.has_active_dialog(app)));
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "three\n"
        );
    }

    #[gpui_kit::test]
    fn an_editor_read_again_takes_the_keyboard_from_nobody(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = two_folders(cx);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let view = |app: &App| owner.read(app).file_dialog.as_ref().unwrap().view.clone();
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_chat_file("a.txt", window, cx));
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| {
            view(app).update(app, |files, cx| {
                files.click_line_for_test("a.txt", 1, window, cx);
            });
        });
        step(&mut |window, app| window.input("see ", app));
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        step(&mut |_, app| owner.update(app, |this, cx| this.refresh_side_data(cx)));
        step(&mut |_, _| {});
        step(&mut |window, app| window.input("this", app));
        step(&mut |_, app| {
            let files = view(app).read(app);
            assert_eq!(files.editor_text("a.txt", app).unwrap(), "two\n");
            assert_eq!(files.comment_text(app), "see this");
        });
    }

    #[gpui_kit::test]
    fn the_find_field_keeps_the_keyboard_when_the_file_is_read_again(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (owner, window, _ids, _dirs) = two_folders(cx);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_chat_file("a.txt", window, cx));
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| window.press("cmd-f", app));
        step(&mut |window, app| window.input("on", app));
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        step(&mut |_, app| owner.update(app, |this, cx| this.refresh_side_data(cx)));
        step(&mut |_, _| {});
        step(&mut |window, app| window.input("XY", app));
        step(&mut |window, app| {
            let files = owner.read(app).file_dialog.as_ref().unwrap().view.read(app);
            assert_eq!(files.editor_text("a.txt", app).unwrap(), "two\n");
            assert!(!files.has_unwritten(app));
            assert!(
                window.focused(app).is_some(),
                "the find field is still there"
            );
        });
    }

    #[gpui_kit::test]
    fn typing_in_the_side_panel_goes_on_after_the_file_is_read_again(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (owner, window, _ids, _dirs) = two_folders(cx);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                this.settings.open_file_links_in_panel = true;
                assert!(this.open_chat_file("a.txt", window, cx));
                this.focus_file(window, cx);
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| window.press("down", app));
        step(&mut |window, app| window.press("end", app));
        std::fs::write(dir.join("a.txt"), "zero\none\ntwo\nthree\n").unwrap();
        step(&mut |window, app| owner.update(app, |this, cx| this.ensure_explorer(window, cx)));
        step(&mut |_, app| {
            owner.update(app, |this, _| {
                let mut files = this.tabs_mut().unwrap().files.values();
                assert!(files.any(|tab| tab.preview), "nobody edited the file");
            });
        });
        step(&mut |window, app| window.input("XY", app));
        step(&mut |_, app| {
            let (files, _) = owner.read(app).file_explorer.as_ref().unwrap();
            let text = files.read(app).editor_text("a.txt", app).unwrap();
            assert_eq!(text, "zero\none\ntwoXY\nthree\n");
        });
    }

    #[gpui_kit::test]
    fn a_blocked_file_shown_rendered_comes_back_with_its_text(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = two_folders(cx);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.md"), "one\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                this.settings.file_view.render_markdown = false;
                assert!(this.open_chat_file("a.md", window, cx));
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| window.input("!", app));
        std::fs::write(dir.join("a.md"), "three\n").unwrap();
        step(&mut |window, app| window.press("escape", app));
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert!(window.try_find("file-conflict-load").is_some());
            window.click("file-rendered", app);
        });
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert!(window.try_find("file-conflict-load").is_none());
            window.press("escape", app);
        });
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert!(window.has_active_dialog(app));
            assert!(window.try_find("file-conflict-load").is_some());
        });
    }

    #[gpui_kit::test]
    fn a_blocked_file_is_shown_when_the_dialog_is_asked_to_close(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (owner, window, _ids, _dirs) = two_folders(cx);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join("b.txt"), "other\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let view = |app: &App| owner.read(app).file_dialog.as_ref().unwrap().view.clone();
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_chat_file("a.txt", window, cx));
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| window.input("!", app));
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        step(&mut |window, app| {
            view(app).update(app, |files, cx| {
                files.show("b.txt", window, cx);
                files.take_focus(window, cx);
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| window.press("escape", app));
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert!(window.has_active_dialog(app));
            assert_eq!(view(app).read(app).selected(), Some("a.txt"));
            assert!(window.try_find("file-conflict-load").is_some());
        });
    }

    #[gpui_kit::test]
    fn open_in_panel_keeps_to_the_folder_the_dialog_reads(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) = two_folders(cx);
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let mut file = PathBuf::new();
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                file = this.open.as_ref().unwrap().workdir.join("a.txt");
                std::fs::write(&file, "one\n").unwrap();
                assert!(this.open_chat_file("a.txt", window, cx));
            });
        });
        step(&mut |window, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[1], window, cx));
        });
        step(&mut |window, app| window.click("file-dialog-panel", app));
        step(&mut |_, app| {
            let this = owner.read(app);
            let Some(right_panel::Surface::File(id)) = this.surface() else {
                panic!("no file tab");
            };
            let workdir = &this.open.as_ref().unwrap().workdir;
            let tab = &this.shown_tabs().unwrap().files[&id];
            assert_eq!(workdir.join(&tab.path), file);
        });
    }

    #[gpui_kit::test]
    fn a_chat_file_link_opens_a_dialog_and_leaves_the_panel(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        cx.executor().allow_parking();
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                this.composer
                    .update(cx, |state, cx| state.focus(window, cx));
                assert!(!this.open_chat_file("https://example.com", window, cx));
                assert!(this.open_chat_file("a.txt:3", window, cx));
                assert_eq!(this.surface(), None, "the panel stays as it was");
            });
        });
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert!(window.has_active_dialog(app));
            assert!(window.try_find("file-explorer-toggle").is_none());
            let view = owner.read(app).file_dialog.as_ref().unwrap().view.clone();
            assert_eq!(view.read(app).cursor_line("a.txt", app), Some(2));
            // The keyboard is in the dialog, and typing is kept on the way out.
            window.input("!", app);
        });
        step(&mut |window, app| {
            let view = owner.read(app).file_dialog.as_ref().unwrap().view.clone();
            assert!(view.read(app).is_unsaved("a.txt", app));
            window.press("escape", app);
        });
        step(&mut |_, _| {});
        step(&mut |window, app| {
            assert!(!window.has_active_dialog(app), "Escape closes");
            let composer = owner.read(app).composer.focus_handle(app);
            assert!(composer.is_focused(window), "focus goes back");
        });
        let text = std::fs::read_to_string(dir.join("a.txt")).unwrap();
        assert_eq!(text, "one\ntwo\n!three\n");

        // "Open in panel", then the other choice of the setting.
        step(&mut |window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_chat_file("a.txt:2", window, cx));
            });
        });
        step(&mut |window, app| window.click("file-dialog-panel", app));
        step(&mut |window, app| {
            assert!(!window.has_active_dialog(app));
            assert!(owner.read(app).surface().is_some());
            owner.update(app, |this, cx| {
                this.close_tab(window, cx);
                this.settings.open_file_links_in_panel = true;
                assert!(this.open_chat_file("a.txt", window, cx));
                assert!(this.surface().is_some());
            });
            assert!(!window.has_active_dialog(app));
        });
    }
}
