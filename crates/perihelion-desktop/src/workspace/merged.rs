//! Tidying a worktree chat away once its pull request has merged: by hand
//! from the details card, or by itself when "Archive chats when their PR
//! merges" is on. Work that exists only there keeps the chat and its worktree.

use perihelion_engine::MergedCleanup;

use super::render::details_card::row as details_row;
use super::*;

/// What to tell the user after trying to archive the chat `title` whose PR
/// `number` merged. `None` when nothing needs saying.
pub(super) fn merged_notice(number: u64, title: &str, verdict: &MergedCleanup) -> Option<String> {
    match verdict {
        MergedCleanup::Ready => Some(format!(
            "PR #{number} merged, so \"{title}\" is archived. Its worktree is removed, unless another chat uses it. The branch is kept."
        )),
        MergedCleanup::Uncommitted(1) => Some(format!(
            "PR #{number} merged, but \"{title}\" has 1 uncommitted file, so it stays."
        )),
        MergedCleanup::Uncommitted(n) => Some(format!(
            "PR #{number} merged, but \"{title}\" has {n} uncommitted files, so it stays."
        )),
        MergedCleanup::OnlyHere => Some(format!(
            "PR #{number} merged, but the worktree of \"{title}\" is locked or may hold work that is nowhere else, so it stays."
        )),
        MergedCleanup::Busy => Some("Stop the agent before archiving this chat.".into()),
        MergedCleanup::NotMerged | MergedCleanup::NoWorktree => None,
    }
}

/// The details card row that archives a chat whose PR merged, or `None`
/// while the PR is open or the chat has no worktree.
pub(super) fn merged_archive_button(
    open: &OpenThread,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let pr = open.current_pr.clone()?;
    let (label, tooltip, ready) = match open.merged.as_ref()? {
        MergedCleanup::Ready => (
            "Archive merged chat",
            "Archive this chat and remove its worktree. The branch is kept.".to_owned(),
            true,
        ),
        MergedCleanup::Uncommitted(n) => (
            "PR merged",
            format!("{n} uncommitted file(s) keep this worktree. Commit or discard them first."),
            false,
        ),
        MergedCleanup::OnlyHere => (
            "PR merged",
            "This worktree is locked or may hold work that is nowhere else, such as commits on no branch, an unfinished rebase or another repository. Move it out first.".to_owned(),
            false,
        ),
        MergedCleanup::Busy => ("PR merged", "The agent is still working.".to_owned(), false),
        MergedCleanup::NotMerged | MergedCleanup::NoWorktree => return None,
    };
    let owner = cx.entity().downgrade();
    let thread_id = open.thread.id.clone();
    Some(
        details_row("archive-merged", IconName::Archive, label, cx)
            .w_full()
            .disabled(!ready)
            .tooltip(tooltip)
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.archive_merged(thread_id.clone(), pr.clone(), cx)
                });
            })
            .into_any_element(),
    )
}

impl Workspace {
    /// Archives `thread_id` and removes its worktree when its PR `pr` has
    /// merged and nothing exists only in the worktree.
    pub(super) fn archive_merged(
        &mut self,
        thread_id: ThreadId,
        pr: PullRequestInfo,
        cx: &mut Context<Self>,
    ) {
        let busy = self.preparing.contains(&thread_id)
            || self
                .live
                .values()
                .any(|live| live.thread_id == thread_id && live.recorder.is_some());
        if busy {
            self.notice = merged_notice(pr.number, "", &MergedCleanup::Busy).map(Into::into);
            cx.notify();
            return;
        }
        if !self.archiving_merged.insert(thread_id.clone()) {
            return;
        }
        // No agent, terminal or git step may start there meanwhile.
        let Some(hold) = self.hold_worktrees_of(&thread_id, cx) else {
            self.archiving_merged.remove(&thread_id);
            return;
        };
        let title = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == thread_id)
            .map(|thread| thread.title.clone())
            .unwrap_or_else(|| UNTITLED.to_owned());
        let engine = self.engine.clone();
        let handle = self.window_handle;
        let target = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let number = pr.number;
            let result = cx
                .background_spawn(async move { engine.archive_merged_thread(&target, &pr) })
                .await;
            hold.release(cx);
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.archiving_merged.remove(&thread_id);
                    match result {
                        Ok(verdict) => {
                            if verdict.is_ready() {
                                this.thread_removed(&thread_id, window, cx);
                            }
                            if let Some(notice) = merged_notice(number, &title, &verdict) {
                                this.notice = Some(notice.into());
                            }
                        }
                        Err(error) => this.fail("Couldn't archive the merged chat", error),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_notices_say_what_happened() {
        let ready = merged_notice(7, "Fix login", &MergedCleanup::Ready).unwrap();
        assert!(ready.contains("PR #7") && ready.contains("branch is kept"));
        assert!(
            merged_notice(7, "Fix login", &MergedCleanup::Uncommitted(1))
                .unwrap()
                .contains("1 uncommitted file,")
        );
        assert!(
            merged_notice(7, "Fix login", &MergedCleanup::Uncommitted(3))
                .unwrap()
                .contains("3 uncommitted files")
        );
        assert!(
            merged_notice(7, "Fix login", &MergedCleanup::OnlyHere)
                .unwrap()
                .contains("nowhere else, so it stays")
        );
        assert_eq!(merged_notice(7, "x", &MergedCleanup::NotMerged), None);
        assert_eq!(merged_notice(7, "x", &MergedCleanup::NoWorktree), None);
    }

    #[gpui_kit::test]
    fn a_folder_something_works_in_is_not_removed(cx: &mut gpui_kit::TestAppContext) {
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
        let (gone, chat) = (chat("Deleted"), chat("Merged"));
        let folder = PathBuf::from(chat.worktree_path.clone().unwrap());
        let deleted = PathBuf::from(gone.worktree_path.clone().unwrap());
        let pr = PullRequestInfo {
            host: perihelion_git::PrHost::GitHub,
            number: 7,
            title: "Merged".into(),
            url: "https://github.com/acme/app/pull/7".into(),
            state: "MERGED".into(),
            is_draft: false,
            head_branch: "merged".into(),
            base_branch: "main".into(),
            head_sha: String::new(),
            ended_at: String::new(),
        };
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let window = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            gpui_kit::component::Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();

        // A commit runs in the folder.
        owner.update(cx, |owner, cx| {
            owner
                .git_busy
                .update(cx, |busy, _| busy.insert(folder.clone()));
            owner.archive_merged(chat.id.clone(), pr.clone(), cx);
            assert!(owner.notice.as_ref().unwrap().contains("Try again"));
            assert!(owner.archiving_merged.is_empty());
            release_git(&owner.git_busy, &folder, cx);
        });
        cx.run_until_parked();
        assert!(folder.is_dir());

        owner.update(cx, |owner, cx| {
            owner.archive_merged(chat.id.clone(), pr, cx);
            // Nothing starts there while it is looked through and removed.
            assert!(owner.held_by_cleanup(&folder, cx));
        });
        cx.run_until_parked();
        assert!(!folder.exists());
        assert!(!engine.being_removed(&folder));
        owner.update(cx, |owner, cx| {
            assert!(owner.git_busy.read(cx).is_empty());
            assert!(owner.notice.as_ref().unwrap().contains("is archived"));
        });

        // Nor does a delete take a folder an agent or a script works in.
        let agent = engine.use_folder(&deleted).unwrap();
        let delete = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window.into(), |_, window, app| {
                owner.update(app, |owner, cx| {
                    owner.notice = None;
                    owner.remove_thread(gone.id.clone(), true, window, cx)
                });
            })
            .unwrap();
        };
        delete(cx);
        owner.update(cx, |owner, _| {
            assert!(owner.notice.as_ref().unwrap().contains("Try again"));
        });
        cx.run_until_parked();
        assert!(deleted.is_dir() && engine.store().get_thread(&gone.id).unwrap().is_some());
        drop(agent);
        cx.update_window(window.into(), |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&gone.id, window, cx);
                owner.open_script_tab("Setup", "sleep 600", Vec::new(), window, cx);
            });
        })
        .unwrap();
        delete(cx);
        owner.update(cx, |owner, _| {
            let notice = owner.notice.as_ref().unwrap();
            assert!(notice.contains("still runs something"), "{notice}");
        });
        cx.run_until_parked();
        assert!(deleted.is_dir() && engine.store().get_thread(&gone.id).unwrap().is_some());
        owner.update(cx, |owner, _| owner.terminals.clear());
        // A shell that waits for a command loses nothing, also one the user chose.
        #[cfg(unix)]
        cx.update_window(window.into(), |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.settings.terminal_shell = "/bin/sh".into();
                owner.push_terminal(deleted.clone(), window, cx);
            });
        })
        .unwrap();
        let start = std::time::Instant::now();
        while cx.read(|app| {
            let tabs = owner.read(app).terminals.values().flatten();
            tabs.into_iter().any(|tab| tab.read(app).is_busy())
        }) {
            assert!(start.elapsed().as_secs() < 30, "the shell never waits");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        delete(cx);
        assert!(engine.being_removed(&deleted));
        cx.run_until_parked();
        assert!(!deleted.exists() && !engine.being_removed(&deleted));
        assert!(engine.store().get_thread(&gone.id).unwrap().is_none());
    }
}
