//! The menus of a chat, row by row as T3 Code's `threadActionMenu.logic.ts`: the title's,
//! a sidebar row's and a draft's.

use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, SharedString, WeakEntity, Window,
    assets::IconName,
    component::{kbd::Kbd, menu::PopupMenu},
};
use perihelion_core::{Project, Thread, ThreadId, now_ms};

use super::sidebar::ThreadFlags;
use super::{Workspace, references};
use crate::keybindings;
use crate::menus::{self, Entry};

/// What a row does with the window it belongs to.
fn on(
    owner: &WeakEntity<Workspace>,
    id: &ThreadId,
    act: impl Fn(&mut Workspace, &ThreadId, &mut Window, &mut Context<Workspace>) + 'static,
) -> impl Fn(&mut Window, &mut App) + 'static {
    let (owner, id) = (owner.clone(), id.clone());
    move |window, cx| {
        let _ = owner.update(cx, |this, cx| act(this, &id, window, cx));
    }
}

fn copies(text: String) -> impl Fn(&mut Window, &mut App) + 'static {
    move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
}

/// What a menu reads of its chat besides the [`ThreadFlags`].
struct Chat {
    branch: Option<String>,
    /// The folder it works in.
    path: Option<String>,
    project: Option<Project>,
    /// `None` while it is at work, or before a turn of it has ended.
    unread: Option<bool>,
    popped: bool,
    popouts: bool,
    /// The key of each command, only for the chat on screen.
    keys: [Option<SharedString>; 4],
}

impl Workspace {
    fn chat_of(&self, id: &ThreadId, cx: &App) -> Chat {
        let found = self.projects.iter().find_map(|entry| {
            let thread = entry.threads.iter().find(|thread| thread.id == *id)?;
            Some((&entry.project, thread))
        });
        let open = self.open.as_ref().is_some_and(|open| open.thread.id == *id);
        let chords = keybindings::effective(crate::keybindings_file::rules(cx));
        let key = |command: &str| {
            let chord = open.then(|| chords.get(command)?.as_deref())??;
            keybindings::keystroke(chord, cx).map(|key| Kbd::format(&key).into())
        };
        Chat {
            branch: found.and_then(|(_, thread)| thread.branch.clone()),
            path: found.and_then(|(_, thread)| self.folder_of(thread)),
            project: found.map(|(project, _)| project.clone()),
            unread: self.unread(id),
            popped: self.popouts.contains_key(id),
            popouts: self.settings.thread_popout_windows,
            keys: [
                key("thread.popout"),
                key("thread.pin"),
                key("thread.settle"),
                key("thread.regenerateTitle"),
            ],
        }
    }

    fn folder_of(&self, thread: &Thread) -> Option<String> {
        let folder = self.engine.workdir(thread).ok()?;
        Some(folder.display().to_string())
    }

    /// The rows of a chat's menu: the title's in the header, else a sidebar row's.
    fn thread_entries(
        owner: &WeakEntity<Self>,
        id: &ThreadId,
        flags: ThreadFlags,
        in_header: bool,
        cx: &App,
    ) -> Vec<Entry> {
        let Some(this) = owner.upgrade() else {
            return Vec::new();
        };
        let this = this.read(cx);
        let chat = this.chat_of(id, cx);
        let ThreadFlags {
            pinned,
            snoozed,
            settled,
            keep_active,
            busy,
            approval,
            confirm_archive,
            confirm_delete,
            scratch,
            regenerating,
        } = flags;
        let [popout_key, pin_key, settle_key, title_key] = chat.keys.clone();
        // The header's rows carry icons and name the thing; a sidebar row's are short text.
        let row = |header: &'static str, sidebar: &'static str, icon: IconName| {
            if in_header {
                Entry::new(header).icon(icon)
            } else {
                Entry::new(sidebar)
            }
        };

        let popout = (chat.popouts || chat.popped).then(|| {
            let popped = chat.popped;
            let (label, icon) = if popped {
                ("Return to main window", IconName::SquareArrowDownLeft)
            } else {
                ("Pop out into window", IconName::SquareArrowOutUpRight)
            };
            row(label, label, icon)
                .detail(popout_key)
                .run(on(owner, id, move |this, id, _, cx| {
                    if popped {
                        this.return_popout(id, cx)
                    } else {
                        this.pop_out(id, cx)
                    }
                }))
        });
        let pin = if pinned {
            row("Unpin thread", "Unpin", IconName::PinOff)
        } else {
            row("Pin thread", "Pin", IconName::Pin)
        }
        .detail(pin_key)
        .run(on(owner, id, |this, id, window, cx| {
            this.request_toggle_pin(id, window, cx)
        }));
        let settle = if settled {
            row("Un-settle thread", "Un-settle", IconName::CircleCheck)
        } else {
            row("Settle thread", "Settle", IconName::CircleCheck)
        }
        .detail(settle_key)
        .disabled(busy && !settled)
        .run(on(owner, id, move |this, id, _, cx| {
            this.settle_thread(id, !settled, cx)
        }));
        let snooze = if snoozed {
            row("Wake thread", "Wake", IconName::Clock)
                .run(on(owner, id, |this, id, _, cx| this.wake_thread(id, cx)))
        } else {
            row("Snooze", "Snooze", IconName::Clock)
                .disabled(approval)
                .children(Self::snooze_entries(
                    owner,
                    std::slice::from_ref(id),
                    &this.settings,
                    now_ms(),
                ))
        };
        let unread = chat.unread;
        let mark_unread = (unread == Some(false)).then(|| {
            row("Mark unread", "Mark unread", IconName::MailOpen).run(on(
                owner,
                id,
                |this, id, _, cx| this.toggle_read(id, cx),
            ))
        });
        let rename = row("Rename thread", "Rename…", IconName::Pencil).run(on(
            owner,
            id,
            move |this, id, window, cx| this.start_rename(id.clone(), in_header, window, cx),
        ));
        let title = if regenerating {
            "Regenerating…"
        } else {
            "Regenerate title"
        };
        let regenerate = row(title, title, IconName::RefreshCw)
            .detail(title_key)
            .disabled(regenerating)
            .run(on(owner, id, |this, id, _, cx| {
                this.regenerate_title(id.clone(), cx)
            }));
        let move_to = row("Move to project…", "Move to project…", IconName::Folder)
            .disabled(busy)
            .run(on(owner, id, |this, id, window, cx| {
                this.open_move_thread(id, None, window, cx)
            }));
        let turn = scratch.then(|| {
            row(
                "Turn into project",
                "Turn into project",
                IconName::FolderPlus,
            )
            .disabled(busy)
            .run(on(owner, id, |this, id, window, cx| {
                this.turn_into_project(id, window, cx)
            }))
        });
        let link = Entry::new("Copy link").run(copies(format!("{}{id}", references::THREAD_LINK)));
        let link = if in_header {
            link.icon(IconName::MessageSquare)
        } else {
            link
        };
        let copy = {
            let thread_id =
                row("Thread ID", "Thread ID", IconName::Hash).run(copies(id.to_string()));
            let branch = chat.branch.clone().map(|branch| {
                row("Branch", "Branch", IconName::GitBranch)
                    .run(copies(branch))
                    .separated()
            });
            let path = chat.path.clone().map(|path| {
                let entry = row("Path", "Path", IconName::Folder).run(copies(path));
                if branch.is_some() {
                    entry
                } else {
                    entry.separated()
                }
            });
            row("Copy other", "Copy other", IconName::Copy).children(
                [Some(thread_id), branch, path]
                    .into_iter()
                    .flatten()
                    .collect(),
            )
        };

        // What only Perihelion has.
        let mut more = Vec::new();
        if unread == Some(true) {
            more.push(
                Entry::new("Mark as read")
                    .run(on(owner, id, |this, id, _, cx| this.toggle_read(id, cx))),
            );
        }
        more.push(
            Entry::new("Fork thread").run(on(owner, id, |this, id, window, cx| {
                this.fork_thread_id(id, window, cx)
            })),
        );
        more.push(
            Entry::new("Open in split view")
                .run(on(owner, id, |this, id, _, cx| this.open_split(id, cx))),
        );
        // These act on the chat on screen, which the title menu's is.
        if in_header {
            more.push(
                Entry::new("Delegate subagent").run(on(owner, id, |this, _, window, cx| {
                    this.toggle_delegate_bar(window, cx)
                })),
            );
            let label = if this.compare_bar_open {
                "Close compare agents"
            } else {
                "Compare agents"
            };
            more.push(Entry::new(label).run(on(owner, id, |this, _, window, cx| {
                if this.compare_bar_open {
                    this.compare_bar_open = false;
                    cx.notify();
                } else {
                    this.open_compare_bar("", window, cx);
                }
            })));
            more.push(
                Entry::new("Rich file preview").run(on(owner, id, |this, _, window, cx| {
                    this.open_preview(None, window, cx)
                })),
            );
        }
        if scratch {
            more.push(Entry::new("Initialize Git").disabled(busy).run(on(
                owner,
                id,
                |this, id, window, cx| this.initialize_git(id, window, cx),
            )));
        }
        more.push(Entry::new("Link pull request or issue…").run(on(
            owner,
            id,
            |this, id, window, cx| this.open_link_dialog(id.clone(), window, cx),
        )));
        let mut more_row = Entry::new("More").children(more);
        if in_header {
            more_row = more_row.icon(IconName::Ellipsis);
        }

        let archive = {
            let (owner, id) = (owner.clone(), id.clone());
            row("Archive thread", "Archive", IconName::Archive)
                .disabled(busy)
                .run(move |window, cx| {
                    Self::ask_remove(&owner, id.clone(), false, confirm_archive, window, cx)
                })
        };
        let delete = {
            let (owner, id) = (owner.clone(), id.clone());
            let label = if confirm_delete {
                "Delete…"
            } else {
                "Delete"
            };
            row("Delete", label, IconName::Trash)
                .danger()
                .run(move |window, cx| {
                    Self::ask_remove(&owner, id.clone(), true, confirm_delete, window, cx)
                })
        };

        let grouping = this.group_entries(owner, std::slice::from_ref(id));
        if !in_header {
            let organize = Entry::submenu_or_single(
                "Organize",
                grouping
                    .into_iter()
                    .chain([Some(move_to), turn].into_iter().flatten())
                    .collect(),
            );
            return menus::groups(vec![
                [Some(pin), Some(snooze), Some(settle), mark_unread]
                    .into_iter()
                    .flatten()
                    .collect(),
                [Some(rename), Some(regenerate), organize]
                    .into_iter()
                    .flatten()
                    .collect(),
                [popout, Some(link), Some(copy), Some(more_row)]
                    .into_iter()
                    .flatten()
                    .collect(),
                vec![archive, delete],
            ]);
        }

        let find = Entry::new("Find in thread")
            .icon(IconName::TextSearch)
            .run(on(owner, id, |this, _, window, cx| {
                this.open_thread_find(window, cx)
            }));
        let on_branch = chat.branch.clone().map(|branch| {
            Entry::new(format!("New thread on {branch}"))
                .icon(IconName::MessageSquarePlus)
                .run(on(owner, id, |this, id, window, cx| {
                    this.new_chat_on_branch(id, window, cx)
                }))
        });
        let auto = {
            let choice = |label: &'static str, follow: bool| {
                Entry::new(label).checked(follow != keep_active).run(on(
                    owner,
                    id,
                    move |this, id, _, cx| this.set_auto_settle(id, follow, cx),
                ))
            };
            Entry::new("Auto-settle behavior")
                .icon(IconName::Timer)
                .children(vec![
                    choice("Follow settings", true),
                    choice("Never", false),
                ])
        };
        // The way back leads a popped-out thread's menu.
        let (back, popout) = if chat.popped {
            (popout, None)
        } else {
            (None, popout)
        };
        let settings = chat.project.filter(|_| !scratch).map(|project| {
            let (owner, project) = (owner.clone(), Rc::new(project));
            Entry::new("Project settings")
                .icon(IconName::Settings)
                .run(move |window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.open_project_defaults(&project, window, cx)
                    });
                })
        });
        menus::groups(vec![
            [
                back,
                Some(find),
                popout,
                on_branch,
                Some(pin),
                Some(settle),
                Some(snooze),
            ]
            .into_iter()
            .flatten()
            .collect(),
            [Some(rename), Some(regenerate), mark_unread]
                .into_iter()
                .flatten()
                .chain(grouping)
                .chain([Some(move_to), turn, Some(auto)].into_iter().flatten())
                .collect(),
            [Some(link), Some(copy), settings, Some(more_row)]
                .into_iter()
                .flatten()
                .collect(),
            vec![archive, delete],
        ])
    }

    /// The title menu in the header and the menu of a sidebar row.
    pub(super) fn thread_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        flags: ThreadFlags,
        in_header: bool,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let entries = Self::thread_entries(owner, thread_id, flags, in_header, cx);
        menus::fill(menu, &entries, window, cx)
    }

    /// The rows of a chat that was not sent.
    fn draft_entries(
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        project: &Project,
        flags: ThreadFlags,
        cx: &App,
    ) -> Vec<Entry> {
        let chat = owner
            .upgrade()
            .map(|this| this.read(cx).chat_of(thread_id, cx));
        let (branch, path) = chat.map_or((None, None), |chat| (chat.branch, chat.path));
        let what: Vec<Entry> = [
            path.map(|path| Entry::new("Path").icon(IconName::Folder).run(copies(path))),
            branch.map(|branch| {
                Entry::new("Branch")
                    .icon(IconName::GitBranch)
                    .run(copies(branch))
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let copy = Entry::new("Copy")
            .icon(IconName::Copy)
            .disabled(what.is_empty())
            .children(what);
        let settings = (!flags.scratch).then(|| {
            let (owner, project) = (owner.clone(), project.clone());
            Entry::new("Project settings")
                .icon(IconName::Settings)
                .run(move |window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.open_project_defaults(&project, window, cx)
                    });
                })
        });
        let discard = Entry::new("Discard draft")
            .icon(IconName::Trash)
            .danger()
            .run(on(owner, thread_id, |this, id, window, cx| {
                this.discard_draft(id, window, cx)
            }));
        menus::groups(vec![
            [Some(copy), settings].into_iter().flatten().collect(),
            vec![discard],
        ])
    }

    pub(super) fn draft_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        project: &Project,
        flags: ThreadFlags,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let entries = Self::draft_entries(owner, thread_id, project, flags, cx);
        menus::fill(menu, &entries, window, cx)
    }

    /// A new chat in the folder, and so on the branch, of `from`.
    fn new_chat_on_branch(&mut self, from: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, from) = (self.engine.clone(), from.clone());
        cx.spawn_in(window, async move |this, cx| {
            let made = cx
                .background_spawn(
                    async move { engine.create_thread_beside(&from, super::UNTITLED) },
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match made {
                    Ok(thread) => this.open_thread(&thread.id, window, cx),
                    Err(error) => this.fail("Couldn't create the chat", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menus::outline;
    use gpui_kit::{
        AnyWindowHandle, Entity, TestAppContext, base::Root, component::WindowExt as _, px, size,
    };
    use perihelion_engine::{Engine, Isolation, SnoozePresetSetting};

    struct Fixture {
        owner: Entity<Workspace>,
        window: AnyWindowHandle,
        /// The first chat is on screen, the second is not.
        ids: [ThreadId; 2],
        _dirs: [tempfile::TempDir; 2],
    }

    fn fixture(cx: &mut TestAppContext) -> Fixture {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let ids = ["One", "Two"].map(|title| {
            engine
                .create_thread(&project.id, title, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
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
        let owner = owner.unwrap();
        let window: AnyWindowHandle = frame.into();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.settings.snooze_presets = vec![SnoozePresetSetting::After { minutes: 30 }];
                this.open_thread(&ids[0], window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        Fixture {
            owner,
            window,
            ids,
            _dirs: [data, folder],
        }
    }

    fn entries(
        cx: &mut TestAppContext,
        fixture: &Fixture,
        chat: usize,
        flags: ThreadFlags,
        in_header: bool,
    ) -> Vec<Entry> {
        cx.update(|app| {
            let owner = fixture.owner.downgrade();
            Workspace::thread_entries(&owner, &fixture.ids[chat], flags, in_header, app)
        })
    }

    /// The rows without the snooze times, whose names come from the settings.
    fn rows(entries: &[Entry]) -> Vec<String> {
        let mut rows = outline(entries);
        rows.retain(|row| {
            !row.starts_with("Snooze > ")
                || ["---", "Custom…", "Indefinitely"]
                    .iter()
                    .any(|kept| row.ends_with(kept))
        });
        rows
    }

    fn set_branch(cx: &mut TestAppContext, fixture: &Fixture, chat: usize) {
        let id = fixture.ids[chat].clone();
        cx.update(|app| {
            fixture.owner.update(app, |this, _| {
                let thread = this
                    .projects
                    .iter_mut()
                    .flat_map(|entry| &mut entry.threads)
                    .find(|thread| thread.id == id)
                    .unwrap();
                thread.branch = Some("topic".into());
            })
        });
    }

    #[gpui_kit::test]
    fn the_title_menu_has_t3_codes_rows_in_their_order(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        assert_eq!(
            rows(&entries(cx, &fixture, 0, ThreadFlags::default(), true)),
            [
                "Find in thread",
                "Pin thread",
                "Settle thread",
                "Snooze",
                "Snooze > ---",
                "Snooze > Custom…",
                "Snooze > Indefinitely",
                "---",
                "Rename thread",
                "Regenerate title",
                "Move to project…",
                "Auto-settle behavior",
                "Auto-settle behavior > Follow settings ✓",
                "Auto-settle behavior > Never",
                "---",
                "Copy link",
                "Copy other",
                "Copy other > Thread ID",
                "Copy other > ---",
                "Copy other > Path",
                "Project settings",
                "More",
                "More > Fork thread",
                "More > Open in split view",
                "More > Delegate subagent",
                "More > Compare agents",
                "More > Rich file preview",
                "More > Link pull request or issue…",
                "---",
                "Archive thread",
                "Delete",
            ]
        );
    }

    #[gpui_kit::test]
    fn the_title_menu_follows_the_chats_state(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        set_branch(cx, &fixture, 0);
        cx.update(|app| {
            fixture.owner.update(app, |this, _| {
                this.settings.thread_popout_windows = true;
            })
        });
        let flags = ThreadFlags {
            pinned: true,
            settled: true,
            keep_active: true,
            busy: true,
            ..ThreadFlags::default()
        };
        let all = rows(&entries(cx, &fixture, 0, flags, true));
        assert_eq!(
            all[..5],
            [
                "Find in thread",
                "Pop out into window",
                "New thread on topic",
                "Unpin thread",
                "Un-settle thread",
            ]
        );
        for row in [
            "Move to project… (off)",
            "Auto-settle behavior > Never ✓",
            "Copy other > ---",
            "Copy other > Branch",
            "Copy other > Path",
            "Archive thread (off)",
        ] {
            assert!(all.iter().any(|found| found == row), "{row}: {all:?}");
        }
        let flags = ThreadFlags {
            snoozed: true,
            scratch: true,
            regenerating: true,
            ..ThreadFlags::default()
        };
        let all = rows(&entries(cx, &fixture, 0, flags, true));
        for row in [
            "Wake thread",
            "Regenerating… (off)",
            "Turn into project",
            "More > Initialize Git",
        ] {
            assert!(all.iter().any(|found| found == row), "{row}: {all:?}");
        }
        assert!(!all.iter().any(|row| row == "Project settings"));
    }

    #[gpui_kit::test]
    fn a_sidebar_row_has_t3_codes_rows_in_their_order(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let asks = ThreadFlags {
            confirm_delete: true,
            ..ThreadFlags::default()
        };
        assert_eq!(
            rows(&entries(cx, &fixture, 1, asks, false)),
            [
                "Pin",
                "Snooze",
                "Snooze > ---",
                "Snooze > Custom…",
                "Snooze > Indefinitely",
                "Settle",
                "---",
                "Rename…",
                "Regenerate title",
                "Move to project…",
                "---",
                "Copy link",
                "Copy other",
                "Copy other > Thread ID",
                "Copy other > ---",
                "Copy other > Path",
                "More",
                "More > Fork thread",
                "More > Open in split view",
                "More > Link pull request or issue…",
                "---",
                "Archive",
                "Delete…",
            ]
        );
        let flags = ThreadFlags {
            pinned: true,
            settled: true,
            snoozed: true,
            busy: true,
            scratch: true,
            ..ThreadFlags::default()
        };
        cx.update(|app| {
            fixture.owner.update(app, |this, _| {
                this.unseen.insert(fixture.ids[1].clone());
            })
        });
        assert_eq!(
            rows(&entries(cx, &fixture, 1, flags, false))[..10],
            [
                "Unpin",
                "Wake",
                "Un-settle",
                "---",
                "Rename…",
                "Regenerate title",
                // Two rows to organize get a submenu.
                "Organize",
                "Organize > Move to project… (off)",
                "Organize > Turn into project (off)",
                "---",
            ]
        );
        let all = rows(&entries(cx, &fixture, 1, flags, false));
        assert!(
            all.iter().any(|row| row == "More > Mark as read"),
            "{all:?}"
        );
    }

    #[gpui_kit::test]
    fn only_the_open_chats_menu_names_the_keys(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let detail = |entries: &[Entry], label: &str| {
            entries
                .iter()
                .find(|entry| entry.label.as_ref() == label)
                .and_then(|entry| entry.detail.clone())
        };
        let open = entries(cx, &fixture, 0, ThreadFlags::default(), false);
        assert!(detail(&open, "Settle").is_some());
        let other = entries(cx, &fixture, 1, ThreadFlags::default(), false);
        assert!(detail(&other, "Settle").is_none());
        cx.update(|app| {
            let engine = fixture.owner.read(app).engine.clone();
            let item = keybindings::item_for("thread.settle").unwrap();
            let edit = crate::keybindings_file::Edit::Unassign { old: None };
            crate::keybindings_file::change(&engine, item, edit, app).unwrap();
        });
        let open = entries(cx, &fixture, 0, ThreadFlags::default(), false);
        assert!(detail(&open, "Settle").is_none(), "the user unassigned it");
    }

    #[gpui_kit::test]
    fn a_draft_offers_what_to_copy_its_project_and_discarding(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let draft = |cx: &mut TestAppContext, flags| {
            cx.update(|app| {
                let project = fixture.owner.read(app).projects[0].project.clone();
                let owner = fixture.owner.downgrade();
                rows(&Workspace::draft_entries(
                    &owner,
                    &fixture.ids[1],
                    &project,
                    flags,
                    app,
                ))
            })
        };
        assert_eq!(
            draft(cx, ThreadFlags::default()),
            [
                "Copy",
                "Copy > Path",
                "Project settings",
                "---",
                "Discard draft",
            ]
        );
        set_branch(cx, &fixture, 1);
        let scratch = ThreadFlags {
            scratch: true,
            ..ThreadFlags::default()
        };
        assert_eq!(
            draft(cx, scratch),
            [
                "Copy",
                "Copy > Path",
                "Copy > Branch",
                "---",
                "Discard draft",
            ]
        );
    }

    /// Chooses a row of the title menu or of its "More".
    fn choose(cx: &mut TestAppContext, fixture: &Fixture, chat: usize, label: &str) {
        let flags = ThreadFlags::default();
        let all = entries(cx, fixture, chat, flags, chat == 0);
        let more = all.iter().find(|entry| entry.label.as_ref() == "More");
        let run = all
            .iter()
            .chain(more.into_iter().flat_map(|more| &more.children))
            .find(|entry| entry.label.as_ref() == label)
            .and_then(|entry| entry.run.clone())
            .unwrap_or_else(|| panic!("no row {label}"));
        cx.update_window(fixture.window, |_, window, app| run(window, app))
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_new_thread_on_a_branch_also_starts_without_a_worktree(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        set_branch(cx, &fixture, 0);
        choose(cx, &fixture, 0, "New thread on topic");
        cx.run_until_parked();
        let open = cx.update(|app| {
            let open = fixture.owner.read(app).open.as_ref();
            open.map(|open| open.thread.id.clone())
        });
        assert!(open.is_some_and(|open| !fixture.ids.contains(&open)));
    }

    #[gpui_kit::test]
    fn the_rows_under_more_still_act(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let owner = fixture.owner.clone();

        choose(cx, &fixture, 0, "Delegate subagent");
        assert!(cx.update(|app| owner.read(app).delegate_bar_open));
        choose(cx, &fixture, 0, "Compare agents");
        assert!(cx.update(|app| owner.read(app).compare_bar_open));
        choose(cx, &fixture, 0, "Close compare agents");
        assert!(!cx.update(|app| owner.read(app).compare_bar_open));

        choose(cx, &fixture, 1, "Open in split view");
        assert!(cx.update(|app| owner.read(app).split.is_some()));

        cx.update(|app| {
            owner.update(app, |this, _| this.unseen.insert(fixture.ids[1].clone()));
        });
        choose(cx, &fixture, 1, "Mark as read");
        assert!(!cx.update(|app| owner.read(app).unseen.contains(&fixture.ids[1])));

        choose(cx, &fixture, 0, "Rich file preview");
        assert!(cx.did_prompt_for_paths());

        choose(cx, &fixture, 0, "Link pull request or issue…");
        cx.update_window(fixture.window, |_, window, app| {
            assert!(window.has_active_dialog(app));
            window.close_dialog(app);
        })
        .unwrap();

        // Neither chat has a message, so forking says why it cannot.
        choose(cx, &fixture, 0, "Fork thread");
        let notice = cx.update(|app| owner.read(app).notice.clone());
        assert!(notice.is_some_and(|notice| notice.contains("forked")));
    }
}
