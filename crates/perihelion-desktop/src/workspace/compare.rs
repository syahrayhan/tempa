//! Best-of-N: one task sent to several agents at once, each in a worktree of
//! its own, compared side by side in the review.

use perihelion_engine::{MAX_COMPARE_AGENTS, MIN_COMPARE_AGENTS};

use super::*;
use crate::review_view::{CompareEntry, CompareStrip};

impl Workspace {
    /// Opens the compare bar with `task` (the text after `/compare`) and the
    /// default agent picks.
    pub(super) fn open_compare_bar(
        &mut self,
        task: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.is_none() && self.projects.is_empty() {
            self.notice = Some("Open a project before comparing agents.".into());
            cx.notify();
            return;
        }
        self.panel = Panel::Chat;
        self.delegate_bar_open = false;
        self.compare_bar_open = true;
        let installed: Vec<&str> = self
            .agents
            .iter()
            .filter(|a| can_compare(a) && !self.off_here(a))
            .map(|a| a.id.as_str())
            .collect();
        self.compare_picks
            .retain(|id| installed.contains(&id.as_str()));
        if self.compare_picks.len() < MIN_COMPARE_AGENTS {
            self.compare_picks =
                default_compare_picks(&self.agents, self.agent_ix, 3, &self.off_providers);
        }
        // Its agents start in chats of their own.
        let quoted = cite::written_out(task, &self.attached_references);
        self.take_cites(task);
        let task = quoted;
        self.compare_input.update(cx, |state, cx| {
            state.set_value(task, window, cx);
            state.focus(window, cx);
        });
        if self.compare_picks.len() < MIN_COMPARE_AGENTS {
            self.notice = Some(
                "Comparing needs at least two agents that are installed and signed in. Set one up in Settings → Providers."
                    .into(),
            );
        }
        cx.notify();
    }

    /// Adds or removes an agent from the compare bar's picks.
    pub(super) fn toggle_compare_pick(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        if let Some(ix) = self.compare_picks.iter().position(|id| id == agent_id) {
            self.compare_picks.remove(ix);
        } else if self.compare_picks.len() < MAX_COMPARE_AGENTS {
            self.compare_picks.push(agent_id.to_string());
        } else {
            self.notice =
                Some(format!("Compare at most {MAX_COMPARE_AGENTS} agents at once.").into());
        }
        cx.notify();
    }

    /// Creates one worktree thread per picked agent and sends each the task.
    pub(super) fn run_comparison_from_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = self.compare_input.read(cx).value().trim().to_string();
        if task.is_empty() {
            return;
        }
        if self.refuses_long_text(&task, cx) {
            return;
        }
        let picks: Vec<AgentChoice> = self
            .compare_picks
            .iter()
            .filter_map(|id| {
                (self.agents.iter()).find(|a| &a.id == id && can_compare(a) && !self.off_here(a))
            })
            .cloned()
            .collect();
        if picks.len() < MIN_COMPARE_AGENTS {
            self.notice = Some(
                format!(
                    "Pick {MIN_COMPARE_AGENTS} to {MAX_COMPARE_AGENTS} agents that are installed and signed in to compare."
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let project_id = self
            .open
            .as_ref()
            .map(|open| open.project.id.clone())
            .or_else(|| self.projects.first().map(|entry| entry.project.id.clone()));
        let Some(project_id) = project_id else {
            self.notice = Some("Open a project before comparing agents.".into());
            cx.notify();
            return;
        };
        self.compare_bar_open = false;
        self.notice = None;
        let engine = self.engine.clone();
        let prompt = task.clone();
        let agents = picks.clone();
        self.watch_submodules(cx);
        // Every compared chat runs in the composer's mode.
        let mode = self.runtime_mode;
        let from = (self.open.as_ref())
            .filter(|open| open.project.id == project_id)
            .map(|open| open.thread.id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let comparison =
                        engine.start_comparison(&project_id, &prompt, &agents, from.as_ref())?;
                    for candidate in &comparison.candidates {
                        engine.set_chat_runtime_mode(&candidate.thread_id, mode)?;
                    }
                    let targets = comparison
                        .candidates
                        .iter()
                        .map(|candidate| {
                            let thread = engine.thread_view(&candidate.thread_id)?.thread;
                            Ok((candidate.clone(), engine.workdir(&thread)?))
                        })
                        .collect::<perihelion_engine::Result<Vec<_>>>()?;
                    Ok::<_, perihelion_engine::Error>((comparison, targets))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match result {
                    Ok((comparison, targets)) => {
                        if let Some((first, _)) = targets.first() {
                            this.open_thread(&first.thread_id, window, cx);
                        }
                        let mut started = 0;
                        for (candidate, workdir) in targets {
                            let Some(choice) = picks.iter().find(|a| a.id == candidate.agent_id)
                            else {
                                continue;
                            };
                            let target = TurnTarget {
                                thread_id: candidate.thread_id.clone(),
                                workdir,
                                model: None,
                                options: Vec::new(),
                            };
                            if this.launch_turn(target, choice.clone(), TurnMessage::Typed(task.clone()), Vec::new(), window, cx) {
                                started += 1;
                            }
                        }
                        this.notice = Some(
                            format!(
                                "Sent the task to {started} of {} agents. Open Review to compare their results.",
                                comparison.candidates.len()
                            )
                            .into(),
                        );
                        this.compare_input
                            .update(cx, |state, cx| state.set_value("", window, cx));
                    }
                    Err(error) => {
                        this.fail("Couldn't start the comparison", error);
                        this.compare_bar_open = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reads the comparison the open thread belongs to (a key-value lookup).
    pub(super) fn load_open_comparison(&mut self) {
        self.open_comparison = self.open.as_ref().and_then(|open| {
            self.engine
                .comparison_for_thread(&open.thread.id)
                .unwrap_or_else(|error| {
                    log::warn!("couldn't read the thread's comparison: {error}");
                    None
                })
        });
    }

    /// Reloads the candidates' state off the UI thread and shows it in the
    /// review's compare strip.
    pub(super) fn refresh_compare_strip(&mut self, cx: &mut Context<Self>) {
        let Some((review, _)) = &self.review else {
            return;
        };
        let review = review.downgrade();
        let Some(open) = &self.open else { return };
        let Some(comparison) = self.open_comparison.clone() else {
            let _ = review.update(cx, |review, cx| review.set_comparison(None, cx));
            return;
        };
        let current = open.thread.id.clone();
        let engine = self.engine.clone();
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_spawn({
                    let comparison = comparison.clone();
                    async move { engine.comparison_status(&comparison) }
                })
                .await;
            let entries = match status {
                Ok(status) => status
                    .into_iter()
                    .map(|s| CompareEntry {
                        thread_id: s.candidate.thread_id,
                        label: s.candidate.agent_label.into(),
                        status: s.thread.status,
                        files_changed: s.files_changed,
                        additions: s.additions,
                        deletions: s.deletions,
                    })
                    .collect(),
                Err(error) => {
                    log::warn!("couldn't read the comparison's candidates: {error}");
                    return;
                }
            };
            let strip = CompareStrip {
                comparison_id: comparison.id,
                current,
                winner: comparison.winner,
                entries,
            };
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision {
                    let _ = review.update(cx, |review, cx| review.set_comparison(Some(strip), cx));
                }
            });
        })
        .detach();
    }

    /// Opens another candidate of the comparison in the review.
    pub(super) fn show_candidate(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_thread(thread_id, window, cx);
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id)
        {
            self.open_review(window, cx);
        }
    }

    /// Keeps `thread_id`'s result and archives the other candidates.
    pub(super) fn pick_candidate(
        &mut self,
        comparison_id: &str,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.engine.pick_comparison_winner(comparison_id, thread_id) {
            Ok(pick) => {
                let label = pick
                    .comparison
                    .candidate(thread_id)
                    .map_or("the agent", |c| c.agent_label.as_str())
                    .to_string();
                let archived = pick.archived.len();
                self.reload_projects();
                if self
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == *thread_id)
                {
                    self.load_open_comparison();
                    self.refresh_compare_strip(cx);
                } else {
                    self.show_candidate(thread_id, window, cx);
                }
                self.notice = Some(
                    format!(
                        "Kept {label}'s result. Archived {archived} other {}; their worktrees stay on disk.",
                        if archived == 1 { "attempt" } else { "attempts" }
                    )
                    .into(),
                );
            }
            Err(error) => self.fail("Couldn't keep this result", error),
        }
        cx.notify();
    }
}
