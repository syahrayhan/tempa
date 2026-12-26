//! Links in replies that name a file: a click opens it on the file surface at
//! its line, a right click offers what to do with the file.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, DismissEvent, Entity, Focusable as _,
    IntoElement as _, ParentElement as _, Pixels, Point, SharedString, Subscription, Window,
    anchored, deferred, px,
};

use super::Workspace;
use crate::file_explorer::REVEAL_LABEL;

/// The open menu of a file link or a project, where it was clicked.
pub(super) struct LinkMenu {
    at: Point<Pixels>,
    menu: Entity<PopupMenu>,
    _dismissed: Subscription,
}

/// `path` without `.` and `..`, by its text alone.
fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

impl Workspace {
    /// What chat Markdown calls on a click of a link.
    pub(super) fn link_click(
        cx: &mut Context<Self>,
    ) -> impl Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
        let this = cx.weak_entity();
        crate::links::on_click(
            Self::chat_link_opener(cx),
            Arc::new(move |url, at, window, cx| {
                let _ = this.update(cx, |this, cx| this.show_link_menu(url, at, window, cx));
            }),
        )
    }

    /// The file `url` names, seen from the chat's folder, and the place in it.
    // shortcut: a link in a side or split chat is read from the focused chat's
    // folder, pass the thread's folder if those ever differ in practice.
    pub(super) fn file_of_link(&self, url: &str) -> Option<(PathBuf, Option<(u32, u32)>)> {
        let root = &self.open.as_ref()?.workdir;
        let link = perihelion_engine::parse_file_link(url)?;
        let path = tidy(&root.join(perihelion_engine::expand_home(&link.path)));
        Some((path, link.line.map(|line| (line, link.column))))
    }

    /// Opens `url` on the file surface when it names a file.
    pub(super) fn open_file_link(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((path, place)) = self.file_of_link(url) else {
            return false;
        };
        self.open_file_tab(&path, false, window, cx);
        self.focus_file(window, cx);
        let root = self.open.as_ref().map(|open| open.workdir.clone());
        let rel = root.as_ref().and_then(|root| path.strip_prefix(root).ok());
        if let (Some((line, column)), Some(rel), Some((explorer, _))) =
            (place, rel.and_then(Path::to_str), &self.file_explorer)
        {
            explorer.update(cx, |files, cx| files.open_at(rel, line, column, window, cx));
        }
        true
    }

    fn show_link_menu(
        &mut self,
        url: &str,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, _)) = self.file_of_link(url) else {
            return;
        };
        let owner = cx.weak_entity();
        let url = url.to_string();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let (opened, copied) = (owner.clone(), owner);
            let (shown, file, named) = (path.clone(), path.clone(), path);
            menu.item(PopupMenuItem::new("Open").on_click(move |_, window, cx| {
                let _ = opened.update(cx, |this, cx| this.open_chat_file(&url, window, cx));
            }))
            .item(PopupMenuItem::new(REVEAL_LABEL).on_click(move |_, _, cx| cx.reveal_path(&shown)))
            .item(PopupMenuItem::new("Copy file").on_click(move |_, _, cx| {
                let file = file.clone();
                let _ = copied.update(cx, |this, cx| this.copy_linked_file(file, cx));
            }))
            .item(PopupMenuItem::new("Copy path").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(named.display().to_string()));
            }))
        });
        self.show_menu(menu, at, window, cx);
    }

    /// Opens a menu that belongs to no element on screen.
    pub(super) fn show_menu(
        &mut self,
        menu: Entity<PopupMenu>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        menu.focus_handle(cx).focus(window, cx);
        let _dismissed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.link_menu = None;
            cx.notify();
        });
        self.link_menu = Some(LinkMenu {
            at,
            menu,
            _dismissed,
        });
        cx.notify();
    }

    fn copy_linked_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let copied = crate::file_clipboard::copy_file(path, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = copied.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Can't copy the file: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn render_link_menu(&self) -> Option<AnyElement> {
        let open = self.link_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(open.at)
                    .snap_to_window_with_margin(px(8.))
                    .child(open.menu.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::AppContext as _;

    #[gpui_kit::test]
    fn a_file_link_opens_at_its_line_and_has_a_menu(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            owner.update(app, |this, cx| {
                this.show_link_menu("https://example.com", Point::default(), window, cx);
                assert!(this.link_menu.is_none(), "a web page has no file menu");
                this.show_link_menu("a.txt:2", Point::default(), window, cx);
                assert!(this.link_menu.is_some());
                assert!(this.open_file_link("./a.txt:3", window, cx));
            });
        });
        step(&|_, _| {});
        step(&|_, app| {
            let this = owner.read(app);
            let (files, _) = this.file_explorer.as_ref().unwrap();
            assert_eq!(files.read(app).cursor_line("a.txt", app), Some(2));
        });
    }

    #[gpui_kit::test]
    fn a_tab_closed_while_its_file_is_read_stays_closed(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_file_link("a.txt:2", window, cx));
                this.close_tab(window, cx);
                assert_eq!(this.surface(), None);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|app| owner.read(app).surface()), None);
    }

    /// Text typed after leaving a link to a line must not reach the file.
    #[gpui_kit::test]
    fn a_link_to_a_line_leaves_the_keyboard_where_the_user_went(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        for hide_panel in [false, true] {
            let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
            let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
            std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                owner.update(app, |this, cx| {
                    assert!(this.open_file_link("a.txt:2", window, cx));
                    if hide_panel {
                        this.close_right_panel(window, cx);
                    }
                    this.composer
                        .update(cx, |state, cx| state.focus(window, cx));
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.input("AGENT", app);
            })
            .unwrap();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(600));
            cx.run_until_parked();
            cx.read(|app| {
                let view = owner.read(app);
                assert_eq!(view.composer.read(app).value().to_string(), "AGENT");
                assert_eq!(view.right_panel_shown(), !hide_panel, "stays as left");
            });
            assert_eq!(
                std::fs::read_to_string(dir.join("a.txt")).unwrap(),
                "one\ntwo\n"
            );
        }
    }

    #[gpui_kit::test]
    fn a_problem_takes_the_keyboard_only_while_the_user_waits_for_it(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::right_panel::Surface;
        use gpui_kit::test::TestWindowExt as _;
        for leave in [false, true] {
            let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
            let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
            std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
            let problem = perihelion_engine::CheckProblem {
                severity: perihelion_engine::Severity::Error,
                path: "a.txt".into(),
                line: 2,
                column: 1,
                code: "code".into(),
                message: "message".into(),
            };
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                owner.update(app, |this, cx| {
                    this.open_surface(Surface::Files, window, cx);
                    let (files, _) = this.file_explorer.as_ref().unwrap();
                    files.update(cx, |files, cx| files.open_problem(&problem, window, cx));
                    if leave {
                        this.composer
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.input("X", app);
            })
            .unwrap();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(600));
            cx.run_until_parked();
            let file = std::fs::read_to_string(dir.join("a.txt")).unwrap();
            let composer = cx.read(|app| owner.read(app).composer.read(app).value().to_string());
            let expected = if leave {
                ("one\ntwo\n", "X")
            } else {
                ("one\nXtwo\n", "")
            };
            assert_eq!(
                (file.as_str(), composer.as_str()),
                expected,
                "left: {leave}"
            );
        }
    }

    /// A read that ends after the list's tab was closed brings nothing back.
    #[gpui_kit::test]
    fn a_problem_read_after_its_tab_closed_stays_closed(cx: &mut gpui_kit::TestAppContext) {
        use super::super::right_panel::Surface;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_surface(Surface::Files, window, cx);
                let (files, _) = this.file_explorer.as_ref().unwrap();
                files.update(cx, |files, cx| files.open_at("a.txt", 2, 1, window, cx));
                this.close_tab(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|app| owner.read(app).surface()), None);
    }

    #[gpui_kit::test]
    fn a_file_outside_the_folder_opens_read_only(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("page.html");
        std::fs::write(&file, "<p>hello</p>").unwrap();
        let url = format!("{}:1", file.display());
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            owner.update(app, |this, cx| {
                assert!(this.open_file_link(&url, window, cx));
            });
        });
        step(&|_, _| {});
        step(&|window, _| {
            assert!(window.try_find("file-crumbs").is_some(), "the file shows");
            assert!(
                window.try_find("file-browser").is_none(),
                "loads nothing beside it"
            );
            assert!(window.try_find("file-explorer-toggle").is_none());
            assert!(window.try_find("file-edit-save").is_none(), "no editor");
        });
        step(&|window, app| {
            // Source shows the lines, still with no editor.
            window.click("file-rendered", app);
        });
        step(&|_, _| {});
        step(&|window, _| {
            assert!(window.try_find("file-edit-save").is_none(), "no editor");
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "<p>hello</p>");
    }
}
