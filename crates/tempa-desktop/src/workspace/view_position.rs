//! Chat navigation remembers the visible history item, not a pixel offset
//! measured in a different conversation or an outdated row index.
use super::*;

pub(super) struct ViewPosition {
    anchor: Option<(ItemId, Pixels)>,
    expanded: HashSet<ItemId>,
    expanded_runs: HashSet<ItemId>,
}

impl Workspace {
    pub(super) fn park_view_position(&mut self) {
        let Some(open) = &self.open else { return };
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let offset = self.transcript_scroll.logical_scroll_top();
        let anchor = (!self.transcript_scroll.is_following_tail())
            .then(|| rows.entries.get(offset.item_ix))
            .flatten()
            .and_then(|row| open.items.get(row.item()))
            .map(|item| (item.id.clone(), offset.offset_in_item));
        self.view_positions.insert(
            open.thread.id.clone(),
            ViewPosition {
                anchor,
                expanded: open.expanded.clone(),
                expanded_runs: open.expanded_runs.clone(),
            },
        );
    }

    pub(super) fn restore_view_position(&mut self) {
        let Some(open) = &mut self.open else { return };
        let Some(saved) = self.view_positions.remove(&open.thread.id) else {
            return;
        };
        open.expanded = saved.expanded;
        open.expanded_runs = saved.expanded_runs;
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        if let Some((id, offset)) = saved.anchor
            && let Some(index) = open.items.iter().position(|item| item.id == id)
        {
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Normal);
            self.transcript_scroll.scroll_to(gpui_kit::ListOffset {
                item_ix: rows.row_for(index),
                offset_in_item: offset,
            });
        }
    }
}
