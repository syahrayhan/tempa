//! A chat whose folder is gone: sending waits until it is back or another one
//! is chosen.

use std::path::Path;

use super::*;

/// What the chooser replaces.
#[derive(Clone, Copy)]
enum Replace {
    Project,
    Chat,
}

impl Workspace {
    /// Notes whether `folder` of the chat `thread_id` exists.
    pub(super) fn check_folder(&mut self, thread_id: &ThreadId, folder: &Path) -> bool {
        // A worktree the next message can make again is not missing.
        let found = folder.is_dir() || self.engine.restorable_worktree(thread_id);
        if !found {
            self.missing_folder = Some(thread_id.clone());
        } else if self.missing_folder.as_ref() == Some(thread_id) {
            self.missing_folder = None;
        }
        found
    }

    fn check_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (thread, folder) = (open.thread.id.clone(), open.workdir.clone());
        if self.check_folder(&thread, &folder) {
            // Reopen so the chat reads the folder's repository again.
            self.open_thread(&thread, window, cx);
        } else {
            self.notice = Some("The folder is still missing.".into());
        }
        cx.notify();
    }

    fn choose_missing_folder(
        &mut self,
        replace: Replace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let (thread, project) = (open.thread.id.clone(), open.project.id.clone());
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| match replace {
                Replace::Project => match this.engine.project_folder_chats(&project) {
                    Ok(chats) => {
                        let chats = chats.into_iter().map(|chat| chat.id).collect();
                        let change =
                            move |engine: &Engine| engine.change_project_folder(&project, &path);
                        this.change_folder(chats, change, window, cx);
                    }
                    Err(error) => this.fail("Could not change the workspace", error),
                },
                Replace::Chat => {
                    let chats = vec![thread.clone()];
                    let change = move |engine: &Engine| {
                        engine.choose_chat_folder(&thread, &path).map(|()| None)
                    };
                    this.change_folder(chats, change, window, cx);
                }
            });
        })
        .detach();
    }

    /// Changes where `chats` work, off the UI thread. They stay busy meanwhile,
    /// so no turn starts, and one that is running a turn refuses the change.
    /// `change` returns a warning to show.
    pub(super) fn change_folder(
        &mut self,
        chats: Vec<ThreadId>,
        change: impl FnOnce(&Engine) -> perihelion_engine::Result<Option<String>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.while_busy(chats, change, Self::after_folder_change, window, cx);
    }

    /// Runs `change` off the UI thread and hands its result to `then`. `chats`
    /// stay busy meanwhile, and one that is running a turn refuses it.
    pub(super) fn while_busy<T: Send + 'static>(
        &mut self,
        chats: Vec<ThreadId>,
        change: impl FnOnce(&Engine) -> perihelion_engine::Result<T> + Send + 'static,
        then: impl FnOnce(
            &mut Self,
            &[ThreadId],
            perihelion_engine::Result<T>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let busy = chats.iter().any(|id| {
            self.preparing.contains(id)
                || self
                    .live
                    .values()
                    .any(|live| live.thread_id == *id && live.recorder.is_some())
        });
        if busy {
            self.notice = Some("Stop the agent before moving this chat.".into());
            cx.notify();
            return;
        }
        self.preparing.extend(chats.iter().cloned());
        let engine = self.engine.clone();
        // Started here, so it finishes even if the window closes.
        let job = cx.background_spawn(async move { change(&engine) });
        cx.spawn_in(window, async move |this, cx| {
            let changed = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                for id in &chats {
                    this.preparing.remove(id);
                }
                then(this, &chats, changed, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn after_folder_change(
        &mut self,
        chats: &[ThreadId],
        changed: perihelion_engine::Result<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match changed {
            Ok(warning) => {
                // Agent processes still sit in the old folder.
                self.live.retain(|_, live| !chats.contains(&live.thread_id));
                self.drop_side_chats(|id| chats.contains(id));
                self.reload_projects();
                if let Some(open) = self.open.as_ref().map(|o| o.thread.id.clone())
                    && chats.contains(&open)
                {
                    self.open_thread(&open, window, cx);
                }
                match warning {
                    Some(warning) => self.keep_line(super::toasts::Kind::Warning, warning),
                    None => self.notice = Some("Thread workspace updated.".into()),
                }
            }
            Err(error) => {
                self.send_queued_in_place(chats, window, cx);
                // After the send, which clears the notice.
                self.fail_and_keep("Could not change the workspace", error);
            }
        }
        cx.notify();
    }

    /// Sends a follow-up queued while `chats` were busy with a change that
    /// failed, unless the chat on screen has no folder.
    pub(super) fn send_queued_in_place(
        &mut self,
        chats: &[ThreadId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| chats.contains(&open.thread.id) && open.workdir.is_dir())
        {
            self.dispatch_queued(window, cx);
        }
    }

    /// The warning under a conversation whose folder is missing.
    pub(super) fn render_missing_folder(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.missing_folder.as_ref() != Some(&open.thread.id) {
            return None;
        }
        let palette = theme::palette(cx);
        let change_project = self
            .engine
            .uses_project_folder(&open.thread.id)
            .unwrap_or(false);
        let scratch = self.engine.is_scratch_project(&open.project);
        let can_leave = self.engine.scratch_available();
        let replace = if change_project && !scratch {
            Replace::Project
        } else {
            Replace::Chat
        };
        let thread = open.thread.id.clone();
        let card = v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().warning)
            .bg(cx.theme().warning.opacity(0.08))
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child("Workspace folder missing"),
            )
            .child(
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(palette.text_secondary)
                    .child(open.workdir.display().to_string()),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1p5()
                    .child(
                        Button::new("folder-choose")
                            .primary()
                            .xsmall()
                            .label(match replace {
                                Replace::Project => "Change project folder",
                                Replace::Chat => "Choose folder",
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_missing_folder(replace, window, cx)
                            })),
                    )
                    .when(can_leave, |row| {
                        row.child(
                            Button::new("folder-leave")
                                .outline()
                                .xsmall()
                                .label("Continue without project")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let id = thread.clone();
                                    let change = move |engine: &Engine| {
                                        engine.continue_without_project(&id).map(|()| None)
                                    };
                                    this.change_folder(vec![thread.clone()], change, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("folder-check")
                            .ghost()
                            .xsmall()
                            .label("Check again")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.check_again(window, cx)),
                            ),
                    ),
            );
        Some(card.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_follow_up_queued_during_a_failed_folder_change_is_sent(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = owner.read_with(cx, |owner, _| owner.open.as_ref().unwrap().workdir.clone());
        let fail_a_change = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |owner, cx| {
                    // No real agent runs: the launch fails later.
                    let choice = &mut owner.agents[owner.agent_ix];
                    choice.available = true;
                    choice.needs_account = false;
                    choice.launch.program = "/not/installed".into();
                    owner.change_folder(
                        vec![chats[0].clone()],
                        |_| Err(perihelion_engine::Error::Invalid("no".into())),
                        window,
                        cx,
                    );
                    owner.queue.push(chats[0].clone(), "next".into());
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        fail_a_change(cx);
        assert!(!owner.read_with(cx, |owner, _| owner.queue.has(&chats[0])));
        // Without a folder there is nowhere to send it.
        std::fs::remove_dir_all(&folder).unwrap();
        fail_a_change(cx);
        assert!(owner.read_with(cx, |owner, _| owner.queue.has(&chats[0])));
    }

    #[gpui_kit::test]
    fn sending_waits_until_the_folder_is_back(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let folder = owner.read_with(cx, |owner, _| owner.open.as_ref().unwrap().workdir.clone());
        let moved = folder.with_extension("moved");
        std::fs::rename(&folder, &moved).unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner
                    .composer
                    .update(cx, |state, cx| state.set_value("hello", window, cx));
                owner.send(window, cx);
                assert_eq!(owner.composer.read(cx).value(), "hello");
                assert!(owner.missing_folder.is_some());
            });
            window.render_frame(app);
            assert!(window.try_find("folder-check").is_some());
        })
        .unwrap();
        std::fs::rename(&moved, &folder).unwrap();
        cx.update_window(window, |_, window, app| {
            window.click("folder-check", app);
            window.render_frame(app);
            assert!(window.try_find("folder-check").is_none());
        })
        .unwrap();
        owner.read_with(cx, |owner, _| assert_eq!(owner.missing_folder, None));
    }
}
