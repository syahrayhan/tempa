//! Chats without a project: starting one, turning its folder into a project,
//! and starting a repository where a chat works.

use gpui_kit::component::menu::PopupMenu;

use super::render::context_menu;
use super::*;

impl Workspace {
    /// Starts a chat in a folder of its own.
    pub(super) fn new_scratch_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.scratch_project() {
            self.new_thread(&project, window, cx);
        }
        cx.notify();
    }

    /// The "No project" entry, listed from now on.
    pub(super) fn scratch_project(&mut self) -> Option<ProjectId> {
        match self.engine.scratch_project() {
            Ok(project) => {
                self.reload_projects();
                Some(project.id)
            }
            Err(error) => {
                self.fail("Couldn't start a chat without a project", error);
                None
            }
        }
    }

    pub(super) fn turn_into_project(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == *thread_id && thread.title != UNTITLED)
            .map(|thread| thread.title.clone());
        let id = thread_id.clone();
        // The folder is the same, so the agent keeps running: only the chat moves.
        self.while_busy(
            vec![thread_id.clone()],
            move |engine| engine.turn_into_project(&id, title.as_deref()),
            |this, chats, made, window, cx| {
                match made {
                    Ok(project) => {
                        this.reload_projects();
                        if let Some(open) = this.open.as_ref().map(|o| o.thread.id.clone())
                            && chats.contains(&open)
                        {
                            this.open_thread(&open, window, cx);
                        }
                        this.notice = Some(format!("{} is now a project.", project.name).into());
                    }
                    Err(error) => {
                        this.send_queued_in_place(chats, window, cx);
                        this.fail("Couldn't turn the folder into a project", error);
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// "Initialize Git" in the folder the chat works in.
    pub(super) fn initialize_git(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let id = thread_id.clone();
        let task = cx.background_spawn(async move {
            let thread = engine.store().get_thread(&id)?.ok_or_else(|| {
                perihelion_engine::Error::Invalid("This chat no longer exists.".into())
            })?;
            let folder = engine.workdir(&thread)?;
            if perihelion_git::Repo::discover(&folder).is_ok() {
                return Ok(false);
            }
            perihelion_git::init_repository(&folder)?;
            Ok::<_, perihelion_engine::Error>(true)
        });
        let id = thread_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let made = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match made {
                    Ok(true) => {
                        // Reopen so the chat reads its new repository.
                        if this.open.as_ref().is_some_and(|o| o.thread.id == id) {
                            this.open_thread(&id, window, cx);
                        }
                        this.notice = Some("Git repository initialized.".into());
                    }
                    Ok(false) => {
                        this.notice = Some("This folder already is a Git repository.".into());
                    }
                    Err(error) => this.fail("Couldn't initialize Git", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The entries of a thread's menu for a chat without a project.
    pub(super) fn scratch_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        busy: bool,
    ) -> PopupMenu {
        let (turn_owner, turn_id) = (owner.clone(), thread_id.clone());
        let (git_owner, git_id) = (owner.clone(), thread_id.clone());
        menu.item(
            context_menu::command("Turn into project")
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ = turn_owner
                        .update(cx, |this, cx| this.turn_into_project(&turn_id, window, cx));
                }),
        )
        .item(
            context_menu::command("Initialize Git").on_click(move |_, window, cx| {
                let _ = git_owner.update(cx, |this, cx| this.initialize_git(&git_id, window, cx));
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_chat_starts_without_a_project_and_can_become_one(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.press("secondary-alt-n", app);
        })
        .unwrap();
        cx.run_until_parked();
        let chat = owner.read_with(cx, |owner, _| {
            let open = owner.open.as_ref().unwrap();
            assert_eq!(open.project.name, "No project");
            assert_ne!(open.thread.id, chats[0]);
            open.thread.id.clone()
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.initialize_git(&chat, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                // A busy chat stays where it is.
                owner.preparing.insert(chat.clone());
                owner.turn_into_project(&chat, window, cx);
                owner.preparing.remove(&chat);
            });
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            assert_eq!(owner.open.as_ref().unwrap().project.name, "No project");
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.turn_into_project(&chat, window, cx);
                // Scanning the folder runs off the UI thread.
                assert!(owner.preparing.contains(&chat));
            });
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let open = owner.open.as_ref().unwrap();
            assert_eq!(open.thread.id, chat);
            assert_ne!(open.project.name, "No project");
            let folder = std::path::Path::new(&open.project.root_path);
            assert!(folder.join(".git").exists());
        });
    }
}
