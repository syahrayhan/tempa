//! Where each chat sits in the sidebar, so a move can be taken back.

use perihelion_core::{ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::{AppSettings, SettleMark};
use crate::settle::{PullNow, ended, same_pull};
use crate::snooze::SnoozeMark;

/// A sidebar list that chats can be dragged into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarList {
    Pinned,
    Active,
    Settled,
}

/// Order keys are Unix milliseconds scaled up, so a chat dropped between two
/// others gets a key of its own and theirs stay as they are.
// shortcut: about 20 drops into one 1 ms gap tie two keys; renumber then.
const KEY_SCALE: i64 = 1 << 20;

/// Where a chat sorts in Active and Settled, greater first: where it was
/// dropped, else by its last change.
pub fn order_key(dragged: Option<i64>, updated_at: i64) -> i64 {
    dragged.unwrap_or_else(|| updated_at.saturating_mul(KEY_SCALE))
}

/// A key for a chat dropped between `above` and `below`; `None` with neither.
fn key_between(above: Option<i64>, below: Option<i64>) -> Option<i64> {
    let second = 1000 * KEY_SCALE;
    match (above, below) {
        (Some(above), Some(below)) => Some(below + (above - below) / 2),
        (Some(above), None) => Some(above.saturating_sub(second)),
        (None, Some(below)) => Some(below.saturating_add(second)),
        (None, None) => None,
    }
}

/// One chat's saved place in the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// Its position among the pinned chats.
    pinned: Option<usize>,
    snoozed: bool,
    snooze: Option<SnoozeMark>,
    settle: Option<SettleMark>,
    key: Option<i64>,
}

impl AppSettings {
    /// What [`Engine::restore_placement`] needs to undo a change to `id`.
    pub fn placement(&self, id: &str) -> Placement {
        Placement {
            pinned: self.pinned_threads.iter().position(|other| other == id),
            snoozed: self.snoozed_threads.iter().any(|other| other == id),
            snooze: self.snooze_marks.get(id).copied(),
            settle: self.settle_marks.get(id).copied(),
            key: self.thread_keys.get(id).copied(),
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

    /// Settles a chat once when its pull request merged or closed. Without a
    /// worktree of its own the branch is the project's, so only a pull request
    /// opened or linked there counts. Another linked one that is open holds it
    /// back, and so does an end before the chat or the user's last word in it,
    /// or one at an unknown time. `None` when nothing changed.
    pub fn settle_for_pr(&self, id: &ThreadId, pull: &PullNow) -> Result<Option<AppSettings>> {
        let (number, state) = (pull.number, pull.state.as_str());
        if !ended(state) {
            return Ok(None);
        }
        let thread = self.thread_of(id)?;
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Ok(None);
        }
        let key = id.to_string();
        let settings = self.settings()?;
        if (state == "MERGED" && !settings.auto_settle_merged)
            || settings.keep_active.contains(&key)
            || settings.pinned_threads.contains(&key)
            || settings.settled_prs.get(&key) == Some(&number)
            || self.watches_any(id)
        {
            return Ok(None);
        }
        let links = self.pull_links(id)?;
        let owned = thread.worktree_path.is_some()
            || links
                .iter()
                .any(|(item, link)| same_pull(&item.url, &pull.url) && link.opened_here());
        let open_beside = links
            .iter()
            .any(|(item, link)| !same_pull(&item.url, &pull.url) && !ended(&link.state));
        if !owned || open_beside {
            return Ok(None);
        }
        // A chat brought back after a snooze counts from that snooze, as T3.
        let brought_back = settings.settle_marks.get(&key).is_some_and(|m| !m.settled);
        let snoozed_at = settings
            .snooze_marks
            .get(&key)
            .filter(|_| brought_back)
            .map_or(0, |snooze| snooze.at);
        if pull.ended_at == 0 || pull.ended_at < self.spoken_at(&thread)?.max(snoozed_at) {
            return Ok(None);
        }
        let mark = SettleMark {
            settled: true,
            at: perihelion_core::now_ms(),
        };
        self.update_settings(|s| {
            s.settled_prs.insert(key.clone(), number);
            s.settle_marks.insert(key.clone(), mark);
            s.thread_keys.remove(&key);
            s.snoozed_threads.retain(|other| *other != key);
            s.snooze_marks.remove(&key);
        })
        .map(Some)
    }

    /// Puts `id` in `list`, between the chats `above` and `below` it there.
    /// Only `id`'s own place is saved, so the chats the sidebar does not show
    /// stay where they are. `moved` says it came from somewhere else, which
    /// pins, settles, wakes or brings it back.
    pub fn place_thread(
        &self,
        id: &str,
        list: SidebarList,
        moved: bool,
        above: Option<&str>,
        below: Option<&str>,
    ) -> Result<AppSettings> {
        let at = perihelion_core::now_ms();
        let keys = self.settings()?.thread_keys;
        let key_of = |other: Option<&str>| -> Result<Option<i64>> {
            let Some(other) = other else { return Ok(None) };
            Ok(Some(match keys.get(other) {
                Some(key) => *key,
                None => order_key(None, self.thread_of(&other.to_owned().into())?.updated_at),
            }))
        };
        // Pins are a list of their own and need no key.
        let key = match list {
            SidebarList::Pinned => None,
            _ => key_between(key_of(above)?, key_of(below)?),
        };
        self.update_settings(|s| {
            if moved {
                s.pinned_threads.retain(|other| other != id);
                s.snoozed_threads.retain(|other| other != id);
                s.snooze_marks.remove(id);
                s.thread_keys.remove(id);
                if list != SidebarList::Pinned {
                    let settled = list == SidebarList::Settled;
                    s.settle_marks
                        .insert(id.to_owned(), SettleMark { settled, at });
                }
            }
            if list == SidebarList::Pinned {
                let pins = &mut s.pinned_threads;
                pins.retain(|other| other != id);
                let find = |other: Option<&str>| pins.iter().position(|pin| Some(&**pin) == other);
                let ix = find(above)
                    .map(|ix| ix + 1)
                    .or_else(|| find(below))
                    .unwrap_or(pins.len());
                pins.insert(ix, id.to_owned());
            } else if let Some(key) = key {
                s.thread_keys.insert(id.to_owned(), key);
            }
        })
    }

    /// Forgets the dragged place of chats that started working, so they come
    /// back to the top of Active.
    pub fn forget_thread_order(&self, ids: &[&str]) -> Result<AppSettings> {
        self.update_settings(|s| {
            s.thread_keys.retain(|id, _| !ids.contains(&id.as_str()));
        })
    }

    /// Puts `id` back where [`AppSettings::placement`] saw it.
    pub fn restore_placement(&self, id: &str, place: Placement) -> Result<AppSettings> {
        self.restore_placements(&[(id, place)])
    }

    /// [`Engine::restore_placement`] for each chat in turn, in one write.
    pub fn restore_placements(&self, places: &[(&str, Placement)]) -> Result<AppSettings> {
        self.update_settings(|s| {
            for (id, place) in places {
                s.restore(id, *place);
            }
        })
    }
}

impl AppSettings {
    fn restore(&mut self, id: &str, place: Placement) {
        self.pinned_threads.retain(|other| other != id);
        if let Some(ix) = place.pinned {
            let ix = ix.min(self.pinned_threads.len());
            self.pinned_threads.insert(ix, id.to_owned());
        }
        self.snoozed_threads.retain(|other| other != id);
        if place.snoozed {
            self.snoozed_threads.push(id.to_owned());
        }
        match place.snooze {
            Some(mark) => self.snooze_marks.insert(id.to_owned(), mark),
            None => self.snooze_marks.remove(id),
        };
        match place.settle {
            Some(mark) => self.settle_marks.insert(id.to_owned(), mark),
            None => self.settle_marks.remove(id),
        };
        match place.key {
            Some(key) => self.thread_keys.insert(id.to_owned(), key),
            None => self.thread_keys.remove(id),
        };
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
        let settle_at = |engine: &Engine, id: &ThreadId, number, state: &str, ended_at| {
            let pull = PullNow {
                url: format!("https://github.com/o/r/pull/{number}"),
                number,
                state: state.into(),
                ended_at,
            };
            engine.settle_for_pr(id, &pull).unwrap().is_some()
        };
        let settle = |engine: &Engine, id: &ThreadId, number, state| {
            settle_at(engine, id, number, state, perihelion_core::now_ms() + 1000)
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

        // One that ended before the chat was made, or at an unknown time, is
        // not the chat's.
        engine.settle_threads(&[thread.id.as_str()], false).unwrap();
        assert!(!settle_at(
            &engine,
            &thread.id,
            9,
            "MERGED",
            thread.created_at - 1
        ));
        assert!(!settle_at(&engine, &thread.id, 9, "MERGED", 0));
        // Nor one from before the snooze the chat was brought back from.
        engine
            .update_settings(|s| {
                let snooze = SnoozeMark {
                    at: thread.created_at + 5000,
                    until: None,
                };
                s.snooze_marks.insert(thread.id.to_string(), snooze);
            })
            .unwrap();
        assert!(!settle_at(
            &engine,
            &thread.id,
            9,
            "MERGED",
            thread.created_at + 4000
        ));
        assert!(settle_at(
            &engine,
            &thread.id,
            9,
            "MERGED",
            thread.created_at + 5000
        ));
    }

    #[test]
    fn dragging_saves_only_the_moved_chat_s_place() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        engine.toggle_pin_thread("p").unwrap();
        engine.snooze_thread("a", None).unwrap();
        let s = engine
            .place_thread("a", SidebarList::Pinned, true, None, Some("p"))
            .unwrap();
        assert_eq!(s.pinned_threads, ids(&["a", "p"]));
        assert!(s.snoozed_threads.is_empty());
        let s = engine
            .place_thread("a", SidebarList::Pinned, false, Some("p"), None)
            .unwrap();
        assert_eq!(s.pinned_threads, ids(&["p", "a"]));
        let s = engine
            .place_thread("a", SidebarList::Settled, true, None, None)
            .unwrap();
        assert!(s.settle_marks["a"].settled);
        assert_eq!((s.pinned_threads, s.thread_keys.len()), (ids(&["p"]), 0));
        // Between two chats never dragged, only the moved one gets a key.
        let project_dir = tempfile::tempdir().unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let [older, newer] = ["Older", "Newer"].map(|title| {
            let mut thread = engine
                .create_thread(&project.id, title, crate::Isolation::ProjectRoot)
                .unwrap();
            thread.updated_at = if title == "Older" { 10 } else { 20 };
            engine.store().update_thread(&thread).unwrap();
            thread.id.to_string()
        });
        let s = engine
            .place_thread("a", SidebarList::Active, true, Some(&newer), Some(&older))
            .unwrap();
        assert_eq!(s.thread_keys.keys().collect::<Vec<_>>(), ["a"]);
        let key = s.thread_keys["a"];
        assert!(order_key(None, 10) < key && key < order_key(None, 20));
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
