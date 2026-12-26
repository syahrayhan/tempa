//! Runs the storage cleanup rules, at launch, every hour and on "Delete now",
//! and "Remove unused", keeping clear of every folder something is using.

use super::*;
use perihelion_core::now_ms;
use perihelion_engine::{CleanupPlan, CleanupScope, RemovalClaim};
use std::path::Path;

const EVERY: Duration = Duration::from_secs(60 * 60);
/// Lets the launch settle first.
const FIRST_AFTER: Duration = Duration::from_secs(60);

/// Folders held for one removal, for git steps and for agents and terminals.
pub(super) struct Hold {
    in_use: Vec<PathBuf>,
    /// The app's set, so that a window that closes meanwhile frees them too.
    busy: GitBusy,
    pub(super) taken: Vec<PathBuf>,
    claim: RemovalClaim,
}

impl Hold {
    pub(super) fn release<C: gpui_kit::AppContext>(self, cx: &mut C) {
        drop(self.claim);
        for dir in &self.taken {
            release_git(&self.busy, dir, cx);
        }
    }
}

impl Workspace {
    pub(super) fn start_cleanup(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = FIRST_AFTER;
            loop {
                cx.background_executor().timer(wait).await;
                wait = EVERY;
                let due = this.update(cx, |this, cx| {
                    this.prune_old_tool_calls(cx);
                    if this.engine.cleanup_enabled() {
                        this.run_cleanup(CleanupScope::Rules, None, cx);
                    }
                });
                if due.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Runs the cleanup. `only` are the worktrees the user agreed to, by hand.
    pub(super) fn run_cleanup(
        &mut self,
        scope: CleanupScope,
        only: Option<std::collections::HashSet<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let in_use = self.folders_in_use(cx);
        cx.spawn(async move |this, cx| {
            let planner = engine.clone();
            let planned = cx
                .background_spawn(async move {
                    planner.plan_cleanup(scope, &in_use, now_ms(), &perihelion_git::current_pr)
                })
                .await;
            let result = match planned {
                Err(error) => Err(error),
                Ok(CleanupPlan {
                    mut report,
                    candidates,
                }) => {
                    let mut failed = None;
                    let agreed =
                        |dirs: &[PathBuf]| only.as_ref().is_none_or(|only| only.contains(&dirs[0]));
                    for candidate in candidates.into_iter().filter(|c| agreed(&c.dirs)) {
                        // The folders' use is read again and the folders are
                        // taken in one step, so nothing starts in between.
                        let Ok(hold) =
                            this.update(cx, |this, cx| this.hold_for_removal(&candidate.dirs, cx))
                        else {
                            // The window closed: remove nothing more.
                            return;
                        };
                        let Some(hold) = hold else {
                            engine.keep_busy(&candidate, &mut report);
                            continue;
                        };
                        let engine = engine.clone();
                        let Hold {
                            in_use,
                            busy,
                            taken,
                            claim,
                        } = hold;
                        let (next, outcome) = cx
                            .background_spawn(async move {
                                let outcome = engine.remove_candidate(
                                    &candidate,
                                    &in_use,
                                    now_ms(),
                                    &mut report,
                                );
                                drop(claim);
                                (report, outcome)
                            })
                            .await;
                        report = next;
                        for dir in &taken {
                            release_git(&busy, dir, cx);
                        }
                        if let Err(error) = outcome {
                            failed = Some(error);
                            break;
                        }
                    }
                    let Ok(in_use) = this.update(cx, |this, cx| this.folders_in_use(cx)) else {
                        return;
                    };
                    let engine = engine.clone();
                    match failed {
                        Some(error) => Err(error),
                        None => {
                            cx.background_spawn(async move {
                                engine.finish_cleanup(report, &in_use, only.as_ref(), now_ms())
                            })
                            .await
                        }
                    }
                }
            };
            let result = result.map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                this.show_cleanup(result, cx);
            });
        })
        .detach();
    }

    /// Takes the worktrees that go with the chat `id`, for its removal. `None`,
    /// with a notice, while something else has one of them.
    pub(super) fn hold_worktrees_of(
        &mut self,
        id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<Hold> {
        let dirs = match self.worktrees_that_go(id) {
            Ok(dirs) => dirs,
            Err(error) => {
                self.fail("Couldn't read the chat's folders", error);
                cx.notify();
                return None;
            }
        };
        // It would lose the files under it, or put new ones back.
        let runs = self.terminals.iter().any(|(at, tabs)| {
            dirs.iter().any(|dir| at.starts_with(dir))
                && tabs.iter().any(|tab| tab.read(cx).is_busy())
        });
        let hold = if runs {
            None
        } else {
            self.hold_for_removal(&dirs, cx)
        };
        if hold.is_none() {
            self.notice = Some(
                if runs {
                    "A terminal of this chat still runs something. Stop it, then try again."
                } else {
                    "Perihelion is working in this chat's folder. Try again in a moment."
                }
                .into(),
            );
            cx.notify();
        }
        hold
    }

    /// The worktrees that go with the chat `id`; none while another chat works
    /// in them.
    fn worktrees_that_go(&self, id: &ThreadId) -> perihelion_engine::Result<Vec<PathBuf>> {
        match self.engine.store().get_thread(id)? {
            Some(thread) if !self.engine.shares_worktree(&thread)? => {
                self.engine.made_thread_worktrees(&thread)
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Takes `dirs` for a removal; `None` when a git step or another cleanup
    /// has one of them.
    pub(super) fn hold_for_removal(
        &mut self,
        dirs: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> Option<Hold> {
        let in_use = self.folders_in_use(cx);
        let claim = self.engine.claim_removal(dirs)?;
        let taken = dirs.to_vec();
        if taken.iter().any(|dir| self.git_busy.read(cx).contains(dir)) {
            return None;
        }
        self.git_busy.update(cx, |busy, cx| {
            busy.extend(taken.iter().cloned());
            cx.notify();
        });
        Some(Hold {
            in_use,
            busy: self.git_busy.clone(),
            taken,
            claim,
        })
    }

    /// Where an agent, a terminal, a review or the screen works right now, the
    /// folders of chats that still have something to send, and the files that
    /// unsent drafts and queued messages hold.
    pub(super) fn folders_in_use(&self, cx: &App) -> Vec<PathBuf> {
        let terminals = self
            .terminals
            .iter()
            .filter(|(_, tabs)| !tabs.is_empty())
            .map(|(dir, _)| dir.clone());
        let threads = self
            .live
            .values()
            .map(|live| live.thread_id.clone())
            .chain(self.side_chats.keys().cloned())
            .chain(self.preparing.iter().cloned())
            .chain(self.open.iter().map(|open| open.thread.id.clone()))
            .chain(self.split.iter().map(|split| split.thread.id.clone()))
            .chain(self.popouts.keys().cloned())
            .chain(self.queue.iter().map(|item| item.thread_id.clone()))
            .chain(self.resumes.keys().cloned())
            .chain(
                self.checks
                    .iter()
                    .filter(|(_, check)| matches!(check, super::checks::CheckView::Running))
                    .map(|(id, _)| id.clone()),
            )
            .chain(self.ci_waiting.iter().cloned())
            .filter_map(|id| self.engine.workdir_of(&id).ok());
        let current = self.open.is_some().then(|| self.current_draft(cx));
        let files = current
            .iter()
            .chain(self.drafts.values())
            .chain(self.spare_drafts.values().flatten())
            .chain(self.queue.iter().map(|item| &item.draft))
            .flat_map(|draft| draft.files.iter().map(PathBuf::from));
        terminals
            .chain(threads)
            .chain(self.reviews.iter().map(|(dir, _)| dir.clone()))
            .chain(self.pull_requests.iter().map(|(dir, _)| dir.clone()))
            .chain(self.list_pages.views().flat_map(|page| {
                page.read(cx)
                    .folders()
                    .map(Path::to_path_buf)
                    .collect::<Vec<_>>()
            }))
            .chain(self.git_busy.read(cx).iter().cloned())
            .chain(files)
            .collect()
    }

    /// Whether an agent or terminal may not start in `dir` yet, with a notice.
    pub(super) fn held_by_cleanup(&mut self, dir: &Path, cx: &mut Context<Self>) -> bool {
        let held = self.engine.being_removed(dir);
        if held {
            self.notice =
                Some("Perihelion is cleaning up this folder. Try again in a moment.".into());
            cx.notify();
        }
        held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::{Root, WindowExt as _};
    use gpui_kit::{TestAppContext, px, size};

    #[gpui_kit::test]
    fn a_cleanup_holds_its_folder_and_a_queued_message_makes_the_worktree_again(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let code = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine
            .create_demo_project(&code.path().join("demo"))
            .unwrap();
        let chat = |title| {
            engine
                .create_thread(&project.id, title, Isolation::Worktree)
                .unwrap()
        };
        let (shown, waiting) = (chat("Shown"), chat("Waiting"));
        let checked = chat("Checked");
        let checked_id = checked.id.clone();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        let folder = PathBuf::from(shown.worktree_path.clone().unwrap());
        cx.update_window(window.into(), |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&shown.id, window, cx);
                // What still has something to send is in use.
                owner.queue.push_draft(
                    waiting.id.clone(),
                    ComposerDraft {
                        text: "later".into(),
                        files: vec!["/shots/device-1.png".into()],
                        ..ComposerDraft::default()
                    },
                );
                let in_use = owner.folders_in_use(cx);
                assert!(in_use.contains(&PathBuf::from(waiting.worktree_path.clone().unwrap())));
                assert!(in_use.contains(&PathBuf::from("/shots/device-1.png")));

                // So is the folder of a running check.
                let checked = PathBuf::from(checked.worktree_path.clone().unwrap());
                assert!(!in_use.contains(&checked));
                owner
                    .checks
                    .insert(checked_id.clone(), super::checks::CheckView::Running);
                assert!(owner.folders_in_use(cx).contains(&checked));

                // A removal holds the folder: no terminal and no turn starts.
                let claim = owner.engine.claim_removal(std::slice::from_ref(&folder));
                owner.add_terminal_tab(window, cx);
                assert!(owner.terminals.is_empty());
                owner
                    .composer
                    .update(cx, |state, cx| state.set_value("hello", window, cx));
                owner.send(window, cx);
                assert_eq!(owner.composer.read(cx).value(), "hello");
                assert!(owner.preparing.is_empty());
                // Nor a check or a side question.
                owner.run_check_again(cx);
                assert!(!owner.checks.contains_key(&shown.id));
                assert!(!owner.ask_side_question("why?".into(), cx));
                assert!(owner.side_chats.is_empty());
                drop(claim);
                owner
                    .composer
                    .update(cx, |state, cx| state.set_value("", window, cx));

                // A git step in the folder stops the removal.
                owner.git_busy.update(cx, |busy, _| {
                    busy.insert(folder.clone());
                });
                assert!(
                    owner
                        .hold_for_removal(std::slice::from_ref(&folder), cx)
                        .is_none()
                );
                assert!(!owner.engine.being_removed(&folder));
                release_git(&owner.git_busy, &folder, cx);
            });
        })
        .unwrap();

        // A commit no ref holds is named, not said to be kept by the old branch.
        let lost = PathBuf::from(checked.worktree_path.clone().unwrap());
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&lost)
                .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["checkout", "-q", "--detach"]);
        git(&["commit", "-qm", "on no branch", "--allow-empty"]);
        let short = git(&["rev-parse", "--short", "HEAD"]);
        let note = super::super::sidebar::local_only_note(&engine, &checked.id).unwrap();
        assert!(note.only_there);
        assert_eq!(
            note.text,
            format!("1 commit is on no branch (at {short}), so the worktree stays on disk.")
        );

        // So it is asked even with "Delete confirmation" off.
        cx.update_window(window.into(), |_, window, app| {
            let owner = owner.downgrade();
            Workspace::ask_remove(&owner, checked.id.clone(), true, false, window, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            assert!(window.has_active_dialog(app));
            window.close_dialog(app);
        })
        .unwrap();
        assert!(engine.store().get_thread(&checked.id).unwrap().is_some());
        assert!(lost.is_dir());

        // A cleanup took the worktree; a queued message brings it back.
        let repo = perihelion_git::Repo::discover(&project.root_path).unwrap();
        repo.remove_worktree(&folder, false).unwrap();
        cx.update_window(window.into(), |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&shown.id, window, cx);
                assert_eq!(owner.missing_folder, None);
                // No real agent runs: the launch fails after the restore.
                let choice = &mut owner.agents[owner.agent_ix];
                choice.available = true;
                choice.needs_account = false;
                choice.launch.program = "/not/installed".into();
                owner.queue.push(shown.id.clone(), "again".into());
                owner.dispatch_queued(window, cx);
                assert!(!folder.is_dir(), "git runs off the UI thread");
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(folder.join("AGENTS.md").is_file());
    }
}
