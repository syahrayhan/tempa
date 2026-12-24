//! Where each chat sits in the sidebar, so a move can be taken back.

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::{AppSettings, SettleMark};
use crate::snooze::SnoozeMark;

/// One chat's saved place in the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// Its position among the pinned chats.
    pinned: Option<usize>,
    snoozed: bool,
    snooze: Option<SnoozeMark>,
    settle: Option<SettleMark>,
}

impl AppSettings {
    /// What [`Engine::restore_placement`] needs to undo a change to `id`.
    pub fn placement(&self, id: &str) -> Placement {
        Placement {
            pinned: self.pinned_threads.iter().position(|other| other == id),
            snoozed: self.snoozed_threads.iter().any(|other| other == id),
            snooze: self.snooze_marks.get(id).copied(),
            settle: self.settle_marks.get(id).copied(),
        }
    }
}

impl Engine {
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
