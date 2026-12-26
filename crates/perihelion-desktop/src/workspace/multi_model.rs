//! One prompt to several models: Shift-click picks them in a new chat's model
//! picker, and sending starts one chat on its own worktree per model.

use std::path::Path;

use super::*;

/// One picked model: the agent's provider scope and the model id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModelPick {
    pub(super) scope: String,
    pub(super) model: String,
    pub(super) label: String,
}

/// Adds `pick` to `picks`, or removes it when already there.
fn toggled(mut picks: Vec<ModelPick>, pick: ModelPick) -> Vec<ModelPick> {
    let same = |p: &ModelPick| p.scope == pick.scope && p.model == pick.model;
    if picks.iter().any(same) {
        picks.retain(|p| !same(p));
    } else {
        picks.push(pick);
    }
    picks
}

/// Attached files named relative to the chat's folder, which the new worktree
/// does not have, are named by their full path.
pub(super) fn rebase_attachments(draft: &mut ComposerDraft, from: &Path, to: &Path) {
    for file in &mut draft.files {
        if Path::new(file.as_str()).is_absolute() || to.join(file.as_str()).exists() {
            continue;
        }
        let full = from.join(file.as_str()).to_string_lossy().into_owned();
        if let Some(origin) = draft.attachment_origins.remove(file.as_str()) {
            draft.attachment_origins.insert(full.clone(), origin);
        }
        *file = full;
    }
}

impl Workspace {
    /// Whether the open chat can send to several models: new, and in a Git project.
    pub(super) fn offers_several_models(&self) -> bool {
        !self.holding_send()
            && self.open.as_ref().is_some_and(|open| {
                open.items.is_empty() && open.running.is_none() && open.repository == Some(true)
            })
    }

    /// The models the open chat sends to, when more than one.
    pub(super) fn several_models(&self) -> Option<&[ModelPick]> {
        let open = self.open.as_ref()?;
        let picks = self.multi_models.get(&open.thread.id)?;
        self.offers_several_models().then_some(picks.as_slice())
    }

    /// Whether models are picked in a chat whose project is not read yet, so
    /// that a send cannot tell where they would go.
    pub(super) fn several_models_unknown(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            open.items.is_empty()
                && open.running.is_none()
                && open.repository.is_none()
                && self.multi_models.contains_key(&open.thread.id)
        })
    }

    /// A plain pick ends the open chat's set.
    pub(super) fn clear_model_picks(&mut self) {
        if let Some(open) = &self.open {
            self.multi_models.remove(&open.thread.id);
        }
    }

    /// Shift-click on a model: adds it to the set, or takes it out.
    pub(super) fn toggle_model_pick(&mut self, pick: ModelPick, cx: &mut Context<Self>) {
        // The sent chat takes no picks, see `holding_send`.
        if self.holding_send() {
            return;
        }
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let current = self.several_models().map_or_else(
            || {
                let model = self.active_model().unwrap_or_default();
                let label = self
                    .model_choices()
                    .into_iter()
                    .find(|(id, _)| *id == model)
                    .map_or_else(|| model_label(&model), |(_, label)| label);
                self.picked_agent()
                    .map(|agent| ModelPick {
                        scope: agent.provider_scope(),
                        model,
                        label,
                    })
                    .into_iter()
                    .collect()
            },
            <[ModelPick]>::to_vec,
        );
        let mut picks = toggled(current, pick);
        // One model left that can't be picked stays a set of one: sending must
        // not fall back to another agent.
        let stays = picks.len() > 1
            || picks.first().is_some_and(|left| {
                !self.agents.iter().any(|agent| {
                    agent.provider_scope() == left.scope
                        && composer_pick_allowed(&self.engine, agent)
                        && !self.off_here(agent)
                })
            });
        if stays {
            self.multi_models.insert(thread, picks);
        } else {
            self.multi_models.remove(&thread);
            if let Some(left) = picks.pop() {
                self.pick_model(&left.scope, left.model, cx);
            }
        }
        cx.notify();
    }

    /// Sends `draft` to every picked model, each in a new chat on a worktree
    /// of its own. This chat stays empty; a model that cannot start keeps its
    /// place in the set and gets the message back into the composer.
    pub(super) fn send_to_models(
        &mut self,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(open), Some(picks)) = (&self.open, self.several_models()) else {
            return;
        };
        let source = open.thread.id.clone();
        let from = open.workdir.clone();
        let project = open.project.id.clone();
        let picks = picks.to_vec();
        // The pick the composer's effort and other options belong to.
        let current = (
            self.picked_agent().map(AgentChoice::provider_scope),
            self.active_model().unwrap_or_default(),
        );
        let current_model = self.selected_model.clone();
        let current_options = self.selected_options.clone();
        let title = title_from(&draft.prompt());
        let mut failed: Vec<(ModelPick, String)> = Vec::new();
        let mut targets = Vec::new();
        for pick in picks {
            let choice = self.agents.iter().find(|agent| {
                agent.provider_scope() == pick.scope && composer_pick_allowed(&self.engine, agent)
            });
            match choice {
                Some(choice) if self.off_here(choice) => {
                    failed.push((pick, "its agent is turned off for this project".to_owned()));
                }
                Some(choice) if can_compare(choice) => targets.push((pick, choice.clone())),
                _ => failed.push((pick, "its agent isn't set up".to_owned())),
            }
        }
        // The modes of the press, not those the composer shows next. A permission
        // mode picked in a new chat itself counts: it is that chat's own.
        let (mode, interaction) = (self.runtime_mode, self.interaction_mode);
        // The saved draft stays until the chats start, so quitting keeps the
        // message. A restart only puts it in the composer; nothing sends it.
        self.flush_composer_draft(cx);
        self.sending_draft.insert(source.clone());
        // Holds the composer: nothing sends twice while the worktrees are made.
        self.preparing.insert(source.clone());
        self.watch_submodules(cx);
        self.clear_composer(window, cx);
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut made = Vec::new();
            for (pick, choice) in targets {
                let (engine, project) = (engine.clone(), project.clone());
                let from_chat = source.clone();
                let name = format!("{title} \u{b7} {}", pick.label);
                let is_current = current.0.as_ref() == Some(&pick.scope) && current.1 == pick.model;
                let (model, options) = if is_current {
                    (current_model.clone(), current_options.clone())
                } else {
                    let model = Some(pick.model.clone()).filter(|model| !model.is_empty());
                    (model, HashMap::new())
                };
                let thread = cx
                    .background_spawn(async move {
                        let thread =
                            engine.create_worktree_thread(&project, &name, Some(&from_chat))?;
                        // Before the setup scripts are read: the mode decides
                        // whether they ask.
                        let ready = (engine.set_chat_runtime_mode(&thread.id, mode))
                            .and_then(|()| engine.workdir(&thread));
                        match ready {
                            Ok(workdir) => {
                                let scripts = engine.worktree_scripts(&thread).ok();
                                Ok((thread, workdir, scripts))
                            }
                            Err(error) => {
                                let _ = engine.delete_thread(&thread.id, true);
                                Err(error)
                            }
                        }
                    })
                    .await;
                // Any reload lists it from now on, but it is no empty chat to
                // write in: the message is on its way, and who opens it sees
                // what it runs with.
                if let Ok((thread, ..)) = &thread {
                    let _ = this.update(cx, |this, _| {
                        this.preparing.insert(thread.id.clone());
                        this.thread_models.insert(
                            thread.id.clone(),
                            ChatModelChoice {
                                agent_id: pick.scope.clone(),
                                model: model.clone(),
                                options: options.clone(),
                            },
                        );
                        this.last_runs.insert(
                            thread.id.clone(),
                            last_run::LastRun {
                                scope: pick.scope.clone(),
                                model: model.clone(),
                                options: Vec::new(),
                                interaction,
                            },
                        );
                    });
                }
                made.push((pick, choice, model, options, thread));
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&source);
                this.sending_draft.remove(&source);
                this.reload_projects();
                let mut started = 0;
                let mut sent = Vec::new();
                for (pick, choice, model, options, thread) in made {
                    let (thread, workdir, scripts) = match thread {
                        Ok(made) => made,
                        Err(error) => {
                            failed.push((pick, error.to_string()));
                            continue;
                        }
                    };
                    this.preparing.remove(&thread.id);
                    if (this.open.as_ref()).is_some_and(|open| open.thread.id == thread.id) {
                        this.interaction_mode = interaction;
                    }
                    // What was picked there meanwhile is for the next message.
                    if let Some(run) = this.last_runs.get_mut(&thread.id) {
                        run.interaction = interaction;
                    }
                    let mut message = draft.clone();
                    rebase_attachments(&mut message, &from, &workdir);
                    let (images, _) = split_images(&message.files, &workdir);
                    let mut target = TurnTarget {
                        thread_id: thread.id.clone(),
                        workdir: workdir.clone(),
                        model,
                        options: options.into_iter().collect(),
                    };
                    this.take_late_picks(&mut target, &choice);
                    if this.launch_turn(
                        target,
                        choice,
                        TurnMessage::Composer(message),
                        images,
                        window,
                        cx,
                    ) {
                        started += 1;
                        sent.push(thread.id.clone());
                        if let Some(scripts) = &scripts {
                            this.start_setup_in(&thread.id, workdir, scripts, window, cx);
                        }
                    } else {
                        let why = this.notice.take().unwrap_or_default();
                        failed.push((pick, why.to_string()));
                        this.drop_unused(thread.id, window, cx);
                    }
                }
                this.hold_draft_for_waits(&source, &sent);
                this.report_models(&source, started, failed, draft, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes a new chat and its worktree away that nothing went to, unless the
    /// user is there already or wrote in it.
    pub(super) fn drop_unused(
        &mut self,
        id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.engine.store().list_items(&id);
        let used = self.open.as_ref().is_some_and(|open| open.thread.id == id)
            || self.drafts.contains_key(&id)
            || !items.is_ok_and(|items| items.is_empty());
        if !used {
            self.remove_thread(id, true, window, cx);
        }
    }

    fn report_models(
        &mut self,
        source: &ThreadId,
        started: usize,
        failed: Vec<(ModelPick, String)>,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut said = format!(
            "Started {started} {} in the background.",
            if started == 1 { "chat" } else { "chats" }
        );
        if !failed.is_empty() {
            for (pick, why) in &failed {
                said.push_str(&format!(" Couldn't start {}: {why}.", pick.label));
            }
            // They stay picked here, even one alone, so that sending again
            // goes to them and never to a model that already ran.
            let left = failed.into_iter().map(|(pick, _)| pick).collect();
            self.multi_models.insert(source.clone(), left);
            self.recover_draft(source, draft, window, cx);
        } else {
            self.multi_models.remove(source);
            // What the composer holds now replaces the sent message on disk.
            if self
                .open
                .as_ref()
                .is_some_and(|open| open.thread.id == *source)
            {
                self.flush_composer_draft(cx);
            } else {
                let parked = self.drafts.get(source).cloned().unwrap_or_default();
                self.persist_composer_draft(source, &parked);
            }
        }
        self.notice = Some(said.into());
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(scope: &str, model: &str) -> ModelPick {
        ModelPick {
            scope: scope.into(),
            model: model.into(),
            label: model.into(),
        }
    }

    #[test]
    fn shift_click_adds_a_model_and_takes_it_out_again() {
        let two = toggled(vec![pick("a", "one")], pick("b", "one"));
        assert_eq!(two, vec![pick("a", "one"), pick("b", "one")]);
        assert_eq!(toggled(two, pick("a", "one")), vec![pick("b", "one")]);
    }

    #[test]
    fn a_file_the_worktree_lacks_is_attached_by_its_full_path() {
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        std::fs::write(to.path().join("tracked.rs"), "x").unwrap();
        let mut draft = ComposerDraft {
            files: vec!["tracked.rs".into(), "new.png".into()],
            ..ComposerDraft::default()
        };
        rebase_attachments(&mut draft, from.path(), to.path());
        assert_eq!(draft.files[0], "tracked.rs");
        assert_eq!(
            draft.files[1],
            from.path().join("new.png").to_string_lossy()
        );
    }
}
