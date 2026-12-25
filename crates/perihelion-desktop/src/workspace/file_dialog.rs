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
    _subscription: Subscription,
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
        let closed = view.downgrade();
        let id = window.open_dialog(cx, move |dialog, window, _| {
            let size = window.viewport_size();
            let width = (size.width - px(64.)).clamp(px(280.), px(1024.));
            let height = (size.height * 0.85 - px(120.)).clamp(px(160.), px(780.));
            let owner = owner.clone();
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
                            let _ = owner.update(cx, |this, cx| this.dialog_to_panel(window, cx));
                        }),
                );
            let body = div()
                .id("file-dialog")
                .h(height)
                .w_full()
                .child(shown.clone())
                .test_support();
            let closed = closed.clone();
            (dialog.title(title).w(width).child(body)).on_close(move |_, _, cx| {
                let _ = closed.update(cx, FileExplorerView::save_edits);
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
            _subscription: subscription,
        });
    }

    /// "Open in panel": the same file and line, in the side panel.
    fn dialog_to_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.file_dialog else {
            return;
        };
        let (id, rel, place) = (dialog.id, dialog.rel.clone(), dialog.place);
        // The crumbs may have led to another file.
        let rel = dialog.view.read(cx).selected().map_or(rel, PathBuf::from);
        let place = place.filter(|_| rel == dialog.rel);
        dialog.view.clone().update(cx, FileExplorerView::save_edits);
        window.close_dialog_by_id(id, cx);
        self.open_file_tab(&rel, false, window, cx);
        self.focus_file(window, cx);
        if let (Some((line, column)), Some(rel), Some((panel, _))) =
            (place, rel.to_str(), &self.file_explorer)
        {
            panel.update(cx, |files, cx| files.open_at(rel, line, column, window, cx));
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
                let dialog = self.file_dialog.as_ref().filter(|d| d.view == *view);
                if let (Some(dialog), Some(open)) = (dialog, &self.open)
                    && open.workdir.join(rel).is_dir()
                {
                    window.close_dialog_by_id(dialog.id, cx);
                    view.update(cx, FileExplorerView::save_edits);
                    self.show_folder_in_panel(Path::new(rel), window, cx);
                }
            }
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
