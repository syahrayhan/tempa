//! The recent-chat switcher: which chats it lists and how its keys move
//! through them. A tap switches to the previous chat; a held Ctrl shows the list.

use perihelion_core::ThreadId;

pub const RECENT_THREAD_LIMIT: usize = 10;

/// Puts `id` at the front of this window's visits.
pub fn record_visit(visits: &mut Vec<ThreadId>, id: &ThreadId) {
    visits.retain(|visit| visit != id);
    visits.insert(0, id.clone());
}

/// The visits that can still be opened, then `recent` chats by last use up to
/// the limit. Visits are never cut. Also returns how many were visits.
pub fn recent_thread_list(
    visits: &[ThreadId],
    recent: &[(ThreadId, i64)],
) -> (Vec<ThreadId>, usize) {
    let openable = |id: &ThreadId| recent.iter().any(|(other, _)| other == id);
    let mut list: Vec<ThreadId> = visits.iter().filter(|id| openable(id)).cloned().collect();
    let own = list.len();
    let mut by_use: Vec<&(ThreadId, i64)> = recent.iter().collect();
    by_use.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
    for (id, _) in by_use {
        if list.len() >= RECENT_THREAD_LIMIT {
            break;
        }
        if !list.contains(id) {
            list.push(id.clone());
        }
    }
    (list, own)
}

/// An open switcher. `covered` says the window is not on the first chat, so
/// that one can be chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switcher {
    pub order: Vec<ThreadId>,
    pub highlight: usize,
    pub shown: bool,
    pub covered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherEvent {
    Tab { backwards: bool },
    Show,
    Commit,
    Choose(usize),
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitcherResult {
    Open,
    /// Closed, switching to the chat if there is one.
    Closed(Option<ThreadId>),
}

impl Switcher {
    /// `None` when there is nothing to switch to.
    pub fn open(
        order: Vec<ThreadId>,
        backwards: bool,
        covered: bool,
        own_count: usize,
    ) -> Option<Self> {
        if order.is_empty() || (order.len() == 1 && !covered) {
            return None;
        }
        let highlight = match (covered, backwards) {
            (true, _) => 0,
            // Back to the oldest of this window's visits.
            (false, true) if own_count >= 2 => own_count - 1,
            (false, true) => order.len() - 1,
            (false, false) => 1,
        };
        Some(Self {
            order,
            highlight,
            shown: false,
            covered,
        })
    }

    pub fn update(&mut self, event: SwitcherEvent) -> SwitcherResult {
        let count = self.order.len();
        match event {
            SwitcherEvent::Tab { backwards } => {
                let step = if backwards { count - 1 } else { 1 };
                self.highlight = (self.highlight + step) % count;
                self.shown = true;
                SwitcherResult::Open
            }
            SwitcherEvent::Show => {
                self.shown = true;
                SwitcherResult::Open
            }
            SwitcherEvent::Commit => self.choose(self.highlight),
            SwitcherEvent::Choose(index) => self.choose(index),
            SwitcherEvent::Cancel => SwitcherResult::Closed(None),
        }
    }

    fn choose(&self, index: usize) -> SwitcherResult {
        let target = self.order.get(index).filter(|_| index != 0 || self.covered);
        SwitcherResult::Closed(target.cloned())
    }
}

/// What a key pressed while the list is open does. The list lasts while Ctrl is
/// held. `command` is `Some(backwards)` when the key is one of the two
/// recent-thread shortcuts.
pub fn switcher_key(
    key: &str,
    control: bool,
    shift: bool,
    command: Option<bool>,
) -> Option<SwitcherEvent> {
    if key == "escape" {
        return Some(SwitcherEvent::Cancel);
    }
    // Ctrl's release was missed, such as over another window.
    if !control {
        return Some(SwitcherEvent::Commit);
    }
    if let Some(backwards) = command {
        return Some(SwitcherEvent::Tab { backwards });
    }
    match key {
        "tab" => Some(SwitcherEvent::Tab { backwards: shift }),
        "up" => Some(SwitcherEvent::Tab { backwards: true }),
        "down" => Some(SwitcherEvent::Tab { backwards: false }),
        "enter" => Some(SwitcherEvent::Commit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> ThreadId {
        ThreadId::from(name.to_owned())
    }

    fn keys(n: usize) -> Vec<ThreadId> {
        (0..n).map(|i| id(&format!("t{i}"))).collect()
    }

    fn tap(order: Vec<ThreadId>, backwards: bool, covered: bool) -> Option<ThreadId> {
        match Switcher::open(order, backwards, covered, 0)?.update(SwitcherEvent::Commit) {
            SwitcherResult::Closed(target) => target,
            SwitcherResult::Open => unreachable!("a commit closes"),
        }
    }

    #[test]
    fn a_tap_goes_to_the_previous_thread_or_the_covered_one() {
        assert_eq!(tap(keys(4), false, false), Some(id("t1")));
        assert_eq!(tap(keys(3), true, true), Some(id("t0")));
        assert_eq!(tap(keys(1), false, true), Some(id("t0")));
        assert_eq!(tap(keys(1), false, false), None);
        assert_eq!(tap(Vec::new(), false, false), None);
    }

    #[test]
    fn back_goes_to_the_oldest_of_this_windows_visits_else_the_last_row() {
        let highlight = |own| {
            Switcher::open(keys(10), true, false, own)
                .unwrap()
                .highlight
        };
        assert_eq!(highlight(3), 2);
        assert_eq!(highlight(1), 9);
    }

    #[test]
    fn tab_wraps_both_ways_and_shows_the_list() {
        let open = || Switcher::open(keys(3), false, false, 0).unwrap();
        let tab = |switcher: &mut Switcher, backwards| {
            switcher.update(SwitcherEvent::Tab { backwards });
            switcher.highlight
        };
        let mut forward = open();
        assert_eq!(tab(&mut forward, false), 2);
        assert!(forward.shown);
        assert_eq!(tab(&mut forward, false), 0);
        let mut back = open();
        tab(&mut back, true);
        assert_eq!(tab(&mut back, true), 2);
    }

    #[test]
    fn keys_commit_when_ctrl_was_released_and_cycle_on_a_bound_enter() {
        assert_eq!(
            switcher_key("tab", false, false, None),
            Some(SwitcherEvent::Commit)
        );
        assert_eq!(
            switcher_key("enter", true, false, Some(false)),
            Some(SwitcherEvent::Tab { backwards: false })
        );
        assert_eq!(
            switcher_key("tab", true, true, None),
            Some(SwitcherEvent::Tab { backwards: true })
        );
        assert_eq!(
            switcher_key("escape", true, false, None),
            Some(SwitcherEvent::Cancel)
        );
        assert_eq!(switcher_key("x", true, false, None), None);
    }

    #[test]
    fn visits_lead_and_recent_use_fills_to_the_limit() {
        let recent = |names: &[(&str, i64)]| -> Vec<(ThreadId, i64)> {
            names.iter().map(|(name, used)| (id(name), *used)).collect()
        };
        // A visit that can no longer be opened is left out.
        let (list, own) = recent_thread_list(
            &[id("c"), id("b"), id("a")],
            &recent(&[("a", 0), ("c", 0), ("f0", 0), ("f1", 1)]),
        );
        assert_eq!(list, [id("c"), id("a"), id("f1"), id("f0")]);
        assert_eq!(own, 2);

        let fill: Vec<(ThreadId, i64)> = (0..12).map(|i| (id(&format!("f{i}")), i)).collect();
        let (list, _) = recent_thread_list(&[id("f1"), id("f0")], &fill);
        assert_eq!(list.len(), RECENT_THREAD_LIMIT);
        assert_eq!(list[2], id("f11"));
        assert_eq!(list[9], id("f4"));

        // Visits are never cut, and nothing is added past the limit.
        let visits: Vec<ThreadId> = (0..11).map(|i| id(&format!("f{i}"))).collect();
        let (list, own) = recent_thread_list(&visits, &fill);
        assert_eq!((list, own), (visits, 11));

        let mut mine = vec![id("a"), id("b")];
        record_visit(&mut mine, &id("b"));
        assert_eq!(mine, [id("b"), id("a")]);
    }
}
