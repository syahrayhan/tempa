//! The panel's file tabs: one click shows a file in the one preview tab, which the next
//! click reuses; a second click or an edit keeps it.

use super::right_panel::{Surface, Tabs};
use super::*;

/// The file of one tab, relative to the chat's folder, or absolute outside it.
pub(super) struct FileTab {
    pub path: PathBuf,
    /// The tab the next file opened replaces.
    pub preview: bool,
}

impl FileTab {
    /// The path as the file surface takes it.
    fn rel(&self) -> String {
        let path = self.path.to_string_lossy().into_owned();
        if cfg!(windows) && self.path.is_relative() {
            path.replace('\\', "/")
        } else {
            path
        }
    }
}

/// Renames `path`, under `root`, when it is `from` or lies below it.
pub(super) fn moved(path: &mut PathBuf, root: &std::path::Path, from: &str, to: &str) {
    let folded = |part: std::path::Component| part.as_os_str().to_string_lossy().to_lowercase();
    let mut parts = path.components();
    let below = std::path::Path::new(from).components().all(|from| {
        parts
            .next()
            .is_some_and(|part| folded(part) == folded(from))
    });
    // Another case names the same file only if nothing is left under it.
    if !below || (!path.starts_with(from) && root.join(&path).exists()) {
        return;
    }
    let rest = parts.as_path();
    *path = if rest.as_os_str().is_empty() {
        PathBuf::from(to)
    } else {
        std::path::Path::new(to).join(rest)
    };
}

impl Tabs {
    /// The tab that shows `path` from now on: its own, the preview tab, or a new one.
    /// `unsaved` says a file has text that is not on disk; its tab is never replaced.
    fn file_tab(&mut self, path: PathBuf, kept: bool, unsaved: impl Fn(&FileTab) -> bool) -> u32 {
        let id = self.file_tab_of(path, kept, unsaved);
        // The list of files gives up its place to the file opened from it.
        let tab = Surface::File(id);
        if self.active == Some(Surface::Files)
            && let Some(files) = self.all.iter().position(|tab| *tab == Surface::Files)
        {
            if self.all.contains(&tab) {
                self.all.remove(files);
            } else {
                self.all[files] = tab;
            }
            self.active = Some(tab);
        }
        id
    }

    fn file_tab_of(
        &mut self,
        path: PathBuf,
        kept: bool,
        unsaved: impl Fn(&FileTab) -> bool,
    ) -> u32 {
        if let Some((&id, tab)) = self.files.iter_mut().find(|(_, tab)| tab.path == path) {
            tab.preview &= !kept;
            return id;
        }
        for tab in self.files.values_mut() {
            if tab.preview && unsaved(tab) {
                tab.preview = false;
            }
        }
        let preview = !kept;
        if let Some((&id, tab)) = self.files.iter_mut().find(|(_, tab)| tab.preview) {
            *tab = FileTab { path, preview };
            return id;
        }
        let id = self.next_file;
        self.next_file += 1;
        self.files.insert(id, FileTab { path, preview });
        id
    }

    pub(super) fn keep(&mut self, id: u32) {
        if let Some(tab) = self.files.get_mut(&id) {
            tab.preview = false;
        }
    }
}

impl Workspace {
    /// Shows `path` in a tab. `kept` gives it a tab the next file does not take.
    pub(super) fn open_file_tab(
        &mut self,
        path: &std::path::Path,
        kept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let path = path
            .strip_prefix(&open.workdir)
            .unwrap_or(path)
            .to_path_buf();
        let explorer = self.file_explorer.as_ref().map(|(view, _)| view.clone());
        let Some(tabs) = self.tabs_mut() else { return };
        let id = tabs.file_tab(path, kept, |tab| {
            explorer
                .as_ref()
                .is_some_and(|view| view.read(cx).is_unsaved(&tab.rel(), cx))
        });
        self.open_surface(Surface::File(id), window, cx);
    }

    /// Puts the file of tab `id` on the file surface.
    pub(super) fn ensure_file_tab(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_explorer(window, cx);
        let Some(rel) = self.file_tab(id).map(FileTab::rel) else {
            return;
        };
        if let Some((explorer, _)) = &self.file_explorer {
            explorer.update(cx, |view, cx| view.show(&rel, window, cx));
        }
    }

    /// After a click on a tab or a link: the text of the file on show takes the keyboard.
    pub(super) fn focus_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(Surface::File(_)), Some((explorer, _))) = (self.surface(), &self.file_explorer)
        {
            explorer.update(cx, |view, cx| view.take_focus(window, cx));
        }
    }

    pub(super) fn file_tab(&self, id: u32) -> Option<&FileTab> {
        self.shown_tabs()?.files.get(&id)
    }

    /// Whether the tab's file has text that is not on disk yet.
    pub(super) fn file_tab_unsaved(&self, id: u32, cx: &App) -> bool {
        let (Some(tab), Some((explorer, _))) = (self.file_tab(id), &self.file_explorer) else {
            return false;
        };
        explorer.read(cx).is_unsaved(&tab.rel(), cx)
    }

    /// Typing in a file keeps its tab.
    pub(super) fn keep_edited_tab(&mut self, rel: &str) {
        let Some(tabs) = self.tabs_mut() else { return };
        for tab in tabs.files.values_mut() {
            if tab.rel() == rel {
                tab.preview = false;
            }
        }
    }

    /// The rich preview of `file`, or of a file the user picks.
    pub(super) fn open_preview(
        &mut self,
        file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.is_none() {
            return;
        }
        if let Some(file) = file {
            return self.open_file_tab(&file, false, window, cx);
        }
        let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Preview".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.open_file_tab(&path, true, window, cx)
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preview_tab_is_reused_until_it_is_kept_or_has_unsaved_text() {
        let mut tabs = Tabs::default();
        tabs.all.push(Surface::Files);
        tabs.active = Some(Surface::Files);
        let clean = |_: &FileTab| false;
        let first = tabs.file_tab("a".into(), false, clean);
        assert_eq!(tabs.all, [Surface::File(first)], "Files gives up its place");
        tabs.all.push(Surface::Diff);
        assert_eq!(tabs.file_tab("b".into(), false, clean), first);
        assert_eq!(tabs.files[&first].path, PathBuf::from("b"));
        // A second click keeps the tab, so the next file gets its own.
        assert_eq!(tabs.file_tab("b".into(), true, clean), first);
        let second = tabs.file_tab("c".into(), false, clean);
        assert_ne!(second, first);
        // Unsaved text is never replaced.
        let third = tabs.file_tab("d".into(), false, |tab| tab.path == *"c");
        assert_ne!(third, second);
        assert!(!tabs.files[&second].preview);
        assert_eq!(tabs.files[&second].path, PathBuf::from("c"));
    }

    #[gpui_kit::test]
    fn clicks_reuse_the_preview_tab_and_typing_keeps_it(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.join(name), "old").unwrap();
        }
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let tabs = |app: &App| {
            let tabs = owner.read(app).shown_tabs().unwrap();
            let mut files: Vec<_> = tabs
                .files
                .values()
                .map(|tab| (tab.rel(), tab.preview))
                .collect();
            files.sort();
            files
        };
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
        });
        step(&|window, app| window.click("file-row-a.txt", app));
        step(&|window, app| {
            assert_eq!(tabs(app), [("a.txt".into(), true)]);
            window.click("file-row-b.txt", app);
        });
        // The editor opens on the frame after the file was read.
        step(&|_, _| {});
        step(&|window, app| {
            assert_eq!(tabs(app), [("b.txt".into(), true)]);
            window.input("typed ", app);
        });
        step(&|window, app| {
            assert_eq!(tabs(app), [("b.txt".into(), false)]);
            assert!(window.try_find("panel-tab-unsaved").is_some());
            window.click("file-row-c.txt", app);
        });
        step(&|_, app| {
            assert_eq!(tabs(app), [("b.txt".into(), false), ("c.txt".into(), true)]);
        });
    }

    #[gpui_kit::test]
    fn a_restored_tab_leaves_the_keyboard_with_the_message_box(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "old").unwrap();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let composer = |app: &App| owner.read(app).composer.read(app).value().to_string();
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
        });
        step(&|window, app| window.click("file-row-a.txt", app));
        step(&|_, _| {});
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
            });
        });
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.composer
                    .update(cx, |state, cx| state.focus(window, cx));
            });
        });
        step(&|_, _| {});
        step(&|_, _| {});
        step(&|window, app| window.input("for the agent", app));
        assert_eq!(cx.read(composer), "for the agent");
        // A click on the tab asks for the file; going to the message box takes that back.
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
        };
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
                view.open_thread(&ids[0], window, cx);
            });
        });
        step(&|window, app| {
            let tab = owner.read(app).surface().unwrap();
            window.click(format!("panel-tab-{}", tab.id()), app);
        });
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |state, cx| state.focus(window, cx));
            });
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| window.render_frame(app))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input(" too", app);
        })
        .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        assert!(cx.read(composer).contains(" too"), "{}", cx.read(composer));
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "old");
    }

    #[gpui_kit::test]
    fn a_rename_moves_the_tab_and_a_new_file_gets_its_own(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(dir.join("a.txt"), "old").unwrap();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let tabs = |app: &App| {
            let tabs = owner.read(app).shown_tabs().unwrap();
            let mut files: Vec<_> = tabs.files.values().map(FileTab::rel).collect();
            files.sort();
            files
        };
        let explorer = |app: &App| owner.read(app).file_explorer.as_ref().unwrap().0.clone();
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
        });
        step(&|window, app| window.click("file-row-a.txt", app));
        step(&|_, _| {});
        step(&|window, app| {
            explorer(app).update(app, |files, cx| {
                files.rename_as_typed("a.txt", "b.txt", window, cx)
            });
        });
        step(&|_, _| {});
        step(&|window, app| {
            assert_eq!(tabs(app), ["b.txt"]);
            let tab = owner.read(app).surface().unwrap();
            window.click(format!("panel-tab-{}", tab.id()), app);
        });
        step(&|_, _| {});
        step(&|window, app| window.input("typed ", app));
        step(&|window, app| {
            assert!(window.try_find("panel-tab-unsaved").is_some());
            assert!(!owner.read(app).shown_tabs().unwrap().files[&0].preview);
            explorer(app).update(app, |files, cx| {
                files.new_file_as_typed("new.txt", window, cx)
            });
        });
        step(&|_, _| {});
        step(&|_, app| {
            assert_eq!(tabs(app), ["b.txt", "new.txt"]);
            let view = owner.read(app);
            let Some(Surface::File(id)) = view.surface() else {
                panic!("the new file's tab is on show");
            };
            assert_eq!(view.file_tab(id).unwrap().rel(), "new.txt");
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(dir.join("b.txt")).unwrap(),
            "typed old"
        );
    }

    #[gpui_kit::test]
    fn a_folder_rename_waits_for_unsaved_files_and_takes_the_tabs(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/x.txt"), "old").unwrap();
        let explorer = |app: &App| owner.read(app).file_explorer.as_ref().unwrap().0.clone();
        let tab = |app: &App| {
            let tabs = owner.read(app).shown_tabs().unwrap();
            tabs.files.values().map(FileTab::rel).collect::<Vec<_>>()
        };
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
        });
        step(&|window, app| window.click("file-row-sub", app));
        step(&|window, app| window.click("file-row-sub/x.txt", app));
        step(&|_, _| {});
        step(&|window, app| {
            window.input("typed ", app);
        });
        step(&|window, app| {
            explorer(app).update(app, |files, cx| {
                files.rename_as_typed("sub", "moved", window, cx)
            });
        });
        assert!(dir.join("sub/x.txt").exists(), "refused while unsaved");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            explorer(app).update(app, |files, cx| {
                files.rename_as_typed("sub", "moved", window, cx)
            });
        });
        step(&|_, _| {});
        step(&|_, app| assert_eq!(tab(app), ["moved/x.txt"]));
        assert_eq!(
            std::fs::read_to_string(dir.join("moved/x.txt")).unwrap(),
            "typed old"
        );
    }

    #[gpui_kit::test]
    fn a_tab_opened_with_another_case_follows_a_rename(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), "old").unwrap();
        // Only where the disk ignores case.
        if !dir.join("SUB/A.TXT").exists() {
            return;
        }
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_file_tab(std::path::Path::new("SUB/A.TXT"), true, window, cx)
            });
        });
        step(&|window, app| {
            let explorer = owner.read(app).file_explorer.as_ref().unwrap().0.clone();
            explorer.update(app, |files, cx| {
                files.rename_as_typed("sub", "moved", window, cx)
            });
        });
        step(&|_, app| {
            let tabs = owner.read(app).shown_tabs().unwrap();
            let files: Vec<_> = tabs.files.values().map(FileTab::rel).collect();
            assert_eq!(files, ["moved/A.TXT"]);
        });
    }

    #[gpui_kit::test]
    fn unsent_comments_follow_a_renamed_folder(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use crate::review_comment::ReviewComment;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), "one\ntwo\n").unwrap();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx);
                let comment = ReviewComment::on_file("sub/a.txt", "one\ntwo", 1, 1, "here");
                view.review_comments
                    .update(cx, |list, _| list.extend(comment));
                view.file_box.update(cx, |comment_box, cx| {
                    let anchor = ReviewComment::file_anchor("sub/a.txt", "one\ntwo", 2, 2);
                    comment_box.open(anchor, window, cx)
                });
                let parked = drafts::ComposerDraft {
                    comments: ReviewComment::on_file("sub/a.txt", "one", 1, 1, "parked")
                        .into_iter()
                        .collect(),
                    ..Default::default()
                };
                view.drafts.insert(ids[1].clone(), parked);
            });
        });
        // The second chat works in the same folder for this test.
        let same_folder = cx.read(|app| {
            let view = owner.read(app);
            view.engine.workdir_of(&ids[1]).unwrap() == dir
        });
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| {
            let explorer = owner.read(app).file_explorer.as_ref().unwrap().0.clone();
            explorer.update(app, |files, cx| {
                files.rename_as_typed("sub", "moved", window, cx)
            });
        });
        step(&|_, app| {
            let view = owner.read(app);
            let comment = &view.review_comments.read(app)[0];
            assert_eq!(
                (comment.path.as_str(), comment.section_id.as_str()),
                ("moved/a.txt", "file:moved/a.txt")
            );
            let anchor = view.file_box.read(app).anchor.as_ref().unwrap();
            assert_eq!(anchor.path, "moved/a.txt");
            let parked = &view.drafts[&ids[1]].comments[0];
            let expected = if same_folder {
                "moved/a.txt"
            } else {
                "sub/a.txt"
            };
            assert_eq!(parked.path, expected);
        });
    }
}
