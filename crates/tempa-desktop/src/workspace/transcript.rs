//! Map history items to variable-height GPUI list rows. A folded trace costs one
//! row regardless of how many steps it contains. Only data changes rebuild the
//! index; scrolling reuses it and asks GPUI to render the visible rows.
use super::*;
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Item(usize),
    Indented(usize),
    Header {
        start: usize,
        end: usize,
        folded: bool,
    },
}

impl Row {
    pub fn item(self) -> usize {
        match self {
            Self::Item(i) | Self::Indented(i) => i,
            Self::Header { start, .. } => start,
        }
    }
}

#[derive(Default)]
pub(super) struct Rows {
    pub entries: Vec<Row>,
    pub markers: Vec<usize>,
    pub bookmarked: Vec<usize>,
}

impl Rows {
    fn new(items: &[Item], running: bool, expanded: &HashSet<ItemId>) -> Self {
        let mut entries = Vec::new();
        let mut cursor = 0;
        for run in trace_runs(items, TRACE_RUN_MIN) {
            entries.extend((cursor..run.start).map(Row::Item));
            let live = (running && run.end == items.len())
                || items[run.clone()]
                    .iter()
                    .any(|item| item.status == ItemStatus::InProgress);
            if live {
                entries.extend(run.clone().map(Row::Item));
            } else {
                let folded = !expanded.contains(&items[run.start].id);
                entries.push(Row::Header {
                    start: run.start,
                    end: run.end,
                    folded,
                });
                if !folded {
                    entries.extend((run.start + 1..run.end).map(Row::Indented));
                }
            }
            cursor = run.end;
        }
        entries.extend((cursor..items.len()).map(Row::Item));
        Self {
            entries,
            markers: markers::marker_positions(items),
            bookmarked: Vec::new(),
        }
    }

    // Prompts always have their own row. Interior trace steps map to their header.
    pub fn row_for(&self, item: usize) -> usize {
        self.entries
            .partition_point(|row| row.item() <= item)
            .saturating_sub(1)
    }
}

#[derive(Default)]
pub(super) struct Index {
    rows: RefCell<Option<Rc<Rows>>>,
    dirty_from: Cell<Option<usize>>,
}

impl Index {
    pub fn changed(&self, item: usize) {
        self.dirty_from.set(Some(
            self.dirty_from.get().map_or(item, |old| old.min(item)),
        ));
    }

    pub fn sync(&self, open: &OpenThread, state: &gpui_kit::ListState) -> Rc<Rows> {
        let mut cached = self.rows.borrow_mut();
        let dirty = self.dirty_from.take();
        if let Some(rows) = &*cached
            && dirty.is_none()
        {
            return rows.clone();
        }
        let mut new = Rows::new(&open.items, open.running.is_some(), &open.expanded_runs);
        new.bookmarked = new
            .markers
            .iter()
            .enumerate()
            .filter_map(|(marker, &i)| open.bookmarks.contains(&open.items[i].id).then_some(marker))
            .collect();
        let new = Rc::new(new);
        if let Some(old) = &*cached {
            let a = &old.entries;
            let b = &new.entries;
            let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            let suffix = a[prefix..]
                .iter()
                .rev()
                .zip(b[prefix..].iter().rev())
                .take_while(|(x, y)| x == y)
                .count();
            if prefix + suffix != a.len() || prefix + suffix != b.len() {
                state.splice(prefix..a.len() - suffix, b.len() - prefix - suffix);
            }
            if !b.is_empty() {
                // Text may have grown without changing the row shape. Keep its
                // logical scroll anchor; do not reset the list on streaming updates.
                let start = new.row_for(dirty.unwrap_or(0));
                state.remeasure_items(start..b.len() + 1);
            }
        } else {
            // Include one footer row for working/permission/changes cards. A hint
            // makes scroll position useful before distant messages are measured.
            state.reset_with_uniform_height(new.entries.len() + 1, scroll::ROW_HINT);
            state.set_follow_mode(gpui_kit::FollowMode::Tail);
        }
        *cached = Some(new.clone());
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: ItemKind) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: String::new(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    #[test]
    fn long_folded_trace_costs_one_row_and_marker_jumps_stay_exact() {
        let mut items = vec![item(ItemKind::UserMessage)];
        items.extend((0..10_000).map(|_| item(ItemKind::ToolCall)));
        items.push(item(ItemKind::UserMessage));
        let rows = Rows::new(&items, false, &HashSet::new());
        assert_eq!(rows.entries.len(), 3);
        assert_eq!(rows.markers, [0, 10_001]);
        assert_eq!(rows.row_for(9_999), 1);
        assert_eq!(rows.row_for(rows.markers[1]), 2);
        assert_eq!(rows.entries[2].item(), 10_001);
    }

    #[test]
    fn completed_expanded_live_and_running_tail_traces_keep_their_steps() {
        let mut items: Vec<_> = (0..3).map(|_| item(ItemKind::Reasoning)).collect();
        let expanded = HashSet::from([items[0].id.clone()]);
        let rows = Rows::new(&items, false, &expanded);
        assert_eq!(
            rows.entries,
            [
                Row::Header {
                    start: 0,
                    end: 3,
                    folded: false
                },
                Row::Indented(1),
                Row::Indented(2)
            ]
        );
        let live = [Row::Item(0), Row::Item(1), Row::Item(2)];
        assert_eq!(Rows::new(&items, true, &HashSet::new()).entries, live);
        items[1].status = ItemStatus::InProgress;
        items.push(item(ItemKind::AssistantMessage));
        assert_eq!(
            &Rows::new(&items, false, &HashSet::new()).entries[..3],
            &live
        );
    }
}
