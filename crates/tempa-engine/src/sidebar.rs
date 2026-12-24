//! Where each chat sits in the sidebar, so a move can be taken back.

use tempa_core::{ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::{AppSettings, SettleMark};
use crate::snooze::SnoozeMark;

/// A sidebar list that chats can be dragged into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarList {
    Pinned,
    Active,
    Settled,
}

/// Replaces `list`'s ids of `order` with `order`, keeping the ids it does not
/// name (filtered out of sight) where they were.
fn reorder(list: &mut Vec<String>, order: &[String]) {
    let at = list
        .iter()
        .position(|id| order.contains(id))
        .unwrap_or(list.len());
    list.retain(|id| !order.contains(id));
    let at = at.min(list.len());
    list.splice(at..at, order.iter().cloned());
}

/// One chat's saved place in the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// Its position among the pinned chats.
    pinned: Option<usize>,
    snoozed: bool,
    snooze: Option<SnoozeMark>,
    settle: Option<SettleMark>,
    order: Option<usize>,
}

impl AppSettings {
    /// What [`Engine::restore_placement`] needs to undo a change to `id`.
    pub fn placement(&self, id: &str) -> Placement {
        Placement {
            pinned: self.pinned_threads.iter().position(|other| other == id),
            snoozed: self.snoozed_threads.iter().any(|other| other == id),
            snooze: self.snooze_marks.get(id).copied(),
            settle: self.settle_marks.get(id).copied(),
            order: self.thread_order.iter().position(|other| other == id),
        }
    }
}

impl Engine {
    /// Whether `id` follows the automatic settle rules or never settles by itself.
    pub fn set_auto_settle(&self, id: &str, follow: bool) -> Result<AppSettings> {
        self.update_settings(|s| {
            s.keep_active.retain(|other| other != id);
            if !follow {
                s.keep_active.push(id.to_owned());
            }
        })
    }

    /// Settles a chat once when its pull request merged or closed. Only a chat
    /// with a worktree of its own: the others share the project's branch.
    /// `None` when nothing changed.
    pub fn settle_for_pr(
        &self,
        id: &ThreadId,
        number: u64,
        state: &str,
    ) -> Result<Option<AppSettings>> {
        if !matches!(state, "MERGED" | "CLOSED") {
            return Ok(None);
        }
        let thread = self.thread_of(id)?;
        if thread.worktree_path.is_none()
            || matches!(
                thread.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            )
        {
            return Ok(None);
        }
        let key = id.to_string();
        let settings = self.settings()?;
        if settings.keep_active.contains(&key) || settings.settled_prs.get(&key) == Some(&number) {
            return Ok(None);
        }
        let mark = SettleMark {
            settled: true,
            at: tempa_core::now_ms(),
        };
        self.update_settings(|s| {
            s.settled_prs.insert(key.clone(), number);
            s.settle_marks.insert(key.clone(), mark);
            s.thread_order.retain(|other| *other != key);
        })
        .map(Some)
    }

    /// Puts `id` in `list`, which then reads as `order`. `moved` says it came
    /// from somewhere else, which pins, settles, wakes or brings it back.
    pub fn place_thread(
        &self,
        id: &str,
        list: SidebarList,
        moved: bool,
        order: &[String],
    ) -> Result<AppSettings> {
        let at = tempa_core::now_ms();
        self.update_settings(|s| {
            if moved {
                s.pinned_threads.retain(|other| other != id);
                s.snoozed_threads.retain(|other| other != id);
                s.snooze_marks.remove(id);
                s.thread_order.retain(|other| other != id);
                if list != SidebarList::Pinned {
                    let settled = list == SidebarList::Settled;
                    s.settle_marks
                        .insert(id.to_owned(), SettleMark { settled, at });
                }
            }
            let target = match list {
                SidebarList::Pinned => &mut s.pinned_threads,
                SidebarList::Active | SidebarList::Settled => &mut s.thread_order,
            };
            reorder(target, order);
        })
    }

    /// Forgets the dragged place of chats that started working, so they come
    /// back to the top of Active.
    pub fn forget_thread_order(&self, ids: &[&str]) -> Result<AppSettings> {
        self.update_settings(|s| {
            s.thread_order.retain(|id| !ids.contains(&id.as_str()));
        })
    }

    /// Puts `id` back where [`AppSettings::placement`] saw it.
    pub fn restore_placement(&self, id: &str, place: Placement) -> Result<AppSettings> {
        self.update_settings(|s| {
            s.pinned_threads.retain(|other| other != id);
            if let Some(ix) = place.pinned {
                let ix = ix.min(s.pinned_threads.len());
                s.pinned_threads.insert(ix, id.to_owned());
            }
            s.snoozed_threads.retain(|other| other != id);
            if place.snoozed {
                s.snoozed_threads.push(id.to_owned());
            }
            match place.snooze {
                Some(mark) => s.snooze_marks.insert(id.to_owned(), mark),
                None => s.snooze_marks.remove(id),
            };
            match place.settle {
                Some(mark) => s.settle_marks.insert(id.to_owned(), mark),
                None => s.settle_marks.remove(id),
            };
            s.thread_order.retain(|other| other != id);
            if let Some(ix) = place.order {
                let ix = ix.min(s.thread_order.len());
                s.thread_order.insert(ix, id.to_owned());
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merged_pull_request_settles_its_chat_once() {
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let mut thread = engine
            .create_thread(&project.id, "PR", crate::Isolation::ProjectRoot)
            .unwrap();
        let settle = |engine: &Engine, id: &ThreadId, number, state| {
            engine.settle_for_pr(id, number, state).unwrap().is_some()
        };
        // Without a worktree the pull request is the project's, not the chat's.
        assert!(!settle(&engine, &thread.id, 7, "MERGED"));
        thread.worktree_path = Some(repo.path().display().to_string());
        engine.store().update_thread(&thread).unwrap();
        assert!(!settle(&engine, &thread.id, 7, "OPEN"));
        engine.set_auto_settle(thread.id.as_str(), false).unwrap();
        assert!(!settle(&engine, &thread.id, 7, "MERGED"));
        engine.set_auto_settle(thread.id.as_str(), true).unwrap();
        assert!(settle(&engine, &thread.id, 7, "MERGED"));
        // Brought back, it stays back until another pull request ends.
        engine.settle_threads(&[thread.id.as_str()], false).unwrap();
        assert!(!settle(&engine, &thread.id, 7, "MERGED"));
        assert!(settle(&engine, &thread.id, 8, "CLOSED"));
    }

    #[test]
    fn dragging_orders_a_list_and_moving_changes_it() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        engine.toggle_pin_thread("p").unwrap();
        engine.snooze_thread("a", None).unwrap();
        let s = engine
            .place_thread("a", SidebarList::Pinned, true, &ids(&["a", "p"]))
            .unwrap();
        assert_eq!(s.pinned_threads, ["a", "p"]);
        assert!(s.snoozed_threads.is_empty());
        let s = engine
            .place_thread("a", SidebarList::Settled, true, &ids(&["a"]))
            .unwrap();
        assert!(s.settle_marks["a"].settled);
        assert_eq!(
            (s.pinned_threads, s.thread_order),
            (ids(&["p"]), ids(&["a"]))
        );
        // Ids the list does not show keep their places.
        let mut list = ids(&["x", "b", "hidden", "c"]);
        reorder(&mut list, &ids(&["c", "b"]));
        assert_eq!(list, ids(&["x", "c", "b", "hidden"]));
    }

    #[test]
    fn a_settled_chat_returns_to_its_pin() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        for id in ["a", "b", "c"] {
            engine.toggle_pin_thread(id).unwrap();
        }
        engine.snooze_thread("b", Some(9)).unwrap();
        let before = engine.settings().unwrap();
        let place = before.placement("b");
        engine.settle_threads(&["b"], true).unwrap();
        let after = engine.restore_placement("b", place).unwrap();
        assert_eq!(after.pinned_threads, before.pinned_threads);
        assert_eq!(after.snoozed_threads, before.snoozed_threads);
        assert_eq!(after.snooze_marks, before.snooze_marks);
        assert!(after.settle_marks.is_empty());
    }
}
