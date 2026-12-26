//! Where a new chat works: the pick under the composer, and the worktree made
//! when the first message is sent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

use super::toasts::Kind;

const PREPARING: &str = "Preparing worktree…";

impl Workspace {
    /// Whether the worktree of the open chat is being made.
    pub(super) fn making_open(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            let id = &open.thread.id;
            self.strip.making.contains_key(id) || self.actions.waiting.contains_key(id)
        })
    }

    /// Stop, while the open chat's worktree is being made. `false` when none is.
    pub(super) fn stop_making(&mut self) -> bool {
        if let Some(open) = &self.open
            && let Some(wait) = self.actions.waiting.get(&open.thread.id)
        {
            wait.stop.store(true, Ordering::Relaxed);
            return true;
        }
        let Some((stop, _)) = self
            .open
            .as_ref()
            .and_then(|open| self.strip.making.get(&open.thread.id))
        else {
            return false;
        };
        stop.store(true, Ordering::Relaxed);
        // shortcut: a submodule checkout has its own stop flag, which is only
        // set while no other chat is making a worktree.
        if self.strip.making.len() == 1 {
            self.engine.stop_submodule_checkouts();
        }
        true
    }

    /// Makes the worktree `target`'s chat waits for and then starts the turn
    /// there. `false` when another git step holds the project's folder.
    pub(super) fn make_then_launch(
        &mut self,
        target: TurnTarget,
        choice: AgentChoice,
        message: TurnMessage,
        images: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let root = target.workdir.clone();
        // Chats sending at once share the claim; another git step refuses.
        let shared = |making: &HashMap<ThreadId, (Arc<AtomicBool>, PathBuf)>| {
            making.values().any(|(_, held)| *held == root)
        };
        if !shared(&self.strip.making) && !self.claim_folder(&root, cx) {
            return false;
        }
        let thread_id = target.thread_id.clone();
        self.late_picks.remove(&turn::live_key(&thread_id, &choice));
        let stop = Arc::new(AtomicBool::new(false));
        self.strip
            .making
            .insert(thread_id.clone(), (stop.clone(), root.clone()));
        self.preparing.insert(thread_id.clone());
        self.progress(PREPARING);
        self.watch_submodules(cx);
        // The saved draft keeps the message until it is sent or back in the
        // composer: the composer is cleared now, and quitting warns.
        let from_composer = matches!(message, TurnMessage::Composer(_));
        if from_composer {
            self.flush_composer_draft(cx);
            self.sending_draft.insert(thread_id.clone());
        }
        cx.notify();

        let engine = self.engine.clone();
        let turn_choice = choice.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let flag = stop.clone();
            let made = cx
                .background_spawn(async move {
                    // Refused before anything is made for it.
                    engine.check_agent_on(&id, &turn_choice)?;
                    let Some(made) = engine.make_workspace(&id, &flag)? else {
                        return Ok(None);
                    };
                    let workdir = engine.workdir(&made.thread)?;
                    let scripts = engine.worktree_scripts(&made.thread).ok();
                    let warning = engine.take_worktree_warnings(&made.thread.id);
                    Ok::<_, perihelion_engine::Error>(Some((made, workdir, scripts, warning)))
                })
                .await;
            // Before the message leaves, so that the wait can still hand it back.
            if matches!(made, Ok(Some(_))) && !stop.load(Ordering::Relaxed) {
                let action = this.update_in(cx, |this, window, cx| {
                    let action = this.engine.take_worktree_action(&thread_id).ok().flatten();
                    if let Some(action) = &action
                        && !action.run_async
                    {
                        this.hold_for_action(&thread_id, action, stop.clone());
                        // The project's folder is free while the action runs.
                        if this.strip.making.remove(&thread_id).is_some()
                            && !this.strip.making.values().any(|(_, held)| *held == root)
                        {
                            release_git(&this.git_busy.clone(), &root, cx);
                        }
                    }
                    let shown = (this.open.as_ref()).is_some_and(|o| o.thread.id == thread_id);
                    // The open chat moves to the worktree, where the action shows.
                    if action.is_some() && shown {
                        this.reload_projects();
                        this.open_thread_inner(&thread_id, false, window, cx);
                    }
                    action
                });
                if let Ok(Some(action)) = action {
                    let id = thread_id.clone();
                    Self::run_worktree_action(&this, id, action, &stop, cx).await;
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&thread_id);
                if this.strip.making.remove(&thread_id).is_some()
                    && !this.strip.making.values().any(|(_, held)| *held == root)
                {
                    release_git(&this.git_busy.clone(), &root, cx);
                }
                // Only this one's progress goes: what another action said stays.
                let other = this.notice.take().filter(|said| said != PREPARING);
                this.reload_projects();
                if from_composer {
                    this.release_sending_draft(&thread_id, cx);
                }
                match made {
                    Ok(made) => {
                        let mut target = target;
                        let mut message = message;
                        let mut images = images;
                        let unsent = draft_of(&message);
                        let mut after = None;
                        // Stop counts until the turn starts.
                        let stopped = stop.load(Ordering::Relaxed);
                        if let Some((made, workdir, scripts, warning)) = made {
                            target.workdir = workdir.clone();
                            if let TurnMessage::Composer(draft) | TurnMessage::Queued(draft, _) =
                                &mut message
                            {
                                multi_model::rebase_attachments(draft, &root, &workdir);
                                images = split_images(&draft.files, &workdir).0;
                            }
                            let shown = this
                                .open
                                .as_ref()
                                .is_some_and(|open| open.thread.id == thread_id);
                            if shown {
                                this.open_thread_inner(&thread_id, false, window, cx);
                            }
                            if let Some(carried) = made.carried {
                                this.notice =
                                    Some(threads::carried_notice(carried, &made.thread).into());
                            }
                            if let Some(warning) = warning {
                                this.keep_line(Kind::Warning, warning);
                            }
                            if !made.kept.is_empty() {
                                let kept = kept_notice(&made.kept);
                                this.keep_line(
                                    Kind::Warning,
                                    format!("{kept} This chat has a new worktree."),
                                );
                            }
                            after = Some((scripts, workdir, shown));
                        }
                        this.take_late_picks(&mut target, &choice);
                        let task = task_of(&message);
                        let notice = this.notice.take();
                        let started = if stopped {
                            this.notice = Some("Stopped. Nothing was sent.".into());
                            false
                        } else {
                            this.launch_turn(target, choice, message, images, window, cx)
                        };
                        // Told once, so a refusal must neither replace it nor take it along.
                        match (this.notice.take(), notice) {
                            (Some(refused), Some(told)) => {
                                this.keep_line(Kind::Warning, format!("{refused} {told}"));
                            }
                            (refused, told) => this.notice = refused.or(told),
                        }
                        if !started {
                            let why = "Perihelion could not send this message.";
                            this.engine.agent_turn_failed(&thread_id, why);
                            this.not_sent(&thread_id, unsent, task, window, cx);
                        }
                        match after {
                            Some((Some(scripts), _, true)) => {
                                this.start_setup(&scripts, window, cx)
                            }
                            Some((Some(scripts), workdir, false)) => {
                                this.start_setup_in(&thread_id, workdir, &scripts, window, cx)
                            }
                            _ => {}
                        }
                    }
                    Err(error) => {
                        let task = task_of(&message);
                        this.engine
                            .agent_turn_failed(&thread_id, &error.to_string());
                        if stop.load(Ordering::Relaxed) {
                            this.notice = Some("Stopped. No worktree was made.".into());
                        } else {
                            this.fail("Couldn't prepare the worktree", &error);
                            this.ask_about_scripts_again(&thread_id, &error, cx);
                            this.notify_thread(
                                &thread_id,
                                NoticeKind::Failed,
                                "couldn't prepare its worktree",
                                cx,
                            );
                        }
                        if let Some(dispatch) = &task {
                            this.task_run_failed(dispatch, &error.to_string(), cx);
                        }
                        this.not_sent(&thread_id, draft_of(&message), task, window, cx);
                    }
                }
                this.end_wait(&thread_id, cx);
                this.notice = this.notice.take().or(other);
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Puts a message that did not go back into its chat's composer. A
    /// scheduled run's prompt never was there.
    pub(super) fn not_sent(
        &mut self,
        thread_id: &ThreadId,
        draft: ComposerDraft,
        task: Option<Box<perihelion_engine::TaskDispatch>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if task.is_none() {
            self.recover_draft(thread_id, draft, window, cx);
            if self
                .open
                .as_ref()
                .is_some_and(|open| &open.thread.id == thread_id)
            {
                self.flush_composer_draft(cx);
            }
        }
    }

    /// Ends the hold on a chat's saved draft and saves what the chat has now.
    pub(super) fn release_sending_draft(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        self.sending_draft.remove(thread_id);
        if self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == thread_id)
        {
            self.flush_composer_draft(cx);
        } else {
            let draft = self.drafts.get(thread_id).cloned().unwrap_or_default();
            self.persist_composer_draft(thread_id, &draft);
        }
    }

    /// Folders with a terminal open: no worktree goes from under one.
    pub(super) fn terminal_folders(&self) -> Vec<PathBuf> {
        self.terminals
            .iter()
            .filter(|(_, tabs)| !tabs.is_empty())
            .map(|(dir, _)| dir.clone())
            .collect()
    }

    /// Changes where the open chat, not started yet, will work.
    pub(super) fn choose_workspace(
        &mut self,
        choice: WorkspaceChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_use = self.terminal_folders();
        self.change_workspace(
            "Couldn't change the workspace",
            move |engine, thread_id| engine.set_workspace_choice(thread_id, choice, &in_use),
            window,
            cx,
        );
    }

    /// Runs a branch menu step on the open chat off the UI thread and shows
    /// the chat again, whose folder it may have changed.
    pub(super) fn change_workspace(
        &mut self,
        failure: &'static str,
        step: impl FnOnce(&Engine, &ThreadId) -> perihelion_engine::Result<Vec<String>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        if self.preparing.contains(&thread_id) || !self.claim_folder(&workdir, cx) {
            return;
        }
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx.background_spawn(async move { step(&engine, &id) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                release_git(&this.git_busy.clone(), &workdir, cx);
                match result {
                    Ok(kept) if !kept.is_empty() => {
                        this.keep_line(Kind::Warning, kept_notice(&kept))
                    }
                    Ok(_) => {}
                    Err(error) => this.fail_and_keep(failure, error),
                }
                this.reload_projects();
                if this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread_id)
                {
                    this.open_thread_inner(&thread_id, false, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Tells what interrupted attempts left on disk.
fn kept_notice(kept: &[String]) -> String {
    format!(
        "Kept {}: an interrupted attempt left work there.",
        kept.join(", ")
    )
}

pub(super) fn task_of(message: &TurnMessage) -> Option<Box<perihelion_engine::TaskDispatch>> {
    match message {
        TurnMessage::Task(dispatch) => Some(dispatch.clone()),
        _ => None,
    }
}

pub(super) fn draft_of(message: &TurnMessage) -> ComposerDraft {
    match message {
        TurnMessage::Composer(draft) | TurnMessage::Queued(draft, _) => draft.clone(),
        TurnMessage::Text(text)
        | TurnMessage::Typed(text)
        | TurnMessage::CarryOn(text)
        | TurnMessage::Request { text, .. } => ComposerDraft {
            text: text.clone(),
            ..ComposerDraft::default()
        },
        TurnMessage::Task(_) | TurnMessage::Compact(_) => ComposerDraft::default(),
    }
}
