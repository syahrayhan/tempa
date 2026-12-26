//! Clones running in the background: their progress, "Cancel", and what became
//! of them, as cards in the corner of the window.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::Global;
use perihelion_git::{CloneProgress, CloneStage};

use super::*;

/// How long quitting waits for clones: within GPUI's 200 ms for quit handlers,
/// and past the 50 ms in which a clone notices it was cancelled.
const QUIT_WAIT: Duration = Duration::from_millis(150);

/// Every clone still running, held by the app: one can outlive its window.
/// The channel closes when the clone's background work has ended.
#[derive(Default)]
struct RunningClones(Vec<(Arc<AtomicBool>, async_channel::Receiver<()>)>);

impl Global for RunningClones {}

/// Makes quitting cancel the running clones and wait for git to be stopped.
pub(super) fn init(cx: &mut App) {
    cx.on_app_quit(|cx| {
        let running = std::mem::take(&mut cx.default_global::<RunningClones>().0);
        for (cancel, _) in &running {
            cancel.store(true, Ordering::Relaxed);
        }
        let deadline = cx.background_executor().timer(QUIT_WAIT);
        let ends: Vec<_> = running.iter().map(|(_, ended)| ended.clone()).collect();
        let give_up = cx.background_executor().spawn(async move {
            deadline.await;
            for ended in ends {
                ended.close();
            }
        });
        async move {
            for (_, ended) in running {
                let _ = ended.recv().await;
            }
            drop(give_up);
        }
    })
    .detach();
}

/// Where a clone has got to.
#[derive(Debug)]
enum CloneState {
    Running(CloneProgress),
    Done(ProjectId),
    Failed(SharedString),
    Cancelled,
}

#[derive(Debug)]
pub(super) struct CloneJob {
    id: usize,
    url: String,
    destination: String,
    name: SharedString,
    cancel: Arc<AtomicBool>,
    state: CloneState,
}

/// The window's workspace owns its jobs, so closing it cancels its clones.
impl Drop for CloneJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Workspace {
    /// Clones `url` into `destination` while the app stays usable.
    pub(super) fn start_clone(&mut self, url: String, destination: String, cx: &mut Context<Self>) {
        let id = self.clones.last().map_or(0, |job| job.id + 1);
        let cancel = Arc::new(AtomicBool::new(false));
        let name = perihelion_engine::expand_home(&destination)
            .file_name()
            .map_or_else(|| "repository".into(), |n| n.to_string_lossy().into_owned());
        self.clones.push(CloneJob {
            id,
            url: url.clone(),
            destination: destination.clone(),
            name: name.into(),
            cancel: cancel.clone(),
            state: CloneState::Running(CloneProgress {
                stage: CloneStage::Starting,
                percent: None,
            }),
        });
        let engine = self.engine.clone();
        let (report, progress) = async_channel::unbounded();
        let (running, ended) = async_channel::bounded::<()>(1);
        let clones = &mut cx.default_global::<RunningClones>().0;
        clones.retain(|(_, ended)| !ended.is_closed());
        clones.push((cancel.clone(), ended));
        let done = cx.background_spawn(async move {
            // Dropped when the clone ends, which closes the channel.
            let _running = running;
            engine.clone_project(&url, &destination, &cancel, &mut |progress| {
                let _ = report.try_send(progress);
            })
        });
        cx.spawn(async move |this, cx| {
            while let Ok(progress) = progress.recv().await {
                let kept = this.update(cx, |this, cx| {
                    this.set_clone_state(id, CloneState::Running(progress), cx)
                });
                if kept.is_err() {
                    return;
                }
            }
            let result = done.await;
            let _ = this.update(cx, |this, cx| {
                let state = match result {
                    Ok(project) => {
                        this.reload_projects();
                        CloneState::Done(project.id)
                    }
                    Err(error) => {
                        let cancelled = this
                            .clones
                            .iter()
                            .any(|job| job.id == id && job.cancel.load(Ordering::Relaxed));
                        if cancelled {
                            CloneState::Cancelled
                        } else {
                            CloneState::Failed(error.to_string().into())
                        }
                    }
                };
                this.set_clone_state(id, state, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn set_clone_state(&mut self, id: usize, state: CloneState, cx: &mut Context<Self>) {
        if let Some(job) = self.clones.iter_mut().find(|job| job.id == id) {
            job.state = state;
            cx.notify();
        }
    }

    fn dismiss_clone(&mut self, id: usize, cx: &mut Context<Self>) {
        self.clones.retain(|job| job.id != id);
        cx.notify();
    }

    /// The cards of every clone not yet dismissed.
    pub(super) fn render_clone_jobs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.clones.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        let cards = self.clones.iter().map(|job| {
            let id = job.id;
            let (title, detail) = match &job.state {
                CloneState::Running(progress) => (
                    format!("Cloning {}", job.name),
                    match progress.percent {
                        Some(percent) => format!("{} {percent}%", progress.stage.label()),
                        None => progress.stage.label().to_owned(),
                    },
                ),
                CloneState::Done(_) => (format!("Cloned {}", job.name), job.destination.clone()),
                CloneState::Failed(error) => {
                    (format!("Failed to clone {}", job.name), error.to_string())
                }
                CloneState::Cancelled => (
                    format!("Cancelled cloning {}", job.name),
                    job.destination.clone(),
                ),
            };
            let button = |action: &str, label: &'static str| {
                Button::new(SharedString::from(format!("clone-{action}-{id}")))
                    .xsmall()
                    .outline()
                    .label(label)
            };
            let actions = h_flex().gap_1p5().justify_end();
            let actions = match &job.state {
                CloneState::Running(_) => {
                    let cancel = job.cancel.clone();
                    actions.child(
                        button("cancel", "Cancel")
                            .on_click(move |_, _, _| cancel.store(true, Ordering::Relaxed)),
                    )
                }
                CloneState::Done(project) => {
                    let project = project.clone();
                    actions
                        .child(button("dismiss", "Dismiss").on_click(
                            cx.listener(move |this, _, _, cx| this.dismiss_clone(id, cx)),
                        ))
                        .child(button("open", "Open project").on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.dismiss_clone(id, cx);
                                this.new_thread(&project, window, cx);
                            },
                        )))
                }
                CloneState::Failed(_) | CloneState::Cancelled => {
                    let (url, destination) = (job.url.clone(), job.destination.clone());
                    actions
                        .child(button("dismiss", "Dismiss").on_click(
                            cx.listener(move |this, _, _, cx| this.dismiss_clone(id, cx)),
                        ))
                        .child(button("retry", "Retry").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.dismiss_clone(id, cx);
                                this.start_clone(url.clone(), destination.clone(), cx);
                            },
                        )))
                }
            };
            v_flex()
                .id(("clone-card", id))
                .w(px(320.))
                .p_3()
                .gap_1p5()
                .rounded(cx.theme().radius)
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_md()
                .child(div().text_sm().font_medium().truncate().child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .max_h(px(96.))
                        .overflow_hidden()
                        .child(detail),
                )
                .child(actions)
        });
        Some(
            v_flex()
                .absolute()
                .right(px(16.))
                .bottom(px(16.))
                .gap_2()
                .occlude()
                .children(cards)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn closing_the_window_cancels_its_clones(cx: &mut TestAppContext) {
        let into = tempfile::tempdir().unwrap();
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let to = into.path().join("copy").to_string_lossy().into_owned();
        let cancel = cx.update(|app| {
            owner.update(app, |view, cx| {
                view.start_clone("/nowhere/at/all".into(), to, cx);
                view.clones[0].cancel.clone()
            })
        });
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        drop(owner);
        cx.update(|_| {});
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[gpui_kit::test(iterations = 20)]
    fn quitting_waits_until_running_clones_have_stopped(cx: &mut TestAppContext) {
        let into = tempfile::tempdir().unwrap();
        let parent = into.path().join("made");
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        // Quitting blocks for a random number of steps in tests, which may be
        // too few to start the clone at all.
        cx.executor().set_block_on_ticks(1000..=1000);
        let to = parent.join("copy").to_string_lossy().into_owned();
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.start_clone("/nowhere/at/all".into(), to, cx)
            })
        });
        // A clone outlives the window that started it by up to one poll.
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        drop(owner);
        cx.update(|app| app.shutdown());
        // The clone ran to its end: it made the parent and removed its staging.
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
    }

    #[gpui_kit::test]
    fn a_clone_ends_in_a_card_that_opens_the_project(cx: &mut TestAppContext) {
        let origin = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(origin.path())
            .status()
            .unwrap();
        assert!(status.success());
        let into = tempfile::tempdir().unwrap();
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let clone = |cx: &mut TestAppContext, url: String, name: &str| {
            let to = into.path().join(name).to_string_lossy().into_owned();
            cx.update(|app| owner.update(app, |view, cx| view.start_clone(url, to, cx)));
            cx.run_until_parked();
        };
        clone(cx, origin.path().to_string_lossy().into_owned(), "copy");
        clone(cx, "/nowhere/at/all".into(), "lost");
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(owner.read(app).projects.len(), 2);
            assert!(window.try_find("clone-retry-1").is_some());
            window.click("clone-dismiss-1", app);
            window.render_frame(app);
            window.click("clone-open-0", app);
            window.render_frame(app);
            assert!(owner.read(app).clones.is_empty());
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let open = owner.read(app).open.as_ref().unwrap();
            assert_eq!(open.project.name, "copy");
        });
    }
}
