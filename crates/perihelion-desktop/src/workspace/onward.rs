//! Where the window goes when the chat on screen leaves the list or is gone,
//! as in T3 Code: on to the next chat, or to a new one.

use super::*;

/// What follows the chat on screen.
#[derive(Debug, PartialEq)]
pub(super) enum Onward {
    Chat(ThreadId),
    /// A new chat of the same project.
    NewIn(ProjectId),
}

/// Makes a new chat.
pub(super) type Asked = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// A new chat that is being made though the user did not ask for one.
pub(super) struct StandIn {
    pub(super) project: ProjectId,
    /// The chat it follows was settled or snoozed; without one, the chat on
    /// screen is gone or there is none yet.
    put_away: Option<ThreadId>,
}

impl Workspace {
    /// What follows the chat `id`, if that is the one on screen. Ask before it
    /// is settled or snoozed, which moves its row. `wrap` starts again at the
    /// top after the last row.
    pub(super) fn onward(&self, id: &ThreadId, wrap: bool) -> Option<Onward> {
        let open = self.open.as_ref().filter(|open| open.thread.id == *id)?;
        if self.panel != Panel::Chat {
            return None;
        }
        let shown = self.visible_threads();
        let (before, after) = match shown.iter().position(|row| row == id) {
            Some(ix) => (&shown[..ix], &shown[ix + 1..]),
            None => Default::default(),
        };
        let next = after
            .iter()
            .chain(wrap.then_some(before).into_iter().flatten())
            .find(|row| self.is_active(row));
        Some(match next {
            Some(next) => Onward::Chat(next.clone()),
            None => Onward::NewIn(open.project.id.clone()),
        })
    }

    /// Goes there once this update is over.
    pub(super) fn go_onward(&self, onward: Onward, cx: &mut Context<Self>) {
        let (this, window) = (cx.weak_entity(), self.window_handle);
        let left = self.open.as_ref().map(|open| open.thread.id.clone());
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| match onward {
                    Onward::Chat(next) => this.open_thread(&next, window, cx),
                    Onward::NewIn(project) => this.stand_in(project, left, window, cx),
                })
            });
        });
    }

    /// Opens a new chat of `project` that the user did not ask for.
    fn stand_in(
        &mut self,
        project: ProjectId,
        put_away: Option<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.creating {
            self.new_thread(&project, window, cx);
        } else if self.stand_in.is_none() {
            // The user asked for the one that is being made.
            return;
        }
        self.stand_in = self.creating.then_some(StandIn { project, put_away });
    }

    /// Shows the chat made for `stand_in`, unless the user did something else
    /// meanwhile or another chat went after it.
    pub(super) fn show_stand_in(
        &mut self,
        made: &Thread,
        stand_in: StandIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_wanted(&stand_in) {
            // It waits as the next new chat, with the words meant for it.
            if let Some(from) = self.moving_draft.take()
                && self.listed(&from).is_none()
            {
                self.hand_draft_on(&from, &made.id, window, cx);
            }
            self.show_chat_modes();
        } else if stand_in.project != made.project_id {
            self.behind_page(|this| this.stand_in(stand_in.project, stand_in.put_away, window, cx));
            if !self.creating {
                self.land_moving_draft(window, cx);
            }
        } else {
            self.behind_page(|this| this.open_thread(&made.id, window, cx));
            self.fall_back(window, cx);
            self.land_moving_draft(window, cx);
        }
    }

    /// Whether the chat made for `why` is still wanted: what the user opened
    /// or brought back meanwhile stays.
    fn is_wanted(&self, stand_in: &StandIn) -> bool {
        let shown = self.open.as_ref();
        shown
            .and_then(|open| self.listed(&open.thread.id))
            .is_none_or(|thread| {
                stand_in.put_away.as_ref() == Some(&thread.id) && self.is_put_away(thread)
            })
    }

    /// Lets `open` change the chat on screen while another page in front stays.
    pub(super) fn behind_page(&mut self, open: impl FnOnce(&mut Self)) {
        if self.panel == Panel::Chat {
            return open(self);
        }
        let (page, pulls) = (self.panel, self.pr_view.take());
        open(self);
        (self.panel, self.pr_view) = (page, pulls);
    }

    /// The newest chat at work, of one project or of all, not one that
    /// another chat started.
    fn newest_active(&self, project: Option<&ProjectId>) -> Option<ThreadId> {
        self.projects
            .iter()
            .filter(|entry| project.is_none_or(|id| entry.project.id == *id))
            .flat_map(|entry| &entry.threads)
            .filter(|thread| thread.parent_thread_id.is_none() && self.is_active(&thread.id))
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| thread.id.clone())
    }

    /// Whether the chat is listed and neither settled, snoozed nor unsent.
    fn is_active(&self, id: &ThreadId) -> bool {
        self.listed(id)
            .is_some_and(|thread| !self.is_put_away(thread) && !self.is_unsent(thread))
    }

    fn is_put_away(&self, thread: &Thread) -> bool {
        let flags = self.thread_flags(thread);
        flags.settled || flags.snoozed
    }

    /// Whether the chat on screen can serve as a new one: nothing was sent in
    /// it, and it was not put away.
    pub(super) fn open_is_new(&self, open: &OpenThread) -> bool {
        open.items.is_empty()
            && open.running.is_none()
            && self.draft_beside(&open.thread.id).is_none()
            && self
                .listed(&open.thread.id)
                .is_some_and(|thread| self.is_unsent(thread) || !self.is_put_away(thread))
    }

    /// The chat as the sidebar knows it; `None` once archived or deleted.
    pub(super) fn listed(&self, id: &ThreadId) -> Option<&Thread> {
        self.projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == *id)
    }

    /// Leaves the chat on screen, which was archived or deleted.
    pub(super) fn leave_removed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (id, project) = (open.thread.id.clone(), open.project.id.clone());
        if self.panel != Panel::Chat {
            return self.open_behind_page(window, cx);
        }
        if matches!(self.engine.store().get_thread(&id), Ok(Some(_))) {
            // Archived: it stays on screen until the new one is made. What is
            // typed until then goes with it, unless the old one has a draft.
            self.save_chat_pick();
            self.stand_in(project, None, window, cx);
            if self.creating && self.current_draft(cx).is_empty() {
                // With the words from a chat that was archived just before.
                if let Some(from) = self.moving_draft.take().filter(|from| *from != id) {
                    self.hand_draft_on(&from, &id, window, cx);
                }
                self.moving_draft = Some(id);
            }
            return;
        }
        match self.newest_active(Some(&project)) {
            Some(next) => self.open_thread(&next, window, cx),
            None => {
                self.close_last_chat(window, cx);
                self.go_home(window, cx);
            }
        }
    }

    /// Replaces the chat behind the page in front, which stays. What is
    /// queued in the next one waits until it is seen.
    pub(super) fn open_behind_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.newest_active(None);
        self.behind_page(|this| match next {
            Some(next) => this.open_thread_inner(&next, false, window, cx),
            None => {
                this.close_last_chat(window, cx);
                this.go_home(window, cx);
            }
        });
    }

    /// Shows the newest chat when a new one could not be made and the one on
    /// screen is gone.
    pub(super) fn fall_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.open.as_ref().map(|open| &open.thread.id);
        if shown.is_some_and(|id| self.listed(id).is_some()) {
            return;
        }
        let next = self.newest_active(None).or_else(|| self.latest_thread_id());
        self.behind_page(|this| match next {
            Some(next) => this.open_thread_inner(&next, false, window, cx),
            None => this.close_last_chat(window, cx),
        });
    }

    /// Opens a new chat in the project used last. Without a project the
    /// window asks for one.
    pub(super) fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.home_project() {
            self.stand_in(project, None, window, cx);
        }
    }

    /// The project of the newest message, else the one added last.
    pub(super) fn home_project(&self) -> Option<ProjectId> {
        let used = |entry: &ProjectEntry| {
            let sent = entry
                .threads
                .iter()
                .filter(|thread| !self.is_unsent(thread));
            sent.map(|thread| thread.updated_at)
                .max()
                .unwrap_or(entry.project.created_at)
        };
        self.projects
            .iter()
            .filter(|entry| !entry.scratch && !entry.meta.archived)
            .max_by_key(|entry| used(entry))
            .map(|entry| entry.project.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, size};
    use perihelion_engine::SidebarList;

    /// Lets `act` change the window and returns the title then on screen.
    fn after(
        cx: &mut TestAppContext,
        (owner, window): (&Entity<Workspace>, AnyWindowHandle),
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) -> String {
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| act(view, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |view, _| {
            view.open.as_ref().unwrap().thread.title.clone()
        })
    }

    #[gpui_kit::test]
    fn a_chat_put_away_makes_room_for_the_next(cx: &mut TestAppContext) {
        let titles = ["One", "Two", "Three", "Four"];
        let (owner, window, ids, _dirs) = window_with_chats(cx, &titles);
        let at = (&owner, window);
        // Not the one on screen, or not with the chat in front.
        assert_eq!(
            after(cx, at, |view, _, cx| view.settle_thread(&ids[1], true, cx)),
            "One"
        );
        let on_board = after(cx, at, |view, _, cx| {
            view.settle_thread(&ids[1], false, cx);
            view.panel = Panel::Board;
            view.settle_thread(&ids[0], true, cx);
        });
        assert_eq!(on_board, "One");
        after(cx, at, |view, _, cx| {
            view.settle_thread(&ids[0], false, cx);
            view.panel = Panel::Chat;
        });

        assert_eq!(
            after(cx, at, |view, _, cx| view.settle_thread(&ids[0], true, cx)),
            "Two"
        );
        // After the last one it starts again at the top, past those put away.
        let wrapped = after(cx, at, |view, window, cx| {
            view.open_thread(&ids[3], window, cx);
            view.snooze_thread(&ids[3], None, cx);
        });
        assert_eq!(wrapped, "Two");
        let dragged = after(cx, at, |view, _, cx| {
            view.move_thread(&ids[1], SidebarList::Settled, &[], cx)
        });
        assert_eq!(dragged, "Three");
        // Undo gives the row back and leaves the window where it is.
        let undone = after(cx, at, |view, window, cx| {
            view.undo_last(window, cx);
            for ix in [0, 1, 3] {
                view.settle_thread(&ids[ix], true, cx);
            }
        });
        assert_eq!(undone, "Three");
        after(cx, at, |view, _, cx| view.snooze_thread(&ids[2], None, cx));
        owner.read_with(cx, |view, _| {
            let open = view.open.as_ref().unwrap();
            assert!(view.is_unsent(&open.thread), "a new chat when none is left");
        });
    }

    #[gpui_kit::test]
    fn a_removed_chat_leaves_a_new_one_or_the_newest(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        let at = (&owner, window);
        let archived = after(cx, at, |view, window, cx| {
            view.remove_thread(ids[0].clone(), false, window, cx)
        });
        assert_eq!(archived, UNTITLED);
        assert_eq!(
            after(cx, at, |view, window, cx| view.undo_last(window, cx)),
            "One"
        );
        // Two is settled, so Three is the newest one at work.
        let deleted = after(cx, at, |view, window, cx| {
            view.settle_thread(&ids[1], true, cx);
            view.remove_thread(ids[0].clone(), true, window, cx);
        });
        assert_eq!(deleted, "Three");
        // Another page stays in front.
        let behind = after(cx, at, |view, window, cx| {
            view.panel = Panel::Board;
            view.remove_thread(ids[2].clone(), true, window, cx);
        });
        assert_ne!(behind, "Three");
        let last = after(cx, at, |view, window, cx| {
            assert!(view.panel == Panel::Board);
            view.open_thread(&ids[1], window, cx);
            view.remove_thread(ids[1].clone(), true, window, cx);
        });
        assert_eq!(last, UNTITLED);
    }

    #[gpui_kit::test]
    fn what_happens_while_the_new_chat_is_made_wins(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        // `act` runs between the archive and the new chat.
        let archive =
            |cx: &mut TestAppContext,
             act: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
                after(cx, at, |view, window, cx| {
                    // No blank chat is left that would be used again.
                    for blank in view.unsent.clone() {
                        view.engine.delete_thread(&blank, false).unwrap();
                    }
                    let id = view.open.as_ref().unwrap().thread.id.clone();
                    view.engine.archive_thread(&id, false).unwrap();
                    view.thread_removed(&id, window, cx);
                    assert!(view.creating);
                    act(view, window, cx);
                })
            };
        // Enter sends nothing to the archived chat; the words go to the new one.
        let title = archive(cx, |view, window, cx| {
            let composer = view.composer.clone();
            composer.update(cx, |state, cx| state.set_value("Next", window, cx));
            assert!(!view.send(window, cx));
        });
        assert_eq!(title, UNTITLED);
        owner.read_with(cx, |view, cx| {
            assert_eq!(view.composer.read(cx).value(), "Next");
            assert!(view.listed(&ids[0]).is_none(), "it stays archived");
        });
        // A chat the user opens stays, and so does one that is brought back.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.engine.unarchive_thread(&ids[0]).unwrap();
                view.reload_projects();
                view.open_thread(&ids[0], window, cx);
            })
        })
        .unwrap();
        let title = archive(cx, |view, window, cx| {
            let two = view.newest_active(None).unwrap();
            let composer = view.composer.clone();
            composer.update(cx, |state, cx| {
                state.set_value("For the new one", window, cx)
            });
            view.open_thread(&two, window, cx);
        });
        assert_eq!(title, "Two");
        owner.read_with(cx, |view, _| {
            let mut drafts = view.drafts.iter();
            let (id, _) = drafts.find(|(_, d)| d.text == "For the new one").unwrap();
            assert!(view.is_unsent(view.listed(id).unwrap()));
        });
        let title = archive(cx, |view, window, cx| {
            let id = view.open.as_ref().unwrap().thread.id.clone();
            view.engine.unarchive_thread(&id).unwrap();
            view.reload_projects();
            view.open_thread(&id, window, cx);
        });
        assert_eq!(title, "Two");
        // One the user asks for meanwhile comes to the front.
        let title = archive(cx, |view, window, cx| {
            view.panel = Panel::Board;
            let project = view.open.as_ref().unwrap().project.id.clone();
            view.create_chat("", move |_| Ok(project), window, cx);
        });
        assert_eq!(title, UNTITLED);
        owner.read_with(cx, |view, _| assert!(view.panel == Panel::Chat));
    }

    #[gpui_kit::test]
    fn nothing_is_sent_to_a_chat_that_was_archived(cx: &mut TestAppContext) {
        for asked_first in [false, true] {
            let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
            let at = (&owner, window);
            let title = after(cx, at, |view, window, cx| {
                for blank in view.unsent.clone() {
                    view.engine.delete_thread(&blank, false).unwrap();
                }
                view.reload_projects();
                let composer = view.composer.clone();
                composer.update(cx, |state, cx| state.set_value("Not sent yet", window, cx));
                let ask = |view: &mut Workspace, window: &mut Window, cx: &mut Context<_>| {
                    let project = view.open.as_ref().unwrap().project.id.clone();
                    view.create_chat("", move |_| Ok(project), window, cx);
                };
                if asked_first {
                    ask(view, window, cx);
                }
                view.engine.archive_thread(&ids[0], false).unwrap();
                view.thread_removed(&ids[0], window, cx);
                if !asked_first {
                    ask(view, window, cx);
                }
                assert!(view.creating && view.holding_send());
                assert!(!view.send(window, cx));
            });
            assert_eq!(title, UNTITLED);
            owner.read_with(cx, |view, _| {
                assert!(view.listed(&ids[0]).is_none());
                assert_eq!(view.drafts[&ids[0]].text, "Not sent yet");
            });
        }
    }

    #[gpui_kit::test]
    fn a_new_chat_asked_for_meanwhile_is_of_the_project_asked_for(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_path_buf();
        // Words typed for the new chat, then a second chat archived as well.
        let title = after(cx, at, |view, window, cx| {
            for id in &ids {
                view.open_thread(id, window, cx);
                view.engine.archive_thread(id, false).unwrap();
                view.thread_removed(id, window, cx);
                if *id == ids[0] {
                    let composer = view.composer.clone();
                    composer.update(cx, |state, cx| state.set_value("First words", window, cx));
                }
            }
            assert!(view.creating && view.stand_in.is_some());
            view.create_chat(
                "",
                move |engine| Ok(engine.add_project(&path)?.id),
                window,
                cx,
            );
        });
        assert_eq!(title, UNTITLED);
        let asked = owner.read_with(cx, |view, cx| {
            let open = view.open.as_ref().unwrap();
            let folder = folder.path().file_name().unwrap();
            assert!(std::path::Path::new(&open.project.root_path).ends_with(folder));
            assert_eq!(view.composer.read(cx).value(), "First words");
            assert!(view.drafts.is_empty());
            open.project.id.clone()
        });
        // Its project removed before the chat is made: another one's is shown.
        after(cx, at, |view, window, cx| {
            view.new_chat_isolated(&asked, Isolation::ProjectRoot, window, cx);
            assert!(view.creating && view.stand_in.is_none());
            view.remove_project(asked.clone(), window, cx);
        });
        let left = owner.read_with(cx, |view, _| {
            let open = view.open.as_ref().unwrap();
            assert!(open.project.id != asked && !view.creating);
            open.project.id.clone()
        });
        // The same when it was only asked for, and no other chat is there.
        let folder = tempfile::tempdir().unwrap();
        after(cx, at, |view, window, cx| {
            let gone = view.engine.add_project(folder.path()).unwrap().id;
            for blank in view.unsent.clone() {
                view.engine.delete_thread(&blank, false).unwrap();
            }
            let last = view
                .engine
                .create_thread(&gone, "Last", Isolation::ProjectRoot)
                .unwrap();
            view.reload_projects();
            view.open_thread(&last.id, window, cx);
            view.engine.archive_thread(&last.id, false).unwrap();
            view.thread_removed(&last.id, window, cx);
            assert!(view.stand_in.is_some());
            view.new_chat_isolated(&gone, Isolation::ProjectRoot, window, cx);
            view.remove_project(gone, window, cx);
        });
        owner.read_with(cx, |view, _| {
            assert_eq!(view.open.as_ref().unwrap().project.id, left);
            assert!(!view.creating && view.asked.is_none());
        });
    }

    #[gpui_kit::test]
    fn a_chat_brought_back_keeps_its_plan_mode(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        after(cx, (&owner, window), |view, window, cx| {
            view.last_runs.insert(
                ids[0].clone(),
                last_run::LastRun {
                    scope: String::new(),
                    model: None,
                    options: Vec::new(),
                    interaction: InteractionMode::Plan,
                },
            );
            let follow_up = drafts::ComposerDraft {
                text: "Then this".into(),
                ..Default::default()
            };
            view.queue.push_draft(ids[0].clone(), follow_up);
            view.queue.pause(ids[0].clone());
            view.engine.archive_thread(&ids[0], false).unwrap();
            view.thread_removed(&ids[0], window, cx);
            assert!(view.creating);
            view.engine.unarchive_thread(&ids[0]).unwrap();
            view.reload_projects();
            view.open_thread(&ids[0], window, cx);
        });
        owner.read_with(cx, |view, _| {
            assert_eq!(view.interaction_for(&ids[0]), InteractionMode::Plan);
        });
    }

    #[gpui_kit::test]
    fn a_removed_project_leaves_a_chat_behind_the_page(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        let at = (&owner, window);
        let other = tempfile::tempdir().unwrap();
        let removed = after(cx, at, |view, window, cx| {
            let project = view.engine.add_project(other.path()).unwrap();
            let chat = view
                .engine
                .create_thread(&project.id, "Other", Isolation::ProjectRoot)
                .unwrap();
            view.reload_projects();
            view.open_thread(&chat.id, window, cx);
            view.panel = Panel::Board;
            view.remove_project(project.id, window, cx);
        });
        assert_eq!(removed, "One");
        // The chat just made can be gone too.
        let gone = after(cx, at, |view, window, cx| {
            let open = view.open.take().unwrap();
            let mut made = open.thread.clone();
            made.id = ThreadId::generate();
            let stand_in = StandIn {
                project: made.project_id.clone(),
                put_away: None,
            };
            view.show_stand_in(&made, stand_in, window, cx);
        });
        assert_eq!(gone, "One");
        // Two archived at once: the new chat is of the second one's project.
        let folder = tempfile::tempdir().unwrap();
        after(cx, at, |view, window, cx| {
            let project = view.engine.add_project(folder.path()).unwrap();
            let second = view
                .engine
                .create_thread(&project.id, "Second", Isolation::ProjectRoot)
                .unwrap();
            view.panel = Panel::Chat;
            for id in [&ids[0], &second.id] {
                view.reload_projects();
                view.open_thread(id, window, cx);
                view.engine.archive_thread(id, false).unwrap();
                view.thread_removed(id, window, cx);
                assert!(view.creating);
            }
        });
        owner.read_with(cx, |view, _| {
            let open = view.open.as_ref().unwrap();
            assert!(view.is_unsent(&open.thread));
            assert_eq!(open.project.root_path, view.projects[1].project.root_path);
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.engine.unarchive_thread(&ids[0]).unwrap();
                view.reload_projects();
                view.open_thread(&ids[0], window, cx);
                view.panel = Panel::Board;
            })
        })
        .unwrap();
        // Without another chat a new one is made there, and the page stays.
        let none = after(cx, at, |view, window, cx| {
            assert!(view.panel == Panel::Board);
            view.remove_thread(ids[0].clone(), true, window, cx);
        });
        assert_eq!(none, UNTITLED);
        owner.read_with(cx, |view, _| assert!(view.panel == Panel::Board));
        drop(dirs);
    }

    #[gpui_kit::test]
    fn the_app_starts_with_a_new_chat_in_the_project_used_last(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folders = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let engine = Engine::open(data.path()).unwrap();
        let projects = folders
            .each_ref()
            .map(|folder| engine.add_project(folder.path()).unwrap());
        let scratch = engine.scratch_project().unwrap();
        // The newest of all belongs to no project; the project added last has none.
        for (project, updated_at) in [(&projects[0], 1), (&projects[1], 2), (&scratch, 3)] {
            let mut thread = engine
                .create_thread(&project.id, "Sent", Isolation::ProjectRoot)
                .unwrap();
            thread.updated_at = i64::MAX - 10 + updated_at;
            engine.store().update_thread(&thread).unwrap();
        }
        cx.update(gpui_kit::init);
        for _ in 0..2 {
            let mut owner = None;
            cx.open_window(size(px(1200.), px(780.)), |window, app| {
                let entity = app
                    .new(|cx| Workspace::at_home(engine.clone(), data.path().into(), window, cx));
                owner = Some(entity.clone());
                Root::new(entity, window, app)
            });
            cx.run_until_parked();
            owner.unwrap().read_with(cx, |view, _| {
                let open = view.open.as_ref().unwrap();
                assert_eq!(open.project.id, projects[1].id);
                assert!(view.is_unsent(&open.thread));
                let listed = view.projects.iter().map(|entry| entry.threads.len());
                assert_eq!(listed.sum::<usize>(), 4, "the same blank chat again");
            });
        }

        // A new chat can't be made in a folder that is gone.
        for blank in engine.store().unsent_threads(UNTITLED).unwrap() {
            engine.delete_thread(&blank, false).unwrap();
        }
        std::fs::remove_dir_all(folders[1].path()).unwrap();
        let mut owner = None;
        cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::at_home(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        owner.unwrap().read_with(cx, |view, _| {
            assert_eq!(view.open.as_ref().unwrap().thread.title, "Sent");
            assert!(view.notice.as_ref().unwrap().contains("Couldn't create"));
        });
    }
}
