//! The menu of the chats picked in the sidebar, row by row as T3 Code's
//! `handleMultiSelectContextMenu`, and what its rows do. Each chat is treated as its
//! own menu would treat it. Thread groups come with their own rows, between
//! "Regenerate titles" and "Delete".

use gpui_kit::{
    App, AppContext as _, Context, WeakEntity, Window,
    component::{button::ButtonVariant, menu::PopupMenu},
};
use perihelion_core::{ThreadId, now_ms};

use super::Workspace;
use super::sidebar::{CommitsNote, ThreadFlags, local_only_note};
use crate::menus::{self, Entry};

/// What a row does with the chats that were picked when the menu opened.
fn on(
    owner: &WeakEntity<Workspace>,
    ids: Vec<ThreadId>,
    act: impl Fn(&mut Workspace, &[ThreadId], &mut Window, &mut Context<Workspace>) + 'static,
) -> impl Fn(&mut Window, &mut App) + 'static {
    let owner = owner.clone();
    move |window, cx| {
        let _ = owner.update(cx, |this, cx| act(this, &ids, window, cx));
    }
}

impl Workspace {
    /// The menu of a sidebar row: for all the picked chats on one of them, else
    /// for that chat alone, which lets the others go.
    pub(super) fn row_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        id: &ThreadId,
        flags: ThreadFlags,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let picked = owner.update(cx, |this, cx| {
            if this.selection.contains(id) {
                return Some(this.selection_entries(&cx.weak_entity()));
            }
            if !this.selection.is_empty() {
                this.selection.clear();
                cx.notify();
            }
            None
        });
        match picked.ok().flatten() {
            Some(entries) => menus::fill(menu, &entries, window, cx),
            None => Self::thread_menu(menu, owner, id, flags, false, window, cx),
        }
    }

    /// The picked chats, those on screen first and in their order.
    fn picked(&self) -> Vec<ThreadId> {
        let mut ids = self.selectable();
        ids.retain(|id| self.selection.contains(id));
        let hidden: Vec<_> = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .map(|thread| thread.id.clone())
            .filter(|id| self.selection.contains(id) && !ids.contains(id))
            .collect();
        ids.extend(hidden);
        ids
    }

    fn selection_entries(&self, owner: &WeakEntity<Self>) -> Vec<Entry> {
        let ids = self.picked();
        let chats: Vec<_> = ids
            .iter()
            .filter_map(|id| Some((id, self.thread_flags(self.listed(id)?))))
            .collect();
        let those = |wanted: &dyn Fn(&ThreadId, ThreadFlags) -> bool| -> Vec<ThreadId> {
            chats
                .iter()
                .filter(|(id, flags)| wanted(id, *flags))
                .map(|(id, _)| (*id).clone())
                .collect()
        };
        let pinned = those(&|_, flags| flags.pinned);
        let unsettled = those(&|_, flags| !flags.settled);
        let read = those(&|id, _| self.unread(id) == Some(false));
        let titled = those(&|_, flags| !flags.regenerating);
        let count = ids.len();

        let unpin = (!pinned.is_empty()).then(|| {
            Entry::new(format!("Unpin ({})", pinned.len())).run(on(
                owner,
                pinned,
                |this, ids, window, cx| this.unpin_picked(ids, window, cx),
            ))
        });
        let snooze = chats.iter().all(|(_, flags)| !flags.approval).then(|| {
            let mut rows = Self::snooze_entries(owner, &ids, &self.settings, now_ms());
            // T3 Code offers its presets and a time of one's own for several.
            rows.retain(|row| row.label.as_ref() != "Indefinitely");
            Entry::new(format!("Snooze ({count})")).children(rows)
        });
        let settle = Entry::new(format!("Settle ({})", unsettled.len()))
            .disabled(unsettled.is_empty())
            .run(on(owner, unsettled, |this, ids, _, cx| {
                this.settle_picked(ids, cx)
            }));
        let mark_unread = (!read.is_empty()).then(|| {
            Entry::new(format!("Mark unread ({})", read.len())).run(on(
                owner,
                read,
                |this, ids, _, cx| {
                    this.selection.clear();
                    for id in ids {
                        if this.unread(id) == Some(false) {
                            this.toggle_read(id, cx);
                        }
                    }
                    cx.notify();
                },
            ))
        });
        let regenerate = if titled.is_empty() {
            Entry::new(format!("Regenerating… ({count})")).disabled(true)
        } else {
            Entry::new(format!("Regenerate titles ({})", titled.len())).run(on(
                owner,
                titled,
                |this, ids, _, cx| {
                    this.selection.clear();
                    this.regenerate_titles(ids.to_vec(), cx);
                    cx.notify();
                },
            ))
        };
        let grouping = self.group_entries(owner, &ids);
        let delete = {
            let owner_ = owner.clone();
            Entry::new(format!("Delete ({count})"))
                .danger()
                .run(move |window, cx| Self::ask_delete_picked(&owner_, ids.clone(), window, cx))
        };
        menus::groups(vec![
            [unpin, snooze, Some(settle), mark_unread]
                .into_iter()
                .flatten()
                .collect(),
            vec![regenerate],
            grouping,
            vec![delete],
        ])
    }

    /// Asks once when there are several and unpinning is asked about.
    pub(super) fn unpin_picked(
        &mut self,
        ids: &[ThreadId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection.clear();
        cx.notify();
        if let [one] = ids {
            return self.request_toggle_pin(one, window, cx);
        }
        if !self.settings.confirm_unpin {
            return self.unpin_all(ids, cx);
        }
        let (owner, ids) = (cx.weak_entity(), ids.to_vec());
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, ids) = (owner.clone(), ids.clone());
            alert
                .title(format!("Unpin {} threads?", ids.len()))
                .description("This will move these threads out of your pinned section.")
                .ok_text("Unpin")
                .confirm()
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.unpin_all(&ids, cx));
                    true
                })
        });
    }

    fn unpin_all(&mut self, ids: &[ThreadId], cx: &mut Context<Self>) {
        for id in ids {
            // One may have been unpinned while the question stood.
            if self
                .settings
                .pinned_threads
                .iter()
                .any(|pin| pin == id.as_str())
            {
                self.toggle_pin(id, cx);
            }
        }
    }

    pub(super) fn settle_picked(&mut self, ids: &[ThreadId], cx: &mut Context<Self>) {
        self.selection.clear();
        let (busy, free): (Vec<_>, Vec<_>) = ids
            .iter()
            .filter_map(|id| Some((id, self.thread_flags(self.listed(id)?))))
            .filter(|(_, flags)| !flags.settled)
            .partition(|(_, flags)| flags.busy);
        let free: Vec<_> = free.into_iter().map(|(id, _)| id.clone()).collect();
        self.settle_all(&free, true, cx);
        if !busy.is_empty() {
            let what = match busy.len() {
                1 => "Failed to settle thread".to_owned(),
                count => format!("Failed to settle {count} threads"),
            };
            self.fail(
                &what,
                "A thread that works or waits for you can't be settled.",
            );
        }
    }

    /// The question one chat asks, once for all of them.
    fn ask_delete_picked(
        owner: &WeakEntity<Self>,
        ids: Vec<ThreadId>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(this) = owner.upgrade() else { return };
        let this = this.read(cx);
        let confirm = this.settings.confirm_delete;
        if let [one] = &ids[..] {
            return Self::ask_remove(owner, one.clone(), true, confirm, window, cx);
        }
        let worktrees: Vec<_> = ids
            .iter()
            .filter_map(|id| this.listed(id))
            .filter(|thread| thread.worktree_path.is_some())
            .map(|thread| (thread.id.clone(), thread.title.clone()))
            .collect();
        let (engine, owner) = (this.engine.clone(), owner.clone());
        // What a delete would leave behind is asked of git first, off the UI thread.
        let notes = cx.background_spawn(async move {
            worktrees
                .into_iter()
                .filter_map(|(id, title)| Some((title, local_only_note(&engine, &id)?)))
                .collect::<Vec<(String, CommitsNote)>>()
        });
        window
            .spawn(cx, async move |cx| {
                let notes = notes.await;
                let _ = cx.update(|window, cx| {
                    let only_there = notes.iter().any(|(_, note)| note.only_there);
                    if !confirm && !only_there {
                        let _ = owner.update(cx, |this, cx| this.delete_all(&ids, window, cx));
                        return;
                    }
                    let mut description = "This permanently clears conversation history for \
                        these threads. A clean worktree is removed; one with uncommitted or \
                        unfinished work stays on disk."
                        .to_owned();
                    for (title, note) in &notes {
                        description.push_str(&format!(" {title}: {}", note.text));
                    }
                    crate::dialogs::alert(window, cx, move |alert, _, _| {
                        let (owner, ids) = (owner.clone(), ids.clone());
                        alert
                            .title(format!("Delete {} threads?", ids.len()))
                            .description(description.clone())
                            .ok_text("Delete")
                            .ok_variant(ButtonVariant::Danger)
                            .confirm()
                            .on_ok(move |_, window, cx| {
                                let _ =
                                    owner.update(cx, |this, cx| this.delete_all(&ids, window, cx));
                                true
                            })
                    });
                });
            })
            .detach();
    }

    /// Deletes one after another, so that the last of those that share a
    /// worktree takes it along.
    // shortcut: the list is read anew after each; a batch delete in the engine if
    // deleting hundreds at once gets slow.
    fn delete_all(&mut self, ids: &[ThreadId], window: &mut Window, cx: &mut Context<Self>) {
        // The open chat last, so that the one gone on to is not about to go.
        let ids = self.open_last(ids).concat();
        cx.spawn_in(window, async move |this, cx| {
            let (mut failed, mut said) = (None, Vec::new());
            for id in ids {
                let Ok(step) = this.update_in(cx, |this, window, cx| {
                    // Gone meanwhile: there is nothing to delete.
                    let there = this.listed(&id).is_some();
                    there.then(|| this.start_removal(id.clone(), true, window, cx))
                }) else {
                    return;
                };
                match step {
                    Some(Ok(removal)) => match removal.await {
                        Ok(note) => said.extend(note),
                        Err(error) => {
                            // Another delete of the same chats can have been first.
                            let gone = this.read_with(cx, |this, _| {
                                matches!(this.engine.store().get_thread(&id), Ok(None))
                            });
                            if !gone.unwrap_or(true) {
                                failed.get_or_insert(error);
                            }
                        }
                    },
                    Some(Err(Some(refused))) => {
                        failed.get_or_insert(refused.to_string());
                    }
                    Some(Err(None)) | None => {}
                }
            }
            let _ = this.update(cx, |this, cx| {
                match failed {
                    Some(error) => {
                        let all: Vec<_> = [error].into_iter().chain(said).collect();
                        this.fail("Failed to delete threads", all.join(" "));
                    }
                    None if !said.is_empty() => this.notice = Some(said.join(" ").into()),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use crate::menus::outline;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, Entity, SharedString, TestAppContext};
    use perihelion_core::ThreadStatus;
    use perihelion_engine::SidebarList;

    fn pick(cx: &mut TestAppContext, owner: &Entity<Workspace>, ids: &[ThreadId]) {
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.selection.clear();
                for id in ids {
                    view.selection.pick(id);
                }
                cx.notify();
            })
        });
    }

    fn entries(cx: &mut TestAppContext, owner: &Entity<Workspace>) -> Vec<Entry> {
        cx.update(|app| owner.update(app, |view, cx| view.selection_entries(&cx.weak_entity())))
    }

    /// Presses the row of the menu whose label starts with `label`.
    fn press(cx: &mut TestAppContext, window: AnyWindowHandle, rows: &[Entry], label: &str) {
        let run = rows
            .iter()
            .find(|row| row.label.starts_with(label))
            .and_then(|row| row.run.clone())
            .unwrap();
        cx.update_window(window, |_, window, app| run(window, app))
            .unwrap();
        cx.run_until_parked();
    }

    fn answer(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("ok", app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn listed(cx: &mut TestAppContext, owner: &Entity<Workspace>) -> Vec<ThreadId> {
        owner.read_with(cx, |view, _| view.visible_threads())
    }

    #[gpui_kit::test]
    fn the_rows_count_what_each_would_change(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three", "Four"]);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.toggle_pin(&ids[1], cx);
                view.settle_thread(&ids[2], true, cx);
            })
        });
        pick(cx, &owner, &ids[1..]);
        let rows = entries(cx, &owner);
        assert_eq!(
            outline(&rows)
                .into_iter()
                .filter(|row| !row.starts_with("Snooze (3) >"))
                .collect::<Vec<_>>(),
            [
                "Unpin (1)",
                "Snooze (3)",
                "Settle (2)",
                "---",
                "Regenerate titles (3)",
                "---",
                "Delete (3)",
            ]
        );
        let snooze = outline(&rows);
        // With Thread groups on, its rows stand before "Delete".
        cx.update(|app| owner.update(app, |view, _| view.settings.thread_groups_enabled = true));
        let grouping = outline(&entries(cx, &owner));
        let at = grouping.iter().position(|row| row == "Add to group…");
        assert_eq!(at.map(|at| grouping[at + 2].as_str()), Some("Delete (3)"));
        assert!(snooze.contains(&"Snooze (3) > Custom…".to_owned()));
        assert!(!snooze.iter().any(|row| row.ends_with("Indefinitely")));
        // A chat that waits for approval holds the whole selection back from Snooze.
        cx.update_window(window, |_, _, app| {
            owner.update(app, |view, _| {
                let mut thread = view.engine.store().get_thread(&ids[3]).unwrap().unwrap();
                thread.status = ThreadStatus::NeedsApproval;
                view.engine.store().update_thread(&thread).unwrap();
                view.reload_projects();
            })
        })
        .unwrap();
        let rows = outline(&entries(cx, &owner));
        assert!(!rows.iter().any(|row| row.starts_with("Snooze")));
    }

    #[gpui_kit::test]
    fn settling_several_takes_one_undo_and_says_which_would_not(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three", "Four"]);
        let settled = |cx: &mut TestAppContext| {
            owner.read_with(cx, |view, _| {
                ids.iter()
                    .filter(|id| view.list_of(id) == Some(SidebarList::Settled))
                    .count()
            })
        };
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.toggle_pin(&ids[0], cx);
                view.toggle_pin(&ids[1], cx);
                let mut thread = view.engine.store().get_thread(&ids[3]).unwrap().unwrap();
                thread.status = ThreadStatus::Running;
                view.engine.store().update_thread(&thread).unwrap();
                view.reload_projects();
                view.undo.forget(&ids[0]);
                view.undo.forget(&ids[1]);
            })
        });
        pick(cx, &owner, &ids);
        let rows = entries(cx, &owner);
        press(cx, window, &rows, "Settle");
        assert_eq!(settled(cx), 3);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                assert!(view.selection.is_empty());
                view.undo_last(window, cx);
                assert_eq!(
                    view.settings.pinned_threads,
                    [ids[0].to_string(), ids[1].to_string()]
                );
                assert!(view.settings.settle_marks.is_empty());
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn snoozing_several_takes_one_undo(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        pick(cx, &owner, &ids[..2]);
        let rows = entries(cx, &owner);
        let snooze = rows
            .iter()
            .find(|row| row.label.starts_with("Snooze"))
            .unwrap();
        press(cx, window, &snooze.children, "");
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                assert_eq!(view.settings.snoozed_threads.len(), 2);
                assert!(view.selection.is_empty());
                view.undo_last(window, cx);
                assert!(view.settings.snoozed_threads.is_empty());
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn several_are_deleted_after_one_question_and_no_other(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        cx.update(|app| {
            owner.update(app, |view, _| view.settings.confirm_delete = true);
        });
        pick(cx, &owner, &ids[..2]);
        let rows = entries(cx, &owner);
        press(cx, window, &rows, "Delete");
        assert_eq!(listed(cx, &owner).len(), 3);
        // Picked after the menu opened, so it stays.
        pick(cx, &owner, &ids);
        answer(cx, window);
        assert_eq!(listed(cx, &owner), [ids[2].clone()]);
        owner.read_with(cx, |view, _| assert!(view.selection.len() <= 1));
        cx.update_window(window, |_, window, app| {
            assert!(!window.has_active_dialog(app));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_chat_at_work_stays_when_the_others_are_deleted(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        cx.update(|app| {
            owner.update(app, |view, _| {
                view.settings.confirm_delete = false;
                view.preparing.insert(ids[1].clone());
            });
        });
        pick(cx, &owner, &ids);
        let rows = entries(cx, &owner);
        press(cx, window, &rows, "Delete");
        assert_eq!(listed(cx, &owner), [ids[1].clone()]);
        // What could not go stays picked, as in T3 Code.
        owner.read_with(cx, |view, _| assert_eq!(view.selection.len(), 1));
    }

    #[gpui_kit::test]
    fn unpinning_several_asks_once(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.toggle_pin(&ids[0], cx);
                view.toggle_pin(&ids[1], cx);
                // After the pins: a change reads the saved settings anew.
                view.settings.confirm_unpin = true;
            })
        });
        pick(cx, &owner, &ids);
        let rows = entries(cx, &owner);
        press(cx, window, &rows, "Unpin");
        answer(cx, window);
        owner.read_with(cx, |view, _| {
            assert!(view.settings.pinned_threads.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_right_click_on_another_row_lets_the_selection_go(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        let right_click = |cx: &mut TestAppContext, id: &ThreadId| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let row = SharedString::from(format!("thread-{id}"));
                let at = window.find(row).bounds().center();
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                        position: at,
                        button: gpui_kit::MouseButton::Right,
                        click_count: 1,
                        ..Default::default()
                    }),
                    app,
                );
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        pick(cx, &owner, &ids[..2]);
        right_click(cx, &ids[0]);
        owner.read_with(cx, |view, _| assert_eq!(view.selection.len(), 2));
        cx.update_window(window, |_, window, app| window.press("escape", app))
            .unwrap();
        cx.run_until_parked();
        // Escape closed the menu only.
        owner.read_with(cx, |view, _| assert_eq!(view.selection.len(), 2));
        right_click(cx, &ids[2]);
        owner.read_with(cx, |view, _| assert!(view.selection.is_empty()));
    }
}
