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
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| match onward {
                    Onward::Chat(next) => this.open_thread(&next, window, cx),
                    Onward::NewIn(project) => this.new_thread(&project, window, cx),
                })
            });
        });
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
            // Another page is in front of it and stays there.
            let (page, pulls) = (self.panel, self.pr_view.take());
            match self.latest_thread_id() {
                Some(next) => self.open_thread(&next, window, cx),
                None => self.close_last_chat(window, cx),
            }
            (self.panel, self.pr_view) = (page, pulls);
            return;
        }
        if matches!(self.engine.store().get_thread(&id), Ok(Some(_))) {
            // Archived: it stays on screen until the new one is made.
            return self.new_thread(&project, window, cx);
        }
        let entry = self
            .projects
            .iter()
            .find(|entry| entry.project.id == project);
        let next = entry
            .into_iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| thread.parent_thread_id.is_none() && self.is_active(&thread.id))
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| thread.id.clone());
        match next {
            Some(next) => self.open_thread(&next, window, cx),
            None => {
                self.close_last_chat(window, cx);
                self.go_home(window, cx);
            }
        }
    }

    /// Opens a new chat in the project used last. Without a project the
    /// window asks for one.
    pub(super) fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.home_project() {
            self.new_thread(&project, window, cx);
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
    }
}
