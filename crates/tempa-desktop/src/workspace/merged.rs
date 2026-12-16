//! Tidying a worktree chat away once its pull request has merged: by hand
//! from the chat header, or by itself when "Archive chats when their PR
//! merges" is on. Uncommitted work keeps the chat and its worktree.

use tempa_engine::MergedCleanup;

use super::*;

/// What to tell the user after trying to archive the chat `title` whose PR
/// `number` merged. `None` when nothing needs saying.
pub(super) fn merged_notice(number: u64, title: &str, verdict: &MergedCleanup) -> Option<String> {
    match verdict {
        MergedCleanup::Ready => Some(format!(
            "PR #{number} merged, so \"{title}\" is archived and its worktree removed. The branch is kept."
        )),
        MergedCleanup::Uncommitted(1) => Some(format!(
            "PR #{number} merged, but \"{title}\" has 1 uncommitted file, so it stays."
        )),
        MergedCleanup::Uncommitted(n) => Some(format!(
            "PR #{number} merged, but \"{title}\" has {n} uncommitted files, so it stays."
        )),
        MergedCleanup::Busy => Some("Stop the agent before archiving this chat.".into()),
        MergedCleanup::NotMerged | MergedCleanup::NoWorktree => None,
    }
}

/// The chat-header button that archives a chat whose PR merged, or `None`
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
        MergedCleanup::Busy => ("PR merged", "The agent is still working.".to_owned(), false),
        MergedCleanup::NotMerged | MergedCleanup::NoWorktree => return None,
    };
    let owner = cx.entity().downgrade();
    let thread_id = open.thread.id.clone();
    Some(
        Button::new("archive-merged")
            .ghost()
            .xsmall()
            .icon(IconName::Archive)
            .label(label)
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
    /// merged and nothing in the worktree is uncommitted.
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
        assert_eq!(merged_notice(7, "x", &MergedCleanup::NotMerged), None);
        assert_eq!(merged_notice(7, "x", &MergedCleanup::NoWorktree), None);
    }
}
