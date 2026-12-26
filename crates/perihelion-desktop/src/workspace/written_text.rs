//! Text a model writes for a chat: its title and its new branch's name.

use gpui_kit::AsyncApp;

use super::*;

/// How often a branch rename looks whether the git step before it is done.
const RENAME_RETRY: std::time::Duration = std::time::Duration::from_millis(500);

/// How many titles of one request are written at a time, as in T3 Code: each
/// can be a whole agent process.
const TITLES_AT_ONCE: usize = 3;

/// Does `work` for each of `items`, at most `lanes` at a time.
async fn in_lanes<T: 'static, F: Future<Output = ()> + 'static>(
    lanes: usize,
    items: Vec<T>,
    cx: &mut AsyncApp,
    work: impl Fn(T, AsyncApp) -> F + 'static,
) {
    let (items, work) = (Rc::new(RefCell::new(items.into_iter())), Rc::new(work));
    let lanes: Vec<_> = (0..lanes)
        .map(|_| {
            let (items, work) = (items.clone(), work.clone());
            cx.spawn(async move |cx| {
                loop {
                    let next = items.borrow_mut().next();
                    let Some(item) = next else { return };
                    work(item, cx.clone()).await;
                }
            })
        })
        .collect();
    for lane in lanes {
        lane.await;
    }
}

impl Workspace {
    /// After the first message: a written title in place of `placeholder`, and
    /// a name for the new worktree's branch. A failure leaves both as they are.
    pub(super) fn write_names(
        &mut self,
        thread_id: ThreadId,
        placeholder: String,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let (engine, id, text) = (self.engine.clone(), thread_id.clone(), message.clone());
        let title = cx.background_spawn(async move {
            match engine.write_title(&id, &text)? {
                Some(title) => engine.replace_title(&id, &placeholder, &title),
                None => Ok(false),
            }
        });
        let branch = self.name_branch(thread_id.clone(), message, cx);
        for (what, task) in [("title", title), ("branch name", branch)] {
            let id = thread_id.clone();
            cx.spawn(async move |this, cx| {
                let written: perihelion_engine::Result<bool> = task.await;
                match written {
                    Ok(true) => drop(this.update(cx, |this, cx| this.names_written(&id, cx))),
                    Ok(false) => {}
                    Err(error) => log::warn!("couldn't write the chat's {what}: {error}"),
                }
            })
            .detach();
        }
    }

    /// The rename takes its turn with the git steps in the chat's folders: a
    /// commit or pull request that is being written counts on their branch.
    fn name_branch(
        &self,
        thread_id: ThreadId,
        message: String,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Task<perihelion_engine::Result<bool>> {
        let (engine, busy) = (self.engine.clone(), self.git_busy.clone());
        cx.spawn(async move |_, cx| {
            let (writer, id) = (engine.clone(), thread_id.clone());
            let written = cx
                .background_spawn(async move { writer.write_branch(&id, &message) })
                .await?;
            let Some(written) = written else {
                return Ok(false);
            };
            let folders = written.folders.clone();
            while !busy.update(cx, |busy, cx| {
                let free = folders.iter().all(|folder| !busy.contains(folder));
                if free {
                    busy.extend(folders.iter().cloned());
                    cx.notify();
                }
                free
            }) {
                cx.background_executor().timer(RENAME_RETRY).await;
            }
            let renamed = cx
                .background_spawn(async move { engine.rename_branch(&thread_id, &written) })
                .await;
            for folder in &folders {
                release_git(&busy, folder, cx);
            }
            Ok(renamed?.is_some())
        })
    }

    /// Writes a new title from the whole chat. A rename made meanwhile wins.
    pub(super) fn regenerate_title(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        self.regenerate_titles(vec![thread_id], cx);
    }

    /// [`Self::regenerate_title`] for several chats at once, with one notice for
    /// those that failed.
    pub(super) fn regenerate_titles(&mut self, ids: Vec<ThreadId>, cx: &mut Context<Self>) {
        let ids: Vec<_> = ids
            .into_iter()
            .filter(|id| self.regenerating_titles.insert(id.clone()))
            .collect();
        if ids.is_empty() {
            return;
        }
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let total = ids.len();
            let errors = Rc::new(RefCell::new(Vec::new()));
            let (view, seen) = (this.clone(), errors.clone());
            in_lanes(TITLES_AT_ONCE, ids, cx, move |thread_id, mut cx| {
                let (this, engine, errors) = (view.clone(), engine.clone(), seen.clone());
                async move {
                    // The window is gone: nobody waits for the rest.
                    if this.upgrade().is_none() {
                        return;
                    }
                    let id = thread_id.clone();
                    let written: perihelion_engine::Result<bool> = cx
                        .background_spawn(async move {
                            match engine.regenerate_title(&id)? {
                                Some((previous, title)) => {
                                    engine.replace_title(&id, &previous, &title)
                                }
                                None => Ok(false),
                            }
                        })
                        .await;
                    let _ = this.update(&mut cx, |this, cx| {
                        this.regenerating_titles.remove(&thread_id);
                        match written {
                            Ok(_) => this.names_written(&thread_id, cx),
                            // Deleted while it waited for its turn.
                            Err(_)
                                if matches!(
                                    this.engine.store().get_thread(&thread_id),
                                    Ok(None)
                                ) => {}
                            Err(error) => errors.borrow_mut().push(error),
                        }
                        cx.notify();
                    });
                }
            })
            .await;
            let failed = errors.borrow().len();
            let Some(error) = errors.take().into_iter().next() else {
                return;
            };
            let what = if total == 1 {
                "Failed to regenerate thread title".to_owned()
            } else {
                format!("Failed to regenerate {failed} of {total} thread titles")
            };
            let _ = this.update(cx, |this, cx| {
                this.fail(&what, error);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows the title and branch the store now has.
    fn names_written(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if let Ok(Some(thread)) = self.engine.store().get_thread(thread_id)
            && let Some(open) = &mut self.open
            && open.thread.id == *thread_id
        {
            open.thread.title = thread.title;
            open.thread.branch = thread.branch;
        }
        self.reload_projects();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::in_lanes;
    use super::unsaved_tests::{Chats, open_workspace, two_chats};
    use crate::writer::test_server::model_server;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, AsyncApp, TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::{GeneratorKind, TextModel};
    use std::{cell::RefCell, rc::Rc};

    /// Has a model on this computer write `answer` for every kind of text.
    fn written_by(chats: &Chats, answer: serde_json::Value) {
        let body = serde_json::json!({"choices":[
            {"finish_reason":"stop","message":{"content":answer.to_string()}}
        ]});
        let url = model_server(body.to_string());
        let engine = &chats.engine;
        let id = engine
            .add_text_generator(GeneratorKind::Custom, "Local", &url, "")
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.text_generation.model = TextModel::Generator {
            id,
            model: "mini".into(),
        };
        engine.save_settings(&settings).unwrap();
    }

    #[gpui_kit::test]
    async fn work_runs_in_as_many_lanes_as_said_and_all_of_it(cx: &mut TestAppContext) {
        let seen = Rc::new(RefCell::new((0, 0, Vec::new())));
        let counts = seen.clone();
        let work = move |item: usize, cx: AsyncApp| {
            let counts = counts.clone();
            async move {
                {
                    let mut counts = counts.borrow_mut();
                    counts.0 += 1;
                    counts.1 = counts.1.max(counts.0);
                }
                let time = std::time::Duration::from_millis(10 + item as u64 % 3);
                cx.background_executor().timer(time).await;
                let mut counts = counts.borrow_mut();
                counts.0 -= 1;
                counts.2.push(item);
            }
        };
        let all = cx.spawn(async move |mut cx| in_lanes(3, (0..10).collect(), &mut cx, work).await);
        for _ in 0..100 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(1));
            cx.run_until_parked();
        }
        all.await;
        let (running, most, mut done) = seen.take();
        done.sort_unstable();
        assert_eq!((running, most, done), (0, 3, (0..10).collect()));
    }

    #[gpui_kit::test]
    fn a_written_title_replaces_only_the_placeholder(cx: &mut TestAppContext) {
        let chats = two_chats();
        written_by(&chats, serde_json::json!({"title": "Fix the login"}));
        let (_, ws) = open_workspace(&chats, cx);

        ws.update(cx, |ws, cx| {
            ws.write_names(chats.a.clone(), "A".into(), "the login fails".into(), cx);
            // Renamed since: this one's placeholder is no longer its title.
            ws.write_names(chats.b.clone(), "first words".into(), "hello".into(), cx);
        });
        cx.run_until_parked();
        let title = |id| chats.engine.store().get_thread(id).unwrap().unwrap().title;
        assert_eq!(title(&chats.a), "Fix the login");
        assert_eq!(title(&chats.b), "B");
    }

    #[gpui_kit::test]
    fn a_branch_is_renamed_only_after_the_git_step_in_its_folder(cx: &mut TestAppContext) {
        let chats = two_chats();
        written_by(&chats, serde_json::json!({"branch": "Fix login"}));
        let project = chats.engine.projects().unwrap()[0].id.clone();
        let chat = chats
            .engine
            .create_thread(&project, "New chat", perihelion_engine::Isolation::Worktree)
            .unwrap();
        let folder = std::path::PathBuf::from(chat.worktree_path.unwrap());
        let (_, ws) = open_workspace(&chats, cx);
        let busy = ws.read_with(cx, |ws, _| ws.git_busy.clone());
        let branch = || {
            let thread = chats.engine.store().get_thread(&chat.id).unwrap().unwrap();
            thread.branch.unwrap()
        };

        busy.update(cx, |busy, _| busy.insert(folder.clone()));
        ws.update(cx, |ws, cx| {
            ws.write_names(
                chat.id.clone(),
                "New chat".into(),
                "the login fails".into(),
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(chat.branch.as_deref(), Some(branch().as_str()));

        busy.update(cx, |busy, _| busy.remove(&folder));
        cx.executor().advance_clock(super::RENAME_RETRY * 2);
        cx.run_until_parked();
        assert_eq!(branch(), "perihelion/fix-login");
        busy.read_with(cx, |busy, _| assert!(busy.is_empty()));
    }

    #[gpui_kit::test]
    fn an_empty_commit_box_is_written_and_typed_text_is_not_replaced(cx: &mut TestAppContext) {
        let chats = two_chats();
        written_by(
            &chats,
            serde_json::json!({"subject": "Change a", "body": "Why."}),
        );
        let mut settings = chats.engine.settings().unwrap();
        settings.show_git_actions = true;
        chats.engine.save_settings(&settings).unwrap();
        let (window, ws) = open_workspace(&chats, cx);
        cx.update_window(window, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.open_thread(&chats.a, window, cx);
                ws.open_review(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let review = ws.read_with(cx, |ws, _| ws.review.as_ref().unwrap().0.clone());
        let message = review.read_with(cx, |review, _| review.commit_message().clone());
        let mut click = |id: &'static str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let log = || {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(chats.repo.path())
                .args(["log", "-1", "--format=%B"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        click("review-write-message");
        assert_eq!(message.read_with(cx, |m, _| m.value()), "Change a\n\nWhy.");
        cx.update_window(window, |_, window, app| {
            message.update(app, |m, cx| m.set_value("Mine", window, cx));
        })
        .unwrap();
        let mut click = |id: &'static str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        // Asked first: the typed text stays until the answer.
        click("review-write-message");
        assert_eq!(message.read_with(cx, |m, _| m.value()), "Mine");
        cx.update_window(window, |_, window, app| {
            window.close_dialog(app);
            message.update(app, |m, cx| m.set_value("", window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("review-commit", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(log(), "Change a\n\nWhy.");
    }
}
