//! Git actions on the open thread: branches, push, fetch and pull requests.

use super::*;
use perihelion_engine::Background;

impl Workspace {
    /// The auto-fetch interval in effect.
    fn auto_fetch_secs(&self) -> u64 {
        Background::of(&self.settings).git_fetch_secs.into()
    }

    /// Fetches origin on the `auto_fetch_secs` interval while the current
    /// thread stays open, the first time right away with `at_once`; a newer
    /// `revision` or another call ends the loop.
    pub(super) fn start_auto_fetch(&mut self, at_once: bool, cx: &mut Context<Self>) {
        self._auto_fetch = gpui_kit::Task::ready(());
        let secs = self.auto_fetch_secs();
        let Some(open) = &self.open else { return };
        if secs == 0 {
            return;
        }
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        let engine = self.engine.clone();
        self._auto_fetch = cx.spawn(async move |this, cx| {
            let mut wait = if at_once { 0 } else { secs };
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(wait))
                    .await;
                wait = secs;
                let Ok(Some((background, host_power))) = this.update(cx, |this, cx| {
                    (this.revision == revision).then(|| (this.background_work(cx), this.host_power))
                }) else {
                    break;
                };
                let Some(background) = background else {
                    continue;
                };
                let (engine, id) = (engine.clone(), thread_id.clone());
                let fetched = cx
                    .background_spawn(async move {
                        let allowed = background.allows(host_power());
                        // Best effort: offline or remote-less repos just skip
                        // the round.
                        if allowed {
                            let _ = engine.fetch_origin(&id);
                        }
                        allowed
                    })
                    .await;
                if !fetched {
                    continue;
                }
                let refreshed = this.update(cx, |this, cx| {
                    if this.revision == revision {
                        this.refresh_side_data(cx);
                    }
                });
                if refreshed.is_err() {
                    break;
                }
            }
        });
    }

    /// Takes `workdir` for a step that rewrites its files, or says why it cannot. Free it
    /// with [`release_git`].
    pub(super) fn claim_folder(
        &mut self,
        workdir: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> bool {
        let taken = self.git_busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(workdir.to_path_buf())
        });
        if !taken {
            self.notice = Some(ANOTHER_GIT_STEP.into());
            cx.notify();
        }
        taken
    }

    pub(super) fn checkout(&mut self, branch: String, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        let revision = self.revision;
        if !self.claim_folder(&workdir, cx) {
            return;
        }
        let busy = self.git_busy.clone();
        self.notice = Some(format!("Switching to {branch}…").into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.checkout_branch(&thread_id, &branch).map(|_| branch)
                })
                .await;
            release_git(&busy, &workdir, cx);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(branch) => {
                        this.notice = Some(format!("Switched to {branch}.").into());
                        if this.revision == revision {
                            this.reload_open_thread();
                            this.refresh_side_data(cx);
                        }
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't switch branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn push_branch(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let named = self.main_repository_prefix();
        self.notice = Some("Pushing…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.push_branch(&thread_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(output) => {
                        let line = output.lines().find(|line| !line.trim().is_empty());
                        let told = match line {
                            Some(line) => format!("Pushed. {}", line.trim()),
                            None => "Pushed.".into(),
                        };
                        this.notice = Some(format!("{named}{told}").into());
                        this.refresh_side_data(cx);
                    }
                    Err(error) => this.fail(&format!("{named}Couldn't push"), error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the new-branch bar, or closes it.
    pub(super) fn toggle_branch_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_bar_open = !self.branch_bar_open;
        if self.branch_bar_open {
            self.branch_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.branch_input
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn create_branch_from_input(&mut self, cx: &mut Context<Self>) {
        let name = self.branch_input.read(cx).value().trim().to_string();
        let Some(open) = &self.open else { return };
        if name.is_empty() {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        self.branch_bar_open = false;
        self.notice = Some(format!("Creating {name}…").into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.create_branch(&thread_id, &name, None).map(|_| name)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(name) => {
                        this.notice = Some(format!("Created and switched to {name}.").into());
                        if this.revision == revision {
                            this.reload_open_thread();
                            this.refresh_side_data(cx);
                        }
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't create the branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn fetch_origin(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        self.notice = Some("Fetching origin…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.fetch_origin(&thread_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.notice = Some("Fetched origin.".into());
                        if this.revision == revision {
                            this.refresh_side_data(cx);
                        }
                    }
                    Err(error) => this.fail("Couldn't fetch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the open chat can start a git step: nothing may be writing to
    /// its folder, and one step runs at a time.
    pub(super) fn git_step_blocked(&self, open: &OpenThread, cx: &App) -> bool {
        self.preparing_open()
            || self.publishing.contains(&open.thread.id)
            || self.git_busy.read(cx).contains(&open.workdir)
            || self.projects.iter().any(|entry| {
                entry.project.id == open.project.id
                    && entry.threads.iter().any(|thread| {
                        thread.worktree_path == open.thread.worktree_path
                            && matches!(
                                thread.status,
                                ThreadStatus::Running | ThreadStatus::NeedsApproval
                            )
                    })
            })
    }

    /// Pushes `branch`, after a commit of what is there with `commit`, and
    /// opens a pull request with `open_pr`. Both are named after the chat.
    pub(super) fn publish(
        &mut self,
        branch: String,
        commit: bool,
        open_pr: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        if self.git_step_blocked(open, cx) {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let title = open.thread.title.clone();
        let open_workdir = open.workdir.clone();
        let revision = self.revision;
        let repository = self.main_repository_prefix();
        self.publishing.insert(thread_id.clone());
        self.git_busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(open_workdir.clone())
        });
        self.notice = Some("Publishing the branch…".into());
        cx.notify();
        let saves = commit.then(|| save_pending(&open_workdir, cx));
        let (busy, claimed) = (self.git_busy.clone(), open_workdir);
        cx.spawn(async move |this, cx| {
            let id = thread_id.clone();
            let saved = match saves {
                Some(saves) => saves.await,
                None => Ok(()),
            };
            let result = match saved {
                Err(error) => Err(perihelion_engine::Error::Invalid(error)),
                Ok(()) => {
                    cx.background_spawn(async move {
                        let named = |wanted: bool| wanted.then_some(title.as_str());
                        engine.publish(&id, &branch, named(commit), named(open_pr))
                    })
                    .await
                }
            };
            // Freed even when this window is gone.
            release_git(&busy, &claimed, cx);
            let _ = this.update(cx, |this, cx| {
                this.publishing.remove(&thread_id);
                match result {
                    Ok(Some(url)) => {
                        this.notice =
                            Some(format!("{repository}Pull request created: {url}").into());
                        if this.settings.open_pr_in_browser {
                            let _ = crate::links::open_url(&url, cx);
                        }
                    }
                    Ok(None) => this.notice = Some(format!("{repository}Pushed.").into()),
                    Err(error) => {
                        this.fail(&format!("{repository}Couldn't finish the git step"), error)
                    }
                }
                // An earlier step may have worked even if a later one failed.
                if this.revision == revision {
                    this.refresh_side_data(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Whether the branch has a pull request that can still take its commits.
pub(super) fn has_open_pr(open: &OpenThread) -> bool {
    open.current_pr
        .as_ref()
        .is_some_and(|pr| pr.state == "OPEN")
}
