//! What holds a quiet chat back from settling, and which pull request settles
//! it, as T3 Code.

use std::path::Path;

use perihelion_core::{ItemKind, ThreadId, TimestampMs};
use perihelion_git::{ItemRef, PrState};

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::AppSettings;

/// A pull request as the host has it now.
pub(crate) struct PullRead {
    /// "OPEN", "MERGED" or "CLOSED".
    pub state: String,
    /// When it merged or closed; 0 when unknown.
    pub ended_at: TimestampMs,
}

fn ended(state: &str) -> bool {
    matches!(state, "MERGED" | "CLOSED")
}

fn read_pull(dir: &Path, item: &ItemRef) -> Result<PullRead> {
    let detail = perihelion_git::pr_detail_in(dir, Some(&item.repo), item.number)?;
    let (state, at) = match detail.state {
        PrState::Open | PrState::Draft => ("OPEN", None),
        PrState::Merged => ("MERGED", detail.merged_at),
        PrState::Closed => ("CLOSED", detail.closed_at),
    };
    let ended_at = at
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .map_or(0, |at| at.as_millisecond());
    Ok(PullRead {
        state: state.into(),
        ended_at,
    })
}

impl Engine {
    /// Quiet days after which `thread_id` settles by itself; 0 never.
    pub fn quiet_days(&self, settings: &AppSettings, thread_id: &ThreadId) -> u32 {
        let held = settings
            .keep_active
            .iter()
            .any(|id| id == thread_id.as_str())
            || self.watches_any(thread_id)
            // shortcut: reads the chat's links each time; cache them if the
            // sidebar gets slow with this on.
            || (settings.settle_keep_pr && self.has_pull_request(thread_id));
        if held { 0 } else { settings.auto_settle_days }
    }

    /// Whether a pull request is linked to `thread_id`.
    pub fn has_pull_request(&self, thread_id: &ThreadId) -> bool {
        self.pull_links(thread_id)
            .is_ok_and(|links| !links.is_empty())
    }

    /// The number and state of the merged or closed pull request that may
    /// settle `thread_id` now, or `None` while a linked one is open. `branch` is
    /// that of the chat's own worktree. Asks the host, so it is blocking.
    pub fn ended_pull_request(
        &self,
        thread_id: &ThreadId,
        branch: Option<(u64, &str)>,
    ) -> Result<Option<(u64, String)>> {
        let dir = self.workdir(&self.thread_of(thread_id)?)?;
        self.ended_pull_request_with(thread_id, branch, &|item| read_pull(Path::new(&dir), item))
    }

    fn ended_pull_request_with(
        &self,
        thread_id: &ThreadId,
        branch: Option<(u64, &str)>,
        read: &dyn Fn(&ItemRef) -> Result<PullRead>,
    ) -> Result<Option<(u64, String)>> {
        if branch.is_some_and(|(_, state)| !ended(state)) {
            return Ok(None);
        }
        let links = self.pull_links(thread_id)?;
        let mut latest: Option<(TimestampMs, u64, String)> = None;
        if !links.is_empty() {
            let thread = self.thread_of(thread_id)?;
            // One that ended before the user came back is done with.
            let spoken = self
                .store()
                .list_items(thread_id)?
                .iter()
                .filter(|item| item.kind == ItemKind::UserMessage)
                .map(|item| item.created_at)
                .max()
                .unwrap_or(thread.created_at);
            for (item, link) in links {
                if branch.is_some_and(|(number, _)| number == item.number) {
                    continue;
                }
                // A merge is final; anything else may have changed.
                let now = if link.state == "MERGED" {
                    PullRead {
                        state: link.state,
                        ended_at: link.ended_at,
                    }
                } else {
                    let Some(target) = ItemRef::parse(&item.url) else {
                        return Ok(None);
                    };
                    let now = read(&target)?;
                    self.change_pull_link(thread_id, &item.url, |link| {
                        link.state = now.state.clone();
                        link.ended_at = now.ended_at;
                    });
                    now
                };
                if !ended(&now.state) {
                    return Ok(None);
                }
                // Linked after it ended: a record of work, not one waited for.
                let late = now.ended_at > 0 && now.ended_at < link.linked_at.max(spoken);
                let owned = thread.worktree_path.is_some() || !link.from_branch;
                if owned && !late && latest.as_ref().is_none_or(|(at, ..)| now.ended_at > *at) {
                    latest = Some((now.ended_at, item.number, now.state));
                }
            }
        }
        Ok(latest
            .map(|(_, number, state)| (number, state))
            .or_else(|| branch.map(|(number, state)| (number, state.to_owned()))))
    }
}

#[cfg(test)]
mod tests {
    use perihelion_core::now_ms;

    use super::*;
    use crate::Isolation;

    fn read_as(state: &'static str) -> impl Fn(&ItemRef) -> Result<PullRead> {
        move |_| {
            Ok(PullRead {
                state: state.into(),
                ended_at: now_ms() + 1000,
            })
        }
    }

    #[test]
    fn quiet_days_and_pull_requests_hold_a_chat_as_t3_code_does() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "PR", Isolation::ProjectRoot)
            .unwrap();
        let id = &thread.id;
        let mut settings = engine.settings().unwrap();
        assert!(settings.auto_settle_merged && !settings.settle_keep_pr);
        assert_eq!(engine.quiet_days(&settings, id), 7);
        settings.settle_keep_pr = true;
        assert_eq!(engine.quiet_days(&settings, id), 7);
        let (one, two) = (
            "https://github.com/o/r/pull/1",
            "https://github.com/o/r/pull/2",
        );
        engine.auto_link(id, one, "One");
        assert_eq!(engine.quiet_days(&settings, id), 0);
        engine.auto_link(id, two, "Two");

        // A linked one still open, or never read, holds the others.
        assert!(engine.settle_for_pr(id, 1, "MERGED").unwrap().is_none());
        let open_two =
            |item: &ItemRef| read_as(if item.number == 2 { "OPEN" } else { "MERGED" })(item);
        let found = engine.ended_pull_request_with(id, None, &open_two).unwrap();
        assert_eq!(found, None);
        let found = engine
            .ended_pull_request_with(id, None, &read_as("CLOSED"))
            .unwrap();
        // Number 1 merged on the first read, which is final.
        let (number, state) = found.expect("all ended");
        assert!([1, 2].contains(&number));

        // Merged ones settle only while the setting is on; a closed one always.
        engine
            .update_settings(|s| s.auto_settle_merged = false)
            .unwrap();
        assert!(engine.settle_for_pr(id, 1, "MERGED").unwrap().is_none());
        engine
            .update_settings(|s| s.auto_settle_merged = true)
            .unwrap();
        // Opened here, so it counts without a worktree.
        assert!(engine.settle_for_pr(id, number, &state).unwrap().is_some());
    }

    #[test]
    fn the_branchs_pull_request_is_the_projects_without_a_worktree() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Root", Isolation::ProjectRoot)
            .unwrap();
        engine.auto_link_branch(&thread.id, "https://github.com/o/r/pull/3", "Three");
        let found = engine
            .ended_pull_request_with(&thread.id, None, &read_as("MERGED"))
            .unwrap();
        assert_eq!(found, None);
        assert!(
            engine
                .settle_for_pr(&thread.id, 3, "MERGED")
                .unwrap()
                .is_none()
        );
    }
}
