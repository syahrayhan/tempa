//! Update from base: merges the base branch into the open chat's branch
//! (`/update` or Update branch in the pull request panel). Conflicts go to
//! the chat's agent, which resolves them and commits the merge.

use perihelion_engine::BaseUpdate;

use super::*;

impl Workspace {
    /// Merges the base branch into the open chat's branch off the UI thread.
    pub(super) fn update_from_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            self.notice = Some("Open a chat to update its branch.".into());
            return;
        };
        if open.thread.worktree_path.is_none() {
            self.notice = Some(
                "Update from base needs a chat with its own worktree. Start one with New chat \
                 (Worktree)."
                    .into(),
            );
            return;
        }
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        if self.thread_busy(&thread_id) {
            self.notice = Some("Wait for the agent to finish before updating the branch.".into());
            return;
        }
        if !self.claim_folder(&workdir, cx) {
            return;
        }
        let busy = self.git_busy.clone();
        self.notice = Some("Merging the base branch\u{2026}".into());
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx
                .background_spawn(async move { engine.update_from_base(&id) })
                .await;
            // Freed before the conflicts go to the agent, and even when this window is gone.
            release_git(&busy, &workdir, cx);
            let _ = this.update_in(cx, |this, window, cx| {
                this.apply_base_update(&thread_id, result, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn apply_base_update(
        &mut self,
        thread_id: &ThreadId,
        result: perihelion_engine::Result<BaseUpdate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(BaseUpdate::UpToDate { base }) => {
                self.notice =
                    Some(format!("The branch already has everything from {base}.").into());
            }
            Ok(BaseUpdate::Merged { base }) => {
                self.notice = Some(format!("Merged {base} into this chat's branch.").into());
                self.refresh_side_data(cx);
            }
            Ok(BaseUpdate::Conflicts {
                base,
                files,
                prompt,
            }) => {
                let still_open = self
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == *thread_id);
                let count = files.len();
                let plural = if count == 1 { "" } else { "s" };
                if still_open && self.start_turn(prompt, Vec::new(), window, cx) {
                    self.panel = Panel::Chat;
                    self.notice = Some(
                        format!(
                            "Merging {base} conflicted in {count} file{plural}. The agent is \
                             resolving them."
                        )
                        .into(),
                    );
                } else {
                    self.keep_line(
                        super::toasts::Kind::Warning,
                        format!(
                            "Merging {base} conflicted in {count} file{plural}. The merge is \
                             still in progress; run /update again to send the conflicts to \
                             the agent."
                        ),
                    );
                }
                self.refresh_side_data(cx);
            }
            Err(error) => self.fail_and_keep("Couldn't update from base", error),
        }
    }
}
