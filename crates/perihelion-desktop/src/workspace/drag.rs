//! Dragging in the sidebar: reordering a section, moving a chat between
//! Pinned, Active and Settled, and dropping files onto a chat.

use super::sidebar::section_of;
use super::*;
use gpui_kit::{Div, ExternalPaths, Stateful};
use perihelion_engine::SidebarList;

/// The chat under the pointer while it is dragged.
#[derive(Clone)]
pub(super) struct DraggedThread {
    pub(super) id: ThreadId,
    title: SharedString,
    /// How many chats go along: the selection, when the row is part of it.
    count: usize,
}

impl Render for DraggedThread {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(240.))
            .flex()
            .gap_2()
            .items_center()
            .px_2p5()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_sm()
            .child(div().min_w_0().truncate().child(self.title.clone()))
            .when(self.count > 1, |ghost| {
                ghost.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded_full()
                        .bg(cx.theme().primary)
                        .text_xs()
                        .text_color(cx.theme().primary_foreground)
                        .child(self.count.to_string()),
                )
            })
    }
}

/// `order` with `moved` at the place `target` holds: after it when moving down
/// the list, before it when moving up or coming from another list.
fn moved_to(mut order: Vec<String>, moved: &str, target: &str) -> Vec<String> {
    let at = order.iter().position(|id| id == target);
    order.retain(|id| id != moved);
    let at = at.unwrap_or(order.len()).min(order.len());
    order.insert(at, moved.to_owned());
    order
}

impl Workspace {
    /// A chat that goes to the Working section comes back to the top of Active.
    pub(super) fn drop_working_order(&mut self) {
        if !self.settings.working_section {
            return;
        }
        let working: Vec<&str> = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| thread.status == ThreadStatus::Running)
            .map(|thread| thread.id.as_str())
            .filter(|id| self.settings.thread_keys.contains_key(*id))
            .collect();
        if working.is_empty() {
            return;
        }
        match self.engine.forget_thread_order(&working) {
            Ok(settings) => self.settings = settings,
            Err(error) => log::warn!("reordering working chats: {error}"),
        }
    }

    /// Makes a sidebar row draggable, and a place to drop another one.
    pub(super) fn draggable_row(
        &self,
        row: Stateful<Div>,
        thread: &Thread,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dragged = DraggedThread {
            id: thread.id.clone(),
            title: thread.title.clone().into(),
            count: self.dragged_chats(&thread.id).len(),
        };
        let target = thread.id.clone();
        let line = cx.theme().primary;
        let fill = cx.theme().primary.opacity(0.12);
        let files_to = thread.id.clone();
        let takes_drops = self.list_of(&thread.id).is_some();
        let owner = cx.entity().downgrade();
        row.when(!self.is_unsent(thread), |row| {
            row.on_drag(dragged, move |dragged, _, _, cx| {
                let preview = cx.new(|_| dragged.clone());
                let _ = owner.update(cx, |this, cx| {
                    this.dragged_row = Some(preview.downgrade());
                    cx.notify();
                });
                preview
            })
        })
        .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(fill))
        .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
            this.attach_to_thread(&files_to, paths, window, cx)
        }))
        .when(takes_drops, |row| {
            row.drag_over::<DraggedThread>(move |style, _, _, _| {
                style.border_t_2().border_color(line)
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedThread, _, cx| {
                this.drop_on_thread(&dragged.id, &target, cx)
            }))
        })
    }

    /// What a drag of the row `id` carries, as in T3 Code: every selected chat when the
    /// row is one of them, top to bottom.
    fn dragged_chats(&self, id: &ThreadId) -> Vec<ThreadId> {
        if !self.selection.contains(id) {
            return vec![id.clone()];
        }
        let listed = self.selectable().into_iter();
        listed.filter(|id| self.selection.contains(id)).collect()
    }

    /// A chat dropped on the composer becomes its chip, and so does each one that
    /// goes along.
    pub(super) fn reference_dragged(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        let chats = self.dragged_chats(id);
        // Without sharing, each chat asks which quotes to take: one at a time.
        if !self.settings.share_chats_with_agents && chats.len() > 1 {
            self.reference_chat(id, cx);
            self.notice = Some(
                "Turn on Share chat history with agents to attach several threads at once.".into(),
            );
            cx.notify();
            return;
        }
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        for chat in chats {
            if Some(&chat) != open.as_ref() && !self.reference_chat(&chat, cx) {
                break;
            }
        }
    }

    /// Opens `thread_id` and attaches files dropped on its row to its draft.
    fn attach_to_thread(
        &mut self,
        thread_id: &ThreadId,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_thread(thread_id, window, cx);
        let Some(open) = self
            .open
            .as_ref()
            .filter(|open| open.thread.id == *thread_id)
        else {
            return;
        };
        let workdir = open.workdir.clone();
        if self.drop_on_question(thread_id, paths, cx) {
            return;
        }
        self.attach_to_draft(thread_id, paths.paths(), &workdir, false, cx);
        self.flush_composer_draft(cx);
        cx.notify();
    }

    /// The list `thread_id` is in, when chats can be dropped there.
    pub(super) fn list_of(&self, thread_id: &ThreadId) -> Option<SidebarList> {
        let thread = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == *thread_id && !self.is_unsent(thread))?;
        section_of(
            thread.status,
            self.thread_flags(thread),
            self.settings.working_section
                && !self.settings.project_folders
                && self.group_of(thread_id).is_none(),
        )
        .list()
    }

    fn drop_on_thread(&mut self, moved: &ThreadId, target: &ThreadId, cx: &mut Context<Self>) {
        let Some(list) = self.list_of(target) else {
            return;
        };
        if moved == target {
            return;
        }
        let order = self.list_order(list);
        let order = moved_to(order, moved.as_str(), target.as_str());
        let group = |this: &Self| {
            this.group_of(moved)
                .map(|group| (group.id.clone(), group.name.clone()))
        };
        let (from, round) = (group(self), self.undo.round);
        self.move_thread(moved, list, &order, cx);
        let undoable = self.undo.round != round;
        self.follow_group(moved, target, cx);
        // Undo of the move takes the chat back to its group too.
        if undoable && group(self) != from {
            let revert = undo::Revert::Group(moved.clone(), from);
            self.offer_undo(self.undo.verb(), revert, cx);
        }
    }

    /// Puts `thread_id` in `list`, which then reads as `order`.
    pub(super) fn move_thread(
        &mut self,
        thread_id: &ThreadId,
        list: SidebarList,
        order: &[String],
        cx: &mut Context<Self>,
    ) {
        let thread = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == *thread_id);
        let Some(thread) = thread else { return };
        let busy = matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        );
        let flags = self.thread_flags(thread);
        // A snoozed or working chat has left the list it came from.
        let stays = !flags.snoozed && self.list_of(thread_id) == Some(list);
        if list == SidebarList::Settled && !stays && busy {
            self.notice = Some("Stop the agent before settling this thread.".into());
            cx.notify();
            return;
        }
        let before = self.settings.placement(thread_id.as_str());
        let onward = (list == SidebarList::Settled && !stays)
            .then(|| self.onward(thread_id, true))
            .flatten();
        let at = order.iter().position(|id| id == thread_id.as_str());
        let above = at.and_then(|at| order.get(at.checked_sub(1)?));
        let below = at.and_then(|at| order.get(at + 1));
        match self.engine.place_thread(
            thread_id.as_str(),
            list,
            !stays,
            above.map(String::as_str),
            below.map(String::as_str),
        ) {
            Ok(settings) => {
                self.settings = settings;
                let verb = match list {
                    _ if stays => None,
                    SidebarList::Settled => Some("Settled"),
                    SidebarList::Pinned => Some("Pinned"),
                    SidebarList::Active if flags.pinned => Some("Unpinned"),
                    SidebarList::Active => None,
                };
                if let Some(verb) = verb {
                    let revert = undo::Revert::Place(thread_id.clone(), before);
                    self.offer_undo(verb, revert, cx);
                } else {
                    self.undo.forget(thread_id);
                }
                if let Some(onward) = onward {
                    self.go_onward(onward, cx);
                }
            }
            Err(error) => self.fail("Couldn't move the thread", error),
        }
        cx.notify();
    }

    /// Where to drop a chat into a list that has no rows to drop onto. Shown
    /// only while a chat is being dragged, not for files from outside.
    pub(super) fn drop_zone(
        &self,
        list: SidebarList,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // The preview lives exactly as long as the drag does.
        let dragging = self
            .dragged_row
            .as_ref()
            .is_some_and(|preview| preview.upgrade().is_some());
        if !dragging || !cx.has_active_drag() {
            return None;
        }
        let line = cx.theme().primary;
        Some(
            div()
                .id(label)
                .my_0p5()
                .px_2p5()
                .py_1p5()
                .rounded(cx.theme().radius)
                .border_1()
                .border_dashed()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label)
                .drag_over::<DraggedThread>(move |style, _, _, _| style.border_color(line))
                .on_drop(cx.listener(move |this, dragged: &DraggedThread, _, cx| {
                    let order = [dragged.id.to_string()];
                    this.move_thread(&dragged.id, list, &order, cx)
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::super::sidebar::SETTLED_PAGE;
    use super::*;
    use gpui_kit::{FileDropEvent, PlatformInput, TestAppContext, test::TestWindowExt as _};

    #[test]
    fn a_drop_takes_the_target_s_place() {
        let list = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        let abc = list(&["a", "b", "c"]);
        assert_eq!(moved_to(abc.clone(), "a", "c"), list(&["b", "c", "a"]));
        assert_eq!(moved_to(abc.clone(), "c", "a"), list(&["c", "a", "b"]));
        assert_eq!(moved_to(abc.clone(), "x", "b"), list(&["a", "x", "b", "c"]));
        assert_eq!(moved_to(vec![], "x", "b"), list(&["x"]));
    }

    #[gpui_kit::test]
    fn files_dropped_on_a_row_join_that_chat_s_draft(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
        let file = dirs[1].path().join("notes.txt");
        std::fs::write(&file, "notes").unwrap();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let row = SharedString::from(format!("thread-{}", ids[1]));
            let position = window.find(row).bounds().center();
            let paths = ExternalPaths(vec![file.clone()].into());
            for event in [
                FileDropEvent::Entered { position, paths },
                FileDropEvent::Submit { position },
            ] {
                window.dispatch_event(PlatformInput::FileDrop(event), app);
                window.render_frame(app);
            }
            let view = owner.read(app);
            assert_eq!(view.open.as_ref().unwrap().thread.id, ids[1]);
            assert_eq!(view.attached_files.len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn dropping_reorders_a_list_and_moves_between_lists(cx: &mut TestAppContext) {
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                assert_eq!(view.visible_threads(), ids);
                view.drop_on_thread(&ids[2], &ids[0], cx);
                let order = [&ids[2], &ids[0], &ids[1]].map(Clone::clone);
                assert_eq!(view.visible_threads(), order);
                // Settle one, then drag it back above the first.
                view.move_thread(&ids[0], SidebarList::Settled, &[], cx);
                assert_eq!(view.list_of(&ids[0]), Some(SidebarList::Settled));
                view.drop_on_thread(&ids[0], &ids[2], cx);
                assert_eq!(view.visible_threads(), ids_in(&ids, [0, 2, 1]));
                // Pin by dropping in the empty Pinned zone's list.
                view.move_thread(&ids[1], SidebarList::Pinned, &[ids[1].to_string()], cx);
                assert_eq!(view.visible_threads(), ids_in(&ids, [1, 0, 2]));
                assert!(view.undo.pending());
            });
        });
    }

    #[gpui_kit::test]
    fn undo_of_a_drag_out_of_a_group_puts_the_chat_back_in_it(cx: &mut TestAppContext) {
        // Alone in the group it is made anew, else joined again.
        for members in [1, 2] {
            let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.settings = view
                        .engine
                        .update_settings(|s| s.thread_groups_enabled = true)
                        .unwrap();
                    let grouped = &ids[..members];
                    view.engine.create_thread_group("Ship", grouped).unwrap();
                    view.load_thread_groups();
                    // Dragged onto a pinned chat that is in no group.
                    view.move_thread(&ids[2], SidebarList::Pinned, &[ids[2].to_string()], cx);
                    view.drop_on_thread(&ids[0], &ids[2], cx);
                    assert!(view.group_of(&ids[0]).is_none());
                    view.undo_last(window, cx);
                    assert_eq!(view.list_of(&ids[0]), Some(SidebarList::Active));
                    let group = view.group_of(&ids[0]).unwrap();
                    assert_eq!(
                        (group.name.as_str(), group.members.len()),
                        ("Ship", members)
                    );
                });
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn a_pointer_drag_reorders_rows(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let row = |ix: usize| SharedString::from(format!("thread-{}", ids[ix]));
            window.drag_to(row(2), row(0), app);
            window.render_frame(app);
            let order = ids_in(&ids, [2, 0, 1]);
            assert_eq!(owner.read(app).visible_threads(), order);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_drop_leaves_paged_and_filtered_chats_in_place_and_undoes_exactly(cx: &mut TestAppContext) {
        let titles: Vec<String> = (0..SETTLED_PAGE + 3)
            .map(|ix| format!("Chat {ix}"))
            .collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (owner, window, ids, _dirs) = window_with_chats(cx, &titles);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                let all: Vec<&str> = ids.iter().map(ThreadId::as_str).collect();
                view.settings = view.engine.settle_threads(&all, true).unwrap();
                view.settled_open = true;
                let mut expected = ids.clone();
                assert_eq!(view.visible_threads(), expected[..SETTLED_PAGE]);
                // Past the first page.
                view.drop_on_thread(&ids[2], &ids[0], cx);
                let moved = expected.remove(2);
                expected.insert(0, moved);
                assert_eq!(view.list_order(SidebarList::Settled), strings(&expected));
                view.drop_on_thread(&ids[12], &ids[1], cx);
                let moved = expected.pop().unwrap();
                expected.insert(2, moved);
                assert_eq!(view.list_order(SidebarList::Settled), strings(&expected));
                assert_eq!(view.settings.thread_keys.len(), 2);
            });
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                // Pinned by dragging, then taken back: exactly as before.
                let before = (view.settings.clone(), view.list_order(SidebarList::Settled));
                view.move_thread(&ids[3], SidebarList::Pinned, &strings(&ids[3..4]), cx);
                view.undo_last(window, cx);
                assert_eq!(view.settings.thread_keys, before.0.thread_keys);
                assert_eq!(view.settings.pinned_threads, before.0.pinned_threads);
                assert_eq!(view.list_order(SidebarList::Settled), before.1);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_selected_row_takes_the_selection_to_the_composer(cx: &mut TestAppContext) {
        let titles = ["One", "Two", "Three", "Four"];
        let (owner, window, ids, _dirs) = window_with_chats(cx, &titles);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.settings.share_chats_with_agents = true;
                view.open_thread(&ids[3], window, cx);
                view.selection.pick(&ids[0]);
                view.selection.pick(&ids[2]);
                assert_eq!(view.dragged_chats(&ids[2]), ids_in(&ids, [0, 2, 1])[..2]);
                assert_eq!(view.dragged_chats(&ids[1]), [ids[1].clone()]);
            });
            window.render_frame(app);
            let row = SharedString::from(format!("thread-{}", ids[2]));
            window.drag_to(row, "composer", app);
            window.render_frame(app);
            let view = owner.read(app);
            let attached = view.attached_references.iter();
            let attached: Vec<_> = attached.map(|chip| chip.source.clone()).collect();
            assert_eq!(attached, [ids[0].clone(), ids[2].clone()]);
            assert_eq!(view.selection.len(), 2);
        })
        .unwrap();
    }

    fn strings(ids: &[ThreadId]) -> Vec<String> {
        ids.iter().map(ToString::to_string).collect()
    }

    fn ids_in(ids: &[ThreadId], order: [usize; 3]) -> Vec<ThreadId> {
        order.map(|ix| ids[ix].clone()).to_vec()
    }
}
