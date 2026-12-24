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
                    let _ = owner.update(cx, |this, cx| this.open_move_thread(&id, window, cx));
                }),
        )
    }

    pub(super) fn open_move_thread(
        &mut self,
        thread_id: &ThreadId,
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
            choices.push((None, tempa_engine::SCRATCH_PROJECT_NAME.into()));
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
            choices,
            target: None,
        };
        let form = cx.new(|_| form);
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .title("Move thread to project")
                .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(440.)))
                .child(form.clone())
        });
    }

    fn move_chat(
        &mut self,
        thread_id: &ThreadId,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let running = self
            .live
            .values()
            .any(|live| live.thread_id == *thread_id && live.recorder.is_some());
        if running || self.preparing.contains(thread_id) {
            self.notice = Some("Stop the agent before moving this chat.".into());
            cx.notify();
            return;
        }
        match self.engine.move_thread(thread_id, target.as_ref()) {
            Ok(_) => {
                // The agent process still sits in the old folder.
                self.live.retain(|_, live| live.thread_id != *thread_id);
                self.reload_projects();
                if self
                    .open
                    .as_ref()
                    .is_some_and(|o| o.thread.id == *thread_id)
                {
                    self.open_thread(thread_id, window, cx);
                }
                self.notice = Some("Thread workspace updated.".into());
            }
            Err(error) => self.fail("Could not change the workspace", error),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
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
                owner.open_move_thread(&chats[0], window, cx)
            });
            window.render_frame(app);
            window.click(("move-to", 0usize), app);
            window.render_frame(app);
            window.click("move-thread", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
        })
        .unwrap();
        owner.read_with(cx, |owner, _| {
            let entry = owner
                .projects
                .iter()
                .find(|entry| entry.project.id == other)
                .unwrap();
            assert!(entry.threads.iter().any(|thread| thread.id == chats[0]));
        });
    }
}
