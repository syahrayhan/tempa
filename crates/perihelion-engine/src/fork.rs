//! Forking a thread and merging the fork's work back.

use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId, RunStatus,
    SentAttachments, Thread, ThreadId, ThreadStatus, now_ms,
};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// The result of [`Engine::merge_back`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeBack {
    /// The thread that received the fork's work.
    pub parent_thread_id: ThreadId,
    /// Items copied into the parent (the merge marker is not counted).
    pub items_added: usize,
}

impl Engine {
    /// Forks a thread: the child gets a copy of the history up to and
    /// including `from_item` (default: the last item), works in the same
    /// directory as the parent and records where it came from in
    /// `parent_thread_id` and `forked_from_item_id`. Items of rolled-back runs
    /// are not copied. The child starts without provider sessions, so its
    /// first turn hands the copied history to the agent.
    pub fn fork_thread(
        &self,
        thread_id: &ThreadId,
        from_item: Option<&ItemId>,
        title: &str,
    ) -> Result<Thread> {
        let store = &self.inner.store;
        let parent = self.thread_of(thread_id)?;
        let up_to = match from_item {
            Some(id) => {
                let item = store
                    .get_item(id)?
                    .filter(|item| item.thread_id == parent.id)
                    .ok_or_else(|| Error::not_found("item", id))?;
                Some(item.id)
            }
            None => store.list_items(&parent.id)?.pop().map(|item| item.id),
        };
        let owner = self.folder_owner(&parent)?;
        let now = now_ms();
        let child = Thread {
            id: ThreadId::generate(),
            project_id: parent.project_id.clone(),
            title: title.to_owned(),
            worktree_path: owner.worktree_path.clone(),
            branch: owner.branch.clone(),
            parent_thread_id: Some(parent.id.clone()),
            forked_from_item_id: up_to.clone(),
            active_session_id: None,
            status: ThreadStatus::Idle,
            created_at: now,
            updated_at: now,
        };
        store.insert_thread(&child)?;
        // It shares the parent's worktree, and only what the parent kept of it.
        self.leave_out_like(&child.id, &owner.id)?;
        self.set_thread_folder(&child.id, self.thread_folder(&owner.id)?.as_deref())?;
        let copies = match &up_to {
            Some(item_id) => store.copy_items_for_fork(&parent.id, item_id, &child.id),
            None => Ok(Vec::new()),
        };
        let copies = match copies {
            Ok(copies) => copies,
            Err(error) => {
                if let Err(cleanup) = store.delete_thread(&child.id) {
                    log::warn!(
                        "could not remove the half-made fork {}: {cleanup}",
                        child.id
                    );
                }
                return Err(error.into());
            }
        };
        for mut copy in copies {
            if self.own_answer_files(&mut copy) {
                store.update_item_detail(&copy.id, copy.detail.as_ref())?;
                store.update_item_text_status(&copy.id, &copy.text, copy.status)?;
            }
        }
        self.inherit_runtime_mode(&child.id, &parent.id)?;
        Ok(child)
    }

    /// Copies what the fork produced after the fork point into its parent as
    /// one new completed run (handoff markers of the fork are left behind),
    /// adds a marker item describing the merge and flags the parent: its next
    /// turn hands the whole thread to the agent instead of a delta, so the
    /// agent learns about the merged work. A fork that produced nothing
    /// changes nothing.
    ///
    /// Fails when `child` is not a fork, when the parent is busy, or when one of
    /// them is a subagent's chat: nothing is ever sent from there.
    pub fn merge_back(&self, child: &ThreadId) -> Result<MergeBack> {
        let store = &self.inner.store;
        let child = self.thread_of(child)?;
        let parent_id = child.parent_thread_id.clone().ok_or_else(|| {
            Error::Invalid(format!(
                "thread {} is not a fork of another thread",
                child.id
            ))
        })?;
        self.refuse_subagent(&child.id)?;
        self.refuse_subagent(&parent_id)?;
        let parent = self.thread_of(&parent_id)?;
        if matches!(
            parent.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Err(Error::Invalid(format!(
                "thread {} is busy; wait for its turn to finish before merging",
                parent.id
            )));
        }
        // Copies of the parent's history have no run; everything the fork's
        // own runs produced does.
        let produced: Vec<Item> = store
            .list_items(&child.id)?
            .into_iter()
            .filter(|item| item.run_id.is_some() && item.kind != ItemKind::HandoffMarker)
            .collect();
        if produced.is_empty() {
            return Ok(MergeBack {
                parent_thread_id: parent.id,
                items_added: 0,
            });
        }

        let session_id = self.merge_session(&parent)?;
        let ordinal = self.next_ordinal(&parent.id)?;
        let started = now_ms();
        let run = Run {
            id: RunId::generate(),
            thread_id: parent.id.clone(),
            ordinal,
            session_id: session_id.clone(),
            status: RunStatus::Completed,
            started_at: started,
            finished_at: Some(started),
        };
        store.insert_run(&run)?;

        let mut stamp = started;
        let mut next_item = |kind, text: String, detail, status| {
            let item = Item {
                id: ItemId::generate(),
                thread_id: parent.id.clone(),
                run_id: Some(run.id.clone()),
                run_ordinal: ordinal,
                session_id: Some(session_id.clone()),
                kind,
                text,
                detail,
                status,
                run_status: Some(RunStatus::Completed),
                created_at: stamp,
            };
            stamp += 1;
            item
        };
        for original in &produced {
            let mut detail = original.detail.clone();
            if let Some(detail) = &mut detail {
                SentAttachments::forget_sources(detail);
            }
            let mut copy = next_item(
                original.kind,
                original.text.clone(),
                detail,
                original.status,
            );
            self.own_answer_files(&mut copy);
            store.insert_item(&copy)?;
            store.copy_html_page(&original.id, &copy.id)?;
        }
        let marker = next_item(
            ItemKind::HandoffMarker,
            format!(
                "Merged {} item{} from fork \"{}\"",
                produced.len(),
                if produced.len() == 1 { "" } else { "s" },
                child.title
            ),
            Some(serde_json::json!({
                "kind": "merge_back",
                "child_thread_id": child.id,
                "child_title": child.title,
                "items": produced.len(),
            })),
            ItemStatus::Completed,
        );
        store.insert_item(&marker)?;
        self.set_merge_back_pending(&parent.id, true)?;
        Ok(MergeBack {
            parent_thread_id: parent.id,
            items_added: produced.len(),
        })
    }

    /// The session the merged run is attributed to: the parent's active
    /// session, else its newest one, else a placeholder session.
    fn merge_session(&self, parent: &Thread) -> Result<ProviderSessionId> {
        let store = &self.inner.store;
        if let Some(id) = &parent.active_session_id {
            return Ok(id.clone());
        }
        if let Some(session) = store.list_sessions(&parent.id)?.pop() {
            return Ok(session.id);
        }
        let session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: parent.id.clone(),
            account_id: None,
            provider: "perihelion".to_owned(),
            model: "merge-back".to_owned(),
            native_session_id: None,
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            created_at: now_ms(),
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
        };
        store.upsert_session(&session)?;
        Ok(session.id)
    }
}
