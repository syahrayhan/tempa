//! What holds a quiet chat back from settling, and which pull request settles
//! it, as T3 Code.

use std::path::Path;

use perihelion_core::{Thread, ThreadId, TimestampMs};
use perihelion_git::{ItemRef, PrDetail, PrState, PullRequestInfo};

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::AppSettings;

/// A pull request that may settle a chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullNow {
    pub url: String,
    pub number: u64,
    /// "OPEN", "MERGED" or "CLOSED".
    pub state: String,
    /// When it merged or closed; 0 when unknown, which settles nothing.
    pub ended_at: TimestampMs,
}

impl From<&PullRequestInfo> for PullNow {
    fn from(pr: &PullRequestInfo) -> Self {
        Self {
            url: pr.url.clone(),
            number: pr.number,
            state: pr.state.clone(),
            ended_at: millis(&pr.ended_at),
        }
    }
}

fn millis(at: &str) -> TimestampMs {
    at.parse::<jiff::Timestamp>()
        .map_or(0, |at| at.as_millisecond())
}

/// Whether two web addresses name one pull request: repository and number.
pub(crate) fn same_pull(a: &str, b: &str) -> bool {
    match (ItemRef::parse(a), ItemRef::parse(b)) {
        (Some(a), Some(b)) => a.number == b.number && a.repo.same(&b.repo),
        _ => a == b,
    }
}

/// A linked pull request as the host has it now.
pub(crate) struct PullRead {
    /// "OPEN", "MERGED" or "CLOSED".
    pub state: String,
    /// When it merged or closed; 0 when unknown.
    pub ended_at: TimestampMs,
    /// The whole read, for the Linked items tab; `None` when nothing was asked.
    pub detail: Option<Box<PrDetail>>,
}

pub(crate) fn ended(state: &str) -> bool {
    matches!(state, "MERGED" | "CLOSED")
}

fn read_pull(dir: &Path, item: &ItemRef) -> Result<PullRead> {
    let detail = perihelion_git::pr_detail_in(dir, Some(&item.repo), item.number)?;
    let (state, at) = match detail.state {
        PrState::Open | PrState::Draft => ("OPEN", None::<&str>),
        PrState::Merged => ("MERGED", detail.merged_at.as_deref()),
        PrState::Closed => ("CLOSED", detail.closed_at.as_deref()),
    };
    let ended_at = at.map_or(0, millis);
    Ok(PullRead {
        state: state.into(),
        ended_at,
        detail: Some(Box::new(detail)),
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
            || (settings.settle_keep_pr && self.has_pull_request(thread_id));
        if held { 0 } else { settings.auto_settle_days }
    }

    /// When the user last asked something of `thread`, or made it.
    pub(crate) fn spoken_at(&self, thread: &Thread) -> Result<TimestampMs> {
        let last = self.store().last_user_message_at(&thread.id)?;
        Ok(last.unwrap_or_default().max(thread.created_at))
    }

    /// The latest merged or closed pull request that may settle `thread_id`
    /// now, or `None` while one of them is open. `branch` is that of the chat's
    /// own worktree. Asks the host, so it is blocking.
    pub fn ended_pull_request(
        &self,
        thread_id: &ThreadId,
        branch: Option<&PullNow>,
    ) -> Result<Option<PullNow>> {
        let dir = self.workdir(&self.thread_of(thread_id)?)?;
        self.ended_pull_request_with(thread_id, branch, &|item| read_pull(Path::new(&dir), item))
    }

    fn ended_pull_request_with(
        &self,
        thread_id: &ThreadId,
        branch: Option<&PullNow>,
        read: &dyn Fn(&ItemRef) -> Result<PullRead>,
    ) -> Result<Option<PullNow>> {
        if branch.is_some_and(|pr| !ended(&pr.state)) {
            return Ok(None);
        }
        let links = self.pull_links(thread_id)?;
        let mut latest = branch.cloned();
        if !links.is_empty() {
            let thread = self.thread_of(thread_id)?;
            // One that ended before the user came back is done with.
            let spoken = self.spoken_at(&thread)?;
            for (item, link) in links {
                if branch.is_some_and(|pr| same_pull(&pr.url, &item.url)) {
                    continue;
                }
                let opened_here = link.opened_here();
                // A merge is final; anything else may have changed.
                let now = if link.state == "MERGED" {
                    PullRead {
                        state: link.state,
                        ended_at: link.ended_at,
                        detail: None,
                    }
                } else {
                    let Some(target) = ItemRef::parse(&item.url) else {
                        return Ok(None);
                    };
                    let now = read(&target)?;
                    self.change_pull_link(thread_id, &item.url, |link| {
                        link.state = now.state.clone();
                        link.ended_at = now.ended_at;
                        if let Some(detail) = &now.detail {
                            link.seen.take_detail(detail);
                        }
                    });
                    now
                };
                if !ended(&now.state) {
                    return Ok(None);
                }
                // Linked after it ended: a record of work, not one waited for.
                let late = now.ended_at > 0 && now.ended_at < link.linked_at.max(spoken);
                let owned = thread.worktree_path.is_some() || opened_here;
                if owned && !late && latest.as_ref().is_none_or(|pr| now.ended_at > pr.ended_at) {
                    latest = Some(PullNow {
                        url: item.url,
                        number: item.number,
                        state: now.state,
                        ended_at: now.ended_at,
                    });
                }
            }
        }
        Ok(latest)
    }
}

#[cfg(test)]
mod tests {
    use perihelion_core::{Item, ItemId, ItemStatus, now_ms};

    use super::*;
    use crate::Isolation;

    fn pull(number: u64, state: &str) -> PullNow {
        PullNow {
            url: format!("https://github.com/o/r/pull/{number}"),
            number,
            state: state.into(),
            ended_at: now_ms() + 1000,
        }
    }

    fn read_as(state: &'static str) -> impl Fn(&ItemRef) -> Result<PullRead> {
        move |_| {
            Ok(PullRead {
                state: state.into(),
                ended_at: now_ms() + 1000,
                detail: None,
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
        assert!(
            engine
                .settle_for_pr(id, &pull(1, "MERGED"))
                .unwrap()
                .is_none()
        );
        let open_two =
            |item: &ItemRef| read_as(if item.number == 2 { "OPEN" } else { "MERGED" })(item);
        let found = engine.ended_pull_request_with(id, None, &open_two).unwrap();
        assert_eq!(found, None);
        let found = engine
            .ended_pull_request_with(id, None, &read_as("CLOSED"))
            .unwrap();
        // Number 1 merged on the first read, which is final.
        let found = found.expect("all ended");
        assert!([1, 2].contains(&found.number));

        // Merged ones settle only while the setting is on; a closed one always.
        engine
            .update_settings(|s| s.auto_settle_merged = false)
            .unwrap();
        assert!(
            engine
                .settle_for_pr(id, &pull(1, "MERGED"))
                .unwrap()
                .is_none()
        );
        engine
            .update_settings(|s| s.auto_settle_merged = true)
            .unwrap();
        // Opened here, so it counts without a worktree.
        assert!(engine.settle_for_pr(id, &found).unwrap().is_some());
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
                .settle_for_pr(&thread.id, &pull(3, "MERGED"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_pull_request_from_before_the_last_message_settles_nothing() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let mut thread = engine
            .create_thread(&project.id, "Follow-up", Isolation::ProjectRoot)
            .unwrap();
        thread.worktree_path = Some(repo.path().display().to_string());
        engine.store().update_thread(&thread).unwrap();
        let mut merged = pull(7, "MERGED");
        merged.ended_at = thread.created_at + 500;
        // The branch's pull request and a later linked one: the latest wins.
        engine.auto_link(&thread.id, "https://github.com/o/r/pull/6", "Six");
        let found = engine
            .ended_pull_request_with(&thread.id, Some(&merged), &read_as("MERGED"))
            .unwrap()
            .unwrap();
        assert_eq!(found.number, 6);
        engine
            .store()
            .insert_item(&Item {
                id: ItemId::generate(),
                thread_id: thread.id.clone(),
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                kind: perihelion_core::ItemKind::UserMessage,
                text: "one more thing".into(),
                detail: None,
                status: ItemStatus::Completed,
                run_status: None,
                created_at: thread.created_at + 2000,
            })
            .unwrap();
        assert!(engine.settle_for_pr(&thread.id, &merged).unwrap().is_none());
        merged.ended_at = thread.created_at + 3000;
        assert!(engine.settle_for_pr(&thread.id, &merged).unwrap().is_some());
    }

    #[test]
    fn the_same_number_elsewhere_is_another_pull_request() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let mut thread = engine
            .create_thread(&project.id, "Two", Isolation::ProjectRoot)
            .unwrap();
        let elsewhere = "https://github.com/other/repo/pull/5";
        engine.auto_link(&thread.id, elsewhere, "Five elsewhere");
        // Not the one opened here, so not the chat's.
        let here = pull(5, "MERGED");
        assert!(engine.settle_for_pr(&thread.id, &here).unwrap().is_none());
        // In a worktree, the open one elsewhere still holds the chat.
        thread.worktree_path = Some(repo.path().display().to_string());
        engine.store().update_thread(&thread).unwrap();
        assert!(engine.settle_for_pr(&thread.id, &here).unwrap().is_none());
        let found = engine
            .ended_pull_request_with(&thread.id, Some(&here), &read_as("OPEN"))
            .unwrap();
        assert_eq!(found, None);
        assert!(same_pull(elsewhere, "https://GitHub.com/Other/Repo/pull/5"));
    }

    #[test]
    fn a_link_recorded_without_its_origin_settles_nothing() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Old", Isolation::ProjectRoot)
            .unwrap();
        // As saved before links kept when and why they were made.
        let record =
            r#"{"items":[{"url":"https://github.com/o/r/pull/3","number":3,"issue":false}]}"#;
        engine
            .store()
            .set_setting(&crate::linked::link_key(&thread.id), record)
            .unwrap();
        assert!(engine.has_pull_request(&thread.id));
        let found = engine
            .ended_pull_request_with(&thread.id, None, &read_as("MERGED"))
            .unwrap();
        assert_eq!(found, None);
        let merged = pull(3, "MERGED");
        assert!(engine.settle_for_pr(&thread.id, &merged).unwrap().is_none());
    }

    #[test]
    fn which_chats_have_a_pull_request_is_read_once_until_a_link_changes() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let chat = || {
            engine
                .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let (one, two) = (chat(), chat());
        let url = "https://github.com/o/r/pull/1";
        assert!(!engine.has_pull_request(&one));
        engine.auto_link(&one, url, "One");
        assert!(engine.has_pull_request(&one) && !engine.has_pull_request(&two));
        // Behind the engine's back: the links are not read again.
        engine
            .store()
            .delete_setting(&crate::linked::link_key(&one))
            .unwrap();
        assert!(engine.has_pull_request(&one));
        engine.auto_link(&two, url, "One");
        assert!(!engine.has_pull_request(&one) && engine.has_pull_request(&two));
        engine.unlink_item(&two, url).unwrap();
        assert!(!engine.has_pull_request(&two));
    }

    /// The pull request tool of an agent runs in a process of its own.
    #[test]
    fn a_pull_request_another_process_links_is_seen_at_once() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let db = data.path().join("test.db");
        let app = Engine::on_file(data.path(), &db).unwrap();
        let project = app.add_project(repo.path()).unwrap();
        let chat = app
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let settings = AppSettings {
            settle_keep_pr: true,
            auto_settle_days: 7,
            ..Default::default()
        };
        assert_eq!(app.quiet_days(&settings, &chat), 7);
        let tool = Engine::on_file(data.path(), &db).unwrap();
        tool.auto_link(&chat, "https://github.com/o/r/pull/1", "One");
        assert!(app.has_pull_request(&chat));
        assert_eq!(app.quiet_days(&settings, &chat), 0);
    }
}
